//! Builds the sidebar rows from open tabs and saved conversations.
use super::saved::{backend_tag, encode_saved_key, parse_saved_key, saved_matches_filter};
use super::tabs::strings;
use crate::{
    navigation::{Row, Target, Target::*},
    Desktop,
};
use fltk::prelude::*;
use serde_json::Value;
use std::path::Path;

impl Desktop {
    pub(super) fn dirs(&self) -> Vec<String> {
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

    pub(super) fn saved_item(&self, key: &str) -> Option<&Value> {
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

    pub(super) fn saved_title(&self, v: &Value) -> String {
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
}
