//! Plugins Manager FLTK dialog, external backend plugin importer UI,
//! and project hook trust prompt.

use crate::modal::{self, EmitTo};
use crate::paint;
use crate::plugins::{
    self, ImportCandidate, Plugin, PluginRegistry, PluginScope,
};
use crate::theme::{self, Theme};
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    dialog,
    enums::{Align, Event, Font, FrameType, Key},
    frame::Frame,
    group::Scroll,
    input::Input,
    prelude::*,
    text::{TextBuffer, TextDisplay, WrapMode},
    window::Window,
};
use serde_json::Value;
use std::path::Path;

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

fn shorten_home(path: &Path) -> String {
    let h = crate::backends::home();
    if let Ok(rel) = path.strip_prefix(&h) {
        if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        }
    } else {
        path.display().to_string()
    }
}

fn format_list_row(p: &Plugin) -> String {
    let marker = if p.enabled { "●" } else { "○" };
    let name = if p.manifest.name.trim().is_empty() {
        p.id.as_str()
    } else {
        p.manifest.name.trim()
    };
    let ver = p.manifest.version.trim();
    let scope = p.scope.as_str();
    let row = if ver.is_empty() {
        format!("{marker} {name}  [{scope}]")
    } else {
        format!("{marker} {name} {ver}  [{scope}]")
    };
    esc(&row)
}

fn format_plugin_details(p: &Plugin) -> String {
    let mut out = String::new();
    let name = if p.manifest.name.trim().is_empty() {
        p.id.as_str()
    } else {
        p.manifest.name.trim()
    };
    out.push_str(name);
    if !p.manifest.version.trim().is_empty() {
        out.push_str(&format!("  v{}", p.manifest.version.trim()));
    }
    out.push('\n');

    if name != p.id {
        out.push_str(&format!("ID: {}\n", p.id));
    }
    out.push_str(&format!(
        "Scope: {}   |   Status: {}\n",
        p.scope.as_str(),
        if p.enabled { "Enabled" } else { "Disabled" }
    ));
    out.push_str(&format!("Path: {}\n", shorten_home(&p.root)));

    if !p.manifest.description.trim().is_empty() {
        out.push('\n');
        out.push_str(p.manifest.description.trim());
        out.push('\n');
    }

    let mut meta = Vec::new();
    if !p.manifest.author.trim().is_empty() {
        meta.push(format!("Author: {}", p.manifest.author.trim()));
    }
    if !p.manifest.license.trim().is_empty() {
        meta.push(format!("License: {}", p.manifest.license.trim()));
    }
    if !meta.is_empty() {
        out.push('\n');
        out.push_str(&meta.join("   |   "));
        out.push('\n');
    }

    // Skills
    if !p.skills.is_empty() {
        out.push_str(&format!("\nSkills ({}):\n", p.skills.len()));
        for s in &p.skills {
            let desc = s.description.lines().next().unwrap_or("").trim();
            let note = if !s.user_invocable { " [model-only]" } else { "" };
            if desc.is_empty() {
                out.push_str(&format!("  /{}{}\n", s.qualified_name, note));
            } else {
                out.push_str(&format!("  /{}{} — {}\n", s.qualified_name, note, desc));
            }
        }
    }

    // Commands
    if !p.commands.is_empty() {
        out.push_str(&format!("\nCommands ({}):\n", p.commands.len()));
        for c in &p.commands {
            let desc = c.description.lines().next().unwrap_or("").trim();
            let hint = if c.argument_hint.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", c.argument_hint.trim())
            };
            if desc.is_empty() {
                out.push_str(&format!("  /{}{}\n", c.qualified_name, hint));
            } else {
                out.push_str(&format!("  /{}{} — {}\n", c.qualified_name, hint, desc));
            }
        }
    }

    // Agents
    if !p.agents.is_empty() {
        out.push_str(&format!("\nAgents ({}):\n", p.agents.len()));
        for a in &p.agents {
            let label = if a.qualified_name.is_empty() {
                a.name.as_str()
            } else {
                a.qualified_name.as_str()
            };
            let desc = a.description.lines().next().unwrap_or("").trim();
            if desc.is_empty() {
                out.push_str(&format!("  {label}\n"));
            } else {
                out.push_str(&format!("  {label} — {desc}\n"));
            }
        }
    }

    // Hooks
    if !p.hooks.is_empty() {
        out.push_str(&format!("\nHooks ({}):\n", p.hooks.len()));
        for h in &p.hooks {
            let n = h.hooks.len();
            let unit = if n == 1 { "command" } else { "commands" };
            if h.matcher.trim().is_empty() {
                out.push_str(&format!("  {} — {n} {unit}\n", h.event));
            } else {
                out.push_str(&format!("  {} ({}) — {n} {unit}\n", h.event, h.matcher.trim()));
            }
        }
    }

    // MCP servers
    if !p.mcp_servers.is_empty() {
        out.push_str(&format!("\nMCP servers ({}):\n", p.mcp_servers.len()));
        for m in &p.mcp_servers {
            let kind = if m.local { "local" } else { "remote" };
            out.push_str(&format!("  {} [{kind}]\n", m.name));
        }
    }

    // Schemas
    if !p.schemas.is_empty() {
        out.push_str(&format!("\nSchemas ({}):\n", p.schemas.len()));
        for s in &p.schemas {
            let name = if s.schema.name.trim().is_empty() {
                s.slug.as_str()
            } else {
                s.schema.name.trim()
            };
            out.push_str(&format!("  {} ({})\n", name, s.slug));
        }
    }

    if p.skills.is_empty()
        && p.commands.is_empty()
        && p.agents.is_empty()
        && p.hooks.is_empty()
        && p.mcp_servers.is_empty()
        && p.schemas.is_empty()
    {
        out.push_str("\nNo skills, commands, agents, hooks, schemas, or MCP servers declared.\n");
    }

    // Warnings
    if !p.warnings.is_empty() {
        out.push_str(&format!("\nWarnings ({}):\n", p.warnings.len()));
        for w in &p.warnings {
            out.push_str(&format!("  ▲ {w}\n"));
        }
    }

    out
}

