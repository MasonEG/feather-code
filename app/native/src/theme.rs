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
    for line in include_str!("../../ui/themes.js").lines() {
        if let Some((id, quoted)) = line.split_once(": ") {
            if let Ok(text) = serde_json::from_str::<String>(quoted.trim_end_matches(',')) {
                builtins.insert(id.trim_matches('"').to_owned(), parse(&text));
            }
        }
    }
    let mut parts = include_str!("../../ui/themes-extra.js").split('`');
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
    match hex.len() {
        3 => Some(Color::from_rgb(
            (n >> 8) as u8 * 17,
            ((n >> 4) & 15) as u8 * 17,
            (n & 15) as u8 * 17,
        )),
        6 => Some(Color::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)),
        _ => None,
    }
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
    let mut win = Window::new(0, 0, 734, 496, "Settings").center_screen();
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
    let mut enabled = CheckButton::new(384, 318, 330, 28, "Use configured MCP servers for Claude");
    enabled.set_label_size(13);
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));
    let mut strict = CheckButton::new(384, 354, 330, 28, "Use only these MCP servers");
    strict.set_label_size(13);
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let mut cancel = Button::new(512, 450, 96, 30, "Cancel");
    let mut save = Button::new(618, 450, 96, 30, "Save");
    let theme = Theme::from_config(cfg);
    crate::paint::button(&mut save, &theme, true);
    crate::paint::button(&mut cancel, &theme, false);
    win.end();
    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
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
    accepted.get()
}
