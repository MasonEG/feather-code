//! The command palette and the theme picker.
use super::*;

impl Desktop {
    pub(super) fn restyle(&mut self, theme: Theme) {
        self.theme = theme;
        self.theme.apply();
        self.ui.style(&self.theme);
        self.ui
            .update_backends(&self.tabs[self.active].session.backend, &self.cfg);
        self.ui.update_models(&self.tabs[self.active], &self.cfg);
        for t in &mut self.tabs {
            if let Some(log) = &mut t.log {
                log.apply_theme(&self.theme);
            }
        }
        self.refresh();
        self.ui.window.redraw();
    }

    /// Searchable theme list. Highlighting a row previews it; Esc restores what was there.
    pub(super) fn pick_theme(&mut self) -> Result<(), String> {
        let gallery = theme::Gallery::load();
        let listing = gallery.list(theme::is_dark(&self.cfg));
        let entries: Vec<palette::Entry> = listing
            .iter()
            .map(|l| palette::Entry {
                title: l.name.clone(),
                group: if l.dark { "Dark" } else { "Light" }.into(),
                shortcut: String::new(),
                tag: l.id.clone(),
            })
            .collect();
        let current = gallery.current(&self.cfg);
        let options = palette::Options {
            current: Some(&current),
            swatches: listing.iter().map(|l| l.swatches).collect(),
        };
        let cfg = self.cfg.clone();
        // Ask the system once, not on every row the cursor passes.
        let mut pinned = cfg.clone();
        pinned["appearance"] = json!(if theme::is_dark(&cfg) {
            "dark"
        } else {
            "light"
        });
        let original = self.theme.clone();
        let picked = palette::pick_with("Choose theme", &entries, &original, options, &mut |id| {
            let theme = Theme::from_config(&gallery.choose(&pinned, id));
            self.restyle(theme.clone());
            Some(theme)
        });
        match picked {
            Some(id) => {
                self.cfg = gallery.choose(&cfg, &id);
                self.restyle(Theme::from_config(&self.cfg));
                self.persist()
            }
            None => {
                self.restyle(original);
                Ok(())
            }
        }
    }

