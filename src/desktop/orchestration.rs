//! Sets up each tab's orchestrator and picks its multi-agent schema.
use super::*;

/// The orchestrator's shutdown signal and flag, filled in once it has started.
type ShutdownSlot = OnceLock<(Arc<(Mutex<bool>, Condvar)>, Arc<AtomicBool>)>;

impl Desktop {
    fn parent_ctx_for(&self, s: &Session) -> ParentContext {
        ParentContext {
            backend: s.backend.clone(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            cwd: s.cwd.clone(),
            system_prompt: s.effective_custom_system_prompt(&self.cfg),
            trusted_project: plugins::is_project_trusted(&self.cfg, &s.cwd),
            cfg: self.cfg.clone(),
            config_dir: config_dir(),
        }
    }

    /// A worker can use a connection different from its tab's own backend.
    pub(super) fn refresh_worker_connections(&self) {
        for tab in &self.tabs {
            if let Some(orch) = &tab.session.orchestrator {
                orch.update_parent_context(self.parent_ctx_for(&tab.session));
            }
        }
    }

    pub(super) fn ensure_orchestrator(&mut self, tab_idx: usize) {
        let Some(tab) = self.tabs.get(tab_idx) else {
            return;
        };
        let parent_ctx = self.parent_ctx_for(&tab.session);
        let cfg_dir = config_dir();
        let (schema_slug, loaded_schema) = match orchestrator_schema::load_schema_with_cfg(
            &tab.session.schema,
            &tab.session.cwd,
            &cfg_dir,
            &self.cfg,
        ) {
            Some(loaded) => (loaded.slug, loaded.schema),
            None => (
                orchestrator_schema::DEFAULT_SCHEMA_SLUG.to_string(),
                orchestrator_schema::default_schema(),
            ),
        };
        // Keep the choice of a schema that only waits for the user's trust; the default stands in until then.
        let session = &self.tabs[tab_idx].session;
        let waiting =
            orchestrator_schema::is_untrusted_schema(&session.schema, &session.cwd, &self.cfg);
        let tab = &mut self.tabs[tab_idx];
        if !waiting {
            tab.session.schema = schema_slug.clone();
        }
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_parent_context(parent_ctx);
            orch.update_schema(schema_slug, loaded_schema);
            orch.set_budget_exceeded(tab.session.is_budget_exceeded());
            if let Err(err) = tab.session.sync_orchestrator_prompt(&self.cfg) {
                self.push_tab_error(tab_idx, &err);
            }
        } else {
            let tab_id = tab.id;
            let tx = self.tx;
            let shutdown_slot: Arc<ShutdownSlot> = Arc::new(OnceLock::new());
            let shutdown_slot_cb = Arc::clone(&shutdown_slot);
            let interview_handler: orchestrator::InterviewHandler =
                Arc::new(move |caller_label, req| {
                    let is_shutting_down = || -> bool {
                        shutdown_slot_cb.get().is_some_and(|(sig, flag)| {
                            flag.load(Ordering::Acquire)
                                || sig.0.lock().map(|g| *g).unwrap_or(false)
                        })
                    };
                    if is_shutting_down() {
                        return Ok(InterviewResponse {
                            cancelled: true,
                            ..Default::default()
                        });
                    }
                    let timeout_ms = req
                        .timeout_ms
                        .unwrap_or(orchestrator::DEFAULT_INTERVIEW_TIMEOUT_MS);
                    let deadline = if timeout_ms == 0 {
                        None
                    } else {
                        Some(Instant::now() + Duration::from_millis(timeout_ms))
                    };
                    let shutdown_flag = shutdown_slot_cb
                        .get()
                        .map(|(_, f)| Arc::clone(f))
                        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                    let reply_slot: Arc<(Mutex<Option<InterviewResponse>>, Condvar)> =
                        Arc::new((Mutex::new(None), Condvar::new()));
                    tx.send(Action::InterviewRequest {
                        tab_id,
                        caller_label: caller_label.to_string(),
                        request: req.clone(),
                        reply_slot: Arc::clone(&reply_slot),
                        shutdown_flag: Arc::clone(&shutdown_flag),
                        deadline,
                    });
                    app::awake();

                    let (lock, cvar) = &*reply_slot;
                    let mut guard = lock.lock().unwrap();
                    loop {
                        if let Some(resp) = guard.take() {
                            return Ok(resp);
                        }
                        if is_shutting_down() || shutdown_flag.load(Ordering::Acquire) {
                            return Ok(InterviewResponse {
                                cancelled: true,
                                ..Default::default()
                            });
                        }
                        let wait_dur = match deadline {
                            Some(dl) => {
                                let now = Instant::now();
                                if now >= dl {
                                    return Ok(InterviewResponse {
                                        timed_out: true,
                                        ..Default::default()
                                    });
                                }
                                (dl - now).min(Duration::from_millis(50))
                            }
                            None => Duration::from_millis(50),
                        };
                        let (next_guard, _) = cvar.wait_timeout(guard, wait_dur).unwrap();
                        guard = next_guard;
                    }
                });

            match Orchestrator::start_with_options(OrchestratorOptions {
                tab_id: tab.id,
                schema_slug,
                schema: loaded_schema,
                parent_ctx,
                parent_emit: emitter(self.tx, tab.id),
                global_active: Some(Arc::clone(&self.global_active)),
                spawner: None,
                sock_path_override: None,
                worktree_base_override: None,
                interview_handler: Some(interview_handler),
            }) {
                Ok(orch) => {
                    let _ = shutdown_slot.set((orch.shutdown_signal(), orch.shutdown_flag()));
                    orch.set_budget_exceeded(tab.session.is_budget_exceeded());
                    tab.session.orchestrator = Some(Arc::new(orch));
                }
                Err(err) => {
                    eprintln!(
                        "warning: failed to start orchestrator for tab {}: {err}",
                        tab.id
                    );
                }
            }
        }
    }

