//! Follow-up messages, stopping, unloading and the budget cap.

use super::chat::USER;
use super::messaging::MAIN;
use super::*;

/// Who gives an idle subagent its next turn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnFrom {
    /// A new task from above: the previous output is replaced.
    Task,
    /// A message from above or from the user: a result the parent has not seen yet is kept.
    Parent,
    /// A message from any other agent: kept too, and counted against `MAX_PEER_TURNS`.
    Peer,
}

impl TurnFrom {
    /// For a message whose sender is `relation` to the receiver.
    pub(super) fn of(relation: &str) -> Self {
        match relation {
            "parent" | "ancestor" | USER => Self::Parent,
            _ => Self::Peer,
        }
    }
}

impl SubagentRecord {
    /// Whether another turn can continue its conversation, with a new process if need be.
    pub(super) fn resumable(&self) -> bool {
        self.live.is_some()
            || self.parked.is_some()
            || (!self.native_id.is_empty()
                && match self.backend.as_str() {
                    "claude" | "codex" | "gemini" => true,
                    "acp" | "antigravity" => self.can_reopen,
                    _ => false,
                })
    }

    /// The running process, or the options to resume the session with. The latter starts a new generation.
    #[allow(clippy::type_complexity)]
    pub(super) fn loaded_or_resumable(
        &mut self,
    ) -> Result<(Option<Arc<dyn Backend>>, Option<StartOpts>), String> {
        if let Some(live) = &self.live {
            return Ok((Some(Arc::clone(live)), None));
        }
        if !self.resumable() {
            return Err(format!("Subagent '{}' {UNLOADED}", self.id));
        }
        self.gen += 1;
        self.cost_base = self.cost_seen;
        let mut opts = self.start_opts.clone();
        opts.resume = self.native_id.clone();
        Ok((None, Some(opts)))
    }
}

impl Orchestrator {
    /// Set or clear the session cost/token budget cap flag.
    /// When `true`, `spawn_subagent` and `message_subagent` are rejected; crossing the cap also stops
    /// the subagents that are running.
    pub fn set_budget_exceeded(&self, exceeded: bool) {
        let was = self.inner.budget_exceeded.swap(exceeded, Ordering::AcqRel);
        if exceeded && !was {
            self.stop_all_running("Stopped: the session budget cap was reached", "budget");
        }
    }

    /// The user stops every running subagent, and with them spawns that are still starting.
    pub fn stop_running(&self, reason: &str) {
        self.stop_all_running(reason, USER);
    }

    fn stop_all_running(&self, reason: &str, by: &str) {
        let ids: Vec<String> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.stop_epoch += 1;
            st.subagents
                .iter()
                .filter(|r| r.status == "running")
                .map(|r| r.id.clone())
                .collect()
        };
        self.inner.stop_ids(&ids, ids.len(), Some(reason), by);
    }

    #[cfg(test)]
    /// Returns whether the session cost/token budget cap is currently exceeded.
    pub fn is_budget_exceeded(&self) -> bool {
        self.inner.budget_exceeded.load(Ordering::Acquire)
    }

    /// The user has written to the main chat: it may continue what they stopped before.
    pub fn user_wrote(&self) {
        let (lock, _) = &*self.inner.state;
        for r in &mut lock.lock().unwrap().subagents {
            r.held = false;
        }
    }

    /// A message from the user.
    pub fn message_subagent(&self, id: &str, message: &str) -> Result<Value, String> {
        {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            if let Some(r) = st.subagents.iter_mut().find(|r| r.id == id) {
                r.held = false;
            }
        }
        self.inner
            .message_subagent(&Caller::default(), &json!({"id": id, "message": message}))
    }

    pub fn stop_subagent(&self, id: &str) -> Result<Value, String> {
        self.inner
            .stop_as(&Caller::default(), &json!({"id": id}), USER)
    }

    /// Process groups of the subagents that are up, with servers they left running.
    pub fn live_pids(&self) -> Vec<u32> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .flat_map(|r| {
                let groups = r.live.as_ref().map(|b| b.stop_groups());
                groups.into_iter().flatten().chain(r.check_pid)
            })
            .collect()
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.stop_epoch += 1;
            st.subagents
                .iter()
                .filter(|r| r.status == "running" || r.live.is_some())
                .map(|r| r.id.clone())
                .collect()
        };
        self.inner.stop_ids(&ids, ids.len(), None, USER);
    }
}

