//! Native Linux frontend.
mod actions;
mod agents;
mod backends;
mod connections;
mod history;
mod markdown;
mod mcp;
mod navigation;
mod paint;
mod palette;
mod preview;
mod session;
mod sys;
mod theme;
mod thumbs;
mod transcript;
mod ui;

use backends::{Attachment, Emit};
use fltk::{app, dialog, enums::Key, prelude::*};
use navigation::{Gesture, Target};
use serde_json::{json, Value};
use session::Session;
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use theme::Theme;
use transcript::Transcript;
use ui::Ui;

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(Into::into)
        .unwrap_or_else(|| backends::home().join(".config"))
        .join("feather-code")
}

fn read_json(file: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(config_dir().join(file)).ok()?).ok()
}

#[derive(Clone)]
enum Action {
    New,
    Close,
    Next,
    Previous,
    Reopen,
    Rename,
    Restart,
    Quit,
    Settings,
    Connections,
    TestConnection,
    ProbeDone(bool, connections::ProbeResult),
    McpSettings,
    Palette,
    BackgroundWork,
    PasteImage,
    RemoveAttachment(usize),
    PreviewAttachment(usize),
    Sidebar,
    Refresh,
    Filter,
    FilterKey(Key),
    History(Vec<Value>),
    Navigate(Gesture),
    DropFiles(i32, i32, String),
    TabMenu,
    Split,
    MovePane,
    Tab(usize),
    TranscriptClick(usize, i32),
    Send,
    Stop,
    Attach,
    Clear,
    ChooseFolder,
    Backend,
    Model,
    Effort,
    Mode,
    Find,
    Save,
    Copy,
    Event(usize, Value),
    Resize,
    FocusFilter,
    ToggleTheme,
}

type Sender = app::Sender<Action>;

fn emitter(tx: Sender, id: usize) -> Emit {
    Arc::new(move |ev| tx.send(Action::Event(id, ev)))
}

struct Tab {
    id: usize,
    session: Session,
    log: Option<Transcript>,
    unread: bool,
    replay: Option<mpsc::Receiver<Value>>,
    models: Vec<String>,
    commands: Vec<(String, String)>,
}

