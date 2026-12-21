//! Operations use stable session and tab IDs so reordering never retargets a live agent.
use crate::{
    config_dir, history,
    navigation::{Gesture, Row, Target, Target::*},
    sys, Action, Desktop, Session,
};
use fltk::{
    app, dialog,
    menu::{MenuButton, MenuButtonType},
    prelude::*,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

fn place(list: &mut Vec<String>, id: String, anchor: &str, after: bool) {
    if id == anchor {
        return;
    }
    list.retain(|v| *v != id);
    let index = list
        .iter()
        .position(|v| v == anchor)
        .map_or(list.len(), |i| i + usize::from(after));
    list.insert(index, id);
}

fn path_from_drop(line: &str) -> Option<PathBuf> {
    let line = line.trim_end_matches('\r');
    let path = if let Some(uri) = line.strip_prefix("file://") {
        let uri = uri
            .strip_prefix("localhost/")
            .map(|s| format!("/{s}"))
            .unwrap_or_else(|| uri.into());
        let mut bytes = uri.bytes();
        let mut out = Vec::new();
        while let Some(b) = bytes.next() {
            if b == b'%' {
                out.push(
                    ((bytes.next()? as char).to_digit(16)? * 16
                        + (bytes.next()? as char).to_digit(16)?) as u8,
                )
            } else {
                out.push(b)
            }
        }
        String::from_utf8(out).ok()?
    } else {
        line.into()
    };
    let p = PathBuf::from(path);
    (p.is_absolute() && p.exists()).then_some(p)
}

impl Desktop {
    fn dirs(&self) -> Vec<String> {
        let mut dirs = Vec::new();
        for item in &self.history {
            let dir = item["cwd"].as_str().unwrap_or("");
            if dirs.last().map(String::as_str) != Some(dir) {
                dirs.push(dir.to_string());
            }
        }
        let order = strings(&self.cfg["dir_order"]);
        dirs.sort_by_key(|dir| order.iter().position(|v| v == dir).unwrap_or(usize::MAX));
        dirs
    }

    fn saved_item(&self, id: &str) -> Option<&Value> {
        self.history.iter().find(|v| v["native_id"] == id)
    }

    fn saved_title(&self, v: &Value) -> String {
        let id = v["native_id"].as_str().unwrap_or("");
        self.cfg["side_titles"][id]
            .as_str()
            .or(v["title"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Untitled")
            .into()
    }

    pub fn filter(&mut self, reset: bool) {
        let q = self.ui.filter.value().trim().to_lowercase();
        let mut rows = Vec::new();
        let mut group = |target: Target, name: String, key: &str, items: Vec<Row>| {
            if !q.is_empty() && items.is_empty() {
                return;
            }
            let mut head = Row::new(target, name);
            head.count = items.len();
            head.folded = q.is_empty() && self.cfg["side_folds"][key] == true;
            let open = !head.folded;
            rows.push(head);
            if open {
                rows.extend(items);
            }
        };
        let active = &self.tabs[self.active];
        let mut open = Vec::new();
        for t in &self.tabs {
            if q.is_empty()
                || t.title().to_lowercase().contains(&q)
                || t.session.cwd.to_lowercase().contains(&q)
            {
                let mut r = Row::new(Tab(t.id), t.title());
                r.active = t.id == active.id;
                r.running = t.session.running || t.unread || t.session.running_bg() > 0;
                open.push(r);
                for bg in &t.session.bg_tasks {
                    if bg.status == "running" {
                        let mut br = Row::new(
                            BgTask(t.id, bg.id.clone()),
                            format!("  ↳ {}", bg.label),
                        );
                        br.running = true;
                        open.push(br);
                    }
                }
            }
        }
        group(Open, "Open".into(), "open", open);
        let saved = |v: &Value| {
            let title = self.saved_title(v);
            let dir = v["cwd"].as_str().unwrap_or("");
            if !q.is_empty()
                && !title.to_lowercase().contains(&q)
                && !dir.to_lowercase().contains(&q)
                && !v["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&q)
            {
                return None;
            }
            let id = v["native_id"].as_str()?;
            let mut r = Row::new(Saved(id.into()), title);
            r.active = active.session.resume == id;
            Some(r)
        };
        let pins = strings(&self.cfg["side_pins"]);
        let pinned = pins
            .iter()
            .filter_map(|id| self.saved_item(id))
            .filter_map(saved)
            .collect();
        group(Pinned, "Pinned".into(), "pinned", pinned);
        let mut grouped = std::collections::HashMap::new();
        for v in &self.history {
            if let Some(row) = saved(v) {
                grouped
                    .entry(v["cwd"].as_str().unwrap_or(""))
                    .or_insert_with(Vec::new)
                    .push(row);
            }
        }
        for dir in self.dirs() {
            let name = if dir.is_empty() {
                "Unknown folder".into()
            } else {
                let home = crate::backends::home();
                let path = Path::new(&dir);
                if path == home {
                    "~".into()
                } else if let Ok(rest) = path.strip_prefix(&home) {
                    format!("~/{}", rest.display())
                } else {
                    dir.clone()
                }
            };
            group(
                Folder(dir.clone()),
                name,
                &dir,
                grouped.remove(dir.as_str()).unwrap_or_default(),
            );
        }
        self.ui.nav.rows(rows, reset);
    }

    pub fn persist(&mut self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.cfg).map_err(|e| e.to_string())?;
        sys::write_atomic(&config_dir().join("config.json"), &bytes)
    }

    pub fn close_tabs(&mut self, ids: &[usize]) {
        let active = self.tabs[self.active].id;
        let mut i = 0;
        while i < self.tabs.len() {
            if !ids.contains(&self.tabs[i].id) {
                i += 1;
                continue;
            }
            let mut removed = self.tabs.remove(i);
            removed.session.stop();
            self.closed.push(removed.session.snapshot());
            if self.closed.len() > 20 {
                self.closed.remove(0);
            }
            if let Some(log) = removed.log {
                log.close();
            }
        }
        if self.tabs.is_empty() {
            self.open(Session::new(&self.cfg));
        }
        if ids.contains(&active) || self.peer.is_some_and(|id| ids.contains(&id)) {
            self.peer = None;
            self.ui.right = None;
        }
        self.active = self
            .tabs
            .iter()
            .position(|t| t.id == active)
            .unwrap_or(self.active.min(self.tabs.len() - 1));
        self.select(self.active);
    }

    fn split_with(&mut self, index: usize) {
        let old = self.tabs[self.active].id;
        if self.tabs[index].id == old {
            return;
        }
        self.peer = None;
        self.ui.right = None;
        self.select(index);
        self.peer = Some(old);
        self.ui.right = Some(self.tabs[index].id);
    }

    pub fn toggle_split(&mut self) {
        if self.peer.take().is_some() {
            self.ui.right = None;
            return;
        }
        if self.tabs.len() == 1 {
            self.open(Session::new(&self.cfg));
        }
        self.split_with((self.active + 1) % self.tabs.len());
    }

    pub fn move_pane(&mut self) {
        if let Some(peer) = self.peer {
            let id = self.tabs[self.active].id;
            self.ui.right = Some(if self.ui.right == Some(id) { peer } else { id });
        } else {
            self.toggle_split();
        }
    }

    fn resolve(&mut self, target: &Target, fork: bool) -> Option<usize> {
        match target {
            Tab(id) | BgTask(id, _) if !fork => self.tabs.iter().position(|t| t.id == *id),
            Tab(id) => {
                let s = &self.tabs.iter().find(|t| t.id == *id)?.session;
                let mut v = s.snapshot();
                v["draft"] = json!("");
                v["attachments"] = json!([]);
                v["title"] = json!(format!("Fork · {}", s.title));
                v["fork"] = json!(true);
                self.open(Session::restore(&v, &self.cfg));
                Some(self.tabs.len() - 1)
            }
            Saved(id) => {
                if !fork {
                    if let Some(i) = self.tabs.iter().position(|t| {
                        t.session.backend == "claude" && t.session.resume == *id && !t.session.fork
                    }) {
                        return Some(i);
                    }
                }
                let item = self.saved_item(id)?;
                let mut session = Session::restore(item, &self.cfg);
                session.title = self.saved_title(item);
                if fork {
                    session.fork = true;
                    session.title = format!("Fork · {}", session.title);
                }
                self.open(session);
                Some(self.tabs.len() - 1)
            }
            _ => None,
        }
    }

    fn activate(&mut self, target: &Target, split: bool, fork: bool) {
        if let Some(i) = self.resolve(target, fork) {
            if split {
                if self.peer.is_some() {
                    if self.peer == Some(self.tabs[i].id) {
                        self.select(i);
                        self.move_pane();
                    } else if i == self.active {
                        self.move_pane();
                    } else {
                        let old = self.tabs[self.active].id;
                        let active_left = self.ui.right != Some(old);
                        self.split_with(i);
                        if !active_left {
                            self.ui.right = Some(old);
                        }
                    }
                } else if i == self.active {
                    if self.tabs.len() == 1 {
                        self.open(Session::new(&self.cfg));
                    }
                    self.select((i + 1) % self.tabs.len());
                    self.split_with(i);
                } else {
                    self.split_with(i)
                }
            } else {
                self.select(i)
            }
        }
    }

    fn reorder(&mut self, from: usize, anchor: Option<usize>, after: bool) {
        let id = self.tabs[from].id;
        if anchor == Some(id) {
            return;
        }
        let previous = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        let dest = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == anchor)
            .map_or(self.tabs.len(), |i| i + usize::from(after));
        self.tabs.insert(dest, tab);
        self.active = self.tabs.iter().position(|t| t.id == previous).unwrap();
        self.select(dest);
    }

    fn drop_item(&mut self, from: Target, to: Target, after: bool) -> Result<(), String> {
        match (&from, &to) {
            (Folder(dir), Folder(anchor)) => {
                let mut order = self.dirs();
                place(&mut order, dir.clone(), anchor, after);
                self.cfg["dir_order"] = json!(order);
                self.persist()?;
            }
            (Saved(_) | Tab(_), Pinned | Saved(_)) => {
                let id = match &from {
                    Saved(id) => id.clone(),
                    Tab(id) => self
                        .tabs
                        .iter()
                        .find(|t| t.id == *id)
                        .map(|t| t.session.resume.clone())
                        .unwrap_or_default(),
                    _ => unreachable!(),
                };
                if self.saved_item(&id).is_none() {
                    return Err("This chat has no saved Claude transcript yet.".into());
                }
                let mut pins = strings(&self.cfg["side_pins"]);
                let anchor = if let Saved(key) = &to {
                    key.as_str()
                } else {
                    ""
                };
                if !anchor.is_empty() && !pins.iter().any(|v| v == anchor) {
                    return Ok(());
                }
                if anchor.is_empty() {
                    pins.retain(|v| *v != id);
                    pins.insert(0, id);
                } else {
                    place(&mut pins, id, anchor, after);
                }
                self.cfg["side_pins"] = json!(pins);
                self.cfg["side_folds"]["pinned"] = json!(false);
                self.persist()?;
            }
            (_, Tab(_) | Strip | Open) => {
                if let Some(i) = self.resolve(&from, false) {
                    let anchor = match to {
                        Tab(id) => Some(id),
                        Open => self.tabs.first().map(|t| t.id),
                        _ => None,
                    };
                    self.reorder(i, anchor, after && to != Open);
                }
            }
            (_, Right | Body) => {
                if let Some(i) = self.resolve(&from, false) {
                    if self.peer.is_none() {
                        if to == Right && self.tabs.len() > 1 {
                            if i == self.active {
                                self.select((i + 1) % self.tabs.len());
                            }
                            self.split_with(i);
                        } else {
                            self.select(i)
                        }
                    } else {
                        let right = self.ui.right.unwrap();
                        let other = if self.tabs[self.active].id == right {
                            self.peer.unwrap()
                        } else {
                            self.tabs[self.active].id
                        };
                        let desired = if to == Right { right } else { other };
                        let opposite = if to == Right { other } else { right };
                        let moved = self.tabs[i].id;
                        self.select(i);
                        self.peer = Some(if moved == opposite { desired } else { opposite });
                        self.ui.right = Some(if to == Right {
                            moved
                        } else {
                            self.peer.unwrap()
                        });
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn files(&mut self, target: Target, data: &str) -> Result<(), String> {
        let paths: Vec<_> = data.lines().filter_map(path_from_drop).collect();
        if paths.is_empty() {
            return Err("Drop local files or folders here.".into());
        }
        let folder = paths.len() == 1 && paths[0].is_dir();
        if folder && matches!(target, Plus | Open | Pinned | Saved(_) | Folder(_)) {
            let mut s = Session::new(&self.cfg);
            s.cwd = paths[0].to_string_lossy().into();
            self.open(s);
            self.select(self.tabs.len() - 1);
            return Ok(());
        }
        if let Tab(id) | Close(id) = target {
            self.activate(&Tab(id), false, false);
        } else if let Some(peer) = self.peer {
            if matches!(target, Body | Right) && (self.ui.right == Some(peer)) == (target == Right)
            {
                self.activate(&Tab(peer), false, false);
            }
        }
        let s = &mut self.tabs[self.active].session;
        if folder && s.live.is_none() && s.resume.is_empty() {
            s.cwd = paths[0].to_string_lossy().into();
            self.ui.cwd.set_value(&s.cwd);
        } else {
            for p in paths {
                let path = p.to_string_lossy().to_string();
                if !s.attachments.iter().any(|a| a.path == path) {
                    s.attachments.push(crate::Attachment {
                        path,
                        name: p.file_name().unwrap_or_default().to_string_lossy().into(),
                        mime: sys::mime_of(&p).into(),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn rename(&mut self, target: &Target) -> Result<(), String> {
        let (id, title) = match target {
            Tab(key) => {
                let Some(tab) = self.tabs.iter().find(|t| t.id == *key) else {
                    return Ok(());
                };
                let s = &tab.session;
                (
                    if s.fork {
                        String::new()
                    } else {
                        s.resume.clone()
                    },
                    s.title.clone(),
                )
            }
            Saved(id) => {
                let Some(item) = self.saved_item(id) else {
                    return Ok(());
                };
                (id.clone(), self.saved_title(item))
            }
            _ => return Ok(()),
        };
        let Some(value) = dialog::input_default("Chat title (clear to restore)", &title) else {
            return Ok(());
        };
        let value = value.trim();
        let title = if value.is_empty() {
            self.saved_item(&id)
                .and_then(|item| item["title"].as_str())
                .unwrap_or("")
                .to_owned()
        } else {
            value.to_owned()
        };
        for tab in &mut self.tabs {
            if target == &Tab(tab.id)
                || (!id.is_empty() && tab.session.resume == id && !tab.session.fork)
            {
                tab.session.title = title.clone();
            }
        }
        if !id.is_empty() {
            if value.is_empty() {
                if let Some(titles) = self.cfg["side_titles"].as_object_mut() {
                    titles.remove(&id);
                }
            } else {
                self.cfg["side_titles"][&id] = json!(value);
            }
            self.persist()?;
        }
        Ok(())
    }

    fn menu(&mut self, target: Target) -> Result<(), String> {
        let mut options = Vec::new();
        let mut cwd = String::new();
        let mut session_id = String::new();
        let mut transcript = String::new();
        let mut backend = String::new();
        let mut idx = self.active;
        let pins = strings(&self.cfg["side_pins"]);
        match &target {
            Tab(id) | Close(id) => {
                let Some(i) = self.tabs.iter().position(|t| t.id == *id) else {
                    return Ok(());
                };
                idx = i;
                let s = &self.tabs[i].session;
                cwd = s.cwd.clone();
                session_id = s.resume.clone();
                transcript = s.history_path.clone();
                backend = s.backend.clone();
                if i != self.active {
                    options.push("Open");
                }
                options.extend(["Rename…", "Duplicate"]);
                if self.tabs.len() > 1 {
                    options.push(if self.peer.is_some() {
                        "Move to other pane"
                    } else {
                        "Split right"
                    });
                }
                if s.running {
                    options.push("Interrupt");
                    if s.backend == "claude" {
                        options.push("Send work to background");
                    }
                }
                if s.live.is_some() {
                    options.push("Restart agent");
                }
                options.push("Attach files…");
            }
            BgTask(tab_id, _) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == *tab_id) {
                    idx = i;
                }
                options.extend(["Open", "Stop background task"]);
            }
            Saved(id) => {
                let Some(v) = self.saved_item(id) else {
                    return Ok(());
                };
                cwd = v["cwd"].as_str().unwrap_or("").into();
                session_id = id.clone();
                transcript = v["path"].as_str().unwrap_or("").into();
                backend = "claude".into();
                options.extend(["Open", "Open in split", "Rename…"]);
            }
            Folder(dir) => {
                cwd = dir.clone();
                if !dir.is_empty() {
                    options.extend(["New session here", "New session in split"]);
                }
                options.extend([
                    "Open latest session",
                    "Collapse all folders",
                    "Expand all folders",
                ]);
                let dirs = self.dirs();
                if dirs.first() != Some(dir) {
                    options.push("Move up");
                }
                if dirs.last() != Some(dir) {
                    options.push("Move down");
                }
                options.push("Reset folder order");
            }
            Open => options.extend(["New tab", "Close all tabs"]),
            Pinned => options.push("Unpin all"),
            _ => {
                options.extend([
                    "New tab",
                    "New tab in this folder",
                    if self.peer.is_some() {
                        "Unsplit"
                    } else {
                        "Split view"
                    },
                    "Close all tabs",
                ]);
            }
        }
        if !session_id.is_empty() {
            if backend == "claude" {
                options.push("Fork conversation");
                if self.saved_item(&session_id).is_some() {
                    options.push(if pins.contains(&session_id) {
                        "Unpin"
                    } else {
                        "Pin to top"
                    });
                }
            }
            options.push("Copy session ID");
            if backend != "acp" {
                options.push("Copy resume command");
            }
        }
        if !cwd.is_empty() {
            options.extend(["Copy folder path", "Reveal folder"]);
        }
        if !transcript.is_empty() || (backend == "claude" && !session_id.is_empty()) {
            options.push("Reveal transcript");
        }
        if matches!(target, Tab(_) | Close(_)) {
            options.push("Close");
            if self.tabs.len() > 1 {
                options.push("Close others");
            }
            if idx + 1 < self.tabs.len() {
                options.push("Close to the right");
            }
        } else if matches!(target, Saved(_)) {
            options.push("Move to Trash…");
        }

        let mut popup = MenuButton::default();
        popup.set_type(MenuButtonType::Popup3);
        popup.set_text_size(self.theme.size - 1);
        popup.set_color(self.theme.color("menu"));
        popup.set_text_color(self.theme.color("menu_fg"));
        for name in options {
            let i = popup.add_choice(name);
            if matches!(
                name,
                "Attach files…"
                    | "Open latest session"
                    | "Reset folder order"
                    | "Pin to top"
                    | "Unpin"
                    | "Reveal transcript"
                    | "Split view"
                    | "Unsplit"
            ) {
                popup.set_mode(i, fltk::menu::MenuFlag::MenuDivider);
            }
        }
        let picked = popup.popup().and_then(|v| v.label());
        app::delete_widget(popup);
        let Some(name) = picked else { return Ok(()) };
        let target = if let Close(id) = target {
            Tab(id)
        } else {
            target
        };
        match name.as_str() {
            "Open" => self.activate(&target, false, false),
            "Split right" | "Open in split" | "Move to other pane" => {
                self.activate(&target, true, false)
            }
            "Split view" | "Unsplit" => self.toggle_split(),
            "New tab" => self.handle(Action::New)?,
            "New session here" | "New session in split" => {
                let mut s = Session::new(&self.cfg);
                s.cwd = cwd;
                self.open(s);
                if name == "New session in split" {
                    self.split_with(self.tabs.len() - 1)
                } else {
                    self.select(self.tabs.len() - 1)
                }
            }
            "New tab in this folder" | "Duplicate" => {
                let original = &self.tabs[idx].session;
                let mut s = Session::new(&self.cfg);
                s.switch_backend(&original.backend, &self.cfg);
                s.cwd = original.cwd.clone();
                s.model = original.model.clone();
                s.effort = original.effort.clone();
                s.mode = original.mode.clone();
                s.agent = original.agent.clone();
                self.open(s);
                self.reorder(self.tabs.len() - 1, Some(self.tabs[idx].id), true);
            }
            "Open latest session" => {
                if let Some(id) = self
                    .history
                    .iter()
                    .find(|v| v["cwd"] == cwd)
                    .and_then(|v| v["native_id"].as_str())
                {
                    self.activate(&Saved(id.into()), false, false);
                }
            }
            "Fork conversation" => self.activate(&target, false, true),
            "Restart agent" | "Interrupt" | "Attach files…" => {
                self.select(idx);
                self.handle(match name.as_str() {
                    "Restart agent" => Action::Restart,
                    "Interrupt" => Action::Stop,
                    _ => Action::Attach,
                })?;
            }
            "Send work to background" => {
                self.tabs[idx].session.task_action("background", "")?;
            }
            "Stop background task" => {
                if let BgTask(tab_id, ref task_id) = target {
                    if let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) {
                        t.session.task_action("stop", task_id)?;
                    }
                }
            }
            "Rename…" => self.rename(&target)?,
            "Pin to top" | "Unpin" | "Unpin all" => {
                let mut list = pins;
                list.retain(|id| id != &session_id);
                if name == "Pin to top" {
                    list.insert(0, session_id);
                    self.cfg["side_folds"]["pinned"] = json!(false);
                }
                if name == "Unpin all" {
                    list.clear();
                }
                self.cfg["side_pins"] = json!(list);
                self.persist()?;
            }
            "Collapse all folders" | "Expand all folders" => {
                for dir in self.dirs() {
                    self.cfg["side_folds"][dir] = json!(name == "Collapse all folders");
                }
                self.persist()?;
            }
            "Move up" | "Move down" | "Reset folder order" => {
                let mut dirs = self.dirs();
                if name == "Reset folder order" {
                    dirs.clear();
                } else if let Some(i) = dirs.iter().position(|v| *v == cwd) {
                    let dest = if name == "Move up" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(dirs.len() - 1)
                    };
                    dirs.swap(i, dest);
                }
                self.cfg["dir_order"] = json!(dirs);
                self.persist()?;
            }
            "Copy session ID" => app::copy(&session_id),
            "Copy folder path" => app::copy(&cwd),
            "Copy resume command" => {
                let how = match backend.as_str() {
                    "claude" => "claude --resume",
                    "antigravity" => "agy --resume",
                    "gemini" => "gemini --resume",
                    _ => "codex resume",
                };
                app::copy(&format!(
                    "cd {} && {} {}",
                    shell_words::quote(&cwd),
                    how,
                    shell_words::quote(&session_id)
                ));
            }
            "Reveal folder" => sys::reveal(Path::new(&cwd))?,
            "Reveal transcript" => {
                let p = if transcript.is_empty() {
                    history::find(&session_id).ok_or("No saved transcript found")?
                } else {
                    PathBuf::from(transcript)
                };
                sys::reveal(&p)?;
            }
            "Move to Trash…" => {
                if self
                    .tabs
                    .iter()
                    .any(|t| t.session.resume == session_id || t.session.history_path == transcript)
                {
                    return Err("Close the open chat before moving it to Trash.".into());
                }
                let path = PathBuf::from(&transcript);
                if path.is_symlink()
                    || !path.is_file()
                    || path.extension().is_none_or(|v| v != "jsonl")
                    || !path
                        .canonicalize()
                        .map_err(|e| e.to_string())?
                        .starts_with(crate::backends::home().join(".claude/projects"))
                {
                    return Err("Expected a saved Claude transcript".into());
                }
                if dialog::choice2_default(
                    &crate::theme::safe_dialog_text(&format!("Move this chat to Trash?\n{transcript}")),
                    "Cancel",
                    "Move to Trash",
                    "",
                ) != Some(1)
                {
                    return Ok(());
                }
                sys::trash(&[path])?;
                self.history.retain(|v| v["native_id"] != session_id);
                self.closed.retain(|v| v["resume"] != session_id);
                self.cfg["side_pins"] = json!(pins
                    .into_iter()
                    .filter(|v| *v != session_id)
                    .collect::<Vec<_>>());
                if let Some(obj) = self.cfg["side_titles"].as_object_mut() {
                    obj.remove(&session_id);
                }
                self.persist()?;
            }
            "Close" | "Close others" | "Close to the right" | "Close all tabs" => {
                let ids: Vec<_> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| match name.as_str() {
                        "Close" => *j == idx,
                        "Close others" => *j != idx,
                        "Close to the right" => *j > idx,
                        _ => true,
                    })
                    .map(|(_, t)| t.id)
                    .collect();
                self.close_tabs(&ids);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn navigate(&mut self, g: Gesture) -> Result<(), String> {
        match g {
            Gesture::ResizeSide(x, done) => {
                let width = x.clamp(150, 520.min(self.ui.window.w() - 530));
                self.ui.sidebar_width = Some(width);
                if done {
                    self.cfg["side_width"] = json!(width);
                    self.persist()?;
                }
            }
            Gesture::Menu(t) => self.menu(t)?,
            Gesture::Files(t, text) => self.files(t, &text)?,
            Gesture::Middle(Tab(id) | Close(id)) | Gesture::Click(Close(id)) => {
                self.close_tabs(&[id])
            }
            Gesture::Double(Tab(id)) => {
                self.activate(&Tab(id), false, false);
                self.handle(Action::Rename)?;
            }
            Gesture::Click(Plus) | Gesture::Double(Strip) => self.handle(Action::New)?,
            Gesture::Click(t @ (Open | Pinned | Folder(_))) => {
                let key = match &t {
                    Open => "open",
                    Pinned => "pinned",
                    Folder(dir) => dir.as_str(),
                    _ => unreachable!(),
                };
                self.cfg["side_folds"][key] = json!(self.cfg["side_folds"][key] != true);
                self.persist()?;
            }
            Gesture::Click(t) => self.activate(&t, false, false),
            Gesture::Drop(from, to, after) => self.drop_item(from, to, after)?,
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placing_a_pin_removes_it_before_resolving_the_anchor() {
        let mut items = vec!["a".into(), "b".into(), "c".into()];
        place(&mut items, "a".into(), "b", true);
        assert_eq!(items, ["b", "a", "c"]);
        place(&mut items, "c".into(), "b", false);
        place(&mut items, "b".into(), "b", true);
        assert_eq!(items, ["c", "b", "a"]);
    }

    #[test]
    fn drop_accepts_local_paths_and_rejects_remote_or_malformed_uris() {
        for value in ["/tmp", "file:///tmp\r", "file://localhost/%74mp"] {
            assert_eq!(path_from_drop(value), Some(PathBuf::from("/tmp")));
        }
        for value in [
            "file://host/tmp",
            "file:///tmp/%",
            "https://example.org",
            "relative",
        ] {
            assert_eq!(path_from_drop(value), None);
        }
    }
}
