//! Operations use stable session and tab IDs so reordering never retargets a live agent.
use crate::{
    history,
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

pub fn backend_tag(backend: &str) -> &str {
    match backend {
        "antigravity" => "agy",
        "" => "claude",
        other => other,
    }
}

pub fn encode_saved_key(backend: &str, native_id: &str) -> String {
    let b = if backend.trim().is_empty() {
        "claude"
    } else {
        backend.trim()
    };
    format!("{b}:{native_id}")
}

pub fn parse_saved_key(key: &str) -> (Option<&str>, &str) {
    if let Some((prefix, rest)) = key.split_once(':') {
        if matches!(
            prefix,
            "claude" | "codex" | "gemini" | "antigravity" | "acp"
        ) && !rest.is_empty()
        {
            return (Some(prefix), rest);
        }
    }
    (None, key)
}

pub fn saved_matches_filter(
    title: &str,
    raw_title: &str,
    cwd: &str,
    backend: &str,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let q = query.to_lowercase();
    title.to_lowercase().contains(&q)
        || raw_title.to_lowercase().contains(&q)
        || cwd.to_lowercase().contains(&q)
        || backend.to_lowercase().contains(&q)
        || backend_tag(backend).to_lowercase().contains(&q)
}

pub fn prepare_saved_session(
    item: &Value,
    title: String,
    fork: bool,
    cfg: &Value,
    summarize_fork: &dyn Fn(&str, &str) -> String,
) -> Session {
    let item_backend = item["backend"].as_str().unwrap_or("claude");
    let mut session = Session::restore(item, cfg);
    session.title = title;
    if fork {
        session.fork = true;
        session.reset_archive_key_for_fork();
        session.title = format!("Fork · {}", session.title);
        if item_backend != "claude" {
            session.resume.clear();
            let path = item["path"].as_str().unwrap_or("");
            session.fork_context = summarize_fork(item_backend, path);
        }
    }
    session
}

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

    fn saved_item(&self, key: &str) -> Option<&Value> {
        let (opt_backend, native_id) = parse_saved_key(key);
        if let Some(backend) = opt_backend {
            self.history
                .iter()
                .find(|v| {
                    v["backend"].as_str().unwrap_or("claude") == backend
                        && v["native_id"] == native_id
                })
                .or_else(|| self.history.iter().find(|v| v["native_id"] == key))
        } else {
            self.history
                .iter()
                .find(|v| {
                    v["backend"].as_str().unwrap_or("claude") == "claude"
                        && v["native_id"] == native_id
                })
                .or_else(|| self.history.iter().find(|v| v["native_id"] == native_id))
        }
    }

    fn saved_title(&self, v: &Value) -> String {
        let backend = v["backend"].as_str().unwrap_or("claude");
        let id = v["native_id"].as_str().unwrap_or("");
        let full_key = encode_saved_key(backend, id);
        self.cfg["side_titles"][&full_key]
            .as_str()
            .or_else(|| self.cfg["side_titles"][id].as_str())
            .or_else(|| v["title"].as_str())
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
                || t.session.backend.to_lowercase().contains(&q)
                || backend_tag(&t.session.backend).to_lowercase().contains(&q)
            {
                let mut r = Row::new(Tab(t.id), t.title());
                r.active = t.id == active.id;
                r.waiting = t
                    .session
                    .orchestrator
                    .as_ref()
                    .is_some_and(|o| !o.pending_permissions().is_empty())
                    || !t.session.pending_main_perms.is_empty();
                r.running = t.session.running || t.session.running_bg() > 0;
                r.unread = t.unread;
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
            let backend = v["backend"].as_str().unwrap_or("claude");
            let title = self.saved_title(v);
            let raw_title = v["title"].as_str().unwrap_or("");
            let dir = v["cwd"].as_str().unwrap_or("");
            if !saved_matches_filter(&title, raw_title, dir, backend, &q) {
                return None;
            }
            let id = v["native_id"].as_str()?;
            let key = encode_saved_key(backend, id);
            let label = format!("[{}] {}", backend_tag(backend), title);
            let mut r = Row::new(Saved(key), label);
            r.active = active.session.backend == backend
                && active.session.resume == id
                && !active.session.fork;
            Some(r)
        };
        let pins = strings(&self.cfg["side_pins"]);
        let mut seen_pins = std::collections::HashSet::new();
        let pinned = pins
            .iter()
            .filter_map(|key| self.saved_item(key))
            .filter(|v| {
                let b = v["backend"].as_str().unwrap_or("claude");
                let id = v["native_id"].as_str().unwrap_or("");
                seen_pins.insert(encode_saved_key(b, id))
            })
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
        self.store.save_config(&mut self.cfg)
    }

    pub fn close_tabs(&mut self, ids: &[usize]) {
        if !self.confirm_stop(|t| ids.contains(&t.id), false) {
            return;
        }
        self.keep_draft();
        let active = self.tabs[self.active].id;
        let mut kept = Vec::new();
        let mut i = 0;
        while i < self.tabs.len() {
            if !ids.contains(&self.tabs[i].id) {
                i += 1;
                continue;
            }
            let mut removed = self.tabs.remove(i);
            self.cancel_interviews_for_tab(removed.id);
            removed.session.stop();
            kept.extend(removed.session.shutdown_orchestrator());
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
        crate::worktrees::announce(&kept);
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
                let tab = self.tabs.iter().find(|t| t.id == *id)?;
                let s = &tab.session;
                let mut v = s.snapshot();
                v["draft"] = json!("");
                v["attachments"] = json!([]);
                v["title"] = json!(format!("Fork · {}", s.title));
                v["fork"] = json!(true);
                if s.backend != "claude" {
                    v["resume"] = json!("");
                    let ctx = if !s.history_path.is_empty() {
                        history::summarize_for_fork(&s.backend, &s.history_path, 4000)
                    } else {
                        tab.log
                            .as_ref()
                            .map(|l| l.export_blocks_summary(4000))
                            .unwrap_or_default()
                    };
                    v["fork_context"] = json!(ctx);
                }
                let mut forked_tab = Session::restore(&v, &self.cfg);
                forked_tab.reset_archive_key_for_fork();
                self.open(forked_tab);
                Some(self.tabs.len() - 1)
            }
            Saved(key) => {
                let item = self.saved_item(key)?.clone();
                let item_backend = item["backend"].as_str().unwrap_or("claude");
                let native_id = item["native_id"].as_str().unwrap_or("");
                if !fork {
                    if let Some(i) = self.tabs.iter().position(|t| {
                        t.session.backend == item_backend
                            && t.session.resume == native_id
                            && !t.session.fork
                    }) {
                        return Some(i);
                    }
                }
                let title = self.saved_title(&item);
                let session = prepare_saved_session(&item, title, fork, &self.cfg, &|b, p| {
                    history::summarize_for_fork(b, p, 4000)
                });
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
                    Saved(key) => {
                        let Some(item) = self.saved_item(key) else {
                            return Err("This chat has no saved transcript yet.".into());
                        };
                        let b = item["backend"].as_str().unwrap_or("claude");
                        let nid = item["native_id"].as_str().unwrap_or("");
                        encode_saved_key(b, nid)
                    }
                    Tab(id) => {
                        let Some(t) = self.tabs.iter().find(|t| t.id == *id) else {
                            return Err("This chat has no saved transcript yet.".into());
                        };
                        if t.session.resume.is_empty() {
                            String::new()
                        } else {
                            encode_saved_key(&t.session.backend, &t.session.resume)
                        }
                    }
                    _ => unreachable!(),
                };
                if id.is_empty() || self.saved_item(&id).is_none() {
                    return Err("This chat has no saved transcript yet.".into());
                }
                let mut pins = strings(&self.cfg["side_pins"]);
                let anchor = if let Saved(key) = &to {
                    key.as_str()
                } else {
                    ""
                };
                if !anchor.is_empty()
                    && !pins
                        .iter()
                        .any(|v| v == anchor || parse_saved_key(anchor).1 == v)
                {
                    return Ok(());
                }
                let (_, raw_id) = parse_saved_key(&id);
                if anchor.is_empty() {
                    pins.retain(|v| *v != id && *v != raw_id);
                    pins.insert(0, id);
                } else {
                    pins.retain(|v| *v != raw_id || *v == id);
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
        let (backend, id, title) = match target {
            Tab(key) => {
                let Some(tab) = self.tabs.iter().find(|t| t.id == *key) else {
                    return Ok(());
                };
                let s = &tab.session;
                (
                    s.backend.clone(),
                    if s.fork {
                        String::new()
                    } else {
                        s.resume.clone()
                    },
                    s.title.clone(),
                )
            }
            Saved(key) => {
                let Some(item) = self.saved_item(key) else {
                    return Ok(());
                };
                let b = item["backend"].as_str().unwrap_or("claude").to_string();
                let nid = item["native_id"].as_str().unwrap_or("").to_string();
                (b, nid, self.saved_title(item))
            }
            _ => return Ok(()),
        };
        let full_key = if id.is_empty() {
            String::new()
        } else {
            encode_saved_key(&backend, &id)
        };
        let Some(value) = dialog::input_default("Chat title (clear to restore)", &title) else {
            return Ok(());
        };
        let value = value.trim();
        let title = if value.is_empty() {
            self.saved_item(&full_key)
                .and_then(|item| item["title"].as_str())
                .unwrap_or("")
                .to_owned()
        } else {
            value.to_owned()
        };
        for tab in &mut self.tabs {
            if target == &Tab(tab.id)
                || (!id.is_empty()
                    && tab.session.backend == backend
                    && tab.session.resume == id
                    && !tab.session.fork)
            {
                tab.session.title = title.clone();
            }
        }
        if !id.is_empty() {
            if value.is_empty() {
                if let Some(titles) = self.cfg["side_titles"].as_object_mut() {
                    titles.remove(&full_key);
                    titles.remove(&id);
                }
            } else {
                self.cfg["side_titles"][&full_key] = json!(value);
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
            Saved(key) => {
                let Some(v) = self.saved_item(key) else {
                    return Ok(());
                };
                cwd = v["cwd"].as_str().unwrap_or("").into();
                session_id = v["native_id"].as_str().unwrap_or("").into();
                transcript = v["path"].as_str().unwrap_or("").into();
                backend = v["backend"].as_str().unwrap_or("claude").into();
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
        let pin_key = if session_id.is_empty() {
            String::new()
        } else {
            encode_saved_key(&backend, &session_id)
        };
        if !session_id.is_empty() {
            options.push("Fork conversation");
            if self.saved_item(&pin_key).is_some() {
                let is_pinned = pins.iter().any(|p| p == &pin_key || p == &session_id);
                options.push(if is_pinned {
                    "Unpin"
                } else {
                    "Pin to top"
                });
            }
            options.push("Copy session ID");
            if backend != "acp" {
                options.push("Copy resume command");
            }
        }
        if !cwd.is_empty() {
            options.extend(["Copy folder path", "Reveal folder"]);
        }
        if !transcript.is_empty() || !session_id.is_empty() {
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
                s.schema = original.schema.clone();
                self.open(s);
                self.reorder(self.tabs.len() - 1, Some(self.tabs[idx].id), true);
            }
            "Open latest session" => {
                if let Some(key) = self
                    .history
                    .iter()
                    .find(|v| v["cwd"] == cwd)
                    .and_then(|v| {
                        let id = v["native_id"].as_str()?;
                        let b = v["backend"].as_str().unwrap_or("claude");
                        Some(encode_saved_key(b, id))
                    })
                {
                    self.activate(&Saved(key), false, false);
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
                list.retain(|id| id != &pin_key && id != &session_id);
                if name == "Pin to top" && !pin_key.is_empty() {
                    list.insert(0, pin_key.clone());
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
                    history::find_for_backend(&backend, &session_id)
                        .ok_or("No saved transcript found")?
                } else {
                    PathBuf::from(transcript)
                };
                sys::reveal(&p)?;
            }
            "Move to Trash…" => {
                if self.tabs.iter().any(|t| {
                    (t.session.backend == backend && t.session.resume == session_id)
                        || (!transcript.is_empty() && t.session.history_path == transcript)
                }) {
                    return Err("Close the open chat before moving it to Trash.".into());
                }
                let path = PathBuf::from(&transcript);
                if !history::is_allowed_session_path(&path) {
                    return Err("Expected a saved session transcript inside a known session root".into());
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
                sys::trash(&history::session_copies(&backend, &session_id, &path))?;
                self.history.retain(|v| {
                    !(v["backend"].as_str().unwrap_or("claude") == backend
                        && v["native_id"] == session_id)
                        && v["path"] != transcript
                });
                self.closed.retain(|v| {
                    !(v["backend"].as_str().unwrap_or("claude") == backend
                        && v["resume"] == session_id)
                });
                self.cfg["side_pins"] = json!(pins
                    .into_iter()
                    .filter(|v| *v != pin_key && *v != session_id)
                    .collect::<Vec<_>>());
                if let Some(obj) = self.cfg["side_titles"].as_object_mut() {
                    obj.remove(&pin_key);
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

    pub fn chat_menu(&mut self) -> Result<(), String> {
        let idx = self.active;
        let s = &self.tabs[idx].session;
        let att_count = s.attachments.len();
        let is_claude = s.backend == "claude";
        let is_running = s.running;
        let is_live = s.live.is_some();
        let can_fork = !s.resume.is_empty()
            || !s.history_path.is_empty()
            || self.tabs[idx]
                .log
                .as_ref()
                .is_some_and(|l| l.block_count() > 0);
        let in_compare = s.compare_group.is_some();
        let broadcast_on = s.broadcast;
        let reg = crate::plugins::PluginRegistry::discover(&s.cwd, &self.cfg);
        let has_commands = !self.tabs[idx].commands.is_empty()
            || !reg.commands().is_empty()
            || !reg.user_invocable_skills().is_empty();
        let in_edit_mode = self.ui.in_edit_mode();

        let mut options: Vec<(&'static str, String, bool)> = Vec::new();
        options.push(("attach", "Attach files…".into(), false));
        options.push((
            "paste-img",
            "Paste image from clipboard".into(),
            att_count == 0,
        ));
        if att_count > 0 {
            options.push((
                "clear-atts",
                format!("Clear attachments ({att_count})"),
                true,
            ));
        }

        // Chat tools & extensions (subagent management and plugin tools slot in here)
        if has_commands {
            options.push(("slash", "Slash commands…".into(), false));
        }
        options.push(("plugins", "Plugins…".into(), false));
        options.push(("mcp", "MCP servers…".into(), false));
        options.push(("compare", "Compare in parallel…".into(), false));
        if in_compare {
            options.push((
                "toggle-broadcast",
                if broadcast_on {
                    "Broadcast: All in group (switch to This)".into()
                } else {
                    "Broadcast: This tab only (switch to All)".into()
                },
                false,
            ));
        }
        options.push((
            "edit-mode",
            if in_edit_mode {
                "Exit text edit mode".into()
            } else {
                "Text edit mode".into()
            },
            true,
        ));

        let mut has_session_ctrl = false;
        if is_claude && is_running {
            options.push(("bg", "Send work to background".into(), false));
            has_session_ctrl = true;
        }
        if can_fork {
            options.push(("fork", "Fork conversation".into(), false));
            has_session_ctrl = true;
        }
        if is_live {
            options.push(("restart", "Restart agent".into(), false));
            has_session_ctrl = true;
        }
        if has_session_ctrl {
            if let Some(last) = options.last_mut() {
                last.2 = true;
            }
        }

        options.push(("find", "Find in transcript…".into(), false));
        options.push(("copy", "Copy transcript".into(), false));
        options.push(("save", "Save transcript…".into(), false));

        let mut popup = MenuButton::default();
        popup.set_type(MenuButtonType::Popup3);
        popup.set_text_size(self.theme.size - 1);
        popup.set_color(self.theme.color("menu"));
        popup.set_text_color(self.theme.color("menu_fg"));
        for (_, label, divider) in &options {
            let i = popup.add_choice(label);
            if *divider {
                popup.set_mode(i, fltk::menu::MenuFlag::MenuDivider);
            }
        }
        let picked = popup.popup().and_then(|v| v.label());
        app::delete_widget(popup);
        let Some(picked_label) = picked else {
            return Ok(());
        };
        let Some((tag, _, _)) = options.iter().find(|(_, label, _)| label == &picked_label) else {
            return Ok(());
        };
        match *tag {
            "attach" => self.handle(Action::Attach)?,
            "paste-img" => self.handle(Action::PasteImage)?,
            "clear-atts" => self.handle(Action::Clear)?,
            "slash" => self.handle(Action::Palette)?,
            "plugins" => self.handle(Action::Plugins)?,
            "mcp" => self.handle(Action::McpSettings)?,
            "compare" => self.handle(Action::Compare)?,
            "toggle-broadcast" => self.handle(Action::ToggleBroadcast)?,
            "edit-mode" => self.handle(Action::ToggleEditMode)?,
            "bg" => self.handle(Action::BackgroundWork)?,
            "fork" => {
                let id = self.tabs[idx].id;
                self.activate(&Tab(id), false, true);
            }
            "restart" => self.handle(Action::Restart)?,
            "find" => self.handle(Action::Find)?,
            "copy" => self.handle(Action::Copy)?,
            "save" => self.handle(Action::Save)?,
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

    #[test]
    fn saved_key_encoding_parsing_and_filter_work_across_backends() {
        assert_eq!(backend_tag("claude"), "claude");
        assert_eq!(backend_tag("codex"), "codex");
        assert_eq!(backend_tag("gemini"), "gemini");
        assert_eq!(backend_tag("antigravity"), "agy");
        assert_eq!(backend_tag("acp"), "acp");

        let k_codex = encode_saved_key("codex", "cx-42");
        assert_eq!(k_codex, "codex:cx-42");
        assert_eq!(parse_saved_key(&k_codex), (Some("codex"), "cx-42"));
        assert_eq!(parse_saved_key("plain-uuid-123"), (None, "plain-uuid-123"));
        assert_eq!(parse_saved_key("antigravity:agy-9"), (Some("antigravity"), "agy-9"));

        assert!(saved_matches_filter("Fix bug", "Fix bug", "/work/app", "codex", "codex"));
        assert!(saved_matches_filter("Design UI", "Design UI", "/work/app", "antigravity", "agy"));
        assert!(saved_matches_filter("Design UI", "Design UI", "/work/app", "gemini", "app"));
        assert!(!saved_matches_filter("Design UI", "Design UI", "/work/app", "gemini", "codex"));
    }

    #[test]
    fn prepare_saved_session_forks_claude_with_resume_and_non_claude_with_context() {
        let cfg = json!({});
        let claude_item = json!({
            "backend": "claude",
            "native_id": "cl-1",
            "cwd": "/tmp",
            "path": "/tmp/.claude/projects/p/cl-1.jsonl",
            "title": "Claude chat"
        });
        let cl_fork = prepare_saved_session(
            &claude_item,
            "Claude chat".into(),
            true,
            &cfg,
            &|_, _| panic!("claude fork should use native --fork-session"),
        );
        assert!(cl_fork.fork);
        assert_eq!(cl_fork.resume, "cl-1");
        assert!(cl_fork.fork_context.is_empty());
        assert_eq!(cl_fork.title, "Fork · Claude chat");

        let codex_item = json!({
            "backend": "codex",
            "native_id": "cx-1",
            "cwd": "/tmp",
            "path": "/tmp/codex/rollout-1.jsonl",
            "title": "Codex chat"
        });
        let cx_fork = prepare_saved_session(
            &codex_item,
            "Codex chat".into(),
            true,
            &cfg,
            &|b, p| format!("Summary from {b}:{p}"),
        );
        assert!(cx_fork.fork);
        assert!(cx_fork.resume.is_empty());
        assert_eq!(cx_fork.fork_context, "Summary from codex:/tmp/codex/rollout-1.jsonl");
        assert_eq!(cx_fork.title, "Fork · Codex chat");
    }

    #[test]
    fn forked_saved_session_writes_to_isolated_local_archive() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let archive_dir = std::env::temp_dir().join(format!(
            "feather-actions-fork-archive-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&archive_dir).unwrap();

        let cfg = json!({});
        let emit: crate::Emit = std::sync::Arc::new(|_| {});

        // Simulate original Claude and Codex sessions and their local archive files.
        for (backend, orig_id) in [("claude", "orig-cl-1"), ("codex", "orig-cx-1")] {
            let item = json!({
                "backend": backend,
                "native_id": orig_id,
                "cwd": "/tmp",
                "path": format!("/tmp/{orig_id}.jsonl"),
                "title": "Original chat"
            });

            let mut orig = prepare_saved_session(&item, "Original chat".into(), false, &cfg, &|_, _| String::new());
            orig.set_local_archive_dir(Some(archive_dir.clone()));
            orig.event(
                &json!({"kind": "block", "key": "k1", "block": "text", "text": "original turn"}),
                &cfg,
                emit.clone(),
            );
            let orig_path = orig.archive_path().expect("original archive path");
            assert_eq!(
                orig_path,
                archive_dir.join(backend).join(format!("{orig_id}.jsonl"))
            );
            let orig_before = std::fs::read_to_string(&orig_path).unwrap();

            let mut forked = prepare_saved_session(
                &item,
                "Original chat".into(),
                true,
                &cfg,
                &|b, p| format!("Context {b}:{p}"),
            );
            forked.set_local_archive_dir(Some(archive_dir.clone()));
            // Before any event, archive_path() must NOT point to orig_path.
            assert_ne!(forked.archive_path().as_ref(), Some(&orig_path));

            forked.event(
                &json!({"kind": "block", "key": "k2", "block": "text", "text": "forked turn"}),
                &cfg,
                emit.clone(),
            );
            let fork_path = forked.archive_path().expect("fork archive path");
            assert_ne!(fork_path, orig_path);
            assert!(fork_path.is_file());
            let fork_content = std::fs::read_to_string(&fork_path).unwrap();
            assert!(fork_content.contains("forked turn"));

            // Original archive file must remain completely untouched.
            let orig_after = std::fs::read_to_string(&orig_path).unwrap();
            assert_eq!(orig_before, orig_after);
            assert!(!orig_after.contains("forked turn"));
        }

        let _ = std::fs::remove_dir_all(&archive_dir);
    }
}