fn empty_plugins_message(cwd: &str) -> String {
    let user_dir = shorten_home(&plugins::user_plugins_dir());
    let proj_dir = shorten_home(&Path::new(cwd).join(".feather-code/plugins"));
    format!(
        "No plugins discovered.\n\n\
         User plugins directory:\n  {user_dir}\n\n\
         Project plugins directory:\n  {proj_dir}\n\n\
         Click \"Add folder…\" to register a local plugin containing \
         .feather-code/plugin.json, \"Install Git…\" to clone a plugin repository, \
         or \"Import…\" to copy plugins and skills from Claude Code, Gemini CLI, \
         Antigravity, or Codex."
    )
}

fn prompt_git_url(theme: &Theme) -> Option<String> {
    let mut win = Window::new(0, 0, 520, 148, "Install Plugin from Git").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let mut lbl = Frame::new(14, 12, 492, 22, "Git repository URL (https://, ssh://, git@host:path, file://):");
    lbl.set_align(Align::Left | Align::Inside | Align::Clip);
    lbl.set_label_size((theme.size - 1).max(12));
    lbl.set_label_color(theme.color("text"));

    let mut inp = Input::new(14, 40, 492, 30, None);
    inp.set_frame(FrameType::ThinDownBox);
    inp.set_color(theme.color("field"));
    inp.set_text_color(theme.color("field_fg"));
    inp.set_cursor_color(theme.color("cursor"));
    inp.set_text_size(theme.size);

    let mut cancel_btn = Button::new(306, 98, 96, 30, "Cancel");
    let mut ok_btn = Button::new(410, 98, 96, 30, "Install");
    paint::button(&mut cancel_btn, theme, false);
    paint::button(&mut ok_btn, theme, true);

    win.end();

    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    let acc1 = accepted.clone();
    ok_btn.set_callback(move |b| {
        acc1.set(true);
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    cancel_btn.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    win.set_callback(|w| w.hide());

    let acc2 = accepted.clone();
    win.handle(move |w, ev| {
        if ev == Event::KeyDown {
            let k = app::event_key();
            if k == Key::Escape {
                w.hide();
                return true;
            }
            if k == Key::Enter {
                acc2.set(true);
                w.hide();
                return true;
            }
        }
        false
    });

    let _ = inp.take_focus();
    win.show();
    while win.shown() {
        app::wait();
    }
    let val = if accepted.get() {
        let s = inp.value().trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    } else {
        None
    };
    app::delete_widget(win);
    val
}

/// Interactive Plugins Manager modal dialog.
/// Returns `true` if plugin configuration or installed plugins changed.
pub fn dialog(cfg: &mut Value, cwd: &str) -> bool {
    let theme = Theme::from_config(cfg);
    let mut win = Window::new(0, 0, 880, 540, "Plugins").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let user_dir_disp = shorten_home(&plugins::user_plugins_dir());
    let proj_dir_disp = shorten_home(&Path::new(cwd).join(".feather-code/plugins"));
    let hint_text = format!("User: {user_dir_disp}   ·   Project: {proj_dir_disp}");
    let mut hint = Frame::new(14, 10, 852, 22, None);
    hint.set_label(&esc(&hint_text));
    hint.set_align(Align::Left | Align::Inside | Align::Clip);
    hint.set_label_size(12);
    hint.set_label_color(theme.color("dim"));

    let mut list = HoldBrowser::new(14, 38, 300, 436, None);
    list.set_color(theme.color("panel"));
    list.set_label_color(theme.color("text"));
    list.set_selection_color(theme.color("sel_bg"));
    list.set_text_size(theme.size);
    list.set_frame(FrameType::ThinDownBox);

    let mut buf = TextBuffer::default();
    let mut detail = TextDisplay::new(324, 38, 542, 436, None);
    detail.set_buffer(buf.clone());
    detail.wrap_mode(WrapMode::AtBounds, 0);
    detail.set_frame(FrameType::ThinDownBox);
    detail.set_color(theme.color("field"));
    detail.set_text_color(theme.color("field_fg"));
    detail.set_text_font(Font::Helvetica);
    detail.set_text_size((theme.size - 1).max(12));
    detail.set_scrollbar_size(12);

    #[derive(Clone)]
    enum Msg {
        Select,
        Toggle,
        AddFolder,
        InstallGit,
        GitInstallDone(Result<std::path::PathBuf, String>),
        UpdatePlugin,
        GitUpdateDone {
            id: String,
            res: Result<String, String>,
        },
        Import,
        Remove,
        OpenFolder,
        Reload,
        Close,
    }
    let (tx, rx) = modal::channel::<Msg>();
    list.emit_to(&tx, Msg::Select);

    let mut toggle_btn = Button::new(14, 492, 76, 30, "Enable");
    let mut add_btn = Button::new(96, 492, 96, 30, "Add folder…");
    let mut git_btn = Button::new(198, 492, 96, 30, "Install Git…");
    let mut update_btn = Button::new(300, 492, 72, 30, "Update");
    let mut import_btn = Button::new(378, 492, 82, 30, "Import…");
    let mut remove_btn = Button::new(466, 492, 74, 30, "Remove");
    let mut open_btn = Button::new(546, 492, 92, 30, "Open folder");
    let mut reload_btn = Button::new(644, 492, 68, 30, "Reload");
    let mut close_btn = Button::new(786, 492, 80, 30, "Close");

    paint::button(&mut toggle_btn, &theme, false);
    paint::button(&mut add_btn, &theme, false);
    paint::button(&mut git_btn, &theme, false);
    paint::button(&mut update_btn, &theme, false);
    paint::button(&mut import_btn, &theme, false);
    paint::button(&mut remove_btn, &theme, false);
    paint::button(&mut open_btn, &theme, false);
    paint::button(&mut reload_btn, &theme, false);
    paint::button(&mut close_btn, &theme, true);

    toggle_btn.emit_to(&tx, Msg::Toggle);
    add_btn.emit_to(&tx, Msg::AddFolder);
    git_btn.emit_to(&tx, Msg::InstallGit);
    update_btn.emit_to(&tx, Msg::UpdatePlugin);
    import_btn.emit_to(&tx, Msg::Import);
    remove_btn.emit_to(&tx, Msg::Remove);
    open_btn.emit_to(&tx, Msg::OpenFolder);
    reload_btn.emit_to(&tx, Msg::Reload);
    close_btn.emit_to(&tx, Msg::Close);

    win.end();
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    let mut registry = PluginRegistry::discover(cwd, cfg);
    let mut changed = false;
    let mut git_busy = false;

    let selected_idx = |list: &HoldBrowser, reg: &PluginRegistry| -> Option<usize> {
        let line = list.value();
        if line > 0 {
            let idx = (line - 1) as usize;
            if idx < reg.plugins.len() {
                return Some(idx);
            }
        }
        None
    };

    let refresh_detail = |list: &HoldBrowser,
                          reg: &PluginRegistry,
                          buf: &mut TextBuffer,
                          toggle_btn: &mut Button,
                          update_btn: &mut Button,
                          git_btn: &mut Button,
                          remove_btn: &mut Button,
                          open_btn: &mut Button,
                          busy: bool| {
        if busy {
            git_btn.deactivate();
        } else {
            git_btn.activate();
        }
        git_btn.redraw();

        if let Some(idx) = selected_idx(list, reg) {
            let p = &reg.plugins[idx];
            buf.set_text(&format_plugin_details(p));
            toggle_btn.set_label(if p.enabled { "Disable" } else { "Enable" });
            toggle_btn.activate();
            remove_btn.activate();
            open_btn.activate();
            let can_update =
                !busy && p.scope == PluginScope::User && p.root.join(".git").exists();
            if can_update {
                update_btn.activate();
            } else {
                update_btn.deactivate();
            }
        } else {
            buf.set_text(&empty_plugins_message(cwd));
            toggle_btn.set_label("Enable");
            toggle_btn.deactivate();
            update_btn.deactivate();
            remove_btn.deactivate();
            open_btn.deactivate();
        }
        toggle_btn.redraw();
        update_btn.redraw();
        remove_btn.redraw();
        open_btn.redraw();
    };

    let repopulate = |list: &mut HoldBrowser,
                      reg: &PluginRegistry,
                      select_id: Option<&str>,
                      select_root: Option<&Path>| {
        list.clear();
        for p in &reg.plugins {
            list.add(&format_list_row(p));
        }
        if !reg.plugins.is_empty() {
            let pos = select_root
                .and_then(|r| reg.plugins.iter().position(|p| p.root == r))
                .or_else(|| select_id.and_then(|id| reg.plugins.iter().position(|p| p.id == id)))
                .unwrap_or(0);
            list.select((pos + 1) as i32);
        }
    };

    repopulate(&mut list, &registry, None, None);
    refresh_detail(
        &list,
        &registry,
        &mut buf,
        &mut toggle_btn,
        &mut update_btn,
        &mut git_btn,
        &mut remove_btn,
        &mut open_btn,
        git_busy,
    );

    win.show();
    while win.shown() {
        app::wait_for(0.05).ok();
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::Select => {
                    refresh_detail(
                        &list,
                        &registry,
                        &mut buf,
                        &mut toggle_btn,
                        &mut update_btn,
                        &mut git_btn,
                        &mut remove_btn,
                        &mut open_btn,
                        git_busy,
                    );
                }
                Msg::Toggle => {
                    if let Some(idx) = selected_idx(&list, &registry) {
                        let id = registry.plugins[idx].id.clone();
                        let next_enabled = !registry.plugins[idx].enabled;
                        plugins::set_plugin_enabled(cfg, &id, next_enabled);
                        changed = true;
                        registry = PluginRegistry::discover(cwd, cfg);
                        repopulate(&mut list, &registry, Some(&id), None);
                        refresh_detail(
                            &list,
                            &registry,
                            &mut buf,
                            &mut toggle_btn,
                            &mut update_btn,
                            &mut git_btn,
                            &mut remove_btn,
                            &mut open_btn,
                            git_busy,
                        );
                        win.redraw();
                    }
                }
                Msg::AddFolder => {
                    let mut chooser =
                        dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseDir);
                    chooser.set_title("Select plugin folder");
                    chooser.show();
                    let p = chooser.filename();
                    if !p.as_os_str().is_empty() {
                        if !p.join(".feather-code").join("plugin.json").is_file() {
                            dialog::alert_default(&theme::safe_dialog_text(&format!(
                                "Selected folder is not a feather-code plugin:\n{}\n\n\
                                 Missing .feather-code/plugin.json.",
                                p.display()
                            )));
                        } else {
                            match plugins::add_plugin_dir(cfg, &p.to_string_lossy()) {
                                Ok(norm) => {
                                    changed = true;
                                    registry = PluginRegistry::discover(cwd, cfg);
                                    repopulate(&mut list, &registry, None, Some(Path::new(&norm)));
                                    refresh_detail(
                                        &list,
                                        &registry,
                                        &mut buf,
                                        &mut toggle_btn,
                                        &mut update_btn,
                                        &mut git_btn,
                                        &mut remove_btn,
                                        &mut open_btn,
                                        git_busy,
                                    );
                                    win.redraw();
                                }
                                Err(e) => {
                                    dialog::alert_default(&theme::safe_dialog_text(&e));
                                }
                            }
                        }
                    }
                }
                Msg::InstallGit => {
                    if git_busy {
                        continue;
                    }
                    if let Some(url) = prompt_git_url(&theme) {
                        if let Err(e) = plugins::validate_git_url(&url) {
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                            continue;
                        }
                        git_busy = true;
                        hint.set_label(&esc(&format!("Installing plugin from {url}…")));
                        refresh_detail(
                            &list,
                            &registry,
                            &mut buf,
                            &mut toggle_btn,
                            &mut update_btn,
                            &mut git_btn,
                            &mut remove_btn,
                            &mut open_btn,
                            git_busy,
                        );
                        win.redraw();
                        let dest_dir = plugins::user_plugins_dir();
                        let bg_tx = tx.clone();
                        std::thread::spawn(move || {
                            let res = plugins::install_plugin_from_git(&url, &dest_dir);
                            bg_tx.send(Msg::GitInstallDone(res));
                            app::awake();
                        });
                    }
                }
                Msg::GitInstallDone(res) => {
                    git_busy = false;
                    hint.set_label(&esc(&hint_text));
                    match res {
                        Ok(dest) => {
                            let plugin_id = dest
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "plugin".to_string());
                            plugins::set_plugin_enabled(cfg, &plugin_id, true);
                            changed = true;
                            registry = PluginRegistry::discover(cwd, cfg);
                            repopulate(&mut list, &registry, Some(&plugin_id), Some(&dest));
                            refresh_detail(
                                &list,
                                &registry,
                                &mut buf,
                                &mut toggle_btn,
                                &mut update_btn,
                                &mut git_btn,
                                &mut remove_btn,
                                &mut open_btn,
                                git_busy,
                            );
                            win.redraw();
                            dialog::message_default(&theme::safe_dialog_text(&format!(
                                "Installed plugin '{plugin_id}' from Git."
                            )));
                        }
                        Err(e) => {
                            refresh_detail(
                                &list,
                                &registry,
                                &mut buf,
                                &mut toggle_btn,
                                &mut update_btn,
                                &mut git_btn,
                                &mut remove_btn,
                                &mut open_btn,
                                git_busy,
                            );
                            win.redraw();
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                Msg::UpdatePlugin => {
                    if git_busy {
                        continue;
                    }
                    if let Some(idx) = selected_idx(&list, &registry) {
                        let p = registry.plugins[idx].clone();
                        if p.scope != PluginScope::User {
                            dialog::alert_default(
                                "Only user-installed git plugins can be updated here.",
                            );
                            continue;
                        }
                        git_busy = true;
                        hint.set_label(&esc(&format!("Updating '{}'…", p.id)));
                        refresh_detail(
                            &list,
                            &registry,
                            &mut buf,
                            &mut toggle_btn,
                            &mut update_btn,
                            &mut git_btn,
                            &mut remove_btn,
                            &mut open_btn,
                            git_busy,
                        );
                        win.redraw();
                        let allowed_base = plugins::user_plugins_dir();
                        let bg_tx = tx.clone();
                        std::thread::spawn(move || {
                            let res = plugins::update_git_plugin(&p.root, &allowed_base);
                            bg_tx.send(Msg::GitUpdateDone { id: p.id, res });
                            app::awake();
                        });
                    }
                }
                Msg::GitUpdateDone { id, res } => {
                    git_busy = false;
                    hint.set_label(&esc(&hint_text));
                    match res {
                        Ok(status_msg) => {
                            changed = true;
                            registry = PluginRegistry::discover(cwd, cfg);
                            repopulate(&mut list, &registry, Some(&id), None);
                            refresh_detail(
                                &list,
                                &registry,
                                &mut buf,
                                &mut toggle_btn,
                                &mut update_btn,
                                &mut git_btn,
                                &mut remove_btn,
                                &mut open_btn,
                                git_busy,
                            );
                            win.redraw();
                            dialog::message_default(&theme::safe_dialog_text(&format!(
                                "{id}: {status_msg}"
                            )));
                        }
                        Err(e) => {
                            refresh_detail(
                                &list,
                                &registry,
                                &mut buf,
                                &mut toggle_btn,
                                &mut update_btn,
                                &mut git_btn,
                                &mut remove_btn,
                                &mut open_btn,
                                git_busy,
                            );
                            win.redraw();
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                Msg::Import => {
                    let cur_id = selected_idx(&list, &registry)
                        .map(|i| registry.plugins[i].id.clone());
                    if import_dialog(cfg, None) {
                        changed = true;
                        registry = PluginRegistry::discover(cwd, cfg);
                        repopulate(&mut list, &registry, cur_id.as_deref(), None);
                        refresh_detail(
                            &list,
                            &registry,
                            &mut buf,
                            &mut toggle_btn,
                            &mut update_btn,
                            &mut git_btn,
                            &mut remove_btn,
                            &mut open_btn,
                            git_busy,
                        );
                        win.redraw();
                    }
                }
                Msg::Remove => {
                    if let Some(idx) = selected_idx(&list, &registry) {
                        let p = registry.plugins[idx].clone();
                        match p.scope {
                            PluginScope::Custom => {
                                plugins::remove_plugin_dir(cfg, &p.root.to_string_lossy());
                                changed = true;
                                registry = PluginRegistry::discover(cwd, cfg);
                                repopulate(&mut list, &registry, None, None);
                                refresh_detail(
                                    &list,
                                    &registry,
                                    &mut buf,
                                    &mut toggle_btn,
                                    &mut update_btn,
                                    &mut git_btn,
                                    &mut remove_btn,
                                    &mut open_btn,
                                    git_busy,
                                );
                                win.redraw();
                            }
                            PluginScope::User => {
                                let prompt = theme::safe_dialog_text(&format!(
                                    "Remove user plugin '{}'?\n\nThis will delete the folder:\n{}",
                                    p.id,
                                    p.root.display()
                                ));
                                if dialog::choice2_default(&prompt, "Cancel", "Remove", "")
                                    == Some(1)
                                {
                                    let user_dir = plugins::user_plugins_dir();
                                    let canon_user = user_dir
                                        .canonicalize()
                                        .unwrap_or_else(|_| user_dir.clone());
                                    let canon_root = p
                                        .root
                                        .canonicalize()
                                        .unwrap_or_else(|_| p.root.clone());
                                    if canon_root.starts_with(&canon_user)
                                        && canon_root != canon_user
                                    {
                                        match std::fs::remove_dir_all(&canon_root) {
                                            Ok(()) => {
                                                changed = true;
                                                registry = PluginRegistry::discover(cwd, cfg);
                                                repopulate(&mut list, &registry, None, None);
                                                refresh_detail(
                                                    &list,
                                                    &registry,
                                                    &mut buf,
                                                    &mut toggle_btn,
                                                    &mut update_btn,
                                                    &mut git_btn,
                                                    &mut remove_btn,
                                                    &mut open_btn,
                                                    git_busy,
                                                );
                                                win.redraw();
                                            }
                                            Err(e) => {
                                                dialog::alert_default(&theme::safe_dialog_text(
                                                    &format!("Failed to remove plugin folder: {e}"),
                                                ));
                                            }
                                        }
                                    } else {
                                        dialog::alert_default(&theme::safe_dialog_text(&format!(
                                            "Refusing to delete path outside {}:\n{}",
                                            canon_user.display(),
                                            canon_root.display()
                                        )));
                                    }
                                }
                            }
                            PluginScope::Project => {
                                dialog::alert_default(&theme::safe_dialog_text(&format!(
                                    "Project plugin '{}' lives in the repository:\n{}\n\n\
                                     Remove it from your repository files, or click Disable to turn it off.",
                                    p.id,
                                    p.root.display()
                                )));
                            }
                        }
                    }
                }
                Msg::OpenFolder => {
                    if let Some(idx) = selected_idx(&list, &registry) {
                        if let Err(e) = crate::sys::reveal(&registry.plugins[idx].root) {
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                Msg::Reload => {
                    let cur_id = selected_idx(&list, &registry)
                        .map(|i| registry.plugins[i].id.clone());
                    registry = PluginRegistry::discover(cwd, cfg);
                    repopulate(&mut list, &registry, cur_id.as_deref(), None);
                    refresh_detail(
                        &list,
                        &registry,
                        &mut buf,
                        &mut toggle_btn,
                        &mut update_btn,
                        &mut git_btn,
                        &mut remove_btn,
                        &mut open_btn,
                        git_busy,
                    );
                    win.redraw();
                }
                Msg::Close => {
                    win.hide();
                }
            }
        }
    }

    app::delete_widget(win);
    changed
}

fn backend_display_name(backend: &str) -> &str {
    match backend {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "gemini" => "Gemini CLI",
        other => other,
    }
}

fn checked_dirs_message(backend_filter: Option<&str>) -> String {
    let dirs = match backend_filter {
        Some("claude") => "  • ~/.claude/plugins/synced\n  • ~/.claude/plugins/cache\n  • ~/.claude/{skills,commands,agents}",
        Some("gemini") => "  • ~/.gemini/extensions",
        Some("antigravity") => "  • ~/.gemini/antigravity/plugins\n  • ~/.gemini/antigravity/skills",
        Some("codex") => "  • ~/.codex/plugins\n  • ~/.codex/skills",
        _ => "  • ~/.claude/plugins (and ~/.claude/{skills,commands,agents})\n  • ~/.gemini/extensions\n  • ~/.gemini/antigravity/plugins (and skills)\n  • ~/.codex/plugins (and ~/.codex/skills)",
    };
    format!(
        "No importable plugins, skills, or extensions were found.\n\n\
         Checked directories:\n{dirs}\n\n\
         You can also add any local plugin folder via \"Add folder…\" in Agent → Plugins…"
    )
}

/// Modal dialog for scanning and importing plugins/skills/extensions from external backends.
/// Returns `true` if at least one plugin was imported.
pub fn import_dialog(cfg: &mut Value, backend_filter: Option<&str>) -> bool {
    let theme = Theme::from_config(cfg);
    let title = match backend_filter {
        Some(b) => format!("Import {} plugins", backend_display_name(b)),
        None => "Import plugins".to_string(),
    };
    let mut win = Window::new(0, 0, 680, 460, None).center_screen();
    win.set_label(&esc(&title));
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let dest_disp = shorten_home(&plugins::user_plugins_dir());
    let mut hint = Frame::new(14, 10, 652, 22, None);
    hint.set_label(&esc(&format!(
        "Copy selected plugins, skills, or extensions into {dest_disp}."
    )));
    hint.set_align(Align::Left | Align::Inside | Align::Clip);
    hint.set_label_size(12);
    hint.set_label_color(theme.color("dim"));

    let candidates: Vec<ImportCandidate> = plugins::scan_importable(backend_filter);

    let mut scroll = Scroll::new(14, 38, 652, 366, None);
    scroll.set_frame(FrameType::ThinDownBox);
    scroll.set_color(theme.color("panel"));

    let mut checkboxes: Vec<CheckButton> = Vec::with_capacity(candidates.len());
    if candidates.is_empty() {
        let mut empty = Frame::new(26, 52, 624, 240, None);
        empty.set_label(&esc(&checked_dirs_message(backend_filter)));
        empty.set_align(Align::Left | Align::Top | Align::Inside | Align::Wrap);
        empty.set_label_size(13);
        empty.set_label_color(theme.color("dim"));
    } else {
        for (idx, cand) in candidates.iter().enumerate() {
            let y = 46 + idx as i32 * 52;
            let ver = if cand.version.trim().is_empty() {
                String::new()
            } else {
                format!(" ({})", cand.version.trim())
            };
            let installed_hint = if cand.already_installed {
                "  (already installed)"
            } else {
                ""
            };
            let label = format!("[{}] {}{}{}", cand.backend, cand.name, ver, installed_hint);

            let mut cb = CheckButton::new(22, y, 620, 24, None);
            cb.set_label(&esc(&label));
            cb.set_label_size(13);
            cb.set_label_color(if cand.already_installed {
                theme.color("dim")
            } else {
                theme.color("text")
            });
            cb.set_value(!cand.already_installed);
            checkboxes.push(cb);

            let src_short = shorten_home(&cand.source_path);
            let sub_text = if cand.summary.trim().is_empty() {
                src_short
            } else {
                format!("{}  ·  {}", cand.summary.trim(), src_short)
            };
            let mut sub = Frame::new(44, y + 23, 598, 20, None);
            sub.set_label(&esc(&sub_text));
            sub.set_align(Align::Left | Align::Inside | Align::Clip);
            sub.set_label_size(11);
            sub.set_label_color(theme.color("dim"));
        }
    }
    scroll.end();

    #[derive(Clone, Copy)]
    enum Msg {
        SelectAll,
        Import,
        Close,
    }
    let (tx, rx) = modal::channel::<Msg>();

    let mut select_all_btn = Button::new(14, 416, 104, 30, "Select all");
    let mut import_btn = Button::new(426, 416, 134, 30, "Import selected");
    let mut close_btn = Button::new(570, 416, 96, 30, "Close");
    paint::button(&mut select_all_btn, &theme, false);
    paint::button(&mut import_btn, &theme, true);
    paint::button(&mut close_btn, &theme, false);

    if candidates.is_empty() {
        select_all_btn.deactivate();
        import_btn.deactivate();
    }
    select_all_btn.emit_to(&tx, Msg::SelectAll);
    import_btn.emit_to(&tx, Msg::Import);
    close_btn.emit_to(&tx, Msg::Close);

    win.end();
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    let mut imported = false;
    win.show();
    while win.shown() {
        app::wait_for(0.05).ok();
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::SelectAll => {
                    let all_checked = checkboxes.iter().all(|cb| cb.value());
                    for cb in &mut checkboxes {
                        cb.set_value(!all_checked);
                    }
                    win.redraw();
                }
                Msg::Import => {
                    let selected: Vec<&ImportCandidate> = candidates
                        .iter()
                        .zip(checkboxes.iter())
                        .filter_map(|(c, cb)| if cb.value() { Some(c) } else { None })
                        .collect();
                    if selected.is_empty() {
                        dialog::alert_default("Select at least one plugin to import.");
                        continue;
                    }
                    let mut ok_count = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    for cand in selected {
                        match plugins::import_candidate(cand) {
                            Ok(dest) => {
                                let plugin_id = dest
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| cand.name.clone());
                                plugins::set_plugin_enabled(cfg, &plugin_id, true);
                                ok_count += 1;
                            }
                            Err(e) => {
                                errors.push(format!("{}: {e}", cand.name));
                            }
                        }
                    }

                    let mut summary = format!(
                        "Imported {ok_count} plugin{}.",
                        if ok_count == 1 { "" } else { "s" }
                    );
                    if !errors.is_empty() {
                        summary.push_str("\n\nErrors:\n");
                        for err in &errors {
                            summary.push_str(&format!("• {err}\n"));
                        }
                    }
                    if ok_count == 0 && !errors.is_empty() {
                        dialog::alert_default(&theme::safe_dialog_text(&summary));
                    } else {
                        dialog::message_default(&theme::safe_dialog_text(&summary));
                    }

                    if ok_count > 0 {
                        imported = true;
                        win.hide();
                    }
                }
                Msg::Close => {
                    win.hide();
                }
            }
        }
    }

    app::delete_widget(win);
    imported
}

/// Prompts the user to trust project-local plugin hooks in `cwd`.
/// If trusted, records `cwd` via `plugins::trust_project` and returns `true`.
pub fn prompt_trust_project(cwd: &str, cfg: &mut Value) -> bool {
    let msg = theme::safe_dialog_text(&format!(
        "Project-local plugin hooks were found in:\n{cwd}\n\n\
         Plugin hooks can execute shell commands automatically during your session. \
         Do you trust this repository to run its plugin hooks?"
    ));
    if dialog::choice2_default(&msg, "Don't trust", "Trust project", "") == Some(1) {
        plugins::trust_project(cfg, cwd);
        true
    } else {
        false
    }
}