    pub(super) fn select_schema(&mut self, slug: &str) {
        let cfg_dir = config_dir();
        let tab_cwd = self.tabs[self.active].session.cwd.clone();
        let (resolved_slug, loaded_schema) =
            match orchestrator_schema::load_schema_with_cfg(slug, &tab_cwd, &cfg_dir, &self.cfg) {
                Some(loaded) => (loaded.slug, loaded.schema),
                None => (
                    orchestrator_schema::DEFAULT_SCHEMA_SLUG.to_string(),
                    orchestrator_schema::default_schema(),
                ),
            };
        let tab = &mut self.tabs[self.active];
        tab.session.schema = resolved_slug.clone();
        self.ui.last_schema_slug = resolved_slug.clone();
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_schema(resolved_slug, loaded_schema);
            let tab_id = tab.id;
            let _ = tab
                .session
                .evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
            if let Err(err) = tab.session.sync_orchestrator_prompt(&self.cfg) {
                self.push_tab_error(self.active, &err);
            }
        } else {
            self.ensure_orchestrator(self.active);
        }
        self.sync_inspector();
    }

    pub(super) fn open_schemas_dialog(&mut self) {
        let tab = &self.tabs[self.active];
        let cwd = tab.session.cwd.clone();
        let active_slug = tab.session.schema.clone();
        let backend = tab.session.backend.clone();
        let empty_hash = trust::empty_hash(&cwd);
        let chosen = orchestrator_ui::dialog_with_cfg(
            &self.cfg,
            &cwd,
            &active_slug,
            &backend,
            &config_dir(),
        );
        // Schemas the user just saved to the project need no question.
        if trust::absorb_own_edits(&mut self.cfg, &cwd, empty_hash) {
            if let Err(e) = self.persist() {
                self.push_tab_error(self.active, &e);
            }
        }
        // The schema editor also opens the agent manager.
        for tab in &mut self.tabs {
            tab.session.refresh_plugins(&self.cfg);
        }
        if let Some(chosen) = chosen {
            if orchestrator_schema::is_untrusted_schema(&chosen, &cwd, &self.cfg) {
                self.ask_project_trust(&cwd, true);
            }
            self.select_schema(&chosen);
        } else {
            self.select_schema(&active_slug);
        }
        self.inspector_scan = None;
        self.refresh();
    }
}
