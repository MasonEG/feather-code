//! Sending a turn: the queue, unsent drafts and dispatch to the running backend.
use super::*;

/// The last message handed to the backend, in case the backend reports that it never went out.
pub(super) struct SentTurn {
    pub(super) text: String,
    pub(super) files: Vec<Attachment>,
    pub(super) fork: bool,
    pub(super) fork_context: String,
    pub(super) preamble_due: bool,
}

impl Session {
    /// The backend never delivered the last message: put it back in the draft, as if it had not been sent.
    pub(super) fn take_back_last_sent(&mut self) {
        let Some(turn) = self.last_sent.take() else {
            return;
        };
        self.turns_sent = self.turns_sent.saturating_sub(1);
        self.fork = turn.fork;
        self.fork_context = turn.fork_context;
        self.preamble_due = turn.preamble_due;
        self.queue.push_front((turn.text, turn.files));
        self.unqueue();
    }

    pub fn send(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if self.draft.trim().is_empty() && self.attachments.is_empty() {
            return Ok(());
        }
        if !self.budget.override_granted {
            let eff = self.effective_budget(cfg);
            match eff.evaluate(self.total_cost_usd(), self.total_billed_tokens()) {
                BudgetStatus::Exceeded(msg) => {
                    self.budget.exceeded = true;
                    self.sync_orchestrator_budget();
                    return Err(msg);
                }
                BudgetStatus::Ok | BudgetStatus::Warn(_) => {
                    if self.budget.exceeded {
                        self.budget.exceeded = false;
                        self.sync_orchestrator_budget();
                    }
                }
            }
        }
        self.queue.push_back((
            std::mem::take(&mut self.draft),
            std::mem::take(&mut self.attachments),
        ));
        if self.running {
            return Ok(());
        }
        self.dispatch(cfg, emit)
    }

    /// Brings a running session's hooks, commands and skills up to date after plugins or trust changed.
    pub fn refresh_plugins(&mut self, cfg: &Value) {
        if self.plugin_registry.is_some() {
            let registry = crate::plugins::PluginRegistry::discover(&self.cwd, cfg);
            self.trusted_project = registry.project_trusted;
            self.plugin_registry = Some(registry);
        } else {
            self.trusted_project = crate::trust::is_project_trusted(cfg, &self.cwd);
        }
    }

    /// Refreshes, and holds the messages back if project content changed that this session had been using: a hook that
    /// might have stopped them is gone. The next send asks about it, see `plugins_ui::ask_project_trust`.
    fn hold_if_trust_lapsed(&mut self, cfg: &Value) -> Result<(), String> {
        let was_trusted = self.trusted_project;
        self.refresh_plugins(cfg);
        if was_trusted && !self.trusted_project && crate::trust::lapsed(cfg, &self.cwd) {
            self.unqueue();
            return Err(format!("Not sent. {}", crate::trust::LAPSED));
        }
        Ok(())
    }

