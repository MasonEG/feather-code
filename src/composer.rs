//! What the message box does with drafts, kept apart from the widgets so it can be tested.
use crate::{
    backends::{Attachment, Emit},
    session::Session,
    Action,
};
use serde_json::Value;

const MAX_SENT: usize = 100;

/// The messages sent from one tab, walked with Up and Down. While walking, each message and the
/// unsent draft keep the edits made to them until something is sent.
#[derive(Default)]
pub struct SentHistory {
    items: Vec<String>,
    /// Editable copies of `items` with the draft last; empty when not walking.
    view: Vec<String>,
    at: usize,
}

impl SentHistory {
    pub fn new(items: impl Iterator<Item = String>) -> Self {
        let mut history = Self::default();
        for text in items {
            history.push(&text);
        }
        history
    }

    pub fn push(&mut self, text: &str) {
        let text = text.trim_end();
        if text.trim().is_empty() || self.items.last().is_some_and(|last| last == text) {
            return;
        }
        if self.items.len() >= MAX_SENT {
            self.items.remove(0);
        }
        self.items.push(text.into());
    }

    /// The text to show after moving one step from `current`, or None at either end.
    pub fn step(&mut self, older: bool, current: &str) -> Option<String> {
        if self.view.is_empty() {
            if !older || self.items.is_empty() {
                return None;
            }
            self.view = self.items.clone();
            self.view.push(String::new());
            self.at = self.items.len();
        }
        let next = if older {
            self.at.checked_sub(1)?
        } else {
            Some(self.at + 1).filter(|&n| n < self.view.len())?
        };
        self.view[self.at] = current.into();
        self.at = next;
        Some(self.view[next].clone())
    }

    /// Records a message sent from the box. Returns the draft that was set aside to recall it.
    pub fn sent(&mut self, text: &str) -> String {
        let draft = self.view.pop().unwrap_or_default();
        let recalled = self.at < self.view.len();
        self.view.clear();
        self.push(text);
        if recalled {
            draft
        } else {
            String::new()
        }
    }
}

/// Puts a slash command in front of the draft, replacing a command that is already there.
pub fn with_slash_command(cmd: &str, draft: &str, is_command: &dyn Fn(&str) -> bool) -> String {
    let draft = draft.trim_start();
    let first = draft.split_whitespace().next().unwrap_or("");
    let rest = if first.starts_with('/') && is_command(first) {
        draft[first.len()..].trim_start()
    } else {
        draft
    };
    format!("{cmd} {rest}")
}

/// Sends a copy of a message from another tab, leaving this tab's own draft and files as they were.
pub fn send_copy(
    s: &mut Session,
    text: &str,
    files: &[Attachment],
    cfg: &Value,
    emit: Emit,
) -> Result<(), String> {
    let own = (
        std::mem::take(&mut s.draft),
        std::mem::take(&mut s.attachments),
    );
    let queued = s.queue.clone();
    s.draft = text.into();
    s.attachments = files.to_vec();
    let result = s.send(cfg, emit);
    (s.draft, s.attachments) = own;
    if result.is_err() && s.queue.is_empty() {
        // A failed send moves everything queued to the draft. Keep that, without the copy.
        for (mut text, mut files) in queued.into_iter().rev() {
            if !text.is_empty() && !s.draft.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&s.draft);
            s.draft = text;
            files.append(&mut s.attachments);
            s.attachments = files;
        }
    }
    result
}

/// Ctrl shortcuts to catch before a text field does: FLTK's fields insert Ctrl+J, L and M as control
/// characters, so the window's shortcuts never see them.
pub fn field_shortcut(key: char, shift: bool) -> Option<Action> {
    match (key.to_ascii_lowercase(), shift) {
        ('e', true) => Some(Action::InsertEmoji),
        ('j', false) => Some(Action::JumpAttention),
        ('k', false) | ('p', true) => Some(Action::Palette),
        ('k', true) => Some(Action::PickTheme),
        ('l', true) => Some(Action::ToggleTheme),
        ('m', true) => Some(Action::MovePane),
        _ => None,
    }
}

