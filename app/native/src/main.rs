//! Native Linux frontend. Both desktop shells use the same agents and event schema.
mod actions;
#[path = "../../src-tauri/src/agents.rs"]
mod agents;
#[path = "../../src-tauri/src/backends/mod.rs"]
mod backends;
#[path = "../../src-tauri/src/history.rs"]
mod history;
mod markdown;
#[path = "../../src-tauri/src/mcp.rs"]
mod mcp;
mod navigation;
mod paint;
mod preview;
mod session;
#[path = "../../src-tauri/src/sys.rs"]
mod sys;
mod theme;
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
        self.ui.load(tab);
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
                            self.ui.status(tab, &self.memory);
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
        self.ui.status(&self.tabs[self.active], &self.memory);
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
        if s.backend != "acp" {
            let model = self.ui.model.value().unwrap_or_default();
            let model = if model == "Default" { "" } else { model.trim() };
            if s.model != model {
                s.set_model(model)?;
                self.ui.update_efforts(s);
            }
        }
        if let Some(mode) = self.ui.mode.choice() {
            if s.mode != mode && mode != "Default" {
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
            if i == self.active {
                self.ui.update_models(tab);
                self.ui.update_efforts(&tab.session);
            }
        }
        if kind == "permission" {
            let prompt = format!(
                "{} requests {}\n{}\n{}",
                tab.title(),
                ev["tool"],
                ev["reason"].as_str().unwrap_or(""),
                ev["input"]
            );
            let answer = dialog::choice2_default(&prompt, "Deny", "Allow once", "Always allow");
            let decision = match answer {
                Some(1) => "allow",
                Some(2) => "always",
                _ => "deny",
            };
            if let Some(b) = &tab.session.live {
                if let Err(e) = b.respond(ev["request_id"].as_str().unwrap_or(""), decision) {
                    dialog::alert_default(&e)
                }
            }
        }
        if i == self.active && tab.session.backend == "acp" && matches!(kind, "effort" | "state") {
            self.ui.update_efforts(&tab.session);
        }
        if matches!(
            kind,
            "state" | "result" | "init" | "user" | "error" | "effort"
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
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if let Some(log) = &mut tab.log {
                        log.click(pos, &tab.session.cwd)?;
                    }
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
                let name = ["claude", "codex", "acp"][self.ui.backend.value() as usize];
                s.switch_backend(name, &self.cfg);
                self.ui.load(tab);
            }
            Action::Effort => {
                if let Some(value) = self.ui.effort_value() {
                    let result = s.set_effort(value);
                    self.ui.update_efforts(s);
                    result?;
                }
            }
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
                self.ui.load(tab);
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
            Action::Find => {
                if let Some(q) = dialog::input_default("Find in transcript", &self.query) {
                    self.query = q;
                    tab.log.as_mut().unwrap().find(&self.query);
                }
            }
            Action::Save => {
                let path = sys::save_text("feather-code.md", &tab.log.as_ref().unwrap().text())?;
                dialog::message_default(&format!("Saved {}", path.display()));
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
                dialog::alert_default(&e);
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
                .status(&desktop.tabs[desktop.active], &desktop.memory);
            last = Instant::now();
        }
    }
    desktop.capture().ok();
    desktop.save_state();
    for tab in &mut desktop.tabs {
        tab.session.stop();
    }
}
