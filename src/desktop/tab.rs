//! One chat tab: its transcript, pending history and draft.
use super::*;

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
            approval_reminders: 0,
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

    /// Nothing has been said or loaded in it, and nothing is on its way.
    pub(crate) fn is_blank(&self) -> bool {
        self.replay.is_none()
            && !self.session.running
            && self.log.as_ref().is_some_and(|l| l.block_count() == 0)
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
