//! Per-turn checkpoints and rewinding to one of them.
use super::*;

impl Session {
    #[cfg(test)]
    pub fn set_checkpoint_dir(&mut self, dir: Option<PathBuf>) {
        self.checkpoint_dir = dir;
    }

    pub(super) fn next_turn_index(&self) -> usize {
        let max_ckpt = self
            .checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .map(|c| c.turn_index)
            .max()
            .unwrap_or(0);
        max_ckpt.max(self.turns_sent as usize) + 1
    }

    pub(super) fn capture_checkpoint_storage(&self) -> CheckpointStorage {
        if let Some(base) = &self.checkpoint_dir {
            crate::checkpoint::capture_checkpoint_fs_in(&self.cwd, base)
        } else {
            crate::checkpoint::capture_checkpoint_fs(&self.cwd)
        }
    }

    /// Finalize a staged turn checkpoint with the exact `Transcript::block_count()`
    /// right before the `"user"` event is pushed into the transcript.
    pub fn finalize_checkpoint_blocks(&mut self, turn_index: usize, block_count: usize) -> bool {
        let Some(pos) = self
            .pending_checkpoints
            .iter()
            .position(|c| c.turn_index == turn_index)
        else {
            return false;
        };
        let mut cp = self.pending_checkpoints.remove(pos);
        cp.transcript_blocks = block_count;
        self.checkpoints.push(cp);
        self.checkpoints.sort_by_key(|c| c.turn_index);
        true
    }

    pub fn find_checkpoint(&self, turn_index: usize) -> Option<&TurnCheckpoint> {
        self.checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .find(|c| c.turn_index == turn_index)
    }

