//! Keeps the message box and the draft of the tab it belongs to the same.
use super::*;

/// Which tab the message box belongs to, and the text both had when they were last the same.
#[derive(Default)]
pub(crate) struct DraftBox {
    tab: Option<usize>,
    text: String,
}

impl DraftBox {
    /// The box now shows the draft of this tab.
    pub(super) fn shows(&mut self, tab: &Tab) {
        self.tab = Some(tab.id);
        self.text = tab.session.draft.clone();
    }

    /// Stores what was typed in the box in the tab's draft, wherever that tab is now. When the session changed the
    /// draft itself, as when queued messages go back into it, returns the text the box has to show instead.
    /// Does nothing when the tab has been closed.
    pub(super) fn sync(&mut self, tabs: &mut [Tab], typed: String) -> Option<String> {
        let tab = tabs.iter_mut().find(|t| Some(t.id) == self.tab)?;
        let draft = &mut tab.session.draft;
        if *draft == typed {
            self.text = typed;
            return None;
        }
        if *draft == self.text {
            *draft = typed.clone();
            self.text = typed;
            return None;
        }
        // Both changed: keep both rather than lose either.
        if typed != self.text && !typed.is_empty() {
            if !draft.is_empty() {
                draft.push_str("\n\n");
            }
            draft.push_str(&typed);
        }
        self.text = draft.clone();
        Some(draft.clone())
    }
}

impl Desktop {
    /// Makes the message box and its tab's draft the same. Every read of the box into a draft goes through here, and
    /// `handle` calls it around every action, so nothing that changes a draft has to update the box itself.
    pub(crate) fn sync_draft(&mut self) -> bool {
        let Some(text) = self.draft_box.sync(&mut self.tabs, self.ui.message.value()) else {
            return false;
        };
        self.ui.message.set_value(&text);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(n: usize) -> Vec<Tab> {
        (1..=n)
            .map(|id| Tab::new(id, Session::new(&json!({}))))
            .collect()
    }

    #[test]
    fn typed_text_returns_to_the_tab_it_was_typed_for() {
        let mut tabs = tabs(3);
        tabs[1].session.draft = "old".into();
        let mut shown = DraftBox::default();
        // Nothing shown yet.
        assert_eq!(shown.sync(&mut tabs, "stray".into()), None);
        assert_eq!(tabs[1].session.draft, "old");
        shown.shows(&tabs[1]);
        // Moved since it was shown.
        tabs.swap(0, 1);
        assert_eq!(shown.sync(&mut tabs, "typed".into()), None);
        assert_eq!(tabs[0].session.draft, "typed");
        assert_eq!(shown.sync(&mut tabs, String::new()), None);
        assert!(tabs.iter().all(|t| t.session.draft.is_empty()));
        // Closed since.
        tabs.remove(0);
        assert_eq!(shown.sync(&mut tabs, "lost".into()), None);
        assert!(tabs.iter().all(|t| t.session.draft.is_empty()));
    }

    #[test]
    fn a_budget_cap_puts_queued_messages_in_the_box_and_they_stay() {
        let emit: Emit = Arc::new(|_| {});
        // Lowered in the dialog or the inspector, or reached by a subagent's result.
        for by_event in [false, true] {
            let mut tabs = tabs(1);
            tabs[0].session.queue.push_back(("queued".into(), vec![]));
            let mut shown = DraftBox::default();
            shown.shows(&tabs[0]);
            // The user typed more since; the action starts.
            assert_eq!(shown.sync(&mut tabs, "typing".into()), None);
            let s = &mut tabs[0].session;
            let mut cfg = json!({});
            if by_event {
                cfg["max_cost_usd"] = json!(0.5);
                let ev = json!({"kind": "orch_event", "subagent_id": "a",
                                "event": {"kind": "result", "cost": 1.0}});
                s.event(&ev, &cfg, emit.clone());
            } else {
                s.event(&json!({"kind": "result", "cost": 1.0}), &cfg, emit.clone());
                s.queue.clear();
                s.queue.push_back(("queued".into(), vec![]));
                s.set_budget(None, Some(0.5), None, None);
                s.evaluate_budget(&cfg, &emit);
            }
            assert!(s.queue.is_empty(), "by_event {by_event}");
            // A save in between reads the box while it still has the old text.
            let text = shown.sync(&mut tabs, "typing".into());
            assert_eq!(text.as_deref(), Some("queued\n\ntyping"));
            assert_eq!(shown.sync(&mut tabs, text.unwrap()), None);
            assert_eq!(tabs[0].session.draft, "queued\n\ntyping");
        }
    }

    #[test]
    fn neither_text_is_lost_when_both_changed() {
        let mut tabs = tabs(1);
        let mut shown = DraftBox::default();
        shown.shows(&tabs[0]);
        tabs[0].session.draft = "queued".into();
        assert_eq!(
            shown.sync(&mut tabs, "typed".into()).as_deref(),
            Some("queued\n\ntyped")
        );
        // Cleared by a send that already emptied the draft.
        tabs[0].session.draft.clear();
        assert_eq!(shown.sync(&mut tabs, String::new()), None);
        assert_eq!(tabs[0].session.draft, "");
    }
}
