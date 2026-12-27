//! Between the good end of a turn and "completed": unread messages are delivered and the slot's check command runs.
//! Either may start another turn. The subagent counts as running all along.

use super::messaging::{format_messages, MAX_PEER_TURNS};
use super::*;

const CHECK_TIMEOUT: Duration = Duration::from_secs(600);
/// The end of a check's output that is kept and shown to the worker.
const CHECK_OUTPUT: usize = 8 << 10;
/// How long a backend may take from the result of a turn to being ready for the next one.
const SETTLE: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 5000 });
/// Claude Code reports idle once more, on its own; after a new prompt that would look like the end of its turn.
const GRACE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 250 });

fn tail(text: &str) -> String {
    let text = text.trim_end();
    if text.len() <= CHECK_OUTPUT {
        return text.to_string();
    }
    let mut from = text.len() - CHECK_OUTPUT;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    format!("[earlier output left out]\n{}", &text[from..])
}

impl SubagentRecord {
    fn has_deliverable_messages(&self) -> bool {
        !self.inbox.is_empty() && self.peer_turns < MAX_PEER_TURNS
    }

    pub(super) fn needs_finishing(&self) -> bool {
        !self.check_command.is_empty() || self.has_deliverable_messages()
    }

    /// Prepares the record for a turn that adds to the present output.
    pub(super) fn continue_output(&mut self) {
        if !self.output.is_empty() {
            self.output.truncate(self.output.trim_end().len());
            self.output.push_str("\n\n");
        }
        self.turn_start = self.output.len();
        self.streaming_delta = false;
    }
}

impl OrchestratorInner {
    /// Runs `f` on the record if it is still the one that is finishing.
    fn finishing<T>(
        &self,
        id: &str,
        gen: u64,
        f: impl FnOnce(&mut SubagentRecord) -> T,
    ) -> Option<T> {
        let (lock, _) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.subagents
            .iter_mut()
            .find(|r| r.id == id && r.gen == gen && r.finishing)
            .map(f)
    }

    /// On its own thread: a check takes time, and a backend may hold a lock while it reports the end of a turn.
    pub(super) fn start_finishing(self: &Arc<Self>, id: &str, gen: u64) {
        let (inner, id) = (Arc::clone(self), id.to_string());
        std::thread::spawn(move || inner.finish_turn(&id, gen));
    }

    fn finish_turn(self: &Arc<Self>, id: &str, mut gen: u64) {
        let messages = self.finishing(id, gen, |r| {
            if !r.has_deliverable_messages() {
                return Vec::new();
            }
            r.peer_turns += 1;
            std::mem::take(&mut r.inbox)
        });
        let Some(messages) = messages else { return };
        let mut undeliverable = false;
        if !messages.is_empty() {
            if self
                .follow_up(id, &mut gen, &format_messages(&messages))
                .is_ok()
            {
                return;
            }
            self.put_back(id, messages);
            undeliverable = true;
        }

        let Some((command, cwd, retries, attempts)) = self.finishing(id, gen, |r| {
            r.push_live_line(format!("[check] {}", r.check_command));
            let attempts = r.check.as_ref().map_or(0, |c| c.attempts) + 1;
            (
                r.check_command.clone(),
                r.cwd.clone(),
                r.check_retries,
                attempts,
            )
        }) else {
            return;
        };
        if command.is_empty() {
            return self.complete(id, gen, None, undeliverable);
        }
        self.emit_snapshot(id);
        let run = hooks::run_shell(
            &command,
            &cwd,
            CHECK_TIMEOUT,
            || self.finishing(id, gen, |_| ()).is_none() || self.shutdown.load(Ordering::Acquire),
            |pid| {
                self.finishing(id, gen, |r| r.check_pid = Some(pid));
            },
        );
        let check = match run {
            Ok((status, out)) => CheckResult {
                passed: status.is_some_and(|s| s.success()),
                attempts,
                exit_code: status.and_then(|s| s.code()),
                output: match status {
                    Some(_) => tail(&out),
                    None => format!("{}\n[stopped: it took too long]", tail(&out)),
                },
            },
            Err(e) => CheckResult {
                passed: false,
                attempts,
                exit_code: None,
                output: format!("The check could not be started: {e}"),
            },
        };
        {
            let (lock, _) = &*self.state;
            // Also when it was stopped meanwhile: the process is gone now.
            if let Some(r) = lock
                .lock()
                .unwrap()
                .subagents
                .iter_mut()
                .find(|r| r.id == id)
            {
                r.check_pid = None;
            }
        }
        let stored = self.finishing(id, gen, |r| {
            r.push_live_line(format!(
                "[check {}] attempt {attempts}",
                if check.passed { "passed" } else { "failed" }
            ));
            r.check = Some(check.clone());
        });
        if stored.is_none() {
            return;
        }
        self.log(
            "check",
            json!({"id": id, "command": command, "passed": check.passed, "attempt": attempts,
                "exit_code": check.exit_code, "output": check.output}),
        );
        if check.passed {
            return self.complete(id, gen, None, undeliverable);
        }
        let code = check
            .exit_code
            .map_or("no exit code".into(), |c| format!("exit code {c}"));
        let mut error = format!("Check failed after {attempts} attempt(s), {code}: {command}");
        if attempts <= retries {
            let prompt = format!(
                "Your work is not finished: the check `{command}` failed ({code}). Fix the cause, not the check. \
                 It runs again when you are done.\n\nIts output:\n{}",
                check.output
            );
            match self.follow_up(id, &mut gen, &prompt) {
                Ok(()) => return,
                Err(e) => error.push_str(&format!(" (could not send it back: {e})")),
            }
        }
        self.complete(id, gen, Some(error), true);
    }