impl Tab {
    fn title(&self) -> String {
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

struct Desktop {
    ui: Ui,
    tx: Sender,
    cfg: Value,
    theme: Theme,
    tabs: Vec<Tab>,
    active: usize,
    next: usize,
    closed: Vec<Value>,
    history: Vec<Value>,
    peer: Option<usize>,
    side: bool,
    memory: String,
    query: String,
}

fn scan(tx: Sender) {
    std::thread::spawn(move || {
        let mut items = history::list(300);
        // Group by folder while keeping the most recently used projects first.
        let mut folders = std::collections::HashMap::new();
        for (index, item) in items.iter().enumerate() {
            folders
                .entry(item["cwd"].as_str().unwrap_or("").to_owned())
                .or_insert(index);
        }
        items.sort_by_key(|item| folders[item["cwd"].as_str().unwrap_or("")]);
        tx.send(Action::History(items));
    });
}

impl Desktop {
    fn open(&mut self, session: Session) {
        self.next += 1;
        self.tabs.push(Tab {
            id: self.next,
            session,
            log: None,
            unread: false,
            replay: None,
            models: vec![],
            commands: vec![],
        });
    }

    fn select(&mut self, i: usize) {
        if let Some(log) = self.tabs[self.active].log.as_mut() {
            log.display.hide();
        }
        let previous = self.tabs[self.active].id;
        let next = self.tabs[i].id;
        if self.peer == Some(next) {
            self.peer = Some(previous);
        } else if self.ui.right == Some(previous) {
            self.ui.right = Some(next);
        }
        self.active = i;
        let tab = &mut self.tabs[i];
        tab.unread = false;
        if tab.log.is_none() {
            self.ui.window.begin();
            let mut log = Transcript::new(0, 0, 400, 300);
            self.ui.window.end();
            log.apply_theme(&self.theme);
            let id = tab.id;
            let tx = self.tx;
            let mut files = ui::file_drop(tx);
            log.display.handle(move |view, e| {
                if files(e) {
                    return true;
                }
                if e == fltk::enums::Event::Released
                    && app::event_button() == 1
                    && app::event_is_click()
                {
                    let (x, y) = app::event_coords();
                    let pos = view.xy_to_position(x, y, fltk::text::PositionType::Character);
                    tx.send(Action::TranscriptClick(id, pos));
                }
                if e == fltk::enums::Event::Push {
                    tx.send(Action::Tab(id));
                }
                false
            });
            let s = &tab.session;
            if !s.history_path.is_empty() || (s.backend == "claude" && !s.resume.is_empty()) {
                let path = s.history_path.clone();
                let resume = s.resume.clone();
                // Backpressure prevents a large replay from filling the global UI queue.
                let (sender, receiver) = mpsc::sync_channel(32);
                tab.replay = Some(receiver);
                std::thread::spawn(move || {
                    let path = if path.is_empty() {
                        history::find(&resume)
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    } else {
                        path
                    };
                    let result = history::replay(&path, &|ev| {
                        if sender.send(ev).is_ok() {
                            app::awake();
                        }
                    });
                    if let Err(e) = result {
                        let _ = sender.send(json!({"kind":"error","text":e}));
                    }
                    app::awake();
                });
            } else if !s.resume.is_empty() {
                log.push(&json!({"kind":"note","text":format!("Next message resumes {} thread {}",s.backend,s.resume)}));
            }
            tab.log = Some(log);
        }
        tab.log.as_mut().unwrap().display.show();
        self.ui.load(tab, &self.cfg);
        self.ui.message.take_focus().ok();
        self.refresh();
    }

    fn replay_pending(&mut self) {
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            let (Some(rx), Some(log)) = (&tab.replay, &mut tab.log) else {
                continue;
            };
            for n in 0..64 {
                match rx.try_recv() {
                    Ok(ev) => log.push(&ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        tab.replay = None;
                        log.scroll_to_end();
                        if tab.session.backend != "claude" && tab.session.resume.is_empty() {
                            log.push(&json!({"kind":"note","text":"This Claude transcript is for reference. Your next message starts a new conversation."}));
                        }
                        if idx == self.active {
                            self.ui.status(tab, &self.memory, &self.cfg);
                        }
                        break;
                    }
                }
                if n == 63 {
                    app::awake();
                }
            }
        }
    }

    fn refresh(&mut self) {
        self.ui.layout(
            &mut self.tabs,
            self.active,
            self.peer,
            self.side,
            &self.theme,
        );
        self.filter(false);
        self.ui.status(&self.tabs[self.active], &self.memory, &self.cfg);
    }

    fn save_state(&mut self) {
        self.tabs[self.active].session.draft = self.ui.message.value();
        let tabs: Vec<_> = self.tabs.iter().map(|t| t.session.snapshot()).collect();
        let peer = self
            .peer
            .and_then(|id| self.tabs.iter().position(|t| t.id == id));
        let state = json!({"v":1,"peer":peer,"rightActive":self.ui.right==Some(self.tabs[self.active].id),"panes":[{"active":self.active,"tabs":tabs}],"closed":self.closed,"sidebar":self.side});
        if let Err(e) = sys::write_atomic(
            &config_dir().join("native-state.json"),
            state.to_string().as_bytes(),
        ) {
            eprintln!("Saving tabs: {e}");
        }
    }

    fn capture(&mut self) -> Result<(), String> {
        let tab = &mut self.tabs[self.active];
        let s = &mut tab.session;
        s.draft = self.ui.message.value();
        if s.live.is_none() {
            s.cwd = self.ui.cwd.value();
            s.agent = self
                .ui
                .agent
                .value()
                .filter(|v| v != "Default agent")
                .unwrap_or_default();
        }
        let model = self.ui.model.value().unwrap_or_default();
        let model = if model == "Default" { "" } else { model.trim() };
        if s.model != model {
            s.set_model(model)?;
            self.ui.update_efforts(s);
        }
        if let Some(mode) = self.ui.mode_value().map(str::to_owned) {
            if s.mode != mode {
                s.set_mode(&mode)?;
            }
        }
        Ok(())
    }

    fn event(&mut self, id: usize, ev: Value) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        if !s.accepts(&ev) {
            return;
        }
        let kind = ev["kind"].as_str().unwrap_or("");
        if let Some(log) = &mut tab.log {
            log.push(&ev);
        }
        // Only terminal events can restore queued turns. Include any typing since the last send.
        let terminal = matches!(kind, "state" | "result");
        if terminal && i == self.active {
            s.draft = self.ui.message.value();
        }
        let queued = s.queue.len();
        s.event(&ev, &self.cfg, emitter(self.tx, id));
        if kind == "commands" {
            tab.models = ev["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().or(m["value"].as_str()).map(String::from))
                .collect();
            tab.commands = ev["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let name = c["name"].as_str().or_else(|| c.as_str())?;
                    let desc = c["description"].as_str().unwrap_or("");
                    Some((name.to_owned(), desc.to_owned()))
                })
                .collect();
            let should_persist = if !tab.models.is_empty() {
                connections::store_models(&mut self.cfg, &tab.session.backend, &tab.models);
                true
            } else {
                false
            };
            if i == self.active {
                self.ui.update_models(tab, &self.cfg);
                self.ui.update_efforts(&tab.session);
            }
            if should_persist {
                let _ = self.persist();
            }
            return;
        }
        if kind == "permission" {
            let decision = theme::permission_dialog(
                &tab.title(),
                ev["tool"].as_str().unwrap_or("tool"),
                ev["reason"].as_str().unwrap_or(""),
                &ev["input"],
                &self.theme,
            );
            if let Some(b) = &tab.session.live {
                if let Err(e) = b.respond(ev["request_id"].as_str().unwrap_or(""), decision) {
                    dialog::alert_default(&theme::safe_dialog_text(&e))
                }
            }
        }
        if i == self.active
            && matches!(tab.session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "effort" | "state")
        {
            self.ui.update_efforts(&tab.session);
        }
        if i == self.active
            && matches!(tab.session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "modes" | "mode_changed" | "init" | "state")
        {
            self.ui.update_modes(&tab.session);
        }
        if matches!(
            kind,
            "state"
                | "result"
                | "init"
                | "user"
                | "error"
                | "effort"
                | "modes"
                | "mode_changed"
                | "task"
                | "tasks"
        ) {
            if i != self.active && matches!(kind, "result" | "error") {
                tab.unread = true;
            }
            if i == self.active {
                if terminal && queued > tab.session.queue.len() {
                    self.ui.message.set_value(&tab.session.draft);
                }
                self.ui.lock_options(tab.session.live.is_some());
            }
            self.refresh();
        }
    }

