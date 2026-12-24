//! Share the existing .theme format and settings with the web frontend.
use fltk::{
    app,
    button::{Button, CheckButton},
    enums::{Color, Font},
    frame::Frame,
    input::Input,
    menu::Choice,
    prelude::*,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

type Palette = BTreeMap<String, String>;

fn parse(text: &str) -> Palette {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

type Catalog = BTreeMap<String, Palette>;

thread_local! {
    static CATALOG: RefCell<Option<Rc<Catalog>>> = const { RefCell::new(None) };
}

fn catalog() -> Rc<Catalog> {
    CATALOG.with_borrow_mut(|c| c.get_or_insert_with(|| Rc::new(load_catalog())).clone())
}

/// Picks up edited theme files; done when Settings opens.
fn forget_catalog() {
    CATALOG.set(None);
}

fn load_catalog() -> Catalog {
    let mut builtins = BTreeMap::new();
    // The generated file stores one JSON-escaped theme per line. The extra
    // themes are multiline template strings. Neither requires a JS runtime.
    let generated = [
        include_str!("../assets/themes.js"),
        include_str!("../assets/themes-gpui.js"),
    ];
    for line in generated.iter().flat_map(|text| text.lines()) {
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

const MIN_FONT_SIZE: i32 = 10;
const MAX_FONT_SIZE: i32 = 20;
const MAX_CONTENT_FONT_SIZE: i32 = 24;
const DEFAULT_FONT_SIZE: i32 = 13;

pub fn clamp_font_size(size: i32) -> i32 {
    size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

pub fn clamp_content_font_size(size: i32) -> i32 {
    size.clamp(MIN_FONT_SIZE, MAX_CONTENT_FONT_SIZE)
}

pub fn default_font_size() -> i32 {
    DEFAULT_FONT_SIZE
}

pub fn font_size_from_config(cfg: &Value) -> i32 {
    cfg["ui_font_size"]
        .as_i64()
        .or_else(|| cfg["font_size"].as_i64())
        .map(|v| clamp_font_size(v as i32))
        .unwrap_or(DEFAULT_FONT_SIZE)
}

pub fn chat_font_size_from_config(cfg: &Value) -> i32 {
    cfg["chat_font_size"]
        .as_i64()
        .map(|v| clamp_content_font_size(v as i32))
        .unwrap_or_else(|| font_size_from_config(cfg))
}

pub fn mono_font_size_from_config(cfg: &Value) -> i32 {
    cfg["mono_font_size"]
        .as_i64()
        .map(|v| clamp_content_font_size(v as i32))
        .unwrap_or_else(|| font_size_from_config(cfg))
}

/// GNOME reports 'default' for its light style, so only 'prefer-dark' means dark.
/// Without a working `gsettings`, stay dark.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn scheme_is_dark(succeeded: bool, stdout: &[u8]) -> bool {
    !succeeded || String::from_utf8_lossy(stdout).contains("prefer-dark")
}

fn query_system_dark() -> bool {
    if let Ok(theme) = std::env::var("GTK_THEME") {
        return theme.to_ascii_lowercase().contains("dark");
    }
    #[cfg(any(windows, target_os = "macos"))]
    return crate::platform::desktop::system_dark();
    #[cfg(not(any(windows, target_os = "macos")))]
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .map(|out| scheme_is_dark(out.status.success(), &out.stdout))
        .unwrap_or(true)
}

pub fn system_dark() -> bool {
    // Saving settings asks several times in a row; a later desktop change still shows.
    thread_local! {
        static LAST: Cell<Option<(Instant, bool)>> = const { Cell::new(None) };
    }
    match LAST.get() {
        Some((at, dark)) if at.elapsed() < Duration::from_secs(5) => dark,
        _ => {
            let dark = query_system_dark();
            LAST.set(Some((Instant::now(), dark)));
            dark
        }
    }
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

/// Bounded, themed, scrollable permission prompt window. Prevents huge tool inputs
/// (such as full file writes) from creating giant unwrapped FLTK alert surfaces.
/// Returns the decision, or `None` when `withdrawn` says that nobody waits for it any more.
pub fn permission_dialog(
    title: &str,
    tool: &str,
    reason: &str,
    input: &Value,
    theme: &Theme,
    withdrawn: &dyn Fn() -> bool,
) -> Option<&'static str> {
    use crate::paint;
    const PAD: i32 = 18;
    let row = paint::row_height(theme);
    let line = theme.size + 10;
    let reason: String = reason.trim().chars().take(240).collect();
    let reason_h = if reason.is_empty() { 0 } else { line * 2 };
    let (win_w, inner) = (640, 640 - 2 * PAD);
    let view_y = PAD + line + reason_h + 8;
    let view_h = 260;
    let win_h = view_y + view_h + 16 + row + PAD;
    let mut win = paint::dialog(win_w, win_h, "Permission required", theme);
    win.make_resizable(true);
    win.size_range(420, 260, 1000, 800);

    let header_text = format!(
        "{} requests {}",
        title.chars().take(60).collect::<String>(),
        tool.chars().take(60).collect::<String>()
    );
    let mut header = Frame::new(PAD, PAD, inner, line, "");
    header.set_label(&crate::util::escape_label(&header_text));
    paint::heading(&mut header, theme);
    if !reason.is_empty() {
        let mut sub = Frame::new(PAD, PAD + line, inner, reason_h, "");
        sub.set_label(&crate::util::escape_label(&reason));
        paint::hint(&mut sub, theme);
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

    let mut styles = fltk::text::TextBuffer::default();
    styles.set_text(&crate::highlight::tool_input(tool, input, &buf.text()));
    let mut view = fltk::text::TextDisplay::new(PAD, view_y, inner, view_h, "");
    view.set_buffer(buf);
    view.wrap_mode(fltk::text::WrapMode::AtBounds, 0);
    paint::text_view(&mut view, theme, true);
    view.set_highlight_data_ext(styles, crate::transcript::style_table_on(theme, "field"));
    win.resizable(&view);

    let mut x = win_w - PAD;
    let mut add = |label: &str, primary: bool| {
        let w = paint::button_width(label, theme, primary, 92);
        x -= w;
        let mut b = Button::new(x, win_h - PAD - row, w, row, None);
        b.set_label(label);
        paint::button(&mut b, theme, primary);
        x -= 8;
        b
    };
    let mut allow = add("Allow once", true);
    let mut always = add("Always allow", false);
    let mut deny = add("Deny", false);
    win.end();
    win.handle(|w, ev| {
        if ev == fltk::enums::Event::KeyDown && app::event_key() == fltk::enums::Key::Escape {
            w.hide();
            return true;
        }
        false
    });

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
    // Every event of an agent wakes `wait`.
    while win.shown() && !withdrawn() {
        app::wait();
    }
    win.hide();
    let result = (!withdrawn()).then(|| decision.get());
    app::delete_widget(win);
    result
}

/// Corner radius of every control, card and field.
pub const RADIUS: i32 = 4;

thread_local! {
    static CURRENT: RefCell<Option<Theme>> = const { RefCell::new(None) };
}

fn luminance(c: Color) -> f64 {
    let (r, g, b) = c.to_rgb();
    let lin = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG contrast ratio of two colors.
pub fn contrast(a: Color, b: Color) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `a` with `weight` of 1, blending towards `b` as it falls to 0. Unlike FLTK's own average this
/// needs no color map, so it works before a window exists.
pub fn mix(a: Color, b: Color, weight: f64) -> Color {
    let ((r1, g1, b1), (r2, g2, b2)) = (a.to_rgb(), b.to_rgb());
    let m = |x: u8, y: u8| (x as f64 * weight + y as f64 * (1.0 - weight)).round() as u8;
    match (m(r1, r2), m(g1, g2), m(b1, b2)) {
        (0, 0, 0) => Color::from_rgb(1, 1, 1),
        (r, g, b) => Color::from_rgb(r, g, b),
    }
}

/// The syntax roles, the theme colors they come from and their lowest contrast on code blocks.
/// A theme can set `syn_<role>` to choose its own.
pub const SYNTAX: [(&str, &str, f64); 13] = [
    ("plain", "text", 4.5),
    ("keyword", "image", 4.5),
    ("string", "exec", 4.5),
    ("comment", "dim", 3.4),
    ("number", "archive", 4.5),
    ("function", "media", 4.5),
    ("type", "dir", 4.5),
    ("property", "link", 4.5),
    ("attribute", "doc", 4.5),
    ("punctuation", "dim", 4.0),
    ("bracket1", "dir", 4.0),
    ("bracket2", "image", 4.0),
    ("bracket3", "media", 4.0),
];

#[derive(Clone)]
pub struct Theme {
    pub dark: bool,
    pub size: i32,
    pub chat_size: i32,
    pub mono_size: i32,
    pub radius: i32,
    colors: BTreeMap<String, Color>,
    ui: String,
    chat: String,
    mono: String,
}

impl Theme {
    pub fn from_config(cfg: &Value) -> Self {
        let (key, fallback) = slot(is_dark(cfg));
        let themes = catalog();
        let values = themes
            .get(cfg[key].as_str().unwrap_or(fallback))
            .unwrap_or(&themes[fallback]);
        Self::build(cfg, values, &themes[fallback])
    }

    fn build(cfg: &Value, values: &Palette, fallback: &Palette) -> Self {
        // A theme only supplies colors. Shape, spacing and fonts are the same for every theme, so
        // the `radius`, `mono`, `caps`, `lines` and font keys of the shared format are not read.
        let font = |key: &str, default: &str| {
            cfg[key]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default)
                .to_owned()
        };
        let mono = font("mono_font", "DejaVu Sans Mono");
        let ui = font("ui_font", "Inter, Noto Sans, DejaVu Sans");
        let chat = font("chat_font", &ui);
        let mut colors: BTreeMap<String, Color> = fallback
            .iter()
            .chain(values)
            .filter_map(|(key, val)| rgb(val).map(|c| (key.clone(), c)))
            .collect();
        // Only some themes have a separate focus ring color.
        if !values.contains_key("ring") {
            if let Some(accent) = colors.get("accent").copied() {
                colors.insert("ring".into(), accent);
            }
        }
        Self {
            dark: values.get("appearance").is_none_or(|v| v != "light"),
            radius: RADIUS,
            size: font_size_from_config(cfg),
            chat_size: chat_font_size_from_config(cfg),
            mono_size: mono_font_size_from_config(cfg),
            colors,
            ui,
            chat,
            mono,
        }
    }

    pub fn color(&self, key: &str) -> Color {
        self.colors.get(key).copied().unwrap_or(Color::Foreground)
    }

    /// The color of one syntax role (see [`SYNTAX`]), moved towards the text color until it is
    /// readable on a code block.
    pub fn syntax(&self, role: &str) -> Color {
        let (_, key, least) = SYNTAX
            .into_iter()
            .find(|(name, ..)| *name == role)
            .unwrap_or(SYNTAX[0]);
        let own = self.colors.get(&format!("syn_{role}")).copied();
        let base = own.unwrap_or_else(|| self.color(key));
        let (back, text) = (self.color("row_alt"), self.color("text"));
        (0..=10)
            .map(|step| mix(base, text, 1.0 - step as f64 / 10.0))
            .find(|c| contrast(*c, back) >= least)
            .unwrap_or(text)
    }

    /// The theme in use, for dialogs opened where none is at hand.
    pub fn current() -> Self {
        CURRENT
            .with_borrow(Clone::clone)
            .unwrap_or_else(|| Self::from_config(&Value::Null))
    }

    pub fn apply(&self) {
        CURRENT.set(Some(self.clone()));
        let (r, g, b) = self.color("panel").to_rgb();
        app::background(r, g, b);
        let (r, g, b) = self.color("field").to_rgb();
        app::background2(r, g, b);
        let (r, g, b) = self.color("text").to_rgb();
        app::foreground(r, g, b);
        let (r, g, b) = self.color("sel_bg").to_rgb();
        app::set_color(Color::Selection, r, g, b);
        // The Wayland/Cairo driver passes the family list and style to Pango.
        // Bind three distinct font families:
        //   - Helvetica* = Interface (UI) font
        //   - Times*     = Chat font (transcript prose + composer input)
        //   - Courier*   = Code / Monospace font
        let ui = with_emoji_fallback(&self.ui, "sans-serif");
        let chat = with_emoji_fallback(&self.chat, "sans-serif");
        let mono = with_emoji_fallback(&self.mono, "monospace");
        for (slot, family) in [
            (Font::Helvetica, ui.clone()),
            (Font::HelveticaBold, format!("{ui} Bold")),
            (Font::HelveticaItalic, format!("{ui} Italic")),
            (Font::HelveticaBoldItalic, format!("{ui} Bold Italic")),
            (Font::Times, chat.clone()),
            (Font::TimesBold, format!("{chat} Bold")),
            (Font::TimesItalic, format!("{chat} Italic")),
            (Font::TimesBoldItalic, format!("{chat} Bold Italic")),
            (Font::Courier, mono.clone()),
            (Font::CourierBold, format!("{mono} Bold")),
            (Font::CourierItalic, format!("{mono} Italic")),
            (Font::CourierBoldItalic, format!("{mono} Bold Italic")),
        ] {
            #[cfg(any(windows, target_os = "macos"))]
            let family = crate::platform::desktop::font_name(&family);
            if app::get_font(slot) != family {
                Font::set_font(slot, &family);
            }
        }
        app::set_font_size(self.size);
        // Re-bind the active graphics font descriptor after Font::set_font clears cached
        // descriptors (avoids an upstream FLTK Cairo driver dangling-descriptor bug on theme switch).
        fltk::draw::set_font(Font::Helvetica, self.size);
        crate::paint::install(self);
        app::redraw();
    }
}

fn looks_like_emoji_family(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("emoji") || lower.contains("twemoji") || lower.contains("symbola")
}

/// Queries Fontconfig once per pattern for its resolved concrete font family name.
fn resolve_fc_family(pattern: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(pattern).cloned() {
        return hit;
    }
    let resolved = std::process::Command::new("fc-match")
        .args(["-f", "%{family}", pattern])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cache
        .lock()
        .unwrap()
        .insert(pattern.to_string(), resolved.clone());
    resolved
}

/// Pure helper that appends a concrete installed primary fallback (when needed) and a concrete
/// color emoji family to a Pango font family list without duplicating entries.
pub(crate) fn compose_font_chain(
    spec: &str,
    concrete_primary: Option<&str>,
    concrete_emoji: Option<&str>,
) -> String {
    let mut families: Vec<String> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let push_unique = |list: &mut Vec<String>, candidate: &str| {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return;
        }
        if !list.iter().any(|f| f.eq_ignore_ascii_case(trimmed)) {
            list.push(trimmed.to_string());
        }
    };
    if let Some(primary) = concrete_primary {
        push_unique(&mut families, primary);
    }
    // Only append a concrete emoji family when we know a concrete text family precedes it
    // (otherwise Fontconfig ranks an exact emoji family match ahead of generic aliases for digits).
    if let Some(emoji) = concrete_emoji.filter(|e| looks_like_emoji_family(e)) {
        if concrete_primary.is_some_and(|p| !looks_like_emoji_family(p)) {
            push_unique(&mut families, emoji);
        }
    }
    // Keep the family list within 110 bytes so appending " Bold Italic" never approaches
    // FLTK's internal 128-byte Fl_Fontdesc::fontname buffer.
    let mut joined = families.join(", ");
    if joined.len() > 110 {
        let mut compact = Vec::new();
        if let Some(primary) = concrete_primary {
            compact.push(primary.trim().to_string());
        } else if let Some(first) = families.first() {
            compact.push(first.clone());
        }
        if let Some(emoji) = concrete_emoji.filter(|e| looks_like_emoji_family(e)) {
            if !compact.iter().any(|f| f.eq_ignore_ascii_case(emoji.trim())) {
                compact.push(emoji.trim().to_string());
            }
        }
        joined = compact.join(", ");
    }
    joined
}

fn with_emoji_fallback(spec: &str, generic_fallback: &str) -> String {
    let primary = resolve_fc_family(spec)
        .filter(|f| !looks_like_emoji_family(f))
        .or_else(|| resolve_fc_family(generic_fallback).filter(|f| !looks_like_emoji_family(f)));
    let emoji = resolve_fc_family("emoji").filter(|f| looks_like_emoji_family(f));
    compose_font_chain(spec, primary.as_deref(), emoji.as_deref())
}

pub fn is_dark(cfg: &Value) -> bool {
    match cfg["appearance"].as_str() {
        Some("dark") => true,
        Some("light") => false,
        _ => system_dark(),
    }
}

/// The config key holding the theme for one appearance, and its default.
fn slot(dark: bool) -> (&'static str, &'static str) {
    if dark {
        ("theme_dark", "codex-dark")
    } else {
        ("theme_light", "blender-light")
    }
}

/// Every loaded theme, ready to list in the theme picker and preview without re-reading disk.
pub struct Gallery(Rc<Catalog>);

pub struct Listing {
    pub id: String,
    pub name: String,
    pub dark: bool,
    pub swatches: crate::palette::Swatches,
}

impl Gallery {
    pub fn load() -> Self {
        forget_catalog();
        Self(catalog())
    }

    /// The current appearance's themes first, each half sorted by name.
    pub fn list(&self, dark_first: bool) -> Vec<Listing> {
        let mut out: Vec<Listing> = self
            .0
            .iter()
            .map(|(id, values)| {
                let color = |key| {
                    values
                        .get(key)
                        .and_then(|v| rgb(v))
                        .unwrap_or(Color::Foreground)
                };
                Listing {
                    id: id.clone(),
                    name: values.get("name").unwrap_or(id).clone(),
                    dark: values.get("appearance").is_none_or(|v| v != "light"),
                    swatches: ["bg", "panel", "accent", "text"].map(color),
                }
            })
            .collect();
        out.sort_by_key(|l| (l.dark != dark_first, l.name.to_lowercase()));
        out
    }

    /// The id in effect for the configured appearance.
    pub fn current(&self, cfg: &Value) -> String {
        let (key, fallback) = slot(is_dark(cfg));
        cfg[key]
            .as_str()
            .filter(|id| self.0.contains_key(*id))
            .unwrap_or(fallback)
            .to_owned()
    }

    /// `cfg` with theme `id` chosen: it fills the slot matching its own appearance and switches
    /// to that appearance. "Follow system" is kept when the system already agrees.
    pub fn choose(&self, cfg: &Value, id: &str) -> Value {
        let mut out = cfg.clone();
        let Some(values) = self.0.get(id) else {
            return out;
        };
        let dark = values.get("appearance").is_none_or(|v| v != "light");
        out[slot(dark).0] = Value::from(id);
        if is_dark(cfg) != dark {
            out["appearance"] = Value::from(if dark { "dark" } else { "light" });
        }
        out
    }
}

/// One distinct menu label per entry. FLTK reads some characters as menu syntax and
/// `add` replaces an entry with the same name, which would shift every later one.
fn menu_titles(entries: &[(&str, &str)]) -> Vec<String> {
    let mut titles: Vec<String> = Vec::with_capacity(entries.len());
    for &(id, name) in entries {
        let clean = |s: &str| {
            s.replace(['|', '/', '\\', '&', '@', '\0'], " ")
                .trim_start_matches('_')
                .to_owned()
        };
        let mut base = clean(name);
        if base.is_empty() {
            base = clean(id);
        }
        let mut title = base.clone();
        let mut n = 1;
        while titles.contains(&title) {
            n += 1;
            title = format!("{base} ({n})");
        }
        titles.push(title);
    }
    titles
}

/// Keep menu IDs separate from display names (including duplicate user theme names).
struct Selector {
    widget: Choice,
    ids: Vec<String>,
}

impl Selector {
    fn new(x: i32, y: i32, label: &'static str, entries: &[(&str, &str)], selected: &str) -> Self {
        let mut widget = Choice::new(x, y, 186, 28, label);
        let mut ids = Vec::new();
        for (&(id, _), title) in entries.iter().zip(menu_titles(entries)) {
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

pub const DEFAULT_COMPOSER_MAX_WIDTH_PCT: i32 = 60;
pub const MIN_COMPOSER_MAX_WIDTH_PCT: i32 = 35;
pub const MAX_COMPOSER_MAX_WIDTH_PCT: i32 = 100;

pub fn clamp_composer_max_width_pct(pct: i32) -> i32 {
    pct.clamp(MIN_COMPOSER_MAX_WIDTH_PCT, MAX_COMPOSER_MAX_WIDTH_PCT)
}

pub fn composer_max_width_pct_from_config(cfg: &Value) -> i32 {
    cfg["composer_max_width_pct"]
        .as_i64()
        .map(|v| clamp_composer_max_width_pct(v as i32))
        .unwrap_or(DEFAULT_COMPOSER_MAX_WIDTH_PCT)
}

/// Whether only Ctrl+Enter sends a message, so that Enter adds a line.
pub fn ctrl_enter_sends_from_config(cfg: &Value) -> bool {
    cfg["send_key"] == "ctrl_enter"
}

/// The Cancel and main button at the bottom right of a dialog.
fn footer(win_w: i32, y: i32, main: &str, theme: &Theme) -> (Button, Button) {
    use crate::paint;
    let h = paint::row_height(theme);
    let main_w = paint::button_width(main, theme, true, 96);
    let cancel_w = paint::button_width("Cancel", theme, false, 96);
    let x = win_w - 18 - main_w;
    let mut cancel = Button::new(x - 8 - cancel_w, y, cancel_w, h, "Cancel");
    let mut ok = Button::new(x, y, main_w, h, None);
    ok.set_label(main);
    paint::button(&mut cancel, theme, false);
    paint::button(&mut ok, theme, true);
    (cancel, ok)
}

pub fn settings(cfg: &mut Value, cwd: &str) -> bool {
    forget_catalog();
    let theme = Theme::from_config(cfg);
    use crate::paint;
    const PAD: i32 = 18;
    let lbl_sz = paint::control_size(&theme);
    let row_h = paint::row_height(&theme);
    let step_y = row_h + 8;
    let labels = [
        "Appearance",
        "Dark theme",
        "Light theme",
        "Interface font",
        "Chat font",
        "Code font",
        "Composer max width (%)",
        "Send messages with",
        "Default folder",
        "On start",
    ];
    let col = labels
        .iter()
        .map(|l| crate::paint::label_width(l, lbl_sz))
        .max()
        .unwrap_or(170)
        + PAD
        + 4;
    let field_w = 340;
    let win_w = col + field_w + PAD;
    let content_w = win_w - 2 * PAD;
    let size_spin_w = theme.size * 2 + 46;
    let font_input_w = field_w - size_spin_w - 8;

    let heading_y = PAD;
    let mut y = PAD + theme.size + 22;
    let y_appearance = y;
    y += step_y;
    let y_dark = y;
    y += step_y;
    let y_light = y;
    y += step_y + 4;
    let y_ui_font = y;
    y += step_y;
    let y_chat_font = y;
    y += step_y;
    let y_mono_font = y;
    y += step_y + 4;
    let y_comp_w = y;
    y += step_y;
    let y_send = y;
    y += step_y;
    let y_cwd = y;
    y += step_y;
    let y_restore = y;
    y += step_y + 8;
    let y_mcp_en = y;
    y += row_h + 4;
    let y_mcp_strict = y;
    y += row_h + 10;
    let y_quick_btns = y;
    y += row_h + 18;
    let y_footer = y;
    let win_h = y_footer + row_h + PAD;

    let mut win = paint::dialog(win_w, win_h, "Settings", &theme);

    let mut heading = Frame::new(
        PAD,
        heading_y,
        content_w,
        theme.size + 10,
        "Appearance, fonts and sessions",
    );
    paint::heading(&mut heading, &theme);

    let mut inputs = Vec::new();
    let mut make_input = |x, y, w, key: &'static str, label: &'static str, tip: Option<&str>| {
        let mut field = Input::new(x, y, w, row_h, label);
        paint::input(&mut field, &theme);
        field.set_value(cfg[key].as_str().unwrap_or(""));
        if let Some(t) = tip {
            field.set_tooltip(t);
        }
        inputs.push((key, field));
    };
    let make_spinner =
        |x, y, w, label: &str, min: f64, max: f64, step: f64, val: f64, tip: &str| {
            let mut sp = fltk::misc::Spinner::new(x, y, w, row_h, None);
            if !label.is_empty() {
                sp.set_label(label);
            }
            paint::spinner(&mut sp, &theme);
            sp.set_range(min, max);
            sp.set_step(step);
            sp.set_value(val);
            sp.set_tooltip(tip);
            sp
        };
    let mut selectors = Vec::new();
    let mut select = |x, y, key: &'static str, label, entries: &[(&str, &str)], fallback: &str| {
        let selected = cfg[key].as_str().unwrap_or(fallback);
        let mut s = Selector::new(x, y, label, entries, selected);
        s.widget.resize(x, y, field_w, row_h);
        paint::choice(&mut s.widget, &theme);
        selectors.push((key, s));
    };

    select(
        col,
        y_appearance,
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
        ("dark", y_dark, "theme_dark", "Dark theme", "codex-dark"),
        (
            "light",
            y_light,
            "theme_light",
            "Light theme",
            "blender-light",
        ),
    ] {
        let choices: Vec<_> = themes
            .iter()
            .filter(|(_, values)| values.get("appearance").is_some_and(|v| v == side))
            .map(|(id, values)| (id.as_str(), values.get("name").unwrap_or(id).as_str()))
            .collect();
        select(col, y, key, label, &choices, fallback);
    }

    // Paired Font Family + Font Size (px) rows
    make_input(
        col,
        y_ui_font,
        font_input_w,
        "ui_font",
        "Interface font",
        Some("System/UI chrome font family (blank = theme default)"),
    );
    let ui_size = make_spinner(
        col + font_input_w + 8,
        y_ui_font,
        size_spin_w,
        "",
        MIN_FONT_SIZE as f64,
        MAX_FONT_SIZE as f64,
        1.0,
        font_size_from_config(cfg) as f64,
        "Interface font size & UI scale in px (10–20; Ctrl+= / Ctrl+- / Ctrl+0)",
    );

    make_input(
        col,
        y_chat_font,
        font_input_w,
        "chat_font",
        "Chat font",
        Some("Font for chat transcript prose & composer input (blank = same as Interface font)"),
    );
    let chat_size = make_spinner(
        col + font_input_w + 8,
        y_chat_font,
        size_spin_w,
        "",
        MIN_FONT_SIZE as f64,
        MAX_CONTENT_FONT_SIZE as f64,
        1.0,
        chat_font_size_from_config(cfg) as f64,
        "Chat transcript & composer text size in px (10–24)",
    );

    make_input(
        col,
        y_mono_font,
        font_input_w,
        "mono_font",
        "Code font",
        Some("Monospace font for code blocks, inline code, tables & diffs (blank = theme default)"),
    );
    let mono_size = make_spinner(
        col + font_input_w + 8,
        y_mono_font,
        size_spin_w,
        "",
        MIN_FONT_SIZE as f64,
        MAX_CONTENT_FONT_SIZE as f64,
        1.0,
        mono_font_size_from_config(cfg) as f64,
        "Code / monospace font size in px (10–24)",
    );

    let comp_width = make_spinner(
        col,
        y_comp_w,
        field_w,
        "Composer max width (%)",
        MIN_COMPOSER_MAX_WIDTH_PCT as f64,
        MAX_COMPOSER_MAX_WIDTH_PCT as f64,
        5.0,
        composer_max_width_pct_from_config(cfg) as f64,
        "Maximum width of the chat input and its buttons as a percentage of window width (35%–100%)",
    );
    select(
        col,
        y_send,
        "send_key",
        "Send messages with",
        &[
            ("enter", "Enter (Shift+Enter adds a line)"),
            ("ctrl_enter", "Ctrl+Enter (Enter adds a line)"),
        ],
        "enter",
    );
    make_input(col, y_cwd, field_w, "cwd", "Default folder", None);
    select(
        col,
        y_restore,
        "restore_tabs",
        "On start",
        &[("yes", "Reopen tabs"), ("no", "New tab")],
        "yes",
    );

    let mut enabled = CheckButton::new(
        PAD,
        y_mcp_en,
        content_w,
        row_h,
        "Use configured MCP servers for Claude",
    );
    paint::check(&mut enabled, &theme);
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));
    let mut strict = CheckButton::new(
        PAD,
        y_mcp_strict,
        content_w,
        row_h,
        "Use only these MCP servers",
    );
    paint::check(&mut strict, &theme);
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let half_w = (content_w - 8) / 2;
    let mut mcp_btn = Button::new(PAD, y_quick_btns, half_w, row_h, "MCP servers…");
    let mut conn_btn = Button::new(
        PAD + half_w + 8,
        y_quick_btns,
        content_w - half_w - 8,
        row_h,
        "Connections…",
    );
    paint::button(&mut mcp_btn, &theme, false);
    paint::button(&mut conn_btn, &theme, false);
    let (mut cancel, mut save) = footer(win_w, y_footer, "Save", &theme);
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
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == fltk::enums::Event::KeyDown && app::event_key() == fltk::enums::Key::Escape {
            w.hide();
            return true;
        }
        false
    });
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
        let ui_px = clamp_font_size(ui_size.value().round() as i32);
        let chat_px = clamp_content_font_size(chat_size.value().round() as i32);
        let mono_px = clamp_content_font_size(mono_size.value().round() as i32);
        cfg["font_size"] = Value::from(ui_px);
        cfg["ui_font_size"] = Value::from(ui_px);
        cfg["chat_font_size"] = Value::from(chat_px);
        cfg["mono_font_size"] = Value::from(mono_px);
        cfg["composer_max_width_pct"] = Value::from(clamp_composer_max_width_pct(
            comp_width.value().round() as i32,
        ));
        cfg["mcp_enabled"] = Value::Bool(enabled.value());
        cfg["mcp_strict"] = Value::Bool(strict.value());
    }
    app::delete_widget(win);
    if open_mcp.get() {
        return mcp_settings(cfg, cwd);
    }
    if open_conn.get() {
        return crate::connections::dialog(cfg);
    }
    accepted.get()
}

/// Per-server MCP configuration dialog (enable/disable, share via mcp-share, or use native binary).
pub fn mcp_settings(cfg: &mut Value, cwd: &str) -> bool {
    let theme = Theme::from_config(cfg);
    let registry = crate::plugins::PluginRegistry::discover(cwd, cfg);
    let scanned = crate::mcp::scan_with_plugins(&registry);
    let share_avail = crate::mcp::mcp_share_path().is_some();
    let saved = cfg["mcp"].as_object().cloned().unwrap_or_default();

    let mut names: Vec<String> = scanned
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    // Choices for a plugin that is not in use here are kept, but there is nothing to show or start.
    let mut unseen = serde_json::Map::new();
    for (k, v) in &saved {
        if !names.contains(k) {
            if crate::mcp::is_plugin_entry(&registry, k, v) {
                unseen.insert(k.clone(), v.clone());
            } else {
                names.push(k.clone());
            }
        }
    }
    names.sort();

    use crate::paint;
    const PAD: i32 = 18;
    let lbl_sz = paint::control_size(&theme);
    let row_h = paint::row_height(&theme);
    let en_w = paint::check_width("Use configured MCP servers for Claude", lbl_sz);
    let st_w = paint::check_width("Use only these MCP servers (--strict)", lbl_sz);
    let win_w = (2 * PAD + en_w + 16 + st_w).max(720);
    let inner = win_w - 2 * PAD;
    let hint_y = PAD + row_h + 4;
    let hint_text = if share_avail {
        "Shared runs one copy behind mcp-share across sessions. Native swaps in a Rust replacement."
    } else {
        "mcp-share not found in PATH or mcp/mcp-share/target/release: sharing is disabled."
    };
    fltk::draw::set_font(fltk::enums::Font::Helvetica, paint::hint_size(&theme));
    let hint_h = fltk::draw::wrap_measure(hint_text, inner - 8, true).1 + 10;
    let list_y = hint_y + hint_h + 8;
    let list_h = 320;
    let y_footer = list_y + list_h + 16;
    let win_h = y_footer + row_h + PAD;
    let mut win = paint::dialog(win_w, win_h, "MCP servers", &theme);

    let mut enabled = CheckButton::new(
        PAD,
        PAD,
        en_w,
        row_h,
        "Use configured MCP servers for Claude",
    );
    paint::check(&mut enabled, &theme);
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));

    let mut strict = CheckButton::new(
        PAD + en_w + 16,
        PAD,
        st_w,
        row_h,
        "Use only these MCP servers (--strict)",
    );
    paint::check(&mut strict, &theme);
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let mut hint = Frame::new(PAD, hint_y, inner, hint_h, hint_text);
    paint::hint(&mut hint, &theme);

    let mut scroll = fltk::group::Scroll::new(PAD, list_y, inner, list_h, None);
    paint::scroll(&mut scroll, &theme, true);
    // Name and source share what the two fixed columns leave.
    let shared_w = paint::check_width("Shared", lbl_sz) + 8;
    let native_w = paint::check_width("Native", lbl_sz) + 8;
    let left = PAD + 12;
    let native_x = PAD + inner - paint::scrollbar_size(&theme) - 12 - native_w;
    let shared_x = native_x - shared_w;
    let name_w = (shared_x - left) * 6 / 10;
    let source_x = left + name_w + 8;

    struct ServerRow {
        name: String,
        config: Value,
        plugin_id: Value,
        en: CheckButton,
        shared: Option<CheckButton>,
        native: Option<CheckButton>,
    }
    let mut rows = Vec::new();
    if names.is_empty() {
        let mut empty = Frame::new(
            left,
            list_y + 8,
            inner - 24,
            row_h,
            "No MCP servers found in ~/.claude.json or ~/.claude/plugins.",
        );
        paint::hint(&mut empty, &theme);
    } else {
        for (idx, name) in names.iter().enumerate() {
            let y = list_y + 8 + idx as i32 * (row_h + 4);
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
            let source = info.and_then(|v| v["source"].as_str()).unwrap_or("saved");

            let mut en = CheckButton::new(left, y, name_w, row_h, None);
            en.set_label(&crate::util::escape_label(name));
            paint::check(&mut en, &theme);
            en.set_value(prev.and_then(|v| v["enabled"].as_bool()).unwrap_or(true));

            let mut src = Frame::new(source_x, y, shared_x - source_x - 8, row_h, None);
            src.set_label(&crate::util::escape_label(source));
            paint::hint(&mut src, &theme);

            let shared = if local {
                let mut cb = CheckButton::new(shared_x, y, shared_w - 8, row_h, "Shared");
                paint::check(&mut cb, &theme);
                cb.set_value(
                    prev.and_then(|v| v["shared"].as_bool())
                        .unwrap_or(share_avail),
                );
                if !share_avail {
                    cb.deactivate();
                }
                Some(cb)
            } else {
                let mut rem = Frame::new(shared_x, y, shared_w - 8, row_h, "remote");
                paint::hint(&mut rem, &theme);
                None
            };

            let native = if has_native {
                let mut cb = CheckButton::new(native_x, y, native_w - 8, row_h, "Native");
                paint::check(&mut cb, &theme);
                cb.set_value(prev.and_then(|v| v["native"].as_bool()).unwrap_or(true));
                Some(cb)
            } else {
                None
            };

            rows.push(ServerRow {
                name: name.clone(),
                config,
                plugin_id: info.map_or(Value::Null, |v| v["plugin_id"].clone()),
                en,
                shared,
                native,
            });
        }
    }
    scroll.end();

    let (mut cancel, mut save) = footer(win_w, y_footer, "Save", &theme);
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
        let mut map = unseen;
        for row in rows {
            map.insert(
                row.name,
                serde_json::json!({
                    "enabled": row.en.value(),
                    "shared": row.shared.as_ref().is_some_and(|c| c.value()),
                    "native": row.native.as_ref().is_some_and(|c| c.value()),
                    "config": row.config,
                    "plugin_id": row.plugin_id,
                }),
            );
        }
        cfg["mcp"] = Value::Object(map);
    }
    app::delete_widget(win);
    accepted.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(a: &str, b: &str) -> f64 {
        contrast(rgb(a).unwrap(), rgb(b).unwrap())
    }

    #[test]
    fn every_theme_shares_one_shape_and_has_readable_syntax_colors() {
        let themes = catalog();
        let fonts = |t: &Theme| (t.ui.clone(), t.chat.clone(), t.mono.clone());
        let cfg = Value::Null;
        let base = Theme::build(&cfg, &themes["blender-dark"], &themes["blender-dark"]);
        for (id, values) in themes.iter() {
            let fallback = if values.get("appearance").is_some_and(|v| v == "light") {
                &themes["blender-light"]
            } else {
                &themes["blender-dark"]
            };
            let t = Theme::build(&cfg, values, fallback);
            assert_eq!(t.radius, RADIUS, "{id}");
            assert_eq!(fonts(&t), fonts(&base), "{id}");
            for (role, _, least) in SYNTAX {
                let got = contrast(t.syntax(role), t.color("row_alt"));
                let best = contrast(t.color("text"), t.color("row_alt"));
                assert!(got >= least.min(best), "{id}: {role} is {got:.2}");
            }
        }
    }

    #[test]
    fn gpui_themes_are_complete_and_legible() {
        let themes = catalog();
        let reference = &themes["blender-dark"];
        let ids: Vec<_> = include_str!("../assets/themes-gpui.js")
            .lines()
            .filter_map(|l| l.split_once(": ").map(|(id, _)| id.trim_matches('"')))
            .collect();
        assert!(ids.len() >= 37, "only {} gpui themes parsed", ids.len());
        for id in ids {
            let t = &themes[id];
            for key in reference.keys() {
                assert!(t.contains_key(key), "{id} lacks {key}");
            }
            for (fg, bg, min) in [
                ("text", "bg", 4.4),
                ("text", "panel", 4.4),
                ("text", "row_alt", 4.4),
                ("sel_fg", "sel_bg", 4.4),
                ("field_fg", "field", 4.4),
                ("button_fg", "button", 4.4),
                ("menu_fg", "menu", 4.4),
                ("accent_fg", "accent_bg", 4.4),
                ("dim", "bg", 3.4),
                ("accent", "bg", 2.9),
                ("good", "bg", 2.9),
                ("bad", "bg", 2.9),
            ] {
                let got = ratio(&t[fg], &t[bg]);
                assert!(got >= min, "{id}: {fg} on {bg} is {got:.2}");
            }
        }
    }

    #[test]
    fn enter_sends_unless_ctrl_enter_was_chosen() {
        for (cfg, ctrl) in [
            (serde_json::json!({}), false),
            (serde_json::json!({"send_key": "enter"}), false),
            (serde_json::json!({"send_key": "ctrl_enter"}), true),
        ] {
            assert_eq!(ctrl_enter_sends_from_config(&cfg), ctrl, "{cfg}");
        }
    }

    #[test]
    fn choosing_a_theme_fills_its_own_appearance_slot() {
        let gallery = Gallery(catalog());
        let cfg = serde_json::json!({"appearance": "dark"});
        let light = gallery.choose(&cfg, "ayu-light");
        assert_eq!(light["theme_light"], "ayu-light");
        assert_eq!(light["appearance"], "light");
        assert!(!Theme::from_config(&light).dark);
        let dark = gallery.choose(&light, "ayu-dark");
        assert_eq!(dark["theme_dark"], "ayu-dark");
        assert_eq!(dark["theme_light"], "ayu-light");
        assert_eq!(gallery.current(&dark), "ayu-dark");
        assert!(Theme::from_config(&dark).dark);
        assert_eq!(gallery.choose(&cfg, "no-such-theme"), cfg);
    }

    #[test]
    fn only_prefer_dark_is_dark_when_gsettings_works() {
        assert!(scheme_is_dark(true, b"'prefer-dark'\n"));
        assert!(!scheme_is_dark(true, b"'default'\n"));
        assert!(!scheme_is_dark(true, b"'prefer-light'\n"));
        assert!(scheme_is_dark(false, b""));
    }

    #[test]
    fn menu_titles_stay_one_per_entry() {
        let titles = menu_titles(&[
            ("a", "Night"),
            ("b", "Night"),
            ("c", "Night (2)"),
            ("d", "_A/B"),
            ("e", ""),
        ]);
        assert_eq!(titles, ["Night", "Night (2)", "Night (2) (2)", "A B", "e"]);
    }

    #[test]
    fn font_chain_places_concrete_primary_before_color_emoji_and_deduplicates() {
        assert_eq!(
            compose_font_chain(
                "DejaVu Sans Mono",
                Some("Noto Sans Mono"),
                Some("Noto Color Emoji")
            ),
            "DejaVu Sans Mono, Noto Sans Mono, Noto Color Emoji"
        );
        assert_eq!(
            compose_font_chain(
                "Inter, Noto Sans, DejaVu Sans",
                Some("Noto Sans"),
                Some("Noto Color Emoji")
            ),
            "Inter, Noto Sans, DejaVu Sans, Noto Color Emoji"
        );
        // Without a concrete non-emoji primary, do not append emoji (prevents digit shadowing).
        assert_eq!(
            compose_font_chain("DejaVu Sans Mono", None, Some("Noto Color Emoji")),
            "DejaVu Sans Mono"
        );
        // Long font chains are compacted so appending " Bold Italic" stays under FLTK's 128-byte buffer.
        let long = "Very Long Font Name One, Very Long Font Name Two, Very Long Font Name Three, Very Long Font Name Four, Very Long Font Name Five";
        let compacted = compose_font_chain(long, Some("Noto Sans"), Some("Noto Color Emoji"));
        assert!(compacted.len() <= 110);
        assert_eq!(compacted, "Noto Sans, Noto Color Emoji");
    }

    #[test]
    fn separate_font_sizes_fall_back_to_ui_and_legacy_font_size() {
        let legacy = serde_json::json!({"font_size": 15});
        assert_eq!(font_size_from_config(&legacy), 15);
        assert_eq!(chat_font_size_from_config(&legacy), 15);
        assert_eq!(mono_font_size_from_config(&legacy), 15);

        let custom = serde_json::json!({
            "font_size": 12,
            "ui_font_size": 13,
            "chat_font_size": 18,
            "mono_font_size": 14,
        });
        assert_eq!(font_size_from_config(&custom), 13);
        assert_eq!(chat_font_size_from_config(&custom), 18);
        assert_eq!(mono_font_size_from_config(&custom), 14);
        assert_eq!(clamp_content_font_size(30), 24);
        assert_eq!(clamp_font_size(30), 20);
    }
}
