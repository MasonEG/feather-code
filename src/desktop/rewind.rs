//! Rewinding a chat and its files to a checkpoint, and undoing that.
use super::*;

impl Desktop {
    /// Asks before files are restored, naming those that change.
    fn confirm_restore(&self, tab_idx: usize, title: &str, storage: &checkpoint::CheckpointStorage) -> Result<bool, String> {
        self.check_shared_files(tab_idx, storage)?;
        let mut text = format!("{title}\n\n{}", checkpoint::preview_restore(storage)?.text());
        if self.tabs[tab_idx].session.busy() {
            text.push_str("\n\nThe agent is still working and will be stopped. It may change more files until then.");
        }
        Ok(dialog::choice2_default(&theme::safe_dialog_text(&text), "Cancel", "Rewind", "") == Some(1))
    }

    /// Fails while another chat works on the files of `storage`.
    fn check_shared_files(&self, tab_idx: usize, storage: &checkpoint::CheckpointStorage) -> Result<(), String> {
        match self.tabs.iter().enumerate().find(|(i, t)| {
            *i != tab_idx && t.session.busy() && storage.shares_files(&t.session.cwd)
        }) {
            Some((_, t)) => Err(format!(
                "Another chat is working in the same folder: {}. Stop it or let it finish, then rewind.",
                t.title()
            )),
            None => Ok(()),
        }
    }

    /// Stops the tab's agents and restores files. Returns what happened to them, for the transcript.
    fn restore_files(&mut self, tab_idx: usize, storage: &checkpoint::CheckpointStorage) -> Result<String, String> {
        self.check_shared_files(tab_idx, storage)?;
        let result = self.tabs[tab_idx].session.stop_and_wait().and_then(|left| {
            let session = &mut self.tabs[tab_idx].session;
            match checkpoint::restore(storage) {
                Ok(report) => {
                    session.rewind_undo = report.undo.clone().or(session.rewind_undo.take());
                    let mut note = report.text();
                    if left > 0 {
                        note.push_str(&format!("\nStill running, started by the agent: {left} background processes."));
                    }
                    Ok(note)
                }
                Err(e) => {
                    session.rewind_undo = e.undo.or(session.rewind_undo.take());
                    Err(e.message)
                }
            }
        });
        if result.is_err() {
            // The agent was stopped, and queued messages went back into the draft.
            if tab_idx == self.active {
                self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
            }
            self.schedule_changes_refresh(tab_idx, true);
            self.refresh();
        }
        result
    }

    /// Puts back the files from before the last rewind of a tab. The conversation stays as it is.
    pub(super) fn undo_rewind(&mut self, tab_idx: usize) -> Result<(), String> {
        let Some(storage) = self.tabs[tab_idx].session.rewind_undo.clone() else {
            return Err("There is no rewind to undo.".into());
        };
        let title = "Put back the files from before the last rewind?\n\nThe conversation stays as it is.";
        if !self.confirm_restore(tab_idx, title, &storage)? {
            return Ok(());
        }
        if tab_idx == self.active {
            self.tabs[tab_idx].session.draft = self.ui.message.value();
        }
        let files_note = self.restore_files(tab_idx, &storage)?;
        if tab_idx == self.active {
            self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
        }
        self.ensure_tab_log(tab_idx);
        self.tabs[tab_idx].show(&json!({"kind": "note", "text": format!("Undid the last rewind of files. {files_note}")}));
        self.schedule_changes_refresh(tab_idx, true);
        self.drain_changes_due();
        self.refresh();
        Ok(())
    }

    pub(super) fn rewind_tab_to_turn(
        &mut self,
        tab_idx: usize,
        turn_index: usize,
    ) -> Result<(), String> {
        let Some(cp) = self
            .tabs
            .get(tab_idx)
            .and_then(|t| t.session.find_checkpoint(turn_index).cloned())
        else {
            return Err(format!("Checkpoint for Turn {turn_index} not found."));
        };
        let title = format!("Rewind to before Turn {}?\n\n{}", cp.turn_index, cp.label);
        if !self.confirm_restore(tab_idx, &title, &cp.storage)? {
            return Ok(());
        }
        if tab_idx == self.active {
            self.tabs[tab_idx].session.draft = self.ui.message.value();
        }
        let files_note = self.restore_files(tab_idx, &cp.storage)?;
        self.ensure_tab_log(tab_idx);
        let summary = if let Some(log) = &mut self.tabs[tab_idx].log {
            log.truncate_blocks(cp.transcript_blocks);
            if cp.turn_index > 1 {
                log.export_blocks_summary(4000)
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        self.tabs[tab_idx]
            .session
            .rewind_to_checkpoint(cp.turn_index, summary);
        if tab_idx == self.active {
            self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
            self.ui.message.take_focus().ok();
        }
        self.tabs[tab_idx].show(&json!({
            "kind": "note",
            "text": format!("Rewound to before Turn {}. {files_note}", cp.turn_index),
        }));
        self.schedule_changes_refresh(tab_idx, true);
        self.drain_changes_due();
        self.refresh();
        Ok(())
    }
}
