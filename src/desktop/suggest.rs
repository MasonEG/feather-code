//! Keeps the list of `/commands` and `@files` above the message box in step with what is typed.
use super::*;
use crate::suggest::{self, Kind, Token};

/// The list on show, or that was closed, and where its rows come from. Emptied when the caret leaves the token.
#[derive(Default)]
pub(crate) struct Suggesting {
    /// Tab, kind and start of the token.
    of: Option<(usize, Kind, usize)>,
    token: Option<Token>,
    /// Closed with Escape. It stays closed for this token.
    closed: bool,
    commands: Option<Vec<(String, String)>>,
    /// None while the folder is read.
    files: Option<Vec<String>>,
}

impl Desktop {
    /// Every slash command of this chat with what it does, those of the agent first, and its group in the palette.
    pub(super) fn slash_commands(&self, i: usize) -> Vec<(String, String, &'static str)> {
        let tab = &self.tabs[i];
        let s = &tab.session;
        let own = if tab.commands.is_empty() {
            // The agent names them when it starts. Until then, those it had last time.
            connections::known_commands(&self.cfg, &s.backend, &s.cwd)
        } else {
            tab.commands.clone()
        };
        let own = own.into_iter().map(|(n, d)| (n, d, "slash"));
        let reg = plugins::PluginRegistry::discover(&s.cwd, &self.cfg);
        let commands = reg.commands().into_iter();
        let commands =
            commands.map(|c| (c.qualified_name.clone(), c.description.clone(), "plugin"));
        let skills = reg.user_invocable_skills().into_iter();
        let skills = skills.map(|s| (s.qualified_name.clone(), s.description.clone(), "skill"));
        let mut seen = HashSet::new();
        own.chain(commands)
            .chain(skills)
            .map(|(n, d, p)| (format!("/{}", n.trim_start_matches('/')), d, p))
            .filter(|c| seen.insert(c.0.clone()))
            .collect()
    }

    fn typed_token(&self) -> Option<Token> {
        let m = &self.ui.message;
        if !m.has_focus() {
            return None;
        }
        suggest::token(&m.value(), m.position().max(0) as usize)
    }

    /// Shows what fits the text at the caret, or nothing.
    pub(super) fn update_suggest(&mut self) {
        let Some(token) = self.typed_token() else {
            self.suggest = Default::default();
            return self.ui.suggest.hide();
        };
        let tab = self.tabs[self.active].id;
        let of = Some((tab, token.kind, token.range.start));
        if self.suggest.of != of {
            self.suggest = Suggesting {
                of,
                ..Default::default()
            };
            if token.kind == Kind::File {
                let (tx, cwd) = (self.tx, self.tabs[self.active].session.cwd.clone());
                std::thread::spawn(move || {
                    let files = files::list_workspace_files(&cwd, 10_000);
                    tx.send(Action::FilesListed(tab, cwd, suggest::with_folders(files)));
                });
            }
        }
        self.suggest.token = Some(token.clone());
        if self.suggest.closed {
            return self.ui.suggest.hide();
        }
        let (items, note) = match token.kind {
            Kind::Command => {
                if self.suggest.commands.is_none() {
                    let all = self.slash_commands(self.active).into_iter();
                    self.suggest.commands = Some(all.map(|(n, d, _)| (n, d)).collect());
                }
                let all = self.suggest.commands.as_deref().unwrap_or_default();
                let note = "No commands yet. The agent names its own once the chat has started.";
                (suggest::commands(all, &token.query), note)
            }
            Kind::File => match &self.suggest.files {
                None => (Vec::new(), ""),
                Some(all) => (
                    suggest::files(all, &token.query),
                    "No files in the working folder",
                ),
            },
        };
        // Text that fits nothing is just text.
        let alone = token.query.is_empty() && (token.kind == Kind::File || token.range.start == 0);
        let note = if alone && items.is_empty() { note } else { "" };
        self.ui.suggest.set(items, note);
        self.ui.place_suggest(&self.theme);
    }