/// The question to ask before stopping agents, or None when nothing is running.
pub fn stop_prompt(running: &[String], quitting: bool) -> Option<String> {
    let what = match running {
        [] => return None,
        [one] => format!("An agent is still running in \"{one}\"."),
        many => {
            let mut names = many.iter().take(6).cloned().collect::<Vec<_>>().join("\n");
            if many.len() > 6 {
                names.push_str(&format!("\nand {} more", many.len() - 6));
            }
            format!(
                "Agents are still running in {} tabs:\n{names}\n",
                many.len()
            )
        }
    };
    let action = if quitting { "Quit" } else { "Close" };
    let them = if running.len() == 1 { "it" } else { "them" };
    Some(format!("{what}\n{action} and stop {them}?"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn walking_sent_messages_keeps_the_draft_and_edits() {
        let mut h = SentHistory::default();
        assert_eq!(h.step(true, "draft"), None);
        for text in ["one", "two", "two", "  "] {
            h.push(text);
        }
        assert_eq!(h.step(false, "draft"), None);
        assert_eq!(h.step(true, "draft").as_deref(), Some("two"));
        assert_eq!(h.step(true, "two, edited").as_deref(), Some("one"));
        assert_eq!(h.step(true, "one"), None);
        assert_eq!(h.step(false, "one").as_deref(), Some("two, edited"));
        assert_eq!(h.step(false, "two, edited").as_deref(), Some("draft"));
        assert_eq!(h.step(false, "draft"), None);
        // Sending a recalled message hands the draft back; sending the draft itself does not.
        h.step(true, "draft");
        assert_eq!(h.sent("two"), "draft");
        h.step(true, "next");
        h.step(false, "two");
        assert_eq!(h.sent("next"), "");
        assert_eq!(h.step(true, "").as_deref(), Some("next"));
    }

    #[test]
    fn sent_messages_are_bounded() {
        let mut h = SentHistory::new((0..MAX_SENT + 5).map(|n| n.to_string()));
        assert_eq!(h.items.len(), MAX_SENT);
        assert_eq!(h.step(true, "").as_deref(), Some("104"));
    }

    #[test]
    fn slash_command_keeps_the_typed_text() {
        let known = |s: &str| s == "/review" || s == "/plan";
        assert_eq!(with_slash_command("/plan", "", &known), "/plan ");
        assert_eq!(
            with_slash_command("/plan", "fix it\nnow", &known),
            "/plan fix it\nnow"
        );
        assert_eq!(
            with_slash_command("/plan", "/review src", &known),
            "/plan src"
        );
        assert_eq!(
            with_slash_command("/plan", "/etc/hosts is odd", &known),
            "/plan /etc/hosts is odd"
        );
    }

    fn file(name: &str) -> Attachment {
        Attachment {
            path: format!("/tmp/{name}"),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn broadcast_leaves_the_target_draft_and_files_alone() {
        let cfg = json!({"backend": "codex", "codex_path": "/dev/null/missing-codex-binary"});
        let mut s = Session::new(&cfg);
        s.draft = "mine".into();
        s.attachments = vec![file("mine.txt")];

        // The agent cannot start.
        assert!(send_copy(&mut s, "all", &[file("all.txt")], &cfg, Arc::new(|_| {})).is_err());
        assert_eq!(s.draft, "mine");
        assert_eq!(s.attachments.len(), 1);
        assert_eq!(s.attachments[0].name, "mine.txt");
        assert!(s.queue.is_empty());

        // A busy target queues the copy.
        s.running = true;
        send_copy(&mut s, "all", &[file("all.txt")], &cfg, Arc::new(|_| {})).unwrap();
        assert_eq!(s.draft, "mine");
        assert_eq!(s.attachments[0].name, "mine.txt");
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.queue[0].0, "all");

        // Messages queued earlier come back when a later copy fails; the copy does not.
        s.running = false;
        assert!(send_copy(&mut s, "again", &[], &cfg, Arc::new(|_| {})).is_err());
        assert_eq!(s.draft, "all\n\nmine");
        assert_eq!(s.attachments.len(), 2);
    }

    #[test]
    fn text_fields_pass_on_app_shortcuts_only() {
        assert!(matches!(
            field_shortcut('j', false),
            Some(Action::JumpAttention)
        ));
        assert!(matches!(field_shortcut('K', false), Some(Action::Palette)));
        assert!(matches!(field_shortcut('k', true), Some(Action::PickTheme)));
        assert!(matches!(field_shortcut('p', true), Some(Action::Palette)));
        for key in ['a', 'c', 'v', 'x', 'z', 'm', 'l', 'p'] {
            assert!(field_shortcut(key, false).is_none(), "{key}");
        }
    }

    #[test]
    fn stop_prompt_names_running_tabs() {
        assert_eq!(stop_prompt(&[], true), None);
        assert_eq!(
            stop_prompt(&["Fix bug".into()], false).unwrap(),
            "An agent is still running in \"Fix bug\".\nClose and stop it?"
        );
        let many: Vec<String> = (1..=8).map(|n| format!("t{n}")).collect();
        let text = stop_prompt(&many, true).unwrap();
        assert!(text.contains("8 tabs") && text.contains("t6\nand 2 more"));
        assert!(text.ends_with("Quit and stop them?"));
    }
}
