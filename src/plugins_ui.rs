//! Plugins Manager FLTK dialog, external backend plugin importer UI,
//! and project trust prompt.

use crate::modal::{self, EmitTo};
use crate::paint;
use crate::platform::RealPath;
use crate::plugins::{
    self, ImportCandidate, Plugin, PluginRegistry, PluginScope, PluginUpdate, StagedPlugin,
};
use crate::theme::Theme;
use crate::util::shorten_home;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    enums::{Align, Event, Font, Key},
    frame::Frame,
    group::Scroll,
    input::Input,
    prelude::*,
    text::{TextBuffer, TextDisplay, WrapMode},
};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

fn format_list_row(p: &Plugin) -> String {
    let marker = if p.enabled && !p.untrusted {
        "●"
    } else {
        "○"
    };
    let name = if p.manifest.name.trim().is_empty() {
        p.id.as_str()
    } else {
        p.manifest.name.trim()
    };
    let ver = p.manifest.version.trim();
    let scope = if p.untrusted {
        "project, untrusted"
    } else {
        p.scope.as_str()
    };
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
        match (p.enabled, p.untrusted) {
            (false, _) => "Disabled",
            (true, true) => "Not used until you trust this project",
            (true, false) => "Enabled",
        }
    ));
    if p.scope == PluginScope::Builtin {
        out.push_str("Comes with feather-code\n");
    } else {
        out.push_str(&format!("Path: {}\n", shorten_home(&p.root)));
    }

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
            let note = if !s.user_invocable {
                " [model-only]"
            } else {
                ""
            };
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
            let runs = h
                .hooks
                .iter()
                .any(|c| crate::hooks::is_supported(&h.event, &c.kind));
            let unit = if runs {
                unit.to_string()
            } else {
                format!("{unit} (never runs: not supported)")
            };
            if h.matcher.trim().is_empty() {
                out.push_str(&format!("  {} — {n} {unit}\n", h.event));
            } else {
                out.push_str(&format!(
                    "  {} ({}) — {n} {unit}\n",
                    h.event,
                    h.matcher.trim()
                ));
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
         \"Import…\" to copy plugins and skills from Claude Code, Antigravity, \
         or Codex, or \"Import folder…\" to auto-detect and import from any folder."
    )
}

/// Window size that grows with the font, at least `min` and no larger than the screen allows.
fn window_size(theme: &Theme, per_size: (i32, i32), min: (i32, i32)) -> (i32, i32) {
    let (screen_w, screen_h) = paint::screen_size();
    (
        (theme.size * per_size.0).max(min.0).min(screen_w - 40),
        (theme.size * per_size.1).max(min.1).min(screen_h - 80),
    )
}

/// Height `text` takes when wrapped to `width` as a hint or caption of size `size`.
fn wrapped_height(text: &str, width: i32, size: i32) -> i32 {
    fltk::draw::set_font(Font::Helvetica, size);
    fltk::draw::wrap_measure(text, width - 6, true).1 + 6
}

fn button(x: i32, y: i32, w: i32, label: &str, primary: bool, theme: &Theme) -> Button {
    let mut b = Button::new(x, y, w, paint::row_height(theme), None);
    b.set_label(label);
    paint::button(&mut b, theme, primary);
    b
}