    /// Follows changes that were not typed, such as another tab, a moved caret or a sent message. They can close
    /// the list but not open it, or going through a message would stop at each link.
    pub(crate) fn sync_suggest(&mut self) {
        if !self.ui.suggest.shown() && !self.suggest.closed {
            return;
        }
        let tab = self.tabs[self.active].id;
        let token = self.typed_token();
        let same_tab = self.suggest.of.is_some_and(|of| of.0 == tab);
        if same_tab && token == self.suggest.token {
            return;
        }
        if self.suggest.of == token.map(|t| (tab, t.kind, t.range.start)) {
            self.update_suggest();
        } else {
            // One that was closed may open again for the next text.
            self.suggest = Default::default();
            self.ui.suggest.hide();
        }
    }

    pub(super) fn files_listed(&mut self, tab: usize, cwd: String, files: Vec<String>) {
        let waits = self.suggest.files.is_none()
            && matches!(self.suggest.of, Some((t, Kind::File, _)) if t == tab);
        if waits && self.tabs[self.active].session.cwd == cwd {
            self.suggest.files = Some(files);
            self.update_suggest();
        }
    }

    /// The agent named its commands.
    pub(super) fn commands_changed(&mut self) {
        self.suggest.commands = None;
        self.links_of = None;
        if self.ui.suggest.shown() {
            self.update_suggest();
        }
    }

    /// Starts a command at the caret, from the menu.
    pub(super) fn browse_commands(&mut self) -> Result<(), String> {
        self.ui.message.take_focus().ok();
        self.ui.message.insert_word("/");
        self.suggest = Default::default();
        self.handle(Action::ComposeChanged)
    }

    /// Tells the message box which commands there are when the chat, its folder or its agent changed.
    pub(crate) fn sync_links(&mut self) {
        let tab = &self.tabs[self.active];
        let s = &tab.session;
        let same = |(id, cwd, backend): &(usize, String, String)| {
            *id == tab.id && *cwd == s.cwd && *backend == s.backend
        };
        if self.links_of.as_ref().is_some_and(same) {
            return;
        }
        self.links_of = Some((tab.id, s.cwd.clone(), s.backend.clone()));
        let cwd = s.cwd.clone();
        let all = self.slash_commands(self.active).into_iter();
        let names = all.map(|c| c.0.trim_start_matches('/').to_owned());
        self.ui.message.set_known(names.collect(), &cwd);
    }

    /// Opens the list again after Escape.
    pub(super) fn reopen_suggest(&mut self) {
        self.suggest = Default::default();
        self.update_suggest();
    }

    pub(super) fn close_suggest(&mut self) {
        self.update_suggest();
        self.suggest.closed = true;
        self.ui.suggest.hide();
    }

    /// Puts the selected row into the message. Enter on something typed in full does what it does without a list.
    pub(super) fn pick_suggest(&mut self, key: Option<Key>) -> Result<(), String> {
        // More may have been typed since the list was drawn.
        // Taking it again after a Tab would move the caret to the end.
        if !self.ui.message.has_focus() {
            self.ui.message.take_focus().ok();
        }
        self.update_suggest();
        let text = self.ui.message.value();
        let enter = matches!(key, Some(Key::Enter | Key::KPEnter));
        let picked = self.ui.suggest.selected().zip(self.suggest.token.clone());
        let picked = picked.filter(|(item, t)| !enter || text[t.range.clone()] != item.text);
        let Some((item, token)) = picked else {
            if !enter {
                return Ok(());
            }
            self.close_suggest();
            if !self.ui.enter_adds_line() {
                return self.handle(Action::Send);
            }
            let (a, b) = (self.ui.message.position(), self.ui.message.mark());
            self.ui.message.replace(a, b, "\n");
            return self.handle(Action::ComposeChanged);
        };
        let (start, end) = (token.range.start as i32, token.range.end as i32);
        let (new, caret) = suggest::insertion(&item, &text[token.range.end..]);
        // Unlike a new value, this can be undone.
        self.ui.message.replace(start, end, &new);
        self.ui.message.set_position(start + caret as i32);
        self.handle(Action::ComposeChanged)
    }
}
