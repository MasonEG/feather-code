//! Context menus and sidebar gestures.
use super::saved::encode_saved_key;
use super::tabs::strings;
use crate::{
    history,
    navigation::{Gesture, Target, Target::*},
    sys, Action, Desktop, Session,
};
use fltk::{
    app, dialog,
    menu::{MenuButton, MenuButtonType},
    prelude::*,
};
use serde_json::json;
use std::path::{Path, PathBuf};

impl Desktop {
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
                options.push(if is_pinned { "Unpin" } else { "Pin to top" });
            }
            options.push("Copy session ID");
            if backend != "acp" && !crate::backends::api::is_api_backend(&backend) {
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
                s.system_prompt = original.system_prompt.clone();
                s.include_workspace_rules = original.include_workspace_rules;
                self.open(s);
                self.reorder(self.tabs.len() - 1, Some(self.tabs[idx].id), true);
            }
            "Open latest session" => {
                if let Some(key) = self.history.iter().find(|v| v["cwd"] == cwd).and_then(|v| {
                    let id = v["native_id"].as_str()?;
                    let b = v["backend"].as_str().unwrap_or("claude");
                    Some(encode_saved_key(b, id))
                }) {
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
                    return Err(
                        "Expected a saved session transcript inside a known session root".into(),
                    );
                }
                if dialog::choice2_default(
                    &crate::theme::safe_dialog_text(&format!(
                        "Move this chat to Trash?\n{transcript}"
                    )),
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
        options.push(("emoji", "Insert emoji…".into(), false));
        options.push(("system-prompt", "System prompt…".into(), false));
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
            "emoji" => self.handle(Action::InsertEmoji)?,
            "system-prompt" => self.handle(Action::OpenSystemPrompt)?,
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
