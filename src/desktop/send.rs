//! Sending prompts: one tab, broadcast, compare, and the project trust prompt.
use super::*;

/// Tab indices for Ctrl+Shift+Enter and for the ordinary Send action.
pub(crate) struct SendTargets {
    pub(crate) all: Vec<usize>,
    active: usize,
    broadcast: bool,
}

impl SendTargets {
    pub(crate) fn ordinary(&self) -> &[usize] {
        if self.broadcast {
            &self.all
        } else {
            std::slice::from_ref(&self.active)
        }
    }
}

impl Tab {
    /// An active compare group takes precedence over the visible split, even
    /// when some of its members are off screen or only one member remains.
    pub(crate) fn send_targets(tabs: &[Self], active: usize, peer: Option<usize>) -> SendTargets {
        let session = &tabs[active].session;
        let all = if let Some(group) = session.compare_group.as_deref() {
            tabs.iter()
                .enumerate()
                .filter(|(_, tab)| tab.session.compare_group.as_deref() == Some(group))
                .map(|(idx, _)| idx)
                .collect()
        } else {
            let mut targets = vec![active];
            if let Some(idx) = peer.and_then(|id| tabs.iter().position(|tab| tab.id == id)) {
                if idx != active {
                    targets.push(idx);
                }
            }
            targets
        };
        SendTargets {
            all,
            active,
            broadcast: session.compare_group.is_some() && session.broadcast,
        }
    }
}

impl Desktop {
    /// Asks about project content that is not trusted yet; `again` also asks if the user declined it before.
    pub(super) fn ask_project_trust(&mut self, cwd: &str, again: bool) {
        if again {
            self.declined_hook_projects.remove(cwd);
        }
        if plugins_ui::ask_project_trust(cwd, &mut self.cfg, &mut self.declined_hook_projects) {
            self.inspector_scan = None;
            self.links_of = None;
            if let Err(e) = self.persist() {
                self.push_tab_error(self.active, &e);
            }
        }
    }

    /// The first message is out: empty chats no longer explain how to send one.
    fn welcomed(&mut self) -> Result<(), String> {
        if self.cfg["welcomed"] == true {
            return Ok(());
        }
        self.cfg["welcomed"] = json!(true);
        self.persist()
    }