    fn handle(&mut self, a: Action) -> Result<(), String> {
        match a {
            Action::TranscriptClick(id, pos) => {
                let mut load_lane: Option<(String, String)> = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if let Some(log) = &mut tab.log {
                        if let transcript::ClickAction::LoadSubagent(tool_use_id) =
                            log.click(pos, &tab.session.cwd)?
                        {
                            let path = if !tab.session.history_path.is_empty() {
                                tab.session.history_path.clone()
                            } else if tab.session.backend == "claude" && !tab.session.resume.is_empty()
                            {
                                history::find(&tab.session.resume)
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            if !path.is_empty() {
                                load_lane = Some((path, tool_use_id));
                            }
                        }
                    }
                }
                if let Some((path, tool_use_id)) = load_lane {
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let _ = history::replay_subagents(&path, Some(&tool_use_id), &|mut ev| {
                            ev["replay"] = json!(true);
                            tx.send(Action::Event(id, ev));
                        });
                    });
                }
                return Ok(());
            }
            Action::Event(id, ev) => {
                self.event(id, ev);
                return Ok(());
            }
            Action::Resize => {
                self.refresh();
                return Ok(());
            }
            Action::FilterKey(Key::Escape) => {
                self.ui.filter.set_value("");
                self.filter(true);
                self.ui.message.take_focus().ok();
                return Ok(());
            }
            Action::FilterKey(key @ (Key::Up | Key::Down)) => {
                self.ui.nav.filter_target(key);
                return Ok(());
            }
            Action::Filter => {
                self.filter(true);
                return Ok(());
            }
            Action::History(items) => {
                self.history = items;
                self.filter(true);
                return Ok(());
            }
            _ => {}
        }
        if let Action::Tab(id) = a {
            if self.tabs[self.active].id == id {
                return Ok(());
            }
        }
        if matches!(a, Action::Effort) {
            if let Some(value) = self.ui.effort_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_effort(&value);
                self.ui.update_efforts(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        if matches!(a, Action::Mode) {
            if let Some(value) = self.ui.mode_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_mode(&value);
                self.ui.update_modes(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        self.capture()?;
        let i = self.active;
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        match a {
            Action::New => {
                self.open(Session::new(&self.cfg));
                self.select(self.tabs.len() - 1);
            }
            Action::Reopen => {
                if let Some(v) = self.closed.pop() {
                    self.open(Session::restore(&v, &self.cfg));
                    self.select(self.tabs.len() - 1);
                }
            }
            Action::Close => self.close_tabs(&[self.tabs[i].id]),
            Action::Next => self.select((i + 1) % self.tabs.len()),
            Action::Previous => self.select((i + self.tabs.len() - 1) % self.tabs.len()),
            Action::Tab(id) => {
                if let Some(j) = self.tabs.iter().position(|t| t.id == id) {
                    self.select(j)
                }
            }
            Action::Navigate(g) => self.navigate(g)?,
            Action::DropFiles(x, y, data) => {
                self.navigate(Gesture::Files(self.ui.nav.target(x, y), data))?
            }
            Action::FilterKey(key) => {
                if let Some(target) = self.ui.nav.filter_target(key) {
                    self.navigate(Gesture::Click(target))?;
                }
            }
            Action::TabMenu => {
                let selected = if self.ui.filter.has_focus() {
                    self.ui.nav.filter_target(Key::Enter)
                } else {
                    None
                };
                self.navigate(Gesture::Menu(
                    selected.unwrap_or(Target::Tab(self.tabs[i].id)),
                ))?
            }
            Action::Split => self.toggle_split(),
            Action::MovePane => self.move_pane(),
            Action::Rename => self.rename(&Target::Tab(self.tabs[i].id))?,
            Action::Backend => {
                let name = ["claude", "codex", "antigravity", "gemini", "acp"]
                    [self.ui.backend.value() as usize];
                s.switch_backend(name, &self.cfg);
                self.ui.load(tab, &self.cfg);
                if connections::cached_models(&self.cfg, name).is_empty()
                    && connections::quick_warning(name, &self.cfg).is_none()
                {
                    let cfg = self.cfg.clone();
                    let backend = name.to_owned();
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let res = connections::probe(&backend, &cfg);
                        tx.send(Action::ProbeDone(false, res));
                    });
                }
            }
            Action::Effort | Action::Mode => {}
            Action::Send => {
                if tab.replay.is_some() {
                    return Err("Transcript is still loading".into());
                }
                if s.draft.trim().is_empty() && s.attachments.is_empty() {
                    return Ok(());
                }
                let result = s.send(&self.cfg, emitter(self.tx, tab.id));
                self.ui.message.set_value(&s.draft);
                self.ui.message.take_focus().ok();
                self.ui.lock_options(s.live.is_some());
                if let Err(e) = result {
                    tab.log
                        .as_mut()
                        .unwrap()
                        .push(&json!({"kind":"error","text":e}));
                }
            }
            Action::Stop if self.ui.nav.cancel_drag() => {}
            Action::Stop => {
                s.interrupt()?;
                self.ui.message.set_value(&s.draft);
            }
            Action::Restart => {
                s.stop();
                self.ui.load(tab, &self.cfg);
            }
            Action::Refresh => scan(self.tx),
            Action::ChooseFolder => {
                if let Some(dir) = dialog::dir_chooser("Working folder", &s.cwd, false) {
                    s.cwd = dir;
                    self.ui.cwd.set_value(&s.cwd);
                }
            }
            Action::Attach => {
                let mut chooser =
                    dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseMultiFile);
                chooser.set_title("Attach files");
                chooser.show();
                for path in chooser.filenames() {
                    if path.is_file() {
                        s.attachments.push(Attachment {
                            path: path.to_string_lossy().into(),
                            name: path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into(),
                            mime: sys::mime_of(&path).into(),
                        });
                    }
                }
            }
            Action::Clear => s.attachments.clear(),
            Action::RemoveAttachment(idx) => {
                if idx < s.attachments.len() {
                    s.attachments.remove(idx);
                }
            }
            Action::PreviewAttachment(idx) => {
                if let Some(att) = s.attachments.get(idx) {
                    let p = Path::new(&att.path);
                    if matches!(
                        att.mime.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                    ) {
                        let gallery: Vec<String> = s
                            .attachments
                            .iter()
                            .filter(|a| {
                                matches!(
                                    a.mime.as_str(),
                                    "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                                )
                            })
                            .map(|a| a.path.clone())
                            .collect();
                        preview::show_gallery(p, &gallery)?;
                    } else {
                        sys::reveal(p)?;
                    }
                }
            }
            Action::PasteImage => {
                if let Some((bytes, ext, mime)) = sys::clipboard_image() {
                    let path = sys::save_pasted_image(&bytes, ext)?;
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    s.attachments.push(Attachment {
                        path: path.to_string_lossy().into_owned(),
                        name,
                        mime: mime.into(),
                    });
                } else {
                    return Err("No image found on the clipboard".into());
                }
            }
            Action::BackgroundWork => {
                if s.backend == "claude" && s.running {
                    s.task_action("background", "")?;
                } else {
                    return Err("Only a running Claude tab can send work to the background".into());
                }
            }
            Action::Connections => {
                if connections::dialog(&mut self.cfg) {
                    self.persist()?;
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                }
            }
            Action::TestConnection => {
                let backend = s.backend.clone();
                let cfg = self.cfg.clone();
                let tx = self.tx;
                std::thread::spawn(move || {
                    let res = connections::probe(&backend, &cfg);
                    tx.send(Action::ProbeDone(true, res));
                });
            }
            Action::ProbeDone(notify_user, res) => {
                if res.ok && !res.models.is_empty() {
                    connections::store_models(&mut self.cfg, &res.backend, &res.models);
                    let _ = self.persist();
                    if self.tabs[self.active].session.backend == res.backend {
                        self.ui.update_models(&self.tabs[self.active], &self.cfg);
                    }
                }
                if notify_user {
                    if res.ok {
                        let msg = if res.models.is_empty() {
                            res.status
                        } else {
                            format!("{}\n\nLoaded models: {}", res.status, res.models.join(", "))
                        };
                        dialog::message_default(&theme::safe_dialog_text(&msg));
                    } else {
                        let detail = res.warning.unwrap_or_default();
                        dialog::alert_default(&theme::safe_dialog_text(&format!(
                            "{}: {}\n{}",
                            res.backend, res.status, detail
                        )));
                    }
                }
            }
            Action::McpSettings => {
                if theme::mcp_settings(&mut self.cfg) {
                    self.persist()?;
                }
            }
            Action::Palette => {
                self.open_palette()?;
            }
            Action::Find => {
                if let Some(q) = dialog::input_default("Find in transcript", &self.query) {
                    self.query = q;
                    tab.log.as_mut().unwrap().find(&self.query);
                }
            }
            Action::Save => {
                let path = sys::save_text("feather-code.md", &tab.log.as_ref().unwrap().text())?;
                dialog::message_default(&theme::safe_dialog_text(&format!(
                    "Saved {}",
                    path.display()
                )));
            }
            Action::Copy => app::copy(&tab.log.as_ref().unwrap().text()),
            Action::Sidebar => self.side = !self.side,
            Action::FocusFilter => {
                self.side = true;
                self.refresh();
                self.ui.filter.take_focus().ok();
            }
            Action::Settings | Action::ToggleTheme => {
                if matches!(a, Action::Settings) {
                    if !theme::settings(&mut self.cfg) {
                        return Ok(());
                    }
                } else {
                    let dark = match self.cfg["appearance"].as_str() {
                        Some("dark") => true,
                        Some("light") => false,
                        _ => theme::system_dark(),
                    };
                    self.cfg["appearance"] = json!(if dark { "light" } else { "dark" });
                }
                self.persist()?;
                self.theme = Theme::from_config(&self.cfg);
                self.theme.apply();
                self.ui.style(&self.theme);
                for t in &mut self.tabs {
                    if let Some(log) = &mut t.log {
                        log.apply_theme(&self.theme);
                    }
                }
                self.ui.window.redraw();
            }
            _ => {}
        }
        self.refresh();
        Ok(())
    }

    fn open_palette(&mut self) -> Result<(), String> {
        let mut entries = Vec::new();
        let tab = &self.tabs[self.active];
        for (name, desc) in &tab.commands {
            let cmd = if name.starts_with('/') {
                name.clone()
            } else {
                format!("/{name}")
            };
            entries.push(palette::Entry {
                title: cmd.clone(),
                group: "slash".into(),
                shortcut: desc.chars().take(50).collect(),
                tag: format!("slash:{cmd}"),
            });
        }
        for (title, group, shortcut, tag) in [
            ("New tab", "session", "Ctrl+T", "cmd:new"),
            ("New Claude Code tab", "session", "", "cmd:new-claude"),
            ("New Codex tab", "session", "", "cmd:new-codex"),
            ("New Antigravity (agy) tab", "session", "", "cmd:new-antigravity"),
            ("New Gemini CLI tab", "session", "", "cmd:new-gemini"),
            ("New OpenClaw (ACP) tab", "session", "", "cmd:new-acp"),
            ("Close tab", "session", "Ctrl+W", "cmd:close"),
            ("Reopen closed tab", "session", "Ctrl+Shift+T", "cmd:reopen"),
            ("Next tab", "session", "Ctrl+Tab", "cmd:next"),
            ("Previous tab", "session", "Ctrl+Shift+Tab", "cmd:prev"),
            ("Rename tab", "session", "", "cmd:rename"),
            ("Attach files…", "session", "Ctrl+Shift+A", "cmd:attach"),
            ("Paste image from clipboard", "session", "Ctrl+V", "cmd:paste-img"),
            ("Clear attachments", "session", "", "cmd:clear-atts"),
            ("Copy transcript", "session", "", "cmd:copy"),
            ("Save transcript", "session", "Ctrl+S", "cmd:save"),
            ("Find in transcript", "view", "Ctrl+Shift+F", "cmd:find"),
            ("Toggle split view", "view", "Ctrl+\\", "cmd:split"),
            ("Move tab to other pane", "view", "Ctrl+Shift+M", "cmd:move-pane"),
            ("Toggle sidebar", "view", "Ctrl+B", "cmd:sidebar"),
            ("Filter sessions", "view", "Ctrl+F", "cmd:filter"),
            ("Refresh saved sessions", "view", "", "cmd:refresh"),
            ("Switch light and dark", "view", "Ctrl+Shift+L", "cmd:theme"),
            ("Interrupt agent", "agent", "Esc", "cmd:stop"),
            ("Send running work to background", "agent", "", "cmd:bg"),
            ("Restart agent", "agent", "", "cmd:restart"),
            ("Connections…", "agent", "", "cmd:connections"),
            ("Test current connection", "agent", "", "cmd:test-conn"),
            ("MCP servers…", "agent", "", "cmd:mcp"),
            ("Settings and themes…", "agent", "Ctrl+,", "cmd:settings"),
        ] {
            entries.push(palette::Entry {
                title: title.into(),
                group: group.into(),
                shortcut: shortcut.into(),
                tag: tag.into(),
            });
        }
        for t in &self.tabs {
            entries.push(palette::Entry {
                title: t.title(),
                group: "tab".into(),
                shortcut: t.session.cwd.clone(),
                tag: format!("tab:{}", t.id),
            });
            for bg in &t.session.bg_tasks {
                if bg.status == "running" {
                    entries.push(palette::Entry {
                        title: format!("Stop task: {}", bg.label),
                        group: "task".into(),
                        shortcut: t.title(),
                        tag: format!("stop-bg:{}:{}", t.id, bg.id),
                    });
                }
            }
        }
        let Some(tag) = palette::pick("Command palette", &entries, &self.theme) else {
            return Ok(());
        };
        if let Some(cmd) = tag.strip_prefix("slash:") {
            self.ui.message.set_value(&format!("{cmd} "));
            self.ui.message.take_focus().ok();
            return Ok(());
        }
        if let Some(id_str) = tag.strip_prefix("tab:") {
            if let Ok(id) = id_str.parse::<usize>() {
                return self.handle(Action::Tab(id));
            }
        }
        if let Some(rest) = tag.strip_prefix("stop-bg:") {
            if let Some((tab_str, task_id)) = rest.split_once(':') {
                if let Ok(tab_id) = tab_str.parse::<usize>() {
                    if let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) {
                        return t.session.task_action("stop", task_id);
                    }
                }
            }
        }
        match tag.as_str() {
            "cmd:new" => self.handle(Action::New),
            "cmd:new-claude" | "cmd:new-codex" | "cmd:new-antigravity" | "cmd:new-gemini" | "cmd:new-acp" => {
                let mut s = Session::new(&self.cfg);
                let b = tag.strip_prefix("cmd:new-").unwrap_or("claude");
                s.switch_backend(b, &self.cfg);
                self.open(s);
                self.select(self.tabs.len() - 1);
                Ok(())
            }
            "cmd:close" => self.handle(Action::Close),
            "cmd:reopen" => self.handle(Action::Reopen),
            "cmd:next" => self.handle(Action::Next),
            "cmd:prev" => self.handle(Action::Previous),
            "cmd:rename" => self.handle(Action::Rename),
            "cmd:attach" => self.handle(Action::Attach),
            "cmd:paste-img" => self.handle(Action::PasteImage),
            "cmd:clear-atts" => self.handle(Action::Clear),
            "cmd:copy" => self.handle(Action::Copy),
            "cmd:save" => self.handle(Action::Save),
            "cmd:find" => self.handle(Action::Find),
            "cmd:split" => self.handle(Action::Split),
            "cmd:move-pane" => self.handle(Action::MovePane),
            "cmd:sidebar" => self.handle(Action::Sidebar),
            "cmd:filter" => self.handle(Action::FocusFilter),
            "cmd:refresh" => self.handle(Action::Refresh),
            "cmd:theme" => self.handle(Action::ToggleTheme),
            "cmd:stop" => self.handle(Action::Stop),
            "cmd:bg" => self.handle(Action::BackgroundWork),
            "cmd:restart" => self.handle(Action::Restart),
            "cmd:connections" => self.handle(Action::Connections),
            "cmd:test-conn" => self.handle(Action::TestConnection),
            "cmd:mcp" => self.handle(Action::McpSettings),
            "cmd:settings" => self.handle(Action::Settings),
            _ => Ok(()),
        }
    }
}