    /// Starts another turn of a finishing subagent. On failure it is still finishing, maybe with a new `gen`.
    fn follow_up(self: &Arc<Self>, id: &str, gen: &mut u64, text: &str) -> Result<(), String> {
        {
            let (lock, cvar) = &*self.state;
            let st = lock.lock().unwrap();
            let waiting = |st: &mut OrchState| {
                st.subagents
                    .iter()
                    .any(|r| r.id == id && r.gen == *gen && r.finishing && !r.settled)
            };
            drop(cvar.wait_timeout_while(st, SETTLE, waiting).unwrap());
        }
        std::thread::sleep(GRACE);
        let (loaded, resume, chat_seen) = self
            .finishing(id, *gen, |r| {
                let (loaded, resume) = r.loaded_or_resumable()?;
                r.finishing = false;
                r.settled = false;
                r.turn_active = false;
                r.last_event = Instant::now();
                r.turns_sent += 1;
                r.error = None;
                r.continue_output();
                *gen = r.gen;
                Ok::<_, String>((loaded, resume, r.chat_seen))
            })
            .unwrap_or_else(|| Err("Stopped".to_string()))?;
        self.emit_snapshot(id);
        let prompt = self.state.0.lock().unwrap().with_posts(id, text);
        let sent = match loaded {
            Some(live) => Ok(live),
            None => self.resume_child(id, *gen, &resume.unwrap_or_default()),
        }
        .and_then(|live| live.send(&prompt, &[]).map(|()| live));
        match sent {
            // A stop meanwhile is final and has been reported.
            Ok(live) => {
                let _ = self.stop_if_stopped(id, &live);
                Ok(())
            }
            Err(e) => {
                let (lock, _) = &*self.state;
                let mut st = lock.lock().unwrap();
                if let Some(r) = st
                    .subagents
                    .iter_mut()
                    .find(|r| r.id == id && r.gen == *gen && r.status == "running")
                {
                    r.finishing = true;
                    r.chat_seen = chat_seen;
                }
                Err(e)
            }
        }
    }

    /// Ends the work of a finishing subagent, as failed when there is an `error`. Messages that came in since it was
    /// last asked for them get a turn first, unless they are `undeliverable`: later nothing would deliver them.
    fn complete(self: &Arc<Self>, id: &str, gen: u64, error: Option<String>, undeliverable: bool) {
        let mut late = false;
        let hook = self.finishing(id, gen, |r| {
            late = !undeliverable && r.has_deliverable_messages();
            if late {
                return None;
            }
            r.finishing = false;
            r.status = if error.is_some() {
                "failed"
            } else {
                "completed"
            }
            .to_string();
            r.error = error;
            r.duration_ms = r.started_at.elapsed().as_millis() as u64;
            self.retire(r)
        });
        let Some(hook) = hook else { return };
        if late {
            return self.finish_turn(id, gen);
        }
        self.after_turn(id, hook);
        self.emit_snapshot(id);
    }

    /// Frees the slot of a subagent whose turn is over. Returns the stop hook's payload if it is due.
    pub(super) fn retire(&self, rec: &mut SubagentRecord) -> Option<StopHookPayload> {
        if rec.active_counted {
            rec.active_counted = false;
            self.global_active.fetch_sub(1, Ordering::AcqRel);
        }
        rec.running_tools.clear();
        if rec.finished_at.is_none() {
            rec.finished_at = Some(Instant::now());
        }
        if rec.duration_ms == 0 {
            rec.duration_ms = rec.started_at.elapsed().as_millis() as u64;
        }
        (!std::mem::replace(&mut rec.stop_hook_fired, true)).then(|| rec.stop_hook_payload())
    }

    /// What follows once a turn is over and the state is unlocked again.
    pub(super) fn after_turn(&self, id: &str, hook: Option<StopHookPayload>) {
        self.log_end(id);
        if let Some(payload) = hook {
            run_stop_hook(payload, &self.parent_emit);
        }
        self.state.1.notify_all();
        self.unload_idle();
    }
}