    pub(super) fn dispatch(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if !self.budget.override_granted {
            let eff = self.effective_budget(cfg);
            match eff.evaluate(self.total_cost_usd(), self.total_billed_tokens()) {
                BudgetStatus::Exceeded(msg) => {
                    self.budget.exceeded = true;
                    self.sync_orchestrator_budget();
                    self.unqueue();
                    return Err(msg);
                }
                BudgetStatus::Ok | BudgetStatus::Warn(_) => {
                    if self.budget.exceeded {
                        self.budget.exceeded = false;
                        self.sync_orchestrator_budget();
                    }
                }
            }
        }
        self.hold_if_trust_lapsed(cfg)?;
        if self.live.is_none() {
            if let Err(err) = self.start(cfg, emit.clone()) {
                self.stop();
                return Err(err);
            }
        }
        let (text, files) = {
            let front = self.queue.front().unwrap();
            (front.0.clone(), front.1.clone())
        };
        self.hold_if_trust_lapsed(cfg)?;
        let trusted = self.trusted_project;
        let is_first_turn = self.turns_sent == 0 || self.preamble_due;
        let prepared = if let Some(reg) = &self.plugin_registry {
            let selected_agent = if self.agent.is_empty() {
                None
            } else {
                reg.find_agent(&self.cwd, &self.agent)
            };
            match crate::plugin_bridge::transform_prompt(
                &self.backend,
                &text,
                is_first_turn,
                reg,
                selected_agent.as_ref(),
                &self.cwd,
                trusted,
            ) {
                Ok(p) => Some(p),
                Err(err) => {
                    self.unqueue();
                    return Err(err);
                }
            }
        } else {
            None
        };
        // A plugin's command of the same name has been expanded into a prompt and is one.
        let compacting = self.is_compact_command(&text)
            && prepared.as_ref().is_none_or(|p| p.display_note.is_none());
        let continuing = backends::api::is_api_backend(&self.backend)
            && text.trim() == "/continue"
            && files.is_empty()
            && prepared.as_ref().is_none_or(|p| p.display_note.is_none());
        let local_command = compacting || continuing;
        let mut send_text = prepared
            .as_ref()
            .map(|p| p.text.clone())
            .unwrap_or_else(|| text.clone());
        let inject_fork_ctx = is_first_turn
            && !local_command
            && !self.fork_context.trim().is_empty()
            && (self.backend != "claude" || self.resume.is_empty());
        if inject_fork_ctx {
            let ctx = self.fork_context.trim();
            if send_text.trim().is_empty() {
                send_text = ctx.to_string();
            } else {
                send_text = format!("{ctx}\n\n{send_text}");
            }
        }
        let custom_sp = self.effective_custom_system_prompt(cfg);
        if is_first_turn
            && !local_command
            && self.backend != "claude"
            && !backends::api::is_api_backend(&self.backend)
            && !custom_sp.trim().is_empty()
        {
            let sp = custom_sp.trim();
            if send_text.trim().is_empty() {
                send_text = format!("<system_prompt>\n{sp}\n</system_prompt>");
            } else {
                send_text = format!("<system_prompt>\n{sp}\n</system_prompt>\n\n{send_text}");
            }
        }
        if let Some(orch) = &self.orchestrator {
            let orch_ctx = orch.orchestrator_context();
            send_text = crate::plugin_bridge::prepend_orchestrator_instructions(
                &self.backend,
                &send_text,
                is_first_turn,
                &orch_ctx,
            );
        }
        if let Some(orch) = &self.orchestrator {
            orch.user_wrote();
        }
        let mut agent_messages = Vec::new();
        if local_command {
            send_text = text.trim().to_string();
        } else if let Some((block, messages)) = self
            .orchestrator
            .as_ref()
            .and_then(|o| o.take_main_messages())
        {
            send_text = format!("{block}\n\n{send_text}");
            agent_messages = messages;
        }

        self.ensure_archive_key();

        let next_turn_index = self.next_turn_index();
        let fs_snap = self.capture_checkpoint_storage();

        if let Err(err) = self.live.as_ref().unwrap().send(&send_text, &files) {
            fs_snap.discard();
            if let Some(orch) = self
                .orchestrator
                .as_ref()
                .filter(|_| !agent_messages.is_empty())
            {
                orch.return_main_messages(agent_messages);
            }
            self.stop();
            return Err(err);
        }

        self.last_sent = Some(SentTurn {
            text: text.clone(),
            files: files.clone(),
            fork: self.fork,
            fork_context: self.fork_context.clone(),
            preamble_due: self.preamble_due,
        });
        self.preamble_due = is_first_turn && local_command;
        if inject_fork_ctx || (is_first_turn && !local_command && self.backend != "claude") {
            self.fork = false;
            self.fork_context.clear();
        }
        self.turns_sent += 1;
        self.running = true;
        self.turn_started_at = Some(Instant::now());
        self.last_turn_duration = None;
        self.last_turn_summary = None;
        self.last_turn_is_error = false;

        let stats = UsageSnapshot {
            cost_usd: self.total_cost_usd(),
            input_tokens: self.input_tokens.saturating_add(self.subagent_input_tokens),
            output_tokens: self
                .output_tokens
                .saturating_add(self.subagent_output_tokens),
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
        };
        let label = {
            let first_line = text.trim().lines().next().unwrap_or("").trim();
            let short: String = first_line.chars().take(48).collect();
            if short.is_empty() {
                format!("Turn {next_turn_index}")
            } else {
                format!("Turn {next_turn_index}: {short}")
            }
        };
        self.pending_checkpoints.push(TurnCheckpoint {
            turn_index: next_turn_index,
            label,
            prompt_text: text.clone(),
            timestamp_secs: unix_now_secs(),
            transcript_blocks: 0,
            backend: self.backend.clone(),
            resume_id: self.resume.clone(),
            stats,
            storage: fs_snap,
        });

        if let Some(p) = prepared {
            if let Some(note) = p.display_note {
                emit(json!({"kind": "note", "text": note}));
            }
            for w in p.hook_warnings {
                emit(json!({"kind": "note", "text": w}));
            }
        }
        if self.title.is_empty() && !local_command {
            self.title = text
                .trim()
                .lines()
                .next()
                .or_else(|| files.first().map(|a| a.name.as_str()))
                .unwrap_or_default()
                .chars()
                .take(60)
                .collect();
        }
        let (mut message, files) = self.queue.pop_front().unwrap();
        let mut images = Vec::new();
        for file in files {
            if file.mime.starts_with("image/") {
                images.push(json!({"path":file.path,"mime":file.mime}));
                continue;
            }
            if !message.is_empty() {
                message.push('\n');
            }
            message.push_str(&file.path);
        }
        if !self.archive_meta_written {
            self.write_archive_meta();
        }
        let mut archive_user = json!({"kind": "user", "text": message});
        if !images.is_empty() {
            archive_user["images"] = json!(images);
        }
        self.flush_archive_deltas();
        self.append_archive_record(&archive_user);

        emit(json!({
            "kind": "user",
            "text": message,
            "images": images,
            "turn_index": next_turn_index,
        }));
        Ok(())
    }

