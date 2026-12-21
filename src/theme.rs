//! Share the existing .theme format and settings with the web frontend.
use fltk::{
    app,
    button::{Button, CheckButton},
    enums::{Color, Font, FrameType},
    frame::Frame,
    input::Input,
    menu::Choice,
    prelude::*,
    window::Window,
};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::PathBuf};

type Palette = BTreeMap<String, String>;

fn parse(text: &str) -> Palette {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

fn catalog() -> BTreeMap<String, Palette> {
    let mut builtins = BTreeMap::new();
    // The generated file stores one JSON-escaped theme per line. The extra
    // themes are multiline template strings. Neither requires a JS runtime.
    for line in include_str!("../assets/themes.js").lines() {
        if let Some((id, quoted)) = line.split_once(": ") {
            if let Ok(text) = serde_json::from_str::<String>(quoted.trim_end_matches(',')) {
                builtins.insert(id.trim_matches('"').to_owned(), parse(&text));
            }
        }
    }
    let mut parts = include_str!("../assets/themes-extra.js").split('`');
    while let (Some(prefix), Some(text)) = (parts.next(), parts.next()) {
        if let Some(id) = prefix.lines().last().and_then(|s| s.split('"').nth(1)) {
            builtins.insert(id.to_owned(), parse(text));
        }
    }
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::backends::home().join(".config"));
    let mut user = BTreeMap::new();
    for dir in ["feather-fm/themes", "feather-code/themes"] {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        for file in entries.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "theme") || !path.is_file() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let values = parse(&text);
            let mut base = values
                .get("inherit")
                .and_then(|key| builtins.get(key))
                .unwrap_or(&builtins["blender-dark"])
                .clone();
            base.insert("name".into(), id.to_owned());
            base.extend(values);
            user.insert(id.to_owned(), base);
        }
    }
    builtins.extend(user);
    builtins
}

pub fn system_dark() -> bool {
    if let Ok(theme) = std::env::var("GTK_THEME") {
        return theme.to_ascii_lowercase().contains("dark");
    }
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .map(|out| !String::from_utf8_lossy(&out.stdout).contains("prefer-light"))
        .unwrap_or(true)
}

fn rgb(value: &str) -> Option<Color> {
    let hex = value.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    let (r, g, b) = match hex.len() {
        3 => (
            ((n >> 8) & 15) as u8 * 17,
            ((n >> 4) & 15) as u8 * 17,
            (n & 15) as u8 * 17,
        ),
        6 => (
            ((n >> 16) & 255) as u8,
            ((n >> 8) & 255) as u8,
            (n & 255) as u8,
        ),
        _ => return None,
    };
    // FLTK encodes Color::from_rgb(0, 0, 0) as 0 (FL_FOREGROUND_COLOR), which
    // causes #000000 backgrounds to paint in the theme's foreground color.
    if (r, g, b) == (0, 0, 0) {
        Some(Color::from_rgb(1, 1, 1))
    } else {
        Some(Color::from_rgb(r, g, b))
    }
}

/// Wraps and bounds text for FLTK's built-in alert/choice dialogs so an unwrapped
/// multi-kilobyte line can never create an oversized Wayland surface or interpret `%`
/// as a printf format specifier.
pub fn safe_dialog_text(s: &str) -> String {
    const MAX_LINE: usize = 76;
    const MAX_LINES: usize = 14;
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;
    'outer: for raw in s.lines() {
        let mut cur = String::new();
        let mut len = 0usize;
        for ch in raw.chars() {
            if len >= MAX_LINE {
                lines.push(std::mem::take(&mut cur));
                len = 0;
                if lines.len() >= MAX_LINES {
                    truncated = true;
                    break 'outer;
                }
            }
            cur.push(ch);
            len += 1;
        }
        lines.push(cur);
        if lines.len() >= MAX_LINES {
            truncated = true;
            break;
        }
    }
    if truncated {
        if let Some(last) = lines.last_mut() {
            last.push('…');
        }
    }
    lines.join("\n").replace('%', "%%")
}

