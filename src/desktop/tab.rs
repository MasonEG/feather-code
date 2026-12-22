//! One chat tab: its transcript, pending history and draft.
use super::*;

/// Gives the message box's text back to the tab it was typed for, wherever that tab is now.
/// Does nothing when that tab has been closed.
pub(super) fn store_draft(tabs: &mut [Tab], owner: Option<usize>, text: String) {
    if let Some(tab) = tabs.iter_mut().find(|t| Some(t.id) == owner) {
        tab.session.draft = text;
    }
}

impl Tab {
    pub(super) fn new(id: usize, session: Session) -> Self {
        let sent = session.checkpoints.iter().map(|c| c.prompt_text.clone());
        Self {
            id,
            sent: composer::SentHistory::new(sent),
            session,
            log: None,
            unread: false,
            replay: None,
            held: vec![],
            models: vec![],
            commands: vec![],
            changes_due: None,
            changes_gen: 0,
            changes_running: false,
            changes_snapshot: None,
            rss_kb: None,
            notified_subagents: HashSet::new(),
            last_notified_turn_seq: 0,
            compare_reported_seq: None,
        }
    }

    /// Adds to the transcript, after any saved history that is still loading.
    pub(super) fn show(&mut self, ev: &Value) {
        if self.replay.is_some() {
            self.held.push(ev.clone());
        } else if let Some(log) = &mut self.log {
            log.push(ev);
        }
    }

    /// Loads the rest of the saved history now instead of in the background.
    pub(super) fn finish_replay(&mut self) {
        let (Some(rx), Some(log)) = (self.replay.take(), &mut self.log) else {
            return;
        };
        for ev in rx.iter().chain(self.held.drain(..)) {
            log.push(&ev);
        }
    }

    pub(crate) fn title(&self) -> String {
        let s = &self.session;
        if !s.title.is_empty() {
            return s
                .title
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(52)
                .collect();
        }
        Path::new(&s.cwd)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_returns_to_the_tab_it_was_typed_for() {
        let mut tabs: Vec<Tab> = (1..=3)
            .map(|id| Tab::new(id, Session::new(&json!({}))))
            .collect();
        tabs[1].session.draft = "old".into();
        // Moved since it was shown.
        tabs.swap(0, 1);
        store_draft(&mut tabs, Some(2), "typed".into());
        assert_eq!(tabs[0].session.draft, "typed");
        assert!(tabs[1..].iter().all(|t| t.session.draft.is_empty()));
        // Closed since, or nothing shown yet.
        store_draft(&mut tabs, Some(9), "lost".into());
        store_draft(&mut tabs, None, String::new());
        assert_eq!(tabs[0].session.draft, "typed");
        assert!(tabs[1..].iter().all(|t| t.session.draft.is_empty()));
    }

    #[test]
    fn lines_wait_for_history_that_is_still_loading() {
        let mut tab = Tab::new(1, Session::new(&json!({})));
        let (_tx, rx) = mpsc::sync_channel(1);
        tab.replay = Some(rx);
        tab.show(&json!({"kind": "note"}));
        assert_eq!(tab.held.len(), 1);
        tab.replay = None;
        tab.show(&json!({"kind": "note"}));
        assert_eq!(tab.held.len(), 1);
    }
}
