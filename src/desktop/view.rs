//! Switching tabs, loading saved history, finding and redrawing.
use super::*;
use crate::welcome::{Facts, Folder};

impl Desktop {
    /// Asks before stopping agents that are still working in the tabs `which` picks.
    pub(crate) fn confirm_stop(&self, which: impl Fn(&Tab) -> bool, quitting: bool) -> bool {
        let running: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| which(t))
            .filter(|t| {
                t.session.running
                    || t.session.running_bg() > 0
                    || t.session
                        .orchestrator
                        .as_ref()
                        .is_some_and(|o| o.session_active_count() > 0)
            })
            .map(Tab::title)
            .collect();
        let Some(text) = composer::stop_prompt(&running, quitting) else {
            return true;
        };
        let verb = if quitting { "Quit" } else { "Close" };
        crate::prompt::confirm(&text, "Cancel", verb)
    }

    pub(super) fn find_again(&mut self, forward: bool) -> Result<(), String> {
        if self.query.is_empty() {
            return self.handle(Action::Find);
        }
        if let Some(log) = &mut self.tabs[self.active].log {
            find_in(log, &self.query, forward);
        }
        Ok(())
    }

    pub(super) fn ensure_tab_log(&mut self, i: usize) {
        let Some(tab) = self.tabs.get_mut(i) else {
            return;
        };
        if tab.log.is_some() {
            return;
        }
        self.ui.window.begin();
        let mut log = Transcript::new(0, 0, 400, 300);
        self.ui.window.end();
        log.cwd = tab.session.cwd.clone();
        log.apply_theme(&self.theme);
        if i != self.active && self.peer != Some(tab.id) {
            log.view.group.hide();
        }
        let id = tab.id;
        let tx = self.tx;
        let mut files = ui::file_drop(tx);
        log.view.on_event(
            move |e| {
                if files(e) {
                    return true;
                }
                if e == fltk::enums::Event::Push {
                    tx.send(Action::Tab(id));
                }
                false
            },
            move |spot| tx.send(Action::TranscriptClick(id, spot)),
        );
        tab.log = Some(log);
        self.start_replay(i);
    }

    pub(super) fn push_tab_error(&mut self, idx: usize, err: &str) {
        if idx >= self.tabs.len() {
            return;
        }
        self.ensure_tab_log(idx);
        self.tabs[idx].show(&json!({"kind":"error","text":err}));
    }

    pub(crate) fn select(&mut self, i: usize) {
        self.sync_draft();
        if let Some(log) = self.tabs[self.active].log.as_mut() {
            log.view.group.hide();
        }
        let previous = self.tabs[self.active].id;
        let next = self.tabs[i].id;
        if self.peer == Some(next) {
            self.peer = Some(previous);
        } else if self.ui.right == Some(previous) {
            self.ui.right = Some(next);
        }
        self.active = i;
        self.tabs[i].unread = false;
        self.ensure_tab_log(i);
        self.tabs[i].log.as_mut().unwrap().view.group.show();
        self.ui.set_edit_mode(false);
        self.ui.load(&self.tabs[i], &self.cfg);
        self.draft_box.shows(&self.tabs[i]);
        self.ui.message.take_focus().ok();
        self.schedule_changes_refresh(i, false);
        self.refresh();
    }

    /// Loads a tab's saved conversation into its new, empty transcript.
    fn start_replay(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        let s = &tab.session;
        if !s.history_path.is_empty() || !s.resume.is_empty() {
            let backend = s.backend.clone();
            let path = s.history_path.clone();
            let resume = s.resume.clone();
            // Backpressure prevents a large replay from filling the global UI queue.
            let (sender, receiver) = mpsc::sync_channel(32);
            tab.replay = Some(receiver);
            std::thread::spawn(move || {
                let path = if path.is_empty() {
                    history::find_for_backend(&backend, &resume)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    path
                };
                if path.is_empty() {
                    let _ = sender.send(json!({
                        "kind": "note",
                        "text": format!("Next message resumes {backend} thread {resume}")
                    }));
                    app::awake();
                    return;
                }
                let result = history::replay_for_backend(&backend, &path, &|ev| {
                    if sender.send(ev).is_ok() {
                        app::awake();
                    }
                });
                if let Err(e) = result {
                    let _ = sender.send(json!({"kind":"error","text":e}));
                }
                app::awake();
            });
        }
    }

    pub(crate) fn replay_pending(&mut self) {
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            let (Some(rx), Some(log)) = (&tab.replay, &mut tab.log) else {
                continue;
            };
            for n in 0..64 {
                match rx.try_recv() {
                    Ok(ev) => log.push(&ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        tab.replay = None;
                        for ev in tab.held.drain(..) {
                            log.push(&ev);
                        }
                        log.scroll_to_end();
                        if tab.session.backend != "claude"
                            && tab.session.resume.is_empty()
                            && session::is_claude_transcript_path(&tab.session.history_path)
                        {
                            log.push(&json!({"kind":"note","text":"This Claude transcript is for reference. Your next message starts a new conversation."}));
                        }
                        if idx == self.active {
                            self.ui.status(tab, &self.memory, &self.cfg);
                        }
                        break;
                    }
                }
                if n == 63 {
                    app::awake();
                }
            }
        }
    }

    fn update_attention_counts(&mut self) {
        let mut perms = 0usize;
        let mut unread = 0usize;
        for (idx, t) in self.tabs.iter().enumerate() {
            let tab_perms = t.session.pending_main_perms.len()
                + t.session
                    .orchestrator
                    .as_ref()
                    .map_or(0, |o| o.pending_permissions().len());
            perms += tab_perms;
            if t.unread && idx != self.active {
                unread += 1;
            }
        }
        self.ui.attention_perms = perms;
        self.ui.attention_unread = unread;
    }

    /// Tells the welcome screen what is set up. It is looked up only while the active chat is empty.
    pub(crate) fn update_welcome(&mut self) {
        let tab = &self.tabs[self.active];
        if !tab.is_blank() {
            return;
        }
        let s = &tab.session;
        let agent_ready = s.live.is_some() || connections::is_ready(&s.backend, &self.cfg);
        let dir = Path::new(&s.cwd);
        self.ui.welcome.set(Facts {
            first: self.cfg["welcomed"] != true,
            agent: ui::backend_label(&s.backend, &self.cfg),
            agent_ready,
            any_ready: agent_ready || connections::any_ready(&self.cfg),
            path: crate::util::shorten_home(dir),
            folder: if !dir.is_dir() {
                Folder::Missing
            } else if dir == crate::backends::home() {
                Folder::Home
            } else {
                Folder::Chosen
            },
            ctrl_enter: theme::ctrl_enter_sends_from_config(&self.cfg),
        });
    }

    /// Shows or hides the welcome screen when the active chat got its first message or lost its last.
    pub(crate) fn sync_welcome(&mut self) {
        if self.tabs[self.active].is_blank() != self.ui.welcome.shown() {
            self.refresh();
        }
    }

    pub(crate) fn refresh(&mut self) {
        self.update_attention_counts();
        self.update_welcome();
        self.ui.layout(
            &mut self.tabs,
            self.active,
            self.peer,
            self.side,
            &self.theme,
        );
        self.filter(false);
        self.ui
            .status(&self.tabs[self.active], &self.memory, &self.cfg);
        self.sync_inspector();
    }
}

pub(super) fn find_in(log: &mut Transcript, query: &str, forward: bool) {
    if forward {
        log.find_next(query);
    } else {
        log.find_prev(query);
    }
}
