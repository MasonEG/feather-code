//! Sets up each tab's orchestrator and picks its team of agents.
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
        let (slug, plan) = self.load_team(tab_idx);
        // Keep the choice of a team that only waits for the user's trust; until then the chat works without.
        let session = &self.tabs[tab_idx].session;
        let waiting =
            plan.workers.is_empty() && teams::is_untrusted(&session.team, &session.cwd, &self.cfg);
        let tab = &mut self.tabs[tab_idx];
        if !waiting {
            tab.session.team = slug.clone();
        }
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_parent_context(parent_ctx);
            orch.update_team(slug, plan);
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
                team_slug: slug,
                team: plan,
                parent_ctx,
                parent_emit: emitter(self.tx, tab.id),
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

    /// The team of a tab as it is on disk now. A chat whose team is gone goes on with none.
    fn load_team(&mut self, tab_idx: usize) -> (String, TeamPlan) {
        let s = &self.tabs[tab_idx].session;
        match teams::load(&s.team, &s.cwd, &config_dir(), &self.cfg) {
            Ok(Some(plan)) => (s.team.clone(), plan),
            Ok(None) => (teams::NONE.into(), TeamPlan::default()),
            Err(e) => {
                let text = format!("The team '{}' cannot be used: {e}", s.team);
                self.push_tab_error(tab_idx, &text);
                (teams::NONE.into(), TeamPlan::default())
            }
        }
    }

    pub(super) fn select_team(&mut self, slug: &str) {
        self.tabs[self.active].session.team = slug.to_string();
        let (slug, plan) = self.load_team(self.active);
        let tab = &mut self.tabs[self.active];
        tab.session.team = slug.clone();
        self.ui.last_team_slug = slug.clone();
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_team(slug, plan);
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

    pub(super) fn open_teams_dialog(&mut self) {
        let session = &self.tabs[self.active].session;
        let (cwd, current) = (session.cwd.clone(), session.team.clone());
        let empty_hash = trust::empty_hash(&cwd);
        let out = teams_ui::dialog(&self.cfg, &cwd, &config_dir(), &current);
        if out.changed {
            // Teams and agents the user just saved to the project need no question.
            if trust::absorb_own_edits(&mut self.cfg, &cwd, empty_hash) {
                if let Err(e) = self.persist() {
                    self.push_tab_error(self.active, &e);
                }
            }
            self.reload_plugins();
        }
        if let Some(chosen) = out.chosen {
            if teams::is_untrusted(&chosen, &cwd, &self.cfg) {
                self.ask_project_trust(&cwd, true);
            }
            self.select_team(&chosen);
        }
        self.inspector_scan = None;
        self.refresh();
    }
}