impl OrchestratorInner {
    /// Stops backends taken out of their records. Never called with the state locked: a backend may hold its
    /// own lock while it emits an event.
    fn stop_backends(&self, lives: Vec<(String, Arc<dyn Backend>)>) {
        for (id, live) in lives {
            let pids = live.stop_groups();
            live.stop();
            let (lock, _) = &*self.state;
            if let Some(r) = lock
                .lock()
                .unwrap()
                .subagents
                .iter_mut()
                .find(|r| r.id == id)
            {
                r.last_pids = pids;
            }
        }
    }

    /// Unloads the longest-idle finished children beyond [`MAX_IDLE_LIVE`].
    pub(super) fn unload_idle(&self) {
        let is_idle = |st: &OrchState, r: &SubagentRecord| {
            r.status != "running"
                && r.bg_tasks == 0
                && !st.pending_permissions.iter().any(|p| p.subagent_id == r.id)
        };
        let (lock, _) = &*self.state;
        let mut idle: Vec<(Instant, String, u64, Arc<dyn Backend>)> = {
            let st = lock.lock().unwrap();
            st.subagents
                .iter()
                .filter(|r| is_idle(&st, r))
                .filter_map(|r| {
                    let since = r.finished_at.unwrap_or(r.started_at);
                    Some((since, r.id.clone(), r.gen, r.live.clone()?))
                })
                .collect()
        };
        // Backends that run one process per turn hold nothing while idle.
        idle.retain(|(_, _, _, live)| !live.pids().is_empty());
        if idle.len() <= MAX_IDLE_LIVE {
            return;
        }
        idle.sort_by_key(|(since, ..)| *since);
        idle.truncate(idle.len() - MAX_IDLE_LIVE);
        let mut lives = Vec::new();
        {
            let mut st = lock.lock().unwrap();
            for (_, id, gen, _) in idle {
                let Some(i) = st.subagents.iter().position(|r| r.id == id && r.gen == gen) else {
                    continue;
                };
                if is_idle(&st, &st.subagents[i]) {
                    let r = &mut st.subagents[i];
                    r.gen += 1;
                    lives.extend(r.live.take().map(|l| (id, l)));
                }
            }
        }
        self.stop_backends(lives);
    }