    pub(super) fn open_palette(&mut self) -> Result<(), String> {
        let mut entries = Vec::new();
        let tab = &self.tabs[self.active];
        let mut seen_slash = std::collections::HashSet::new();
        for (name, desc) in &tab.commands {
            let cmd = if name.starts_with('/') {
                name.clone()
            } else {
                format!("/{name}")
            };
            seen_slash.insert(cmd.clone());
            entries.push(palette::Entry {
                title: cmd.clone(),
                group: "slash".into(),
                shortcut: desc.chars().take(50).collect(),
                tag: format!("slash:{cmd}"),
            });
        }
        let reg = plugins::PluginRegistry::discover(&tab.session.cwd, &self.cfg);
        for cmd in reg.commands() {
            let slash = format!("/{}", cmd.qualified_name);
            if seen_slash.insert(slash.clone()) {
                entries.push(palette::Entry {
                    title: slash.clone(),
                    group: "plugin".into(),
                    shortcut: cmd.description.chars().take(50).collect(),
                    tag: format!("slash:{slash}"),
                });
            }
        }
        for skill in reg.user_invocable_skills() {
            let slash = format!("/{}", skill.qualified_name);
            if seen_slash.insert(slash.clone()) {
                entries.push(palette::Entry {
                    title: slash.clone(),
                    group: "skill".into(),
                    shortcut: skill.description.chars().take(50).collect(),
                    tag: format!("slash:{slash}"),
                });
            }
        }
        for (title, group, shortcut, tag) in [
            ("New tab", "session", "Ctrl+T", "cmd:new"),
            ("New Claude Code tab", "session", "", "cmd:new-claude"),
            ("New Codex tab", "session", "", "cmd:new-codex"),
            (
                "New Antigravity (agy) tab",
                "session",
                "",
                "cmd:new-antigravity",
            ),
            ("New Gemini CLI tab", "session", "", "cmd:new-gemini"),
            ("New OpenClaw (ACP) tab", "session", "", "cmd:new-acp"),
            ("Close tab", "session", "Ctrl+W", "cmd:close"),
            ("Reopen closed tab", "session", "Ctrl+Shift+T", "cmd:reopen"),
            ("Next tab", "session", "Ctrl+Tab", "cmd:next"),
            ("Previous tab", "session", "Ctrl+Shift+Tab", "cmd:prev"),
            ("Rename tab", "session", "", "cmd:rename"),
            ("Attach files…", "session", "Ctrl+Shift+A", "cmd:attach"),
            (
                "Paste image from clipboard",
                "session",
                "Ctrl+V",
                "cmd:paste-img",
            ),
            ("Insert emoji…", "session", "Ctrl+Shift+E", "cmd:emoji"),
            ("Clear attachments", "session", "", "cmd:clear-atts"),
            ("Copy transcript", "session", "", "cmd:copy"),
            ("Save transcript", "session", "Ctrl+S", "cmd:save"),
            ("Find in transcript", "view", "Ctrl+Shift+F", "cmd:find"),
            ("Find next", "view", "F3", "cmd:find-next"),
            ("Find previous", "view", "Shift+F3", "cmd:find-prev"),
            (
                "Jump to tab needing attention",
                "view",
                "Ctrl+J",
                "cmd:jump-attention",
            ),
            ("Compare in parallel…", "session", "", "cmd:compare"),
            ("Toggle split view", "view", "Ctrl+\\", "cmd:split"),
            (
                "Move tab to other pane",
                "view",
                "Ctrl+Shift+M",
                "cmd:move-pane",
            ),
            ("Toggle sidebar", "view", "Ctrl+B", "cmd:sidebar"),
            (
                "Toggle right inspector",
                "view",
                "Ctrl+Shift+B",
                "cmd:toggle_inspector",
            ),
            ("Filter sessions", "view", "Ctrl+F", "cmd:filter"),
            ("Refresh saved sessions", "view", "", "cmd:refresh"),
            ("Switch light and dark", "view", "Ctrl+Shift+L", "cmd:theme"),
            ("Choose theme…", "view", "Ctrl+Shift+K", "cmd:pick-theme"),
            ("Zoom in (larger UI)", "view", "Ctrl+=", "cmd:zoom-in"),
            ("Zoom out (smaller UI)", "view", "Ctrl+-", "cmd:zoom-out"),
            (
                "Reset zoom (default size)",
                "view",
                "Ctrl+0",
                "cmd:zoom-reset",
            ),
            ("Interrupt agent", "agent", "Esc", "cmd:stop"),
            ("Send running work to background", "agent", "", "cmd:bg"),
            ("Restart agent", "agent", "", "cmd:restart"),
            ("System prompt…", "agent", "", "cmd:system-prompt"),
            ("Multi-agent schemas…", "agent", "", "cmd:schemas"),
            ("Kept worktrees…", "agent", "", "cmd:worktrees"),
            ("Compact context", "agent", "", "cmd:compact"),
            (
                "Continue in a new chat with a summary",
                "agent",
                "",
                "cmd:continue",
            ),
            ("Budget & guardrails…", "agent", "", "cmd:budget"),
            ("Connections…", "agent", "", "cmd:connections"),
            ("Test current connection", "agent", "", "cmd:test-conn"),
            ("Plugins…", "agent", "", "cmd:plugins"),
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
        for ep in crate::backends::api::endpoints_from_cfg(&self.cfg) {
            entries.push(palette::Entry {
                title: format!("New {} (API) tab", ep.name),
                group: "session".into(),
                shortcut: String::new(),
                tag: format!("cmd:new-{}", ep.id),
            });
        }
        for cp in &tab.session.checkpoints {
            entries.push(palette::Entry {
                title: format!("Rewind: {}", cp.label),
                group: "checkpoint".into(),
                shortcut: format!("Turn {}", cp.turn_index),
                tag: format!("rewind:{}", cp.turn_index),
            });
        }
        if tab.session.rewind_undo.is_some() {
            entries.push(palette::Entry {
                title: "Undo last rewind (files)".into(),
                group: "checkpoint".into(),
                shortcut: String::new(),
                tag: "undo-rewind".into(),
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
            let known = |s: &str| {
                entries
                    .iter()
                    .any(|e| e.tag.strip_prefix("slash:") == Some(s))
            };
            let text = composer::with_slash_command(cmd, &self.ui.message.value(), &known);
            self.ui.message.set_value(&text);
            self.tabs[self.active].session.draft = text;
            self.ui.message.take_focus().ok();
            return Ok(());
        }
        if tag == "undo-rewind" {
            return self.undo_rewind(self.active);
        }
        if let Some(turn_str) = tag.strip_prefix("rewind:") {
            if let Ok(turn_idx) = turn_str.parse::<usize>() {
                return self.handle(Action::RewindToTurn(turn_idx));
            }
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
        if let Some(b) = tag.strip_prefix("cmd:new-") {
            let mut s = Session::new(&self.cfg);
            s.switch_backend(b, &self.cfg);
            self.open(s);
            self.select(self.tabs.len() - 1);
            return Ok(());
        }
        match tag.as_str() {
            "cmd:new" => self.handle(Action::New),
            "cmd:close" => self.handle(Action::Close),
            "cmd:reopen" => self.handle(Action::Reopen),
            "cmd:next" => self.handle(Action::Next),
            "cmd:prev" => self.handle(Action::Previous),
            "cmd:rename" => self.handle(Action::Rename),
            "cmd:attach" => self.handle(Action::Attach),
            "cmd:paste-img" => self.handle(Action::PasteImage),
            "cmd:emoji" => self.handle(Action::InsertEmoji),
            "cmd:clear-atts" => self.handle(Action::Clear),
            "cmd:copy" => self.handle(Action::Copy),
            "cmd:save" => self.handle(Action::Save),
            "cmd:find" => self.handle(Action::Find),
            "cmd:find-next" => self.handle(Action::FindAgain(true)),
            "cmd:find-prev" => self.handle(Action::FindAgain(false)),
            "cmd:jump-attention" => self.handle(Action::JumpAttention),
            "cmd:compare" => self.handle(Action::Compare),
            "cmd:split" => self.handle(Action::Split),
            "cmd:move-pane" => self.handle(Action::MovePane),
            "cmd:sidebar" => self.handle(Action::Sidebar),
            "cmd:toggle_inspector" => self.handle(Action::ToggleInspector),
            "cmd:filter" => self.handle(Action::FocusFilter),
            "cmd:refresh" => self.handle(Action::Refresh),
            "cmd:theme" => self.handle(Action::ToggleTheme),
            "cmd:pick-theme" => self.handle(Action::PickTheme),
            "cmd:zoom-in" => self.handle(Action::ZoomIn),
            "cmd:zoom-out" => self.handle(Action::ZoomOut),
            "cmd:zoom-reset" => self.handle(Action::ZoomReset),
            "cmd:stop" => self.handle(Action::Stop),
            "cmd:worktrees" => worktrees::manage(&self.theme),
            "cmd:bg" => self.handle(Action::BackgroundWork),
            "cmd:restart" => self.handle(Action::Restart),
            "cmd:system-prompt" => self.handle(Action::OpenSystemPrompt),
            "cmd:schemas" => self.handle(Action::OpenSchemas),
            "cmd:compact" => self.handle(Action::Compact),
            "cmd:continue" => self.handle(Action::ContinueInNewChat),
            "cmd:budget" => self.handle(Action::OpenBudget),
            "cmd:connections" => self.handle(Action::Connections),
            "cmd:test-conn" => self.handle(Action::TestConnection),
            "cmd:plugins" => self.handle(Action::Plugins),
            "cmd:mcp" => self.handle(Action::McpSettings),
            "cmd:settings" => self.handle(Action::Settings),
            _ => Ok(()),
        }
    }
}