    pub(super) fn dispatch_prompt_to_targets(
        &mut self,
        target_indices: &[usize],
    ) -> Result<(), String> {
        if target_indices.is_empty() {
            return Ok(());
        }
        let active_idx = self.active;
        let draft = self.tabs[active_idx].session.draft.clone();
        let attachments = self.tabs[active_idx].session.attachments.clone();
        if draft.trim().is_empty() && attachments.is_empty() {
            return Ok(());
        }
        let live = |i: &usize| self.tabs.get(*i).is_some_and(|t| t.session.live.is_some());
        if !target_indices.iter().any(live) && !connections::any_ready(&self.cfg) {
            let text = "No agent is connected yet.\nInstall Claude Code, Codex or Antigravity, or add an API endpoint. Your message stays in the message box.";
            if crate::prompt::confirm(text, "Cancel", "Connections…") {
                return self.handle(Action::Connections);
            }
            return Ok(());
        }

        if target_indices.len() == 1 && target_indices[0] == active_idx {
            if self.tabs[active_idx].replay.is_some() {
                return Err("Transcript is still loading".into());
            }
            let cwd = self.tabs[active_idx].session.cwd.clone();
            self.ask_project_trust(&cwd, false);
            self.ensure_orchestrator(active_idx);
            self.ensure_tab_log(active_idx);
            let tab = &mut self.tabs[active_idx];
            let s = &mut tab.session;
            let result = s.send(&self.cfg, emitter(self.tx, tab.id));
            let sent = result.is_ok();
            if sent {
                s.draft = tab.sent.sent(&draft);
            }
            self.ui.set_edit_mode(false);
            self.ui.message.set_value(&s.draft);
            self.ui.message.take_focus().ok();
            self.ui.lock_options(s.live.is_some());
            if let Err(e) = result {
                self.push_tab_error(active_idx, &e);
            }
            return if sent { self.welcomed() } else { Ok(()) };
        }

        // Clear stale summaries on all targets (and any compare_group members) before broadcasting.
        for &idx in target_indices {
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.session.last_turn_summary = None;
                tab.compare_reported_seq = None;
            }
        }
        let mut checked_cwds = HashSet::new();
        let mut any_sent = false;
        for &idx in target_indices {
            if idx >= self.tabs.len() {
                continue;
            }
            if self.tabs[idx].replay.is_some() {
                self.push_tab_error(idx, "Transcript is still loading");
                continue;
            }
            let cwd = self.tabs[idx].session.cwd.clone();
            if checked_cwds.insert(cwd.clone()) {
                self.ask_project_trust(&cwd, false);
            }
            self.ensure_orchestrator(idx);
            self.ensure_tab_log(idx);
            // The saved conversation has to be in place before the new message goes below it.
            self.tabs[idx].finish_replay();
            let tab_id = self.tabs[idx].id;
            let res = composer::send_copy(
                &mut self.tabs[idx].session,
                &draft,
                &attachments,
                &self.cfg,
                emitter(self.tx, tab_id),
            );
            match res {
                Ok(()) => {
                    any_sent = true;
                    if idx != active_idx {
                        self.tabs[idx].sent.push(&draft);
                    }
                }
                Err(e) => self.push_tab_error(idx, &e),
            }
        }
        if any_sent {
            let tab = &mut self.tabs[active_idx];
            tab.session.draft = tab.sent.sent(&draft);
            tab.session.attachments.clear();
            self.ui.set_edit_mode(false);
            self.welcomed()?;
        }
        self.ui
            .message
            .set_value(&self.tabs[active_idx].session.draft);
        self.ui.message.take_focus().ok();
        self.ui
            .lock_options(self.tabs[active_idx].session.live.is_some());
        Ok(())
    }

    pub(super) fn open_compare_dialog(&mut self) {
        let mut entries = vec![
            palette::Entry {
                title: "Claude + Codex".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:claude+codex".into(),
            },
            palette::Entry {
                title: "Claude Opus + Claude Sonnet".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:opus+sonnet".into(),
            },
            palette::Entry {
                title: "Claude + Antigravity".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:claude+antigravity".into(),
            },
        ];
        if self.peer.is_some() {
            entries.push(palette::Entry {
                title: "Link current split panes".into(),
                group: "compare".into(),
                shortcut: "Use open split".into(),
                tag: "cmp:link-split".into(),
            });
        }
        let Some(tag) = palette::pick("Compare in parallel", &entries, &self.theme) else {
            return;
        };
        self.compare_seq += 1;
        let group_id = format!("cmp-{}", self.compare_seq);
        if tag == "cmp:link-split" {
            if let Some(peer_id) = self.peer {
                if let Some(peer_idx) = self.tabs.iter().position(|t| t.id == peer_id) {
                    let active_idx = self.active;
                    self.tabs[active_idx].session.compare_group = Some(group_id.clone());
                    self.tabs[active_idx].session.broadcast = true;
                    self.tabs[peer_idx].session.compare_group = Some(group_id);
                    self.tabs[peer_idx].session.broadcast = true;
                    self.ensure_tab_log(active_idx);
                    self.ensure_tab_log(peer_idx);
                    self.refresh();
                }
            }
            return;
        }
        let (b1, m1, b2, m2) = match tag.as_str() {
            "cmp:claude+codex" => ("claude", "", "codex", ""),
            "cmp:opus+sonnet" => ("claude", "opus", "claude", "sonnet"),
            "cmp:claude+antigravity" => ("claude", "", "antigravity", ""),
            _ => return,
        };
        let cwd = self.tabs[self.active].session.cwd.clone();
        let make_session = |backend: &str, model: &str| {
            let mut s = Session::new(&self.cfg);
            s.switch_backend(backend, &self.cfg);
            s.cwd = cwd.clone();
            if !model.is_empty() {
                s.model = model.to_string();
            }
            s.compare_group = Some(group_id.clone());
            s.broadcast = true;
            s.title = if model.is_empty() {
                format!("Compare · {backend}")
            } else {
                format!("Compare · {backend}:{model}")
            };
            s
        };
        let s1 = make_session(b1, m1);
        let s2 = make_session(b2, m2);
        self.open(s1);
        let idx1 = self.tabs.len() - 1;
        self.open(s2);
        let idx2 = self.tabs.len() - 1;
        self.ensure_tab_log(idx1);
        self.ensure_tab_log(idx2);
        let id2 = self.tabs[idx2].id;
        self.select(idx1);
        self.peer = Some(id2);
        self.ui.right = Some(id2);
        self.refresh();
    }

    pub(super) fn maybe_emit_compare_summary(&mut self, tab_idx: usize) {
        let Some(group) = self
            .tabs
            .get(tab_idx)
            .and_then(|t| t.session.compare_group.clone())
        else {
            return;
        };
        let members: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group.as_str()))
            .map(|(idx, _)| idx)
            .collect();
        if members.len() < 2 {
            return;
        }
        if !members.iter().all(|&m| {
            !self.tabs[m].session.running && self.tabs[m].session.last_turn_summary.is_some()
        }) {
            return;
        }
        let round_seq = members
            .iter()
            .filter_map(|&m| {
                self.tabs[m]
                    .session
                    .last_turn_summary
                    .as_ref()
                    .map(|s| s.completed_seq)
            })
            .max()
            .unwrap_or(0);
        if round_seq == 0
            || members
                .iter()
                .all(|&m| self.tabs[m].compare_reported_seq == Some(round_seq))
        {
            return;
        }
        let summaries: Vec<&session::TurnSummary> = members
            .iter()
            .filter_map(|&m| self.tabs[m].session.last_turn_summary.as_ref())
            .collect();
        let note_text = format_compare_summary(&summaries);
        for &m in &members {
            self.tabs[m].compare_reported_seq = Some(round_seq);
            self.ensure_tab_log(m);
            self.tabs[m].show(&json!({"kind": "note", "text": &note_text}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: usize, group: Option<&str>) -> Tab {
        let mut session = Session::new(&json!({}));
        session.compare_group = group.map(str::to_owned);
        Tab::new(id, session)
    }

    #[test]
    fn compare_includes_offscreen_tabs_and_ignores_unrelated_peer() {
        let group = Some("cmp-1");
        let mut tabs = [
            tab(13, group),
            tab(42, Some("cmp-2")),
            tab(7, group),
            tab(8, group),
        ];
        let targets = Tab::send_targets(&tabs, 2, Some(42));
        assert_eq!(targets.ordinary(), [2]);
        assert_eq!(targets.all, [0, 2, 3]);

        tabs[2].session.broadcast = true;
        for peer in [None, Some(42), Some(13)] {
            let targets = Tab::send_targets(&tabs, 2, peer);
            assert_eq!(targets.ordinary(), [0, 2, 3]);
            assert_eq!(targets.all, targets.ordinary());
        }
        tabs[2].session.broadcast = false;
        assert_eq!(Tab::send_targets(&tabs, 2, None).ordinary(), [2]);
    }

    #[test]
    fn split_sends_to_the_peer_only_with_the_shortcut() {
        let mut tabs = [tab(30, Some("cmp-1")), tab(50, None), tab(40, None)];
        tabs[2].session.broadcast = true; // A stale flag cannot broadcast outside a group.
        let targets = Tab::send_targets(&tabs, 2, Some(30));
        assert_eq!(targets.ordinary(), [2]);
        assert_eq!(targets.all, [2, 0]);
        for peer in [None, Some(40), Some(99)] {
            let targets = Tab::send_targets(&tabs, 2, peer);
            assert_eq!(targets.ordinary(), [2]);
            assert_eq!(targets.all, [2]);
        }
    }

    #[test]
    fn last_compare_member_never_broadcasts_to_an_unrelated_split() {
        let mut tabs = [tab(7, Some("cmp-1")), tab(8, None)];
        tabs[0].session.broadcast = true;
        let targets = Tab::send_targets(&tabs, 0, Some(8));
        assert_eq!(targets.ordinary(), [0]);
        assert_eq!(targets.all, [0]);
    }

    #[test]
    fn session_checkpoint_finalize_and_compare_broadcast_state_flow() {
        let cfg = json!({
            "backend": "codex",
            "codex_path": "/dev/null/missing-codex-binary",
        });
        let mut s1 = Session::new(&cfg);
        s1.compare_group = Some("cmp-1".into());
        s1.broadcast = true;
        s1.last_turn_summary = Some(session::TurnSummary {
            backend: "codex".into(),
            model: "".into(),
            duration_ms: 500,
            cost_usd: 0.01,
            is_error: false,
            completed_seq: 1,
        });

        // Before a broadcast, clearing last_turn_summary prevents stale Compare notes.
        s1.last_turn_summary = None;
        s1.draft = "Compare prompt".into();
        let err = s1.send(&cfg, Arc::new(|_| {})).unwrap_err();
        assert!(!err.is_empty());
        assert!(s1.last_turn_summary.is_none());

        // Checkpoint finalization records exact block count before user event push.
        let mut s2 = Session::new(&json!({}));
        s2.pending_checkpoints.push(checkpoint::TurnCheckpoint {
            turn_index: 1,
            label: "Turn 1: hi".into(),
            prompt_text: "hi".into(),
            timestamp_secs: 100,
            transcript_blocks: 0,
            backend: "claude".into(),
            resume_id: String::new(),
            stats: checkpoint::UsageSnapshot::default(),
            storage: checkpoint::CheckpointStorage::None,
        });
        assert!(s2.finalize_checkpoint_blocks(1, 3));
        assert_eq!(s2.find_checkpoint(1).unwrap().transcript_blocks, 3);
    }
}
