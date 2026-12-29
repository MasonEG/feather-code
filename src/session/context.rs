//! How full the agent's context is, and asking the agent to compact it.
use super::*;

/// What the agent last reported. It belongs to one conversation and says nothing about another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextUse {
    conversation: String,
    /// Tokens; 0 = not known.
    pub used: u64,
    /// The most that fits; 0 = not known.
    pub window: u64,
    /// Where the agent compacts by itself; 0 = not known, or it does not.
    pub compact_at: u64,
}

impl ContextUse {
    pub fn percent(&self) -> Option<u64> {
        (self.window > 0).then(|| (self.used.saturating_mul(100) / self.window).min(100))
    }

    pub fn label(&self) -> String {
        match self.percent() {
            Some(p) => format!(
                "{p}% full · {} of {}",
                short_tokens(self.used),
                short_tokens(self.window)
            ),
            None => format!("{} tokens", short_tokens(self.used)),
        }
    }
}

pub fn short_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_499 => format!("{}k", (n + 500) / 1_000),
        _ => {
            let tenths = (n + 50_000) / 100_000;
            match tenths % 10 {
                0 => format!("{}M", tenths / 10),
                t => format!("{}.{t}M", tenths / 10),
            }
        }
    }
}

impl Session {
    pub fn context_use(&self) -> Option<&ContextUse> {
        let c = &self.context;
        (c.used > 0 && !self.resume.is_empty() && c.conversation == self.resume).then_some(c)
    }

    /// A `context` event. A field that is missing stays as it was; `used` 0 means no longer known.
    pub(super) fn note_context(&mut self, ev: &Value) {
        if self.context.conversation != self.resume {
            self.context = ContextUse {
                conversation: self.resume.clone(),
                ..Default::default()
            };
        }
        let c = &mut self.context;
        for (key, field) in [
            ("used", &mut c.used),
            ("window", &mut c.window),
            ("compact_at", &mut c.compact_at),
        ] {
            if let Some(n) = ev[key].as_u64() {
                *field = n;
            }
        }
    }

    /// An ACP agent lists the commands it takes; compacting goes by one of two names.
    pub(super) fn note_commands(&mut self, ev: &Value) {
        self.compact_command = ev["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["name"].as_str().or_else(|| c.as_str()))
            .map(|name| name.trim_start_matches('/'))
            .find(|name| matches!(*name, "compact" | "compress"))
            .map(|name| format!("/{name}"));
    }

    /// The agent's own command for compacting, if it takes one from here.
    pub fn compact_command(&self) -> Option<&str> {
        match self.backend.as_str() {
            "claude" => Some("/compact"),
            b if backends::api::is_api_backend(b) => Some("/compact"),
            _ => self.compact_command.as_deref(),
        }
    }

    /// Whether `text` is that command. It only works as the very start of a message, so nothing may go before it.
    pub(super) fn is_compact_command(&self, text: &str) -> bool {
        let first = text.split_whitespace().next();
        first.is_some() && first == self.compact_command()
    }

    /// Sends the compact command as a turn of its own. What is written in the message box stays there.
    pub fn compact(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        let Some(command) = self.compact_command().map(String::from) else {
            return Err("This agent cannot be asked to compact its context from here.".into());
        };
        if self.running || !self.queue.is_empty() {
            return Err("Wait until the agent is done, then compact.".into());
        }
        if self.resume.is_empty() {
            return Err("There is no conversation to compact yet.".into());
        }
        let draft = self.draft.clone();
        let attachments = self.attachments.clone();
        self.queue.push_back((command, Vec::new()));
        let result = self.dispatch(cfg, emit);
        if result.is_err() {
            // Failing puts the command into the draft, as it does with a message.
            self.queue.clear();
            self.draft = draft;
            self.attachments = attachments;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    fn quiet() -> Emit {
        Arc::new(|_| {})
    }

    #[test]
    fn context_use_belongs_to_one_conversation_and_survives_a_restart() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        assert_eq!(tab.context_use(), None);
        tab.resume = "a".into();
        tab.event(
            &json!({"kind": "context", "used": 144_000, "window": 200_000, "compact_at": 167_000}),
            &cfg,
            quiet(),
        );
        assert_eq!(
            tab.context_use().unwrap().label(),
            "72% full · 144k of 200k"
        );
        // A report of only the tokens keeps the window.
        tab.event(&json!({"kind": "context", "used": 150_000}), &cfg, quiet());
        assert_eq!(tab.context_use().unwrap().percent(), Some(75));

        let back = Session::restore(&tab.snapshot(), &cfg);
        assert_eq!(back.context_use(), tab.context_use());

        tab.event(&json!({"kind": "context", "used": 0}), &cfg, quiet());
        assert_eq!(tab.context_use(), None);
        tab.event(&json!({"kind": "context", "used": 5}), &cfg, quiet());
        tab.resume = "b".into();
        assert_eq!(tab.context_use(), None);
        tab.event(&json!({"kind": "context", "used": 1_200}), &cfg, quiet());
        assert_eq!(tab.context_use().unwrap().label(), "1k tokens");
    }

    #[test]
    fn tokens_are_short() {
        for (n, s) in [
            (0, "0"),
            (999, "999"),
            (29_494, "29k"),
            (999_600, "1M"),
            (1_000_000, "1M"),
            (1_048_576, "1M"),
            (1_500_000, "1.5M"),
        ] {
            assert_eq!(short_tokens(n), s);
        }
    }

    #[test]
    fn compact_goes_out_bare_and_the_next_message_carries_the_preamble() {
        let tmp = temp_session_dir("compact");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.set_checkpoint_dir(Some(tmp.join("cp")));
        tab.cwd = tmp.to_string_lossy().into_owned();
        tab.backend = "acp".into();
        tab.resume = "s1".into();
        tab.fork_context = "earlier work".into();
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        assert!(tab.compact(&cfg, quiet()).is_err());

        tab.event(
            &json!({"kind": "commands", "commands": [{"name": "plan"}, {"name": "compress"}]}),
            &cfg,
            quiet(),
        );
        tab.draft = "half a thought".into();
        tab.compact(&cfg, quiet()).unwrap();
        assert_eq!(tab.draft, "half a thought");
        assert!(tab.compact(&cfg, quiet()).unwrap_err().contains("Wait"));
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, quiet());

        tab.send(&cfg, quiet()).unwrap();
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, quiet());
        tab.draft = "more".into();
        tab.send(&cfg, quiet()).unwrap();
        assert_eq!(
            mock.sent_prompts(),
            ["/compress", "earlier work\n\nhalf a thought", "more"]
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_failed_compact_leaves_the_draft_alone() {
        let tmp = temp_session_dir("compact-fail");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.set_checkpoint_dir(Some(tmp.join("cp")));
        tab.cwd = tmp.to_string_lossy().into_owned();
        assert!(tab
            .compact(&cfg, quiet())
            .unwrap_err()
            .contains("no conversation"));
        tab.resume = "s1".into();
        tab.live = Some(MockBackend::new(true));
        tab.draft = "mine".into();
        assert!(tab.compact(&cfg, quiet()).is_err());
        assert_eq!(tab.draft, "mine");
        assert!(tab.queue.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
