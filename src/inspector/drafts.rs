//! Unsent input text kept per owner behind one shared input box.

use fltk::{input::Input, prelude::*};
use std::collections::HashMap;

/// Unsent text per owner (a repository, or a subagent) behind one shared input box.
pub(super) struct Drafts<K> {
    key: Option<K>,
    saved: HashMap<K, String>,
}

impl<K: Clone + Eq + std::hash::Hash> Drafts<K> {
    pub(super) fn new() -> Self {
        Self {
            key: None,
            saved: HashMap::new(),
        }
    }

    /// Point the input at `key`. If the owner changes, keeps `current` for the old one
    /// and returns the text the input should now show.
    pub(super) fn switch(&mut self, key: Option<K>, current: &str) -> Option<String> {
        if self.key == key {
            return None;
        }
        if let Some(old) = self.key.take() {
            if !current.is_empty() {
                self.saved.insert(old, current.to_string());
            }
        }
        let next = key.as_ref().and_then(|k| self.saved.remove(k));
        self.key = key;
        Some(next.unwrap_or_default())
    }
}

/// `(context, is_native, id)`: subagent ids repeat between tabs.
pub(super) type SubagentDraftKey = (String, bool, String);

pub(super) fn swap_input_draft<K: Clone + Eq + std::hash::Hash>(
    drafts: &mut Drafts<K>,
    key: Option<K>,
    input: &mut Input,
) {
    if let Some(text) = drafts.switch(key, &input.value()) {
        input.set_value(&text);
        input.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::Drafts;

    #[test]
    fn drafts_stay_with_their_owner() {
        let mut drafts: Drafts<String> = Drafts::new();
        assert_eq!(drafts.switch(Some("a".into()), "").as_deref(), Some(""));
        // Same owner: the input is left alone.
        assert_eq!(drafts.switch(Some("a".into()), "msg for a"), None);
        assert_eq!(
            drafts.switch(Some("b".into()), "msg for a").as_deref(),
            Some("")
        );
        assert_eq!(drafts.switch(None, "msg for b").as_deref(), Some(""));
        assert_eq!(
            drafts.switch(Some("a".into()), "").as_deref(),
            Some("msg for a")
        );
        assert_eq!(
            drafts.switch(Some("b".into()), "").as_deref(),
            Some("msg for b")
        );
    }
}