    /// Reset session state when rewinding to before `turn_index`.
    /// Stops any live backend, puts the target turn's prompt back into `draft` (before what is written or queued there),
    /// resets `turns_sent = turn_index - 1`, sets `fork_context` (for turns > 1),
    /// clears `resume`/`history_path`, and drops checkpoints `>= turn_index`.
    pub fn rewind_to_checkpoint(
        &mut self,
        turn_index: usize,
        summary_context: String,
    ) -> Option<TurnCheckpoint> {
        let cp = self
            .checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .find(|c| c.turn_index == turn_index)
            .cloned()?;
        self.stop();
        self.turns_sent = cp.turn_index.saturating_sub(1) as u64;
        let mine = std::mem::take(&mut self.draft);
        self.draft = cp.prompt_text.clone();
        // Keep unsent text, except the untouched prompt of an earlier rewind.
        if !mine.trim().is_empty() && mine != self.rewound_draft && mine != cp.prompt_text {
            self.draft.push_str("\n\n");
            self.draft.push_str(&mine);
        }
        self.rewound_draft = cp.prompt_text.clone();
        self.fork = false;
        self.fork_context = if cp.turn_index > 1 {
            summary_context
        } else {
            String::new()
        };
        self.resume.clear();
        self.history_path.clear();
        self.checkpoints.retain(|c| c.turn_index < turn_index);
        self.pending_checkpoints.clear();
        self.last_turn_summary = None;
        Some(cp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn rewind_keeps_queued_and_typed_text() {
        let work = temp_session_dir("rewind-draft");
        let base = temp_session_dir("rewind-draft-base");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = work.to_string_lossy().into_owned();
        tab.set_checkpoint_dir(Some(base.clone()));
        tab.live = Some(MockBackend::new(false));
        for text in ["first prompt", "queued"] {
            tab.draft = text.into();
            tab.send(&cfg, Arc::new(|_| {})).unwrap();
        }
        tab.draft = "typed".into();
        assert_eq!(tab.stop_and_wait(), Ok(0));
        assert!(!tab.busy());
        tab.rewind_to_checkpoint(1, String::new()).unwrap();
        assert_eq!(tab.draft, "first prompt\n\nqueued\n\ntyped");

        // Again, with that text still unsent.
        tab.live = Some(MockBackend::new(false));
        let unsent = std::mem::replace(&mut tab.draft, "second prompt".into());
        tab.send(&cfg, Arc::new(|_| {})).unwrap();
        tab.draft = unsent.clone();
        tab.rewind_to_checkpoint(1, String::new()).unwrap();
        assert_eq!(tab.draft, format!("second prompt\n\n{unsent}"));
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn checkpoints_stage_finalize_discard_on_fail_and_rewind() {
        let work = temp_session_dir("ckpt-work");
        let ckpt_base = temp_session_dir("ckpt-base");
        std::fs::write(work.join("main.txt"), "v1\n").unwrap();

        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = work.to_string_lossy().into_owned();
        tab.resume = "thread-1".into();
        tab.set_checkpoint_dir(Some(ckpt_base.clone()));

        // 1. Failed send must NOT leave an orphan checkpoint.
        tab.live = Some(MockBackend::new(true));
        tab.draft = "failing prompt".into();
        assert!(tab.send(&cfg, Arc::new(|_| {})).is_err());
        assert!(tab.checkpoints.is_empty());
        assert!(tab.pending_checkpoints.is_empty());

        // 2. Successful Turn 1 + Queued Turn 2
        let mock = MockBackend::new(false);
        tab.live = Some(mock);
        let events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ev_clone = events.clone();
        let emit: Emit = Arc::new(move |v| ev_clone.lock().unwrap().push(v));

        tab.draft = "turn 1 prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        {
            let evs = events.lock().unwrap();
            let u = evs.iter().find(|v| v["kind"] == "user").unwrap();
            assert_eq!(u["turn_index"], 1);
        }
        assert!(tab.finalize_checkpoint_blocks(1, 0));
        assert_eq!(tab.checkpoints.len(), 1);
        assert_eq!(tab.checkpoints[0].transcript_blocks, 0);

        // Mutate disk before queued turn 2 dispatches
        std::fs::write(work.join("main.txt"), "v2\n").unwrap();
        tab.draft = "turn 2 prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.pending_checkpoints.is_empty());

        // Dispatch queued turn 2 on idle
        tab.event(
            &json!({"kind": "state", "state": "idle"}),
            &cfg,
            emit.clone(),
        );
        {
            let evs = events.lock().unwrap();
            let users: Vec<_> = evs.iter().filter(|v| v["kind"] == "user").collect();
            assert_eq!(users.len(), 2);
            assert_eq!(users[1]["turn_index"], 2);
        }
        assert!(tab.finalize_checkpoint_blocks(2, 5));
        assert_eq!(tab.checkpoints.len(), 2);
        assert_eq!(tab.checkpoints[1].transcript_blocks, 5);

        // 3. Rewind to before Turn 2 -> keeps Turn 1 checkpoint, sets fork_context & draft
        let cp2 = tab
            .rewind_to_checkpoint(2, "Summary of turn 1".to_string())
            .unwrap();
        assert_eq!(cp2.turn_index, 2);
        assert_eq!(tab.turns_sent, 1);
        assert_eq!(tab.draft, "turn 2 prompt");
        assert_eq!(tab.fork_context, "Summary of turn 1");
        assert!(tab.resume.is_empty());
        assert_eq!(tab.checkpoints.len(), 1);
        assert_eq!(tab.checkpoints[0].turn_index, 1);
        assert_eq!(tab.next_turn_index(), 2);

        // 4. Rewind to before Turn 1 -> clears fork_context and all checkpoints
        let cp1 = tab
            .rewind_to_checkpoint(1, "Ignored context".to_string())
            .unwrap();
        assert_eq!(cp1.turn_index, 1);
        assert_eq!(tab.turns_sent, 0);
        assert_eq!(tab.draft, "turn 1 prompt");
        assert!(tab.fork_context.is_empty());
        assert!(tab.checkpoints.is_empty());
        assert_eq!(tab.next_turn_index(), 1);

        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&ckpt_base);
    }
}