fn main() {
    let _app = app::App::default().with_scheme(app::Scheme::Base);
    let (tx, rx) = app::channel::<Action>();
    let cfg = read_json("config.json")
        .filter(Value::is_object)
        .unwrap_or(json!({}));
    let theme = Theme::from_config(&cfg);
    theme.apply();
    let mut ui = Ui::new(tx);
    ui.sidebar_width = cfg["side_width"].as_i64().map(|v| v.clamp(150, 520) as i32);
    ui.style(&theme);
    let state = read_json("native-state.json")
        .or_else(|| read_json("state.json"))
        .unwrap_or_default();
    let mut desktop = Desktop {
        ui,
        tx,
        cfg,
        theme,
        tabs: Vec::new(),
        active: 0,
        next: 0,
        closed: state["closed"].as_array().cloned().unwrap_or_default(),
        history: vec![],
        peer: None,
        side: state["sidebar"].as_bool().unwrap_or(true),
        memory: String::new(),
        query: String::new(),
    };
    let mut active = 0;
    let mut peer = state["peer"].as_u64().map(|v| v as usize);
    let focus = state["focus"].as_u64().unwrap_or(0) as usize;
    let mut right_active = state["rightActive"] == true;
    if desktop.cfg["restore_tabs"] != "no" && desktop.cfg["restore_tabs"] != false {
        for (index, pane) in state["panes"].as_array().into_iter().flatten().enumerate() {
            let Some(tabs) = pane["tabs"].as_array().filter(|tabs| !tabs.is_empty()) else {
                continue;
            };
            let selected = desktop.tabs.len()
                + (pane["active"].as_u64().unwrap_or(0) as usize).min(tabs.len() - 1);
            if index == focus {
                active = selected;
            } else if index < 2 {
                // First import from Tauri has one active tab per pane.
                peer = Some(selected);
                right_active = focus == 1;
            }
            for snap in tabs {
                desktop.open(Session::restore(snap, &desktop.cfg));
            }
        }
    }
    if desktop.tabs.is_empty() {
        desktop.open(Session::new(&desktop.cfg));
    }
    desktop.ui.window.show();
    let active = active.min(desktop.tabs.len() - 1);
    if let Some(other) = peer.filter(|i| *i < desktop.tabs.len() && *i != active) {
        desktop.select(other);
        desktop.select(active);
        desktop.peer = Some(desktop.tabs[other].id);
        desktop.ui.right = Some(desktop.tabs[if right_active { active } else { other }].id);
        desktop.refresh();
    } else {
        desktop.select(active);
    }
    scan(tx);
    std::thread::spawn(|| sys::prune_old(&backends::img_cache_dir(), 14));
    let mut last = Instant::now() - Duration::from_secs(3);
    let mut dirty = true;
    while desktop.ui.window.shown() {
        app::wait_for(0.2).ok();
        desktop.replay_pending();
        // Leave time for painting and input while replaying a long conversation.
        for index in 0..128 {
            let Some(a) = rx.recv() else { break };
            if index == 127 {
                app::awake();
            }
            if matches!(a, Action::Quit) {
                desktop.ui.window.hide();
                break;
            }
            if !matches!(a, Action::Event(_, _) | Action::Resize | Action::Filter) {
                dirty = true;
            }
            if let Action::Event(_, ref ev) = a {
                if ev["kind"] == "init" || ev["kind"] == "result" {
                    dirty = true;
                }
            }
            if let Err(e) = desktop.handle(a) {
                dialog::alert_default(&theme::safe_dialog_text(&e));
            }
        }
        for tab in &mut desktop.tabs {
            if let Some(log) = &mut tab.log {
                log.flush();
            }
        }
        if last.elapsed() >= Duration::from_secs(3) {
            if dirty || desktop.ui.message.changed() {
                desktop.save_state();
                desktop.ui.message.clear_changed();
                dirty = false;
            }
            let table = sys::ProcTable::read();
            let total = table.tree_rss_kb(std::process::id());
            let agents: u64 = desktop
                .tabs
                .iter()
                .filter_map(|t| t.session.live.as_ref())
                .flat_map(|b| b.pids())
                .map(|pid| table.tree_rss_kb(pid))
                .sum();
            desktop.memory = format!(
                "App {} MiB   Agents {} MiB",
                total.saturating_sub(agents) / 1024,
                agents / 1024
            );
            desktop
                .ui
                .status(&desktop.tabs[desktop.active], &desktop.memory, &desktop.cfg);
            last = Instant::now();
        }
    }
    desktop.capture().ok();
    desktop.save_state();
    for tab in &mut desktop.tabs {
        tab.session.stop();
    }
}