/// Bounded, themed, scrollable permission prompt window. Prevents huge tool inputs
/// (such as full file writes) from creating giant unwrapped FLTK alert surfaces.
pub fn permission_dialog(
    title: &str,
    tool: &str,
    reason: &str,
    input: &Value,
    theme: &Theme,
) -> &'static str {
    let mut win = Window::new(0, 0, 620, 390, "Permission required").center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(420, 260, 960, 720);
    win.set_color(theme.color("panel"));

    let header_text = format!(
        "{} requests {}",
        title.chars().take(60).collect::<String>(),
        tool.chars().take(60).collect::<String>()
    );
    let mut header = Frame::new(16, 12, 588, 24, "");
    header.set_label(&header_text.replace('@', "@@"));
    header.set_label_font(Font::HelveticaBold);
    header.set_label_size(theme.size);
    header.set_label_color(theme.color("heading"));
    header.set_align(fltk::enums::Align::Inside | fltk::enums::Align::Left | fltk::enums::Align::Clip);

    let mut body_y = 40;
    if !reason.trim().is_empty() {
        let mut sub = Frame::new(16, 38, 588, 22, "");
        let r_txt: String = reason.trim().chars().take(120).collect();
        sub.set_label(&r_txt.replace('@', "@@"));
        sub.set_label_size(theme.size - 1);
        sub.set_label_color(theme.color("dim"));
        sub.set_align(fltk::enums::Align::Inside | fltk::enums::Align::Left | fltk::enums::Align::Clip);
        body_y = 64;
    }

    let mut buf = fltk::text::TextBuffer::default();
    let pretty = if input.is_null() {
        String::new()
    } else if let Some(s) = input.as_str() {
        s.to_owned()
    } else {
        serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string())
    };
    const MAX_PREVIEW: usize = 16 * 1024;
    if pretty.len() > MAX_PREVIEW {
        let mut cut = MAX_PREVIEW;
        while !pretty.is_char_boundary(cut) {
            cut -= 1;
        }
        buf.set_text(&format!(
            "{}\n\n… ({} bytes omitted) …",
            &pretty[..cut],
            pretty.len() - cut
        ));
    } else {
        buf.set_text(&pretty);
    }

    let mut view = fltk::text::TextDisplay::new(16, body_y, 588, 332 - body_y, "");
    view.set_buffer(buf);
    view.wrap_mode(fltk::text::WrapMode::AtBounds, 0);
    view.set_frame(FrameType::ThinDownBox);
    view.set_color(theme.color("field"));
    view.set_text_color(theme.color("field_fg"));
    view.set_text_font(Font::Courier);
    view.set_text_size((theme.size - 1).max(11));
    view.set_scrollbar_size(12);
    win.resizable(&view);

    let mut deny = Button::new(266, 344, 100, 32, "Deny");
    let mut allow = Button::new(374, 344, 110, 32, "Allow once");
    let mut always = Button::new(492, 344, 112, 32, "Always allow");
    crate::paint::button(&mut deny, theme, false);
    crate::paint::button(&mut allow, theme, true);
    crate::paint::button(&mut always, theme, false);
    win.end();

    let decision = std::rc::Rc::new(std::cell::Cell::new("deny"));
    for (btn, val) in [
        (&mut deny, "deny"),
        (&mut allow, "allow"),
        (&mut always, "always"),
    ] {
        let d = decision.clone();
        btn.set_callback(move |b| {
            d.set(val);
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
    }
    win.show();
    while win.shown() {
        app::wait();
    }
    let result = decision.get();
    app::delete_widget(win);
    result
}

#[derive(Clone)]
pub struct Theme {
    pub size: i32,
    pub radius: i32,
    colors: BTreeMap<String, Color>,
    ui: String,
    mono: String,
}

impl Theme {
    pub fn from_config(cfg: &Value) -> Self {
        let dark = match cfg["appearance"].as_str() {
            Some("dark") => true,
            Some("light") => false,
            _ => system_dark(),
        };
        let (key, fallback) = if dark {
            ("theme_dark", "codex-dark")
        } else {
            ("theme_light", "blender-light")
        };
        let themes = catalog();
        let values = themes
            .get(cfg[key].as_str().unwrap_or(fallback))
            .unwrap_or(&themes[fallback]);
        let font = |key: &str, theme_key: &str, default: &str| {
            cfg[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| values.get(theme_key).map(String::as_str))
                .unwrap_or(default)
                .to_owned()
        };
        let mono = font("mono_font", "mono_font", "DejaVu Sans Mono");
        let ui = if values.get("mono").is_some_and(|v| v == "yes") {
            mono.clone()
        } else {
            font("ui_font", "font", "Inter, Noto Sans, DejaVu Sans")
        };
        Self {
            radius: values
                .get("radius")
                .and_then(|n| n.parse::<i32>().ok())
                .unwrap_or(3)
                .clamp(0, 6),
            size: cfg["font_size"].as_i64().unwrap_or(13).clamp(10, 20) as i32,
            colors: themes[fallback]
                .iter()
                .chain(values)
                .filter_map(|(key, val)| rgb(val).map(|c| (key.clone(), c)))
                .collect(),
            ui,
            mono,
        }
    }

    pub fn color(&self, key: &str) -> Color {
        self.colors.get(key).copied().unwrap_or(Color::Foreground)
    }

    pub fn apply(&self) {
        let (r, g, b) = self.color("panel").to_rgb();
        app::background(r, g, b);
        let (r, g, b) = self.color("field").to_rgb();
        app::background2(r, g, b);
        let (r, g, b) = self.color("text").to_rgb();
        app::foreground(r, g, b);
        let (r, g, b) = self.color("sel_bg").to_rgb();
        app::set_color(Color::Selection, r, g, b);
        // The Wayland/Cairo driver passes the family list and style to Pango.
        for (slot, family) in [(Font::Helvetica, &self.ui), (Font::Courier, &self.mono)] {
            if app::get_font(slot) != *family {
                Font::set_font(slot, family);
            }
        }
        app::set_font_size(self.size);
        crate::paint::install(self);
        app::redraw();
    }
}

/// Keep menu IDs separate from display names (including duplicate user theme names).
struct Selector {
    widget: Choice,
    ids: Vec<String>,
}

impl Selector {
    fn new(x: i32, y: i32, label: &'static str, entries: &[(&str, &str)], selected: &str) -> Self {
        let mut widget = Choice::new(x, y, 186, 28, label);
        widget.set_frame(FrameType::ThinUpBox);
        widget.set_label_size(13);
        widget.set_text_size(13);
        let mut ids = Vec::new();
        for &(id, name) in entries {
            let title = name.replace(['|', '/', '\\', '&', '@', '\0'], " ");
            widget.add_choice(&title);
            ids.push(id.to_owned());
        }
        widget.set_value(ids.iter().position(|id| id == selected).unwrap_or_default() as i32);
        Self { widget, ids }
    }

    fn selected(&self) -> Option<&str> {
        self.ids
            .get(self.widget.value() as usize)
            .map(String::as_str)
    }
}

pub fn settings(cfg: &mut Value) -> bool {
    let mut win = Window::new(0, 0, 734, 604, "Settings").center_screen();
    win.make_modal(true);
    for (x, title) in [(18, "Agents"), (384, "Appearance and sessions")] {
        let mut heading = Frame::new(x, 12, 320, 24, title);
        heading.set_label_font(Font::HelveticaBold);
        heading.set_label_size(15);
        heading.set_align(fltk::enums::Align::Inside | fltk::enums::Align::Left);
    }

    let mut inputs = Vec::new();
    let mut input = |x, y, key: &'static str, label: &'static str| {
        let mut field = Input::new(x, y, 186, 28, label);
        field.set_label_size(13);
        field.set_text_size(13);
        field.set_frame(FrameType::ThinDownBox);
        field.set_value(cfg[key].as_str().unwrap_or(""));
        inputs.push((key, field));
    };
    let mut selectors = Vec::new();
    let mut select = |x, y, key: &'static str, label, entries: &[(&str, &str)], fallback: &str| {
        let selected = cfg[key].as_str().unwrap_or(fallback);
        selectors.push((key, Selector::new(x, y, label, entries, selected)));
    };
    let left = 158;
    let right = 528;
    select(
        left,
        46,
        "backend",
        "New tabs use",
        &[
            ("claude", "Claude Code"),
            ("codex", "Codex"),
            ("antigravity", "Antigravity (agy)"),
            ("gemini", "Gemini CLI"),
            ("acp", "OpenClaw (ACP)"),
        ],
        "claude",
    );
    input(left, 82, "cwd", "Default folder");
    input(left, 118, "claude_path", "Claude program");
    input(left, 154, "claude_args", "Claude arguments");
    input(left, 190, "claude_model", "Claude model");
    select(
        left,
        226,
        "permission_mode",
        "Claude permissions",
        &[
            ("default", "Ask first"),
            ("acceptEdits", "Accept edits"),
            ("auto", "Auto"),
            ("plan", "Plan"),
            ("bypassPermissions", "Bypass"),
        ],
        "default",
    );
    input(left, 262, "codex_path", "Codex program");
    input(left, 298, "codex_args", "Codex arguments");
    input(left, 334, "codex_model", "Codex model");
    select(
        left,
        370,
        "sandbox",
        "Codex sandbox",
        &[
            ("read-only", "Read only"),
            ("workspace-write", "Workspace write"),
            ("danger-full-access", "Full access"),
        ],
        "workspace-write",
    );
    input(left, 406, "acp_command", "ACP command");
    input(left, 442, "gemini_path", "Gemini program");
    input(left, 478, "gemini_args", "Gemini arguments");
    input(left, 514, "gemini_model", "Gemini model");
    select(
        left,
        550,
        "gemini_mode",
        "Gemini approval",
        &[
            ("auto_edit", "Auto edit"),
            ("default", "Ask first"),
            ("yolo", "YOLO"),
            ("plan", "Plan"),
        ],
        "auto_edit",
    );

    select(
        right,
        46,
        "appearance",
        "Appearance",
        &[
            ("system", "Follow system"),
            ("dark", "Dark"),
            ("light", "Light"),
        ],
        "system",
    );
    let themes = catalog();
    for (side, y, key, label, fallback) in [
        ("dark", 82, "theme_dark", "Dark theme", "codex-dark"),
        ("light", 118, "theme_light", "Light theme", "blender-light"),
    ] {
        let choices: Vec<_> = themes
            .iter()
            .filter(|(_, values)| values.get("appearance").is_some_and(|v| v == side))
            .map(|(id, values)| (id.as_str(), values.get("name").unwrap_or(id).as_str()))
            .collect();
        select(right, y, key, label, &choices, fallback);
    }
    let mut size = fltk::misc::Spinner::new(right, 154, 186, 28, "Text size (px)");
    size.set_label_size(13);
    size.set_range(10., 20.);
    size.set_value(cfg["font_size"].as_f64().unwrap_or(13.).clamp(10., 20.));
    input(right, 190, "ui_font", "Interface font");
    input(right, 226, "mono_font", "Code font");
    select(
        right,
        262,
        "restore_tabs",
        "On start",
        &[("yes", "Reopen tabs"), ("no", "New tab")],
        "yes",
    );
    select(
        right,
        298,
        "antigravity_mode",
        "Antigravity mode",
        &[
            ("default", "Ask first"),
            ("accept-edits", "Accept edits"),
            ("auto", "Auto"),
            ("plan", "Plan"),
        ],
        "default",
    );
    let mut enabled = CheckButton::new(384, 344, 330, 28, "Use configured MCP servers for Claude");
    enabled.set_label_size(13);
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));
    let mut strict = CheckButton::new(384, 378, 330, 28, "Use only these MCP servers");
    strict.set_label_size(13);
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));
    let mut mcp_btn = Button::new(384, 418, 162, 28, "MCP servers…");
    let mut conn_btn = Button::new(554, 418, 160, 28, "Connections…");

    let mut cancel = Button::new(512, 558, 96, 30, "Cancel");
    let mut save = Button::new(618, 558, 96, 30, "Save");
    let theme = Theme::from_config(cfg);
    crate::paint::button(&mut mcp_btn, &theme, false);
    crate::paint::button(&mut conn_btn, &theme, false);
    crate::paint::button(&mut save, &theme, true);
    crate::paint::button(&mut cancel, &theme, false);
    win.end();
    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    let open_mcp = std::rc::Rc::new(std::cell::Cell::new(false));
    let open_conn = std::rc::Rc::new(std::cell::Cell::new(false));
    let mcp_flag = open_mcp.clone();
    mcp_btn.set_callback(move |b| {
        mcp_flag.set(true);
        b.window().unwrap().hide();
    });
    let conn_flag = open_conn.clone();
    conn_btn.set_callback(move |b| {
        conn_flag.set(true);
        b.window().unwrap().hide();
    });
    let confirm = accepted.clone();
    save.set_callback(move |b| {
        confirm.set(true);
        b.window().unwrap().hide();
    });
    cancel.set_callback(|b| b.window().unwrap().hide());
    win.show();
    while win.shown() {
        app::wait();
    }
    if accepted.get() {
        for (key, field) in inputs {
            cfg[key] = Value::String(field.value().trim().to_owned());
        }
        for (key, selector) in selectors {
            if let Some(value) = selector.selected() {
                cfg[key] = Value::from(value);
            }
        }
        cfg["font_size"] = Value::from(size.value().clamp(10., 20.) as i32);
        cfg["mcp_enabled"] = Value::Bool(enabled.value());
        cfg["mcp_strict"] = Value::Bool(strict.value());
    }
    app::delete_widget(win);
    if open_mcp.get() {
        return mcp_settings(cfg);
    }
    if open_conn.get() {
        return crate::connections::dialog(cfg);
    }
    accepted.get()
}