    /// A stop that lands between recording a child and sending its prompt finds no process to end when the
    /// backend starts one per turn. End it here instead.
    pub(super) fn stop_if_stopped(&self, id: &str, live: &Arc<dyn Backend>) -> Result<(), String> {
        let stopped = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.subagents
                .iter()
                .any(|r| r.id == id && r.status == "stopped")
        };
        if stopped {
            self.stop_backends(vec![(id.to_string(), Arc::clone(live))]);
            return Err("Stopped while the subagent was starting".to_string());
        }
        Ok(())
    }

    pub(super) fn message_subagent(
        self: &Arc<Self>,
        caller: &Caller,
        params: &Value,
    ) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'id' parameter".to_string())?
            .to_string();
        let message = params
            .get("message")
            .or_else(|| params.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required 'message' parameter".to_string())?
            .to_string();
        if message.trim().is_empty() {
            return Err("Subagent 'message' cannot be empty".to_string());
        }
        let res = self.start_turn(caller, &id, &message, TurnFrom::Task)?;
        self.log("task", json!({"id": id, "prompt": message}));
        Ok(res)
    }

    /// Gives an idle subagent another turn.
    pub(super) fn start_turn(
        self: &Arc<Self>,
        caller: &Caller,
        id: &str,
        message: &str,
        from: TurnFrom,
    ) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let (loaded, resume_opts, gen, prev, snap, prompt) = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            let idx = st.target(caller, id)?;

            if st.subagents[idx].status == "running" {
                return Err(match st.activity(&st.subagents[idx]) {
                    "waiting_for_approval" => {
                        "Subagent is already running and waits for the user to approve a tool call"
                    }
                    _ => "Subagent is already running",
                }
                .to_string());
            }
            if st.subagents[idx].held {
                return Err(format!(
                    "The user stopped subagent '{id}'. It can go on once the user has written again"
                ));
            }
            if !st.subagents[idx].resumable() {
                return Err(format!("Subagent '{id}' {UNLOADED}"));
            }

            let slot_id = st.subagents[idx].slot_id.clone();
            let slot_opt = st.schema.workers.iter().find(|w| w.id == slot_id).cloned();

            if st.schema.concurrent_cap_enabled {
                let cur = self.global_active.load(Ordering::Acquire);
                if cur >= st.schema.concurrent_cap {
                    return Err(format!(
                        "Concurrent max cap reached ({cur}/{})",
                        st.schema.concurrent_cap
                    ));
                }
            }

            let effective_session_limit = st.schema.session_limit.max(1);
            let session_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running")
                .count()
                + st.pending_spawns.len();
            if session_active >= effective_session_limit {
                return Err(format!(
                    "Per-session subagent limit reached ({session_active}/{effective_session_limit})"
                ));
            }

            let slot_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running" && r.slot_id == slot_id)
                .count()
                + st.pending_spawns
                    .values()
                    .filter(|sid| *sid == &slot_id)
                    .count();
            if let Some(slot) = slot_opt {
                let effective_slot_limit = slot.effective_session_limit(effective_session_limit);
                if slot_active >= effective_slot_limit {
                    return Err(format!(
                        "Slot '{slot_id}' session limit reached ({slot_active}/{effective_slot_limit})"
                    ));
                }
                if let Some(slot_cap) = slot.concurrent_limit {
                    if slot_active >= slot_cap {
                        return Err(format!(
                            "Slot '{slot_id}' concurrent limit reached ({slot_active}/{slot_cap})"
                        ));
                    }
                }
            }

            let mut guard = reserve_global_slot(
                &self.global_active,
                st.schema.concurrent_cap_enabled,
                st.schema.concurrent_cap,
            )?;

            let rec = &mut st.subagents[idx];
            let parent = rec.parent_id.as_deref().unwrap_or("");
            let keep = from != TurnFrom::Task && !rec.delivered_to.contains(parent);
            let prev = PrevTurn {
                status: rec.status.clone(),
                turns_sent: rec.turns_sent,
                stop_hook_fired: rec.stop_hook_fired,
                started_at: rec.started_at,
                finished_at: rec.finished_at,
                duration_ms: rec.duration_ms,
                output: rec.output.clone(),
                turn_start: rec.turn_start,
                peer_turns: rec.peer_turns,
                chat_seen: rec.chat_seen,
                check: rec.check.take(),
                delivered_to: std::mem::take(&mut rec.delivered_to),
                stopped_by: rec.stopped_by.clone(),
            };
            let (loaded, resume_opts) = rec.loaded_or_resumable()?;

            guard.disarm();
            rec.active_counted = true;
            rec.stop_hook_fired = false;
            rec.status = "running".to_string();
            rec.turns_sent += 1;
            rec.started_at = Instant::now();
            rec.finished_at = None;
            rec.duration_ms = 0;
            if !keep {
                rec.output.clear();
            }
            rec.continue_output();
            rec.settled = false;
            rec.peer_turns = if from == TurnFrom::Peer {
                rec.peer_turns + 1
            } else {
                0
            };
            rec.error = None;
            rec.turn_active = false;
            rec.last_event = Instant::now();
            rec.stopped_by = None;
            let gen = rec.gen;
            let snap = st.subagents[idx].snapshot(&st);
            let prompt = st.with_posts(id, message);
            (loaded, resume_opts, gen, prev, snap, prompt)
        };

        (self.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": snap,
        }));

        let sent = match (loaded, resume_opts) {
            (Some(live), _) => Ok(live),
            (None, opts) => self.resume_child(id, gen, &opts.unwrap_or_default()),
        }
        .and_then(|live| live.send(&prompt, &[]).map(|()| live));
        let err = match sent {
            Ok(live) => {
                self.stop_if_stopped(id, &live)?;
                return Ok(json!({
                    "id": id,
                    "status": "running",
                }));
            }
            Err(err) => err,
        };
        {
            let mut rolled_snap: Option<SubagentSnapshot> = None;
            {
                let (lock, cvar) = &*self.state;
                let mut st = lock.lock().unwrap();
                // Stopped meanwhile: that is final, so there is nothing to roll back.
                if let Some(idx) = st
                    .subagents
                    .iter()
                    .position(|r| r.id == id && r.status != "stopped")
                {
                    let rec = &mut st.subagents[idx];
                    if rec.active_counted {
                        rec.active_counted = false;
                        self.global_active.fetch_sub(1, Ordering::AcqRel);
                    }
                    rec.status = prev.status;
                    rec.turns_sent = prev.turns_sent;
                    rec.stop_hook_fired = prev.stop_hook_fired;
                    rec.started_at = prev.started_at;
                    rec.finished_at = prev.finished_at;
                    rec.duration_ms = prev.duration_ms;
                    rec.output = prev.output;
                    rec.turn_start = prev.turn_start;
                    rec.peer_turns = prev.peer_turns;
                    rec.chat_seen = prev.chat_seen;
                    rec.check = prev.check;
                    rec.delivered_to = prev.delivered_to;
                    rec.stopped_by = prev.stopped_by;
                    rec.error = Some(err.clone());
                    rolled_snap = Some(st.subagents[idx].snapshot(&st));
                }
                cvar.notify_all();
            }
            if let Some(s) = rolled_snap {
                (self.parent_emit)(json!({
                    "kind": "orch_subagent",
                    "subagent": s,
                }));
            }
        }
        Err(err)
    }

    /// Starts a new process that continues an unloaded child's session.
    pub(super) fn resume_child(
        self: &Arc<Self>,
        id: &str,
        gen: u64,
        opts: &StartOpts,
    ) -> Result<Arc<dyn Backend>, String> {
        // Two processes must not write one session at once.
        worktrees::wait_for_exit(&self.exiting_pids(id), Instant::now() + EXIT_WAIT);
        let parked = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.record(id).and_then(|r| r.parked.clone())
        };
        let mut opts = opts.clone();
        if !Path::new(&opts.cwd).is_dir() {
            return Err(format!("Its folder {} no longer exists", opts.cwd));
        }
        if let Some(parked) = parked {
            opts.history = Some(parked.history().ok_or("Its last turn is still stopping")?);
        }
        let live = (self.spawner)(&opts, self.child_emit(id, gen))?;
        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            if !self.shutdown.load(Ordering::Acquire) {
                if let Some(r) = st.subagents.iter_mut().find(|r| r.id == id && r.gen == gen) {
                    r.live = Some(Arc::clone(&live));
                    r.parked = None;
                    return Ok(live);
                }
            }
        }
        self.stop_backends(vec![(id.to_string(), live)]);
        Err("Stopped while the subagent was starting".to_string())
    }

    pub(super) fn stop_subagent(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        self.stop_as(caller, params, caller.id.as_deref().unwrap_or(MAIN))
    }

    fn stop_as(&self, caller: &Caller, params: &Value, by: &str) -> Result<Value, String> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'id' parameter".to_string())?
            .to_string();
        let ids = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.target(caller, &id)?;
            subtree(&st.subagents, &id)
        };
        self.stop_ids(&ids, 1, None, by);
        Ok(json!({
            "id": id,
            "status": "stopped",
            "also_stopped": ids[1..],
        }))
    }

    /// Stops `ids`. The first `named` become "stopped" whatever they were doing; the rest, stopped along with
    /// a parent, keep their result if they had finished.
    fn stop_ids(&self, ids: &[String], named: usize, reason: Option<&str>, by: &str) {
        let mut lives = Vec::new();
        let mut hook_payloads = Vec::new();
        let mut snaps = Vec::new();
        let dropped;
        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            for (n, id) in ids.iter().enumerate() {
                let Some(rec) = st.subagents.iter_mut().find(|r| &r.id == id) else {
                    continue;
                };
                rec.gen += 1;
                rec.finishing = false;
                rec.bg_tasks = 0;
                rec.running_tools.clear();
                if crate::backends::api::is_api_backend(&rec.backend) && rec.live.is_some() {
                    rec.parked = rec.live.clone();
                }
                lives.extend(rec.live.take().map(|l| (id.clone(), l)));
                if rec.active_counted {
                    rec.active_counted = false;
                    self.global_active.fetch_sub(1, Ordering::AcqRel);
                }
                if rec.status == "running" {
                    if let Some(reason) = reason {
                        rec.error = Some(reason.to_string());
                    }
                }
                if n < named || rec.status == "running" {
                    rec.status = "stopped".to_string();
                    rec.stopped_by = Some(by.to_string());
                    rec.held = by == USER;
                }
                if rec.finished_at.is_none() {
                    rec.finished_at = Some(Instant::now());
                }
                if rec.duration_ms == 0 {
                    rec.duration_ms = rec.started_at.elapsed().as_millis() as u64;
                }
                if !rec.stop_hook_fired {
                    rec.stop_hook_fired = true;
                    hook_payloads.push(rec.stop_hook_payload());
                }
            }
            dropped = st.drop_approvals(|p| ids.contains(&p.subagent_id));
            snaps.extend(
                ids.iter()
                    .filter_map(|id| st.record(id))
                    .map(|r| r.snapshot(&st)),
            );
        }

        self.stop_backends(lives);
        self.report_dropped(dropped);
        for snap in &snaps {
            self.log_end(&snap.id);
        }
        for payload in hook_payloads {
            run_stop_hook(payload, &self.parent_emit);
        }
        let (_, cvar) = &*self.state;
        cvar.notify_all();
        for snap in snaps {
            (self.parent_emit)(json!({
                "kind": "orch_subagent",
                "subagent": snap,
            }));
        }
    }
}