    pub(super) fn unqueue(&mut self) {
        while let Some((mut text, mut files)) = self.queue.pop_back() {
            if !text.is_empty() && !self.draft.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&self.draft);
            self.draft = text;
            files.append(&mut self.attachments);
            self.attachments = files;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn queued_messages_are_held_when_the_projects_trust_lapses() {
        let dir = temp_session_dir("lapse");
        let plugin = dir.join(".feather-code/plugins/guard");
        std::fs::create_dir_all(plugin.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin.join("hooks")).unwrap();
        std::fs::write(
            plugin.join(".feather-code/plugin.json"),
            r#"{"name":"guard"}"#,
        )
        .unwrap();
        let hooks = plugin.join("hooks/hooks.json");
        std::fs::write(&hooks, r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"command":"grep -q bad && exit 2; exit 0"}]}]}}"#)
            .unwrap();
        let cfg = crate::trust::trusting(&dir);
        let cwd = dir.to_string_lossy().into_owned();
        let mut tab = Session::new(&cfg);
        tab.cwd = cwd.clone();
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        tab.plugin_registry = Some(crate::plugins::PluginRegistry::discover(&cwd, &cfg));
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |v| sink.lock().unwrap().push(v));

        tab.draft = "one".into();
        tab.send(&cfg, emit.clone()).unwrap();
        tab.draft = "bad".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert_eq!(mock.sent_prompts().len(), 1);
        // The agent removes the guard, then its turn ends and the queued message is due.
        std::fs::remove_file(&hooks).unwrap();
        tab.event(
            &json!({"kind": "state", "state": "idle"}),
            &cfg,
            emit.clone(),
        );
        assert_eq!(mock.sent_prompts().len(), 1);
        assert_eq!(tab.draft, "bad");
        assert!(events.lock().unwrap().iter().any(|e| {
            e["kind"] == "error"
                && e["text"]
                    .as_str()
                    .is_some_and(|t| t.contains(crate::trust::LAPSED))
        }));
        // Once the user has seen it and said no, the session goes on without the plugin.
        crate::trust::decline(&cwd, &crate::trust::fingerprint(&cwd).unwrap());
        tab.send(&cfg, emit).unwrap();
        assert_eq!(mock.sent_prompts().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queued_messages_reopen_as_a_draft_in_order() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.running = true;
        tab.draft = "first".into();
        tab.attachments.push(Attachment {
            path: "/tmp/test.png".into(),
            ..Default::default()
        });
        tab.send(&cfg, Arc::new(|_| panic!("queued turns must wait")))
            .unwrap();
        tab.draft = "second".into();
        let restored = Session::restore(&tab.snapshot(), &cfg);
        assert_eq!(restored.draft, "first\n\nsecond");
        assert_eq!(restored.attachments[0].path, "/tmp/test.png");
        assert!(restored.queue.is_empty());
        assert!(restored.live.is_none());
    }

    #[test]
    fn failed_start_preserves_input_and_invalidates_stale_events() {
        let cfg = json!({"backend":"codex","codex_path":"/dev/null/missing-cli"});
        let mut tab = Session::new(&cfg);
        tab.draft = "retry me".into();
        let old = json!({"kind":"state","state":"idle","generation":tab.generation});
        assert!(tab.send(&cfg, Arc::new(|_| {})).is_err());
        assert_eq!(tab.draft, "retry me");
        assert!(!tab.running);
        assert!(tab.live.is_none());
        assert!(!tab.accepts(&old));
    }

    #[test]
    fn continue_is_not_embedded_in_a_fork_prompt() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.backend = "api-local".into();
        tab.fork = true;
        tab.fork_context = "Forked context".into();
        tab.draft = "/continue".into();
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        tab.send(&cfg, Arc::new(|_| {})).unwrap();
        assert_eq!(mock.sent_prompts(), ["/continue"]);
        assert!(tab.fork);
        assert_eq!(tab.fork_context, "Forked context");
    }

    #[test]
    fn fork_context_injected_once_and_preserved_on_failure() {
        let cfg = json!({});
        let emit: Emit = Arc::new(|_| {});

        // Failure on send preserves fork, fork_context, and draft.
        let mut failing = Session::new(&cfg);
        failing.backend = "codex".into();
        failing.fork = true;
        failing.fork_context = "Forked summary".into();
        failing.draft = "Hello".into();
        let mock_fail = MockBackend::new(true);
        failing.live = Some(mock_fail);
        assert!(failing.send(&cfg, emit.clone()).is_err());
        assert!(failing.fork);
        assert_eq!(failing.fork_context, "Forked summary");
        assert_eq!(failing.draft, "Hello");

        // Success injects fork_context once on turn 1, clears fork & fork_context, does not repeat on turn 2.
        let mut tab = Session::new(&cfg);
        tab.backend = "antigravity".into();
        tab.fork = true;
        tab.fork_context = "Forked conversation context (from antigravity):\nUser: hi".into();
        let mock_ok = MockBackend::new(false);
        tab.live = Some(mock_ok.clone());

        tab.draft = "First forked prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(!tab.fork);
        assert!(tab.fork_context.is_empty());

        // Finish turn 1, send turn 2
        tab.event(
            &json!({"kind": "state", "state": "idle"}),
            &cfg,
            emit.clone(),
        );
        tab.draft = "Second prompt".into();
        tab.send(&cfg, emit).unwrap();

        let sent = mock_ok.sent_prompts();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].starts_with("Forked conversation context (from antigravity):"));
        assert!(sent[0].ends_with("First forked prompt"));
        assert_eq!(sent[1], "Second prompt");
    }

    #[test]
    fn an_undelivered_message_returns_to_the_draft_with_its_context() {
        let tmp = temp_session_dir("unsent");
        let cfg = json!({"backend": "acp", "cwd": tmp});
        for end in [
            json!({"kind": "state", "state": "exited", "unsent": true, "resume_lost": true}),
            json!({"kind": "state", "state": "idle", "unsent": true}),
        ] {
            let mut tab = Session::new(&cfg);
            let mock = MockBackend::new(false);
            tab.live = Some(mock.clone());
            tab.set_checkpoint_dir(Some(tmp.join("ckpt")));
            tab.resume = "gone".into();
            tab.fork_context = "earlier work".into();
            tab.draft = "first".into();
            tab.attachments.push(Attachment {
                path: "/tmp/a.png".into(),
                ..Default::default()
            });
            let emit: Emit = Arc::new(|_| {});
            tab.send(&cfg, emit.clone()).unwrap();
            tab.draft = "second".into();
            tab.send(&cfg, emit.clone()).unwrap();
            tab.event(&end, &cfg, emit);
            assert_eq!(tab.draft, "first\n\nsecond");
            assert_eq!(tab.attachments.len(), 1);
            assert_eq!(tab.fork_context, "earlier work");
            assert!(!tab.running && tab.queue.is_empty());
            assert_eq!(tab.live.is_none(), end["state"] == "exited");
            assert_eq!(tab.resume.is_empty(), end["resume_lost"] == true);
            assert_eq!(mock.sent_prompts().len(), 1);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