/// Per-server MCP configuration dialog (enable/disable, share via mcp-share, or use native binary).
pub fn mcp_settings(cfg: &mut Value) -> bool {
    let theme = Theme::from_config(cfg);
    let scanned = crate::mcp::scan();
    let share_avail = crate::mcp::mcp_share_path().is_some();
    let saved = cfg["mcp"].as_object().cloned().unwrap_or_default();

    let mut names: Vec<String> = scanned
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    for k in saved.keys() {
        if !names.contains(k) {
            names.push(k.clone());
        }
    }
    names.sort();

    let mut win = Window::new(0, 0, 680, 460, "MCP servers").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let mut enabled = CheckButton::new(14, 12, 320, 26, "Use configured MCP servers for Claude");
    enabled.set_label_size(13);
    enabled.set_label_color(theme.color("text"));
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));

    let mut strict = CheckButton::new(344, 12, 320, 26, "Use only these MCP servers (--strict)");
    strict.set_label_size(13);
    strict.set_label_color(theme.color("text"));
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let mut hint = Frame::new(
        14,
        40,
        652,
        22,
        if share_avail {
            "Shared runs one copy behind mcp-share across sessions. Native swaps in a Rust replacement."
        } else {
            "mcp-share not found in PATH or mcp/mcp-share/target/release: sharing is disabled."
        },
    );
    hint.set_align(fltk::enums::Align::Left | fltk::enums::Align::Inside);
    hint.set_label_size(12);
    hint.set_label_color(theme.color("dim"));

    let mut scroll = fltk::group::Scroll::new(14, 68, 652, 336, None);
    scroll.set_frame(FrameType::ThinDownBox);
    scroll.set_color(theme.color("panel"));

    struct ServerRow {
        name: String,
        config: Value,
        en: CheckButton,
        shared: Option<CheckButton>,
        native: Option<CheckButton>,
    }
    let mut rows = Vec::new();
    if names.is_empty() {
        let mut empty = Frame::new(
            24,
            84,
            620,
            28,
            "No MCP servers found in ~/.claude.json or ~/.claude/plugins.",
        );
        empty.set_align(fltk::enums::Align::Left | fltk::enums::Align::Inside);
        empty.set_label_color(theme.color("dim"));
        empty.set_label_size(13);
    } else {
        for (idx, name) in names.iter().enumerate() {
            let y = 76 + idx as i32 * 34;
            let info = scanned.get(name);
            let prev = saved.get(name);
            let config = info
                .and_then(|v| v.get("config"))
                .or_else(|| prev.and_then(|v| v.get("config")))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            let local = info
                .and_then(|v| v["local"].as_bool())
                .unwrap_or_else(|| config.get("command").is_some() && config.get("url").is_none());
            let has_native = info.and_then(|v| v["native"].as_str()).is_some();
            let source = info
                .and_then(|v| v["source"].as_str())
                .unwrap_or("saved");

            let mut en = CheckButton::new(22, y, 220, 26, None);
            en.set_label(&name.replace('@', "@@"));
            en.set_label_size(13);
            en.set_label_color(theme.color("text"));
            en.set_value(
                prev.and_then(|v| v["enabled"].as_bool())
                    .unwrap_or(true),
            );

            let mut src = Frame::new(248, y, 180, 26, None);
            src.set_label(&source.replace('@', "@@"));
            src.set_align(fltk::enums::Align::Left | fltk::enums::Align::Inside | fltk::enums::Align::Clip);
            src.set_label_size(12);
            src.set_label_color(theme.color("dim"));

            let shared = if local {
                let mut cb = CheckButton::new(436, y, 96, 26, "Shared");
                cb.set_label_size(12);
                cb.set_label_color(theme.color("text"));
                cb.set_value(
                    prev.and_then(|v| v["shared"].as_bool())
                        .unwrap_or(share_avail),
                );
                if !share_avail {
                    cb.deactivate();
                }
                Some(cb)
            } else {
                let mut rem = Frame::new(436, y, 96, 26, "remote");
                rem.set_align(fltk::enums::Align::Left | fltk::enums::Align::Inside);
                rem.set_label_size(12);
                rem.set_label_color(theme.color("dim"));
                None
            };

            let native = if has_native {
                let mut cb = CheckButton::new(540, y, 100, 26, "Native");
                cb.set_label_size(12);
                cb.set_label_color(theme.color("text"));
                cb.set_value(prev.and_then(|v| v["native"].as_bool()).unwrap_or(true));
                Some(cb)
            } else {
                None
            };

            rows.push(ServerRow {
                name: name.clone(),
                config,
                en,
                shared,
                native,
            });
        }
    }
    scroll.end();

    let mut cancel = Button::new(464, 416, 96, 30, "Cancel");
    let mut save = Button::new(570, 416, 96, 30, "Save");
    crate::paint::button(&mut cancel, &theme, false);
    crate::paint::button(&mut save, &theme, true);
    win.end();

    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    let confirm = accepted.clone();
    save.set_callback(move |b| {
        confirm.set(true);
        b.window().unwrap().hide();
    });
    cancel.set_callback(|b| b.window().unwrap().hide());
    win.set_callback(|w| w.hide());
    win.show();
    while win.shown() {
        app::wait();
    }
    if accepted.get() {
        cfg["mcp_enabled"] = Value::Bool(enabled.value());
        cfg["mcp_strict"] = Value::Bool(strict.value());
        let mut map = serde_json::Map::new();
        for row in rows {
            map.insert(
                row.name,
                serde_json::json!({
                    "enabled": row.en.value(),
                    "shared": row.shared.as_ref().is_some_and(|c| c.value()),
                    "native": row.native.as_ref().is_some_and(|c| c.value()),
                    "config": row.config,
                }),
            );
        }
        cfg["mcp"] = Value::Object(map);
    }
    app::delete_widget(win);
    accepted.get()
}
