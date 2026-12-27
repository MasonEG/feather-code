//! Closing, splitting, reordering, dropping and renaming. Stable IDs keep reordering from retargeting a live agent.
use super::emitter;
use super::saved::{encode_saved_key, parse_saved_key, prepare_saved_session};
use crate::{
    handoff, history,
    navigation::{Target, Target::*},
    sys, Desktop, Session,
};
use fltk::prelude::*;
use serde_json::{json, Value};
use std::path::PathBuf;

/// What a new chat is told about this one. The open transcript has the newest turns; the file may not.
fn handoff_text(tab: &super::Tab) -> String {
    let shown = tab
        .log
        .as_ref()
        .filter(|_| tab.replay.is_none())
        .map(|l| l.export_blocks_summary(handoff::MAX_CHARS))
        .unwrap_or_default();
    if !shown.is_empty() || tab.session.history_path.is_empty() {
        return shown;
    }
    let s = &tab.session;
    history::summarize_for_fork(&s.backend, &s.history_path, handoff::MAX_CHARS)
}

/// The saved form of a chat that goes on from `s` with the same settings but a conversation of its own.
fn continued(s: &Session, summary: &str) -> Value {
    let mut v = s.snapshot();
    let old = s.title.strip_prefix("Continued · ").unwrap_or(&s.title);
    v["title"] = json!(format!("Continued · {old}"));
    v["fork_context"] = json!(summary);
    v["draft"] = json!("");
    v["attachments"] = json!([]);
    v["resume"] = json!("");
    v["historyPath"] = json!("");
    v["fork"] = json!(false);
    v["compare_group"] = Value::Null;
    v["broadcast"] = json!(false);
    for key in ["usage", "context", "selections"] {
        v[key] = json!({});
    }
    v
}

pub(super) fn strings(value: &Value) -> Vec<String> {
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
    pub fn persist(&mut self) -> Result<(), String> {
        self.store.save_config(&mut self.cfg)
    }

    pub fn close_tabs(&mut self, ids: &[usize]) {
        if !self.confirm_stop(|t| ids.contains(&t.id), false) {
            return;
        }
        self.sync_draft();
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

    pub(super) fn split_with(&mut self, index: usize) {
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

    /// Asks the active tab's agent to compact its context.
    pub(super) fn compact(&mut self) -> Result<(), String> {
        let i = self.active;
        if self.tabs[i].replay.is_some() {
            return Err("Transcript is still loading".into());
        }
        let cwd = self.tabs[i].session.cwd.clone();
        self.ask_project_trust(&cwd, false);
        self.ensure_orchestrator(i);
        self.ensure_tab_log(i);
        let tab = &mut self.tabs[i];
        let result = tab.session.compact(&self.cfg, emitter(self.tx, tab.id));
        self.ui.lock_options(self.tabs[i].session.live.is_some());
        result
    }

    /// Opens a new chat that is told about this one. This one stays as it is.
    pub(super) fn continue_in_new_chat(&mut self) -> Result<(), String> {
        let tab = &self.tabs[self.active];
        let summary = handoff_text(tab);
        if summary.is_empty() {
            return Err("There is no conversation to continue yet.".into());
        }
        let next = Session::restore(&continued(&tab.session, &summary), &self.cfg);
        self.open(next);
        let i = self.tabs.len() - 1;
        self.select(i);
        self.ensure_tab_log(i);
        self.tabs[i].show(&json!({"kind": "note", "text":
            "This chat continues an earlier one. Your first message goes out with its first request and newest messages; \
             the rest is not known here."}));
        self.ui.message.take_focus().ok();
        Ok(())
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
                    v["fork_context"] = json!(handoff_text(tab));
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
                let mut session = prepare_saved_session(&item, title, fork, &self.cfg, &|b, p| {
                    history::summarize_for_fork(b, p, handoff::MAX_CHARS)
                });
                let same = |v: &&Value| v["backend"] == item_backend && v["resume"] == native_id;
                if let Some(closed) = self.closed.iter().rev().find(same) {
                    session.take_sections(closed);
                }
                self.open(session);
                Some(self.tabs.len() - 1)
            }
            _ => None,
        }
    }

    pub(super) fn activate(&mut self, target: &Target, split: bool, fork: bool) {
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

    pub(super) fn reorder(&mut self, from: usize, anchor: Option<usize>, after: bool) {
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

    pub(super) fn drop_item(
        &mut self,
        from: Target,
        to: Target,
        after: bool,
    ) -> Result<(), String> {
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

    pub(super) fn files(&mut self, target: Target, data: &str) -> Result<(), String> {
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
        let Some(value) = crate::prompt::input("Chat title (clear to restore)", &title) else {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_continued_chat_keeps_the_settings_but_not_the_conversation() {
        let cfg = json!({});
        let mut old = Session::new(&cfg);
        old.title = "Continued · Parser".into();
        old.model = "opus".into();
        old.resume = "s1".into();
        old.history_path = "/x.jsonl".into();
        old.draft = "typed".into();
        old.input_tokens = 5;
        let new = Session::restore(&continued(&old, "what happened"), &cfg);
        assert_eq!(new.title, "Continued · Parser");
        assert_eq!(
            (new.model.as_str(), new.backend.as_str()),
            ("opus", "claude")
        );
        assert_eq!(new.fork_context, "what happened");
        assert!(new.resume.is_empty() && new.history_path.is_empty() && new.draft.is_empty());
        assert!(!new.fork && new.input_tokens == 0);
        assert_eq!(old.draft, "typed");
    }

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