/// Shows what plugins or a project would run and asks for a decision. Closing the window or Escape means no.
fn review_dialog(
    theme: &Theme,
    title: &str,
    intro: &str,
    body: &str,
    accept: &str,
    reject: &str,
) -> bool {
    let (win_w, win_h) = window_size(theme, (40, 32), (680, 460));
    let row = paint::row_height(theme);
    let inner = win_w - 36;
    let intro = esc(intro);
    let intro_h = wrapped_height(&intro, inner, paint::control_size(theme)).min(win_h / 3);
    let mut win = paint::dialog(win_w, win_h, &esc(title), theme);

    let mut top = Frame::new(18, 18, inner, intro_h, None);
    top.set_label(&intro);
    paint::caption(&mut top, theme);
    top.set_align(Align::Left | Align::Top | Align::Inside | Align::Wrap | Align::Clip);

    let mut buf = TextBuffer::default();
    buf.set_text(body.trim_end());
    let view_y = 18 + intro_h + 8;
    let foot_y = win_h - 18 - row;
    let mut view = TextDisplay::new(18, view_y, inner, foot_y - 14 - view_y, None);
    view.set_buffer(buf);
    view.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut view, theme, true);

    let yes_w = paint::button_width(accept, theme, true, 120);
    let no_w = paint::button_width(reject, theme, false, 120);
    let yes_x = win_w - 18 - yes_w;
    let no_x = if accept.is_empty() {
        win_w - 18 - no_w
    } else {
        yes_x - 8 - no_w
    };
    let mut no = button(no_x, foot_y, no_w, reject, false, theme);
    let mut yes = button(yes_x, foot_y, yes_w, accept, true, theme);
    if accept.is_empty() {
        yes.hide();
    }
    win.end();

    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    let a = accepted.clone();
    yes.set_callback(move |b| {
        a.set(true);
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    no.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    win.set_callback(|w| w.hide());
    win.show();
    let _ = no.take_focus();
    while win.shown() {
        app::wait();
    }
    app::delete_widget(win);
    accepted.get()
}

fn confirm_plugin(theme: &Theme, verb: &str, id: &str, review: &str) -> bool {
    review_dialog(
        theme,
        &format!("{verb} plugin"),
        &format!("{verb} '{id}'? Its hooks and MCP servers run on this computer with your rights. Only continue if you trust where it comes from."),
        review,
        verb,
        "Cancel",
    )
}

/// Asks once per run and folder about the project's plugins, schemas and agents, if they are not trusted as they are
/// now. Until the user agrees, sessions work without them. Returns whether `cfg` changed and must be saved.
pub fn ask_project_trust(
    cwd: &str,
    cfg: &mut Value,
    declined: &mut std::collections::HashSet<String>,
) -> bool {
    // Content that was trusted before is asked about again even so.
    if declined.contains(cwd) && !crate::trust::lapsed(cfg, cwd) {
        return false;
    }
    let Some(pending) = crate::trust::pending(cwd, cfg) else {
        return false;
    };
    let theme = Theme::from_config(cfg);
    let later = "You can decide later in Menu → Plugins…";
    let agreed = match &pending.hash {
        Ok(_) => review_dialog(
            &theme,
            "Trust this project?",
            &format!(
                "{}\nThis project brings plugins, schemas or agents that are new or have changed. They can run \
                 commands and instruct the agent. Without trust, the session works without them. {later}",
                shorten_home(Path::new(cwd))
            ),
            &pending.text,
            "Trust project",
            "Don't trust",
        ),
        Err(e) => {
            review_dialog(
                &theme,
                "Project content not used",
                &format!(
                    "{}\nThis project's plugins, schemas and agents cannot be checked, so the session works without them: {e}",
                    shorten_home(Path::new(cwd))
                ),
                &pending.text,
                "",
                "Close",
            );
            false
        }
    };
    if let (true, Ok(hash)) = (agreed, &pending.hash) {
        crate::trust::trust_project(cfg, cwd, hash);
        return true;
    }
    declined.insert(cwd.to_string());
    crate::trust::decline(cwd, pending.hash.as_deref().unwrap_or_default());
    false
}

/// A result handed from a worker thread through a `Clone` message.
type Handed<T> = Arc<Mutex<Option<T>>>;

fn hand<T>(v: T) -> Handed<T> {
    Arc::new(Mutex::new(Some(v)))
}

fn take<T>(h: &Handed<T>) -> Option<T> {
    h.lock().unwrap().take()
}

fn prompt_git_url(theme: &Theme) -> Option<String> {
    let row = paint::row_height(theme);
    let win_w = (theme.size * 32).max(520);
    let inner = win_w - 36;
    let text = "Git repository URL (https://, ssh://, git@host:path, file://):";
    let text = esc(text);
    let text_h = wrapped_height(&text, inner, paint::control_size(theme));
    let win_h = 18 + text_h + 8 + row + 14 + row + 18;
    let mut win = paint::dialog(win_w, win_h, "Install Plugin from Git", theme);

    let mut lbl = Frame::new(18, 18, inner, text_h, None);
    lbl.set_label(&text);
    paint::caption(&mut lbl, theme);
    lbl.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);

    let mut inp = Input::new(18, 18 + text_h + 8, inner, row, None);
    paint::input(&mut inp, theme);

    let foot_y = win_h - 18 - row;
    let ok_w = paint::button_width("Install", theme, true, 96);
    let cancel_w = paint::button_width("Cancel", theme, false, 96);
    let ok_x = win_w - 18 - ok_w;
    let mut cancel_btn = button(
        ok_x - 8 - cancel_w,
        foot_y,
        cancel_w,
        "Cancel",
        false,
        theme,
    );
    let mut ok_btn = button(ok_x, foot_y, ok_w, "Install", true, theme);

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
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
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
    let (win_w, win_h) = window_size(&theme, (52, 34), (880, 540));
    let row = paint::row_height(&theme);
    let inner = win_w - 36;

    // Lay out the two bottom button rows first: the list and details fill what is left above them.
    // Top row: actions for the selected plugin.
    // Bottom row: add / import / reload on the left, Close (primary) on the right.
    let selected_labels = ["Enable", "Update", "Open folder", "Remove"];
    let global_labels = [
        "Add folder…",
        "Install Git…",
        "Import…",
        "Import folder…",
        "Reload",
    ];
    let width = |l: &str| paint::button_width(l, &theme, false, 68);

    let mut selected_spots = Vec::with_capacity(selected_labels.len());
    let (mut bx, mut line) = (0, 0);
    for (i, label) in selected_labels.into_iter().enumerate() {
        // The first button is relabelled with the selection.
        let w = if i == 0 {
            width("Disable").max(width("Trust…")).max(width(label))
        } else {
            width(label)
        };
        if bx > 0 && bx + w > inner {
            (bx, line) = (0, line + 1);
        }
        selected_spots.push((18 + bx, line, w));
        bx += w + 8;
    }

    let mut global_spots = Vec::with_capacity(global_labels.len());
    let (mut bx, mut line) = (0, line + 1);
    for label in global_labels {
        let w = width(label);
        if bx > 0 && bx + w > inner {
            (bx, line) = (0, line + 1);
        }
        global_spots.push((18 + bx, line, w));
        bx += w + 8;
    }
    let close_w = paint::button_width("Close", &theme, true, 80);
    if bx + close_w > inner {
        line += 1;
    }
    let foot_y = win_h - 18 - row;
    let line_y = |n: i32| foot_y - (line - n) * (row + 8);

    let mut win = paint::dialog(win_w, win_h, "Plugins", &theme);

    let user_dir_disp = shorten_home(&plugins::user_plugins_dir());
    let proj_dir_disp = shorten_home(&Path::new(cwd).join(".feather-code/plugins"));
    let hint_text = format!("User: {user_dir_disp}   ·   Project: {proj_dir_disp}");
    let hint_h = wrapped_height(&esc(&hint_text), inner, paint::hint_size(&theme));
    let mut hint = Frame::new(18, 18, inner, hint_h, None);
    hint.set_label(&esc(&hint_text));
    paint::hint(&mut hint, &theme);

    let top = 18 + hint_h + 8;
    let body_h = line_y(0) - 14 - top;
    let list_w = inner * 34 / 100;
    let mut list = HoldBrowser::new(18, top, list_w, body_h, None);
    paint::list_or(
        &mut list,
        &theme,
        "No plugins yet. Add a folder, install one from Git, or import those of an agent.",
    );

    let mut buf = TextBuffer::default();
    let mut detail = TextDisplay::new(18 + list_w + 8, top, inner - list_w - 8, body_h, None);
    detail.set_buffer(buf.clone());
    detail.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut detail, &theme, false);

    #[derive(Clone)]
    enum Msg {
        Select,
        Toggle,
        AddFolder,
        InstallGit,
        GitInstallDone(Handed<Result<StagedPlugin, String>>),
        UpdatePlugin,
        GitUpdateDone {
            id: String,
            res: Handed<Result<Option<PluginUpdate>, String>>,
        },
        Import,
        ImportFolder,
        Remove,
        OpenFolder,
        Reload,
        Close,
    }
    let (tx, rx) = modal::channel::<Msg>();
    list.emit_to(&tx, Msg::Select);

    let mut sel_buttons = selected_labels
        .into_iter()
        .zip(selected_spots)
        .map(|(label, (x, n, w))| button(x, line_y(n), w, label, false, &theme));
    let mut next_sel = || sel_buttons.next().expect("one button per selected label");
    let mut toggle_btn = next_sel();
    let mut update_btn = next_sel();
    let mut open_btn = next_sel();
    let mut remove_btn = next_sel();

    let mut glob_buttons = global_labels
        .into_iter()
        .zip(global_spots)
        .map(|(label, (x, n, w))| button(x, line_y(n), w, label, false, &theme));
    let mut next_glob = || glob_buttons.next().expect("one button per global label");
    let mut add_btn = next_glob();
    let mut git_btn = next_glob();
    let mut import_btn = next_glob();
    let mut import_folder_btn = next_glob();
    let mut reload_btn = next_glob();
    let mut close_btn = button(win_w - 18 - close_w, foot_y, close_w, "Close", true, &theme);

    toggle_btn.emit_to(&tx, Msg::Toggle);
    update_btn.emit_to(&tx, Msg::UpdatePlugin);
    open_btn.emit_to(&tx, Msg::OpenFolder);
    remove_btn.emit_to(&tx, Msg::Remove);
    add_btn.emit_to(&tx, Msg::AddFolder);
    git_btn.emit_to(&tx, Msg::InstallGit);
    import_btn.emit_to(&tx, Msg::Import);
    import_folder_btn.emit_to(&tx, Msg::ImportFolder);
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
            toggle_btn.set_label(match (p.enabled, p.untrusted) {
                (true, true) => "Trust…",
                (true, false) => "Disable",
                (false, _) => "Enable",
            });
            toggle_btn.activate();
            if p.scope == PluginScope::Builtin {
                remove_btn.deactivate();
                open_btn.deactivate();
            } else {
                remove_btn.activate();
                open_btn.activate();
            }
            let can_update = !busy && p.scope == PluginScope::User && p.root.join(".git").exists();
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
                        if registry.plugins[idx].untrusted && !next_enabled {
                            if !ask_project_trust(cwd, cfg, &mut Default::default()) {
                                continue;
                            }
                        } else {
                            plugins::set_plugin_enabled(cfg, &id, next_enabled);
                        }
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
                    if let Some(p) = crate::file_dialog::pick_folder("Select plugin folder", None) {
                        if !p.join(".feather-code").join("plugin.json").is_file() {
                            crate::prompt::alert(&format!(
                                "Selected folder is not a feather-code plugin:\n{}\n\n\
                                 Missing .feather-code/plugin.json.",
                                p.display()
                            ));
                        } else {
                            match plugins::load_plugin(&p, PluginScope::Custom, true) {
                                Ok(new) => {
                                    let review = crate::trust::describe_plugin(&new);
                                    if !confirm_plugin(&theme, "Add", &new.id, &review) {
                                        continue;
                                    }
                                }
                                Err(e) => {
                                    crate::prompt::alert(&e);
                                    continue;
                                }
                            }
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
                                    crate::prompt::alert(&e);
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
                            crate::prompt::alert(&e);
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
                            let res = plugins::stage_plugin_from_git(&url, &dest_dir);
                            bg_tx.send(Msg::GitInstallDone(hand(res)));
                            app::awake();
                        });
                    }
                }
                Msg::GitInstallDone(res) => {
                    git_busy = false;
                    hint.set_label(&esc(&hint_text));
                    let res = match take(&res) {
                        Some(Ok(staged)) => confirm_plugin(
                            &theme,
                            "Install",
                            &staged.plugin.id,
                            &staged.review_text(),
                        )
                        .then(|| staged.install()),
                        Some(Err(e)) => Some(Err(e)),
                        None => None,
                    };
                    let Some(res) = res else {
                        tx.send(Msg::Select);
                        continue;
                    };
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
                            crate::prompt::message(&format!(
                                "Installed plugin '{plugin_id}' from Git."
                            ));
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
                            crate::prompt::alert(&e);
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
                            crate::prompt::alert(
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
                            let res = plugins::fetch_plugin_update(&p.root, &allowed_base);
                            bg_tx.send(Msg::GitUpdateDone {
                                id: p.id,
                                res: hand(res),
                            });
                            app::awake();
                        });
                    }
                }
                Msg::GitUpdateDone { id, res } => {
                    git_busy = false;
                    hint.set_label(&esc(&hint_text));
                    let res = match take(&res) {
                        Some(Ok(Some(up))) => confirm_plugin(&theme, "Update", &id, &up.review)
                            .then(|| plugins::apply_plugin_update(&up)),
                        Some(Ok(None)) => Some(Ok("Already up to date.".to_string())),
                        Some(Err(e)) => Some(Err(e)),
                        None => None,
                    };
                    let Some(res) = res else {
                        tx.send(Msg::Select);
                        continue;
                    };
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
                            crate::prompt::message(&format!("{id}: {status_msg}"));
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
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::Import => {
                    let cur_id =
                        selected_idx(&list, &registry).map(|i| registry.plugins[i].id.clone());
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
                Msg::ImportFolder => {
                    if let Some(dir) = crate::file_dialog::pick_folder(
                        "Choose folder to import plugins from",
                        Some(Path::new(cwd)),
                    ) {
                        let candidates = plugins::scan_importable_from_folder(&dir);
                        if candidates.is_empty() {
                            crate::prompt::alert(&format!(
                                "No importable plugins, skills, or extensions were found in:\n{}\n\n\
                                 Auto-detected layouts:\n\
                                 • Claude Code plugins (.claude-plugin/plugin.json)\n\
                                 • Antigravity extensions (gemini-extension.json, antigravity/plugins, antigravity/skills)\n\
                                 • Codex plugins & skills (plugin.json, codex/plugins, codex/skills)\n\
                                 • feather-code plugins (.feather-code/plugin.json)\n\
                                 • Standalone skills (SKILL.md) and bundle folders (skills/, commands/, agents/, hooks/, .mcp.json, schemas/)",
                                shorten_home(&dir)
                            ));
                            continue;
                        }
                        let cur_id =
                            selected_idx(&list, &registry).map(|i| registry.plugins[i].id.clone());
                        let dest_disp = shorten_home(&plugins::user_plugins_dir());
                        let src_disp = shorten_home(&dir);
                        let subtitle = format!(
                            "Detected in {src_disp}. Copy selected plugins, skills, or extensions into {dest_disp}."
                        );
                        if import_candidates_dialog(
                            cfg,
                            "Import plugins from folder",
                            &subtitle,
                            candidates,
                            "",
                        ) {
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
                }
                Msg::Remove => {
                    if let Some(idx) = selected_idx(&list, &registry) {
                        let p = registry.plugins[idx].clone();
                        match p.scope {
                            PluginScope::Custom => {
                                if !plugins::remove_plugin_dir(cfg, &p.root.to_string_lossy()) {
                                    // Found in a folder that holds several plugins.
                                    let Some(dir) = plugins::registered_dir_of(cfg, &p.root) else {
                                        crate::prompt::alert(&format!(
                                            "'{}' is no longer in the list of plugin folders. Click Reload.",
                                            p.id
                                        ));
                                        continue;
                                    };
                                    let prompt = format!(
                                        "'{}' was found in this folder, which can hold more plugins:\n{dir}\n\n\
                                         Turn off only this plugin, or remove the folder with all its plugins from \
                                         the list? No files are deleted.",
                                        p.id
                                    );
                                    match crate::prompt::choose(
                                        &prompt,
                                        "Cancel",
                                        "Disable plugin",
                                        "Remove folder",
                                    ) {
                                        Some(1) => plugins::set_plugin_enabled(cfg, &p.id, false),
                                        Some(2) => {
                                            plugins::remove_plugin_dir(cfg, &dir);
                                        }
                                        _ => continue,
                                    }
                                }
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
                                let prompt = format!(
                                    "Remove user plugin '{}'?\n\nThis will delete the folder:\n{}",
                                    p.id,
                                    p.root.display()
                                );
                                if crate::prompt::confirm(&prompt, "Cancel", "Remove") {
                                    let user_dir = plugins::user_plugins_dir();
                                    let canon_user =
                                        user_dir.real_path().unwrap_or_else(|_| user_dir.clone());
                                    let canon_root =
                                        p.root.real_path().unwrap_or_else(|_| p.root.clone());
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
                                                crate::prompt::alert(&format!(
                                                    "Failed to remove plugin folder: {e}"
                                                ));
                                            }
                                        }
                                    } else {
                                        crate::prompt::alert(&format!(
                                            "Refusing to delete path outside {}:\n{}",
                                            canon_user.display(),
                                            canon_root.display()
                                        ));
                                    }
                                }
                            }
                            PluginScope::Builtin => {}
                            PluginScope::Project => {
                                crate::prompt::alert(&format!(
                                    "Project plugin '{}' lives in the repository:\n{}\n\n\
                                     Remove it from your repository files, or click Disable to turn it off.",
                                    p.id,
                                    p.root.display()
                                ));
                            }
                        }
                    }
                }
                Msg::OpenFolder => {
                    if let Some(idx) = selected_idx(&list, &registry) {
                        if let Err(e) = crate::sys::reveal(&registry.plugins[idx].root) {
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::Reload => {
                    let cur_id =
                        selected_idx(&list, &registry).map(|i| registry.plugins[i].id.clone());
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
        other => other,
    }
}

fn checked_dirs_message(backend_filter: Option<&str>) -> String {
    let dirs = match backend_filter {
        Some("claude") => "  • ~/.claude/plugins/synced\n  • ~/.claude/plugins/cache\n  • ~/.claude/{skills,commands,agents}",
        Some("antigravity") => "  • ~/.gemini/antigravity/plugins\n  • ~/.gemini/antigravity/skills",
        Some("codex") => "  • ~/.codex/plugins\n  • ~/.codex/skills",
        _ => "  • ~/.claude/plugins (and ~/.claude/{skills,commands,agents})\n  • ~/.gemini/antigravity/plugins (and skills)\n  • ~/.codex/plugins (and ~/.codex/skills)",
    };
    format!(
        "No importable plugins, skills, or extensions were found.\n\n\
         Checked directories:\n{dirs}\n\n\
         You can also add any local plugin folder via \"Add folder…\" in Menu → Plugins…"
    )
}

/// Modal dialog for scanning and importing plugins/skills/extensions from external backends.
/// Returns `true` if at least one plugin was imported.
pub fn import_dialog(cfg: &mut Value, backend_filter: Option<&str>) -> bool {
    let title = match backend_filter {
        Some(b) => format!("Import {} plugins", backend_display_name(b)),
        None => "Import plugins".to_string(),
    };
    let dest_disp = shorten_home(&plugins::user_plugins_dir());
    let subtitle = format!("Copy selected plugins, skills, or extensions into {dest_disp}.");
    let candidates = plugins::scan_importable(backend_filter);
    let empty_msg = checked_dirs_message(backend_filter);
    import_candidates_dialog(cfg, &title, &subtitle, candidates, &empty_msg)
}

fn import_candidates_dialog(
    cfg: &mut Value,
    title: &str,
    subtitle: &str,
    candidates: Vec<ImportCandidate>,
    empty_msg: &str,
) -> bool {
    let theme = Theme::from_config(cfg);
    let (win_w, win_h) = window_size(&theme, (40, 32), (680, 460));
    let row = paint::row_height(&theme);
    let inner = win_w - 36;
    let mut win = paint::dialog(win_w, win_h, &esc(title), &theme);

    let text = esc(subtitle);
    let hint_h = wrapped_height(&text, inner, paint::hint_size(&theme));
    let mut hint = Frame::new(18, 18, inner, hint_h, None);
    hint.set_label(&text);
    paint::hint(&mut hint, &theme);

    let top = 18 + hint_h + 8;
    let foot_y = win_h - 18 - row;
    let mut scroll = Scroll::new(18, top, inner, foot_y - 14 - top, None);
    paint::scroll(&mut scroll, &theme, true);
    let item_x = 18 + 5 + 8;
    let item_w = inner - 10 - 16 - paint::scrollbar_size(&theme);

    let mut checkboxes: Vec<CheckButton> = Vec::with_capacity(candidates.len());
    if candidates.is_empty() {
        let mut empty = Frame::new(item_x, top + 13, item_w, foot_y - top - 40, None);
        empty.set_label(&esc(empty_msg));
        paint::hint(&mut empty, &theme);
        empty.set_align(Align::Left | Align::Top | Align::Inside | Align::Wrap);
    } else {
        let sub_h = paint::hint_size(&theme) + 6;
        // Where a checkbox's own label starts.
        let indent = theme.size + 14;
        for (idx, cand) in candidates.iter().enumerate() {
            let y = top + 13 + idx as i32 * (row + sub_h + 8);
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

            let mut cb = CheckButton::new(item_x, y, item_w, row, None);
            cb.set_label(&esc(&label));
            paint::check(&mut cb, &theme);
            cb.set_value(!cand.already_installed);
            checkboxes.push(cb);

            let src_short = shorten_home(&cand.source_path);
            let sub_text = if cand.summary.trim().is_empty() {
                src_short
            } else {
                format!("{}  ·  {}", cand.summary.trim(), src_short)
            };
            let mut sub = Frame::new(item_x + indent, y + row, item_w - indent, sub_h, None);
            sub.set_label(&esc(&sub_text));
            sub.set_tooltip(&esc(&sub_text));
            paint::hint(&mut sub, &theme);
            sub.set_align(Align::Left | Align::Inside | Align::Clip);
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

    let sel_all_w = paint::button_width("Select all", &theme, false, 104);
    let close_w = paint::button_width("Close", &theme, false, 96);
    let imp_w = paint::button_width("Import selected", &theme, true, 134);
    let imp_x = win_w - 18 - imp_w;
    let mut select_all_btn = button(18, foot_y, sel_all_w, "Select all", false, &theme);
    let mut close_btn = button(imp_x - 8 - close_w, foot_y, close_w, "Close", false, &theme);
    let mut import_btn = button(imp_x, foot_y, imp_w, "Import selected", true, &theme);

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
                        crate::prompt::alert("Select at least one plugin to import.");
                        continue;
                    }
                    let mut ok_count = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    let mut staged = Vec::new();
                    for cand in selected {
                        match plugins::stage_candidate(cand, &plugins::user_plugins_dir()) {
                            Ok(s) => staged.push((cand, s)),
                            Err(e) => errors.push(format!("{}: {e}", cand.name)),
                        }
                    }
                    if !staged.is_empty() {
                        let review: Vec<String> =
                            staged.iter().map(|(_, s)| s.review_text()).collect();
                        let ids: Vec<&str> =
                            staged.iter().map(|(_, s)| s.plugin.id.as_str()).collect();
                        if !confirm_plugin(&theme, "Import", &ids.join("', '"), &review.join("\n"))
                        {
                            continue;
                        }
                    }
                    for (cand, s) in staged {
                        match s.install() {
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
                        crate::prompt::alert(&summary);
                    } else {
                        crate::prompt::message(&summary);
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
