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

/// Wraps and bounds text for FLTK's built-in alert/choice dialogs so an unwrapped
/// multi-kilobyte line can never create an oversized Wayland surface. `@` is doubled
/// because FLTK labels read it as a symbol name. `%` needs nothing: the text is
/// passed to FLTK as an argument, not as the format.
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
    lines.join("\n").replace('@', "@@")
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
    header.set_align(
        fltk::enums::Align::Inside | fltk::enums::Align::Left | fltk::enums::Align::Clip,
    );

    let mut body_y = 40;
    if !reason.trim().is_empty() {
        let mut sub = Frame::new(16, 38, 588, 22, "");
        let r_txt: String = reason.trim().chars().take(120).collect();
        sub.set_label(&r_txt.replace('@', "@@"));
        sub.set_label_size(theme.size - 1);
        sub.set_label_color(theme.color("dim"));
        sub.set_align(
            fltk::enums::Align::Inside | fltk::enums::Align::Left | fltk::enums::Align::Clip,
        );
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
    view.set_text_size((theme.mono_size - 1).max(10));
    view.set_scrollbar_size(crate::paint::scrollbar_size(theme));
    win.resizable(&view);

    let always_w = crate::paint::button_width("Always allow", theme, false, 112);
    let allow_w = crate::paint::button_width("Allow once", theme, true, 108);
    let deny_w = crate::paint::button_width("Deny", theme, false, 92);
    let always_x = 604 - always_w;
    let allow_x = always_x - 8 - allow_w;
    let deny_x = allow_x - 8 - deny_w;
    let mut deny = Button::new(deny_x, 344, deny_w, 32, "Deny");
    let mut allow = Button::new(allow_x, 344, allow_w, 32, "Allow once");
    let mut always = Button::new(always_x, 344, always_w, 32, "Always allow");
    crate::paint::button(&mut deny, theme, false);
    crate::paint::button(&mut allow, theme, true);
    crate::paint::button(&mut always, theme, false);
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

#[derive(Clone)]
pub struct Theme {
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
        let chat = cfg["chat_font"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| values.get("chat_font").map(String::as_str))
            .map(str::to_owned)
            .unwrap_or_else(|| ui.clone());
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
            radius: values
                .get("radius")
                .and_then(|n| n.parse::<i32>().ok())
                .unwrap_or(3)
                .clamp(0, 6),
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
        widget.set_frame(FrameType::ThinUpBox);
        widget.set_label_size(13);
        widget.set_text_size(13);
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

pub fn settings(cfg: &mut Value, cwd: &str) -> bool {
    forget_catalog();
    let theme = Theme::from_config(cfg);
    let lbl_sz = (theme.size - 1).max(11);
    let row_h = (theme.size + 15).max(28);
    let step_y = row_h + 8;
    let labels = [
        "Appearance",
        "Dark theme",
        "Light theme",
        "Interface font",
        "Chat font",
        "Code font",
        "Composer max width (%)",
        "Default folder",
        "On start",
    ];
    let col = labels
        .iter()
        .map(|l| crate::paint::label_width(l, lbl_sz))
        .max()
        .unwrap_or(170)
        + 22;
    let field_w = 320;
    let win_w = (col + field_w + 20).max(540);
    let content_w = win_w - 36;
    let size_spin_w = 72;
    let font_input_w = field_w - size_spin_w - 8;

    let heading_y = 14;
    let mut y = 48;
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
    let y_cwd = y;
    y += step_y;
    let y_restore = y;
    y += step_y + 8;
    let y_mcp_en = y;
    y += row_h + 4;
    let y_mcp_strict = y;
    y += row_h + 10;
    let y_quick_btns = y;
    y += row_h + 16;
    let y_footer = y;
    let win_h = y_footer + row_h + 18;

    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let mut win = Window::new(0, 0, win_w, win_h, "Settings").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    let mut heading = Frame::new(
        18,
        heading_y,
        content_w,
        24,
        "Appearance, fonts and sessions",
    );
    heading.set_label_font(Font::HelveticaBold);
    heading.set_label_size((theme.size + 1).max(14));
    heading.set_label_color(theme.color("heading"));
    heading.set_align(fltk::enums::Align::Inside | fltk::enums::Align::Left);

    let mut inputs = Vec::new();
    let mut make_input = |x, y, w, key: &'static str, label: &'static str, tip: Option<&str>| {
        let mut field = Input::new(x, y, w, row_h, label);
        field.set_label_size(lbl_sz);
        field.set_label_color(theme.color("text"));
        field.set_text_size(lbl_sz);
        field.set_color(theme.color("field"));
        field.set_text_color(theme.color("field_fg"));
        field.set_cursor_color(theme.color("cursor"));
        field.set_frame(FrameType::ThinDownBox);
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
            sp.set_label_size(lbl_sz);
            sp.set_label_color(theme.color("text"));
            sp.set_text_size(lbl_sz);
            sp.set_color(theme.color("field"));
            sp.set_text_color(theme.color("field_fg"));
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
        crate::paint::choice(&mut s.widget, &theme);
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
        18,
        y_mcp_en,
        content_w,
        row_h,
        "Use configured MCP servers for Claude",
    );
    enabled.set_label_size(lbl_sz);
    enabled.set_label_color(theme.color("text"));
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));
    let mut strict = CheckButton::new(
        18,
        y_mcp_strict,
        content_w,
        row_h,
        "Use only these MCP servers",
    );
    strict.set_label_size(lbl_sz);
    strict.set_label_color(theme.color("text"));
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let half_w = (content_w - 10) / 2;
    let mut mcp_btn = Button::new(18, y_quick_btns, half_w, row_h, "MCP servers…");
    let mut conn_btn = Button::new(
        18 + half_w + 10,
        y_quick_btns,
        content_w - half_w - 10,
        row_h,
        "Connections…",
    );

    let save_w = crate::paint::button_width("Save", &theme, true, 96);
    let cancel_w = crate::paint::button_width("Cancel", &theme, false, 96);
    let mut save = Button::new(win_w - 18 - save_w, y_footer, save_w, row_h + 2, "Save");
    let mut cancel = Button::new(
        win_w - 18 - save_w - 10 - cancel_w,
        y_footer,
        cancel_w,
        row_h + 2,
        "Cancel",
    );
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

    let lbl_sz = (theme.size - 1).max(11);
    let en_w = crate::paint::check_width("Use configured MCP servers for Claude", lbl_sz);
    let st_w = crate::paint::check_width("Use only these MCP servers (--strict)", lbl_sz);
    let win_w = (14 + en_w + 16 + st_w + 14).max(700);
    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let mut win = Window::new(0, 0, win_w, 476, "MCP servers").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    let mut enabled = CheckButton::new(14, 12, en_w, 26, "Use configured MCP servers for Claude");
    enabled.set_label_size(lbl_sz);
    enabled.set_label_color(theme.color("text"));
    enabled.set_value(cfg["mcp_enabled"].as_bool().unwrap_or(false));

    let mut strict = CheckButton::new(
        14 + en_w + 16,
        12,
        st_w,
        26,
        "Use only these MCP servers (--strict)",
    );
    strict.set_label_size(lbl_sz);
    strict.set_label_color(theme.color("text"));
    strict.set_value(cfg["mcp_strict"].as_bool().unwrap_or(true));

    let mut hint = Frame::new(
        14,
        42,
        win_w - 28,
        34,
        if share_avail {
            "Shared runs one copy behind mcp-share across sessions. Native swaps in a Rust replacement."
        } else {
            "mcp-share not found in PATH or mcp/mcp-share/target/release: sharing is disabled."
        },
    );
    hint.set_align(
        fltk::enums::Align::Left
            | fltk::enums::Align::Inside
            | fltk::enums::Align::Wrap
            | fltk::enums::Align::Clip,
    );
    hint.set_label_size((theme.size - 2).max(10));
    hint.set_label_color(theme.color("dim"));

    let mut scroll = fltk::group::Scroll::new(14, 80, win_w - 28, 336, None);
    scroll.set_frame(FrameType::ThinDownBox);
    scroll.set_color(theme.color("panel"));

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
            let source = info.and_then(|v| v["source"].as_str()).unwrap_or("saved");

            let mut en = CheckButton::new(22, y, 220, 26, None);
            en.set_label(&name.replace('@', "@@"));
            en.set_label_size(13);
            en.set_label_color(theme.color("text"));
            en.set_value(prev.and_then(|v| v["enabled"].as_bool()).unwrap_or(true));

            let mut src = Frame::new(248, y, 180, 26, None);
            src.set_label(&source.replace('@', "@@"));
            src.set_align(
                fltk::enums::Align::Left | fltk::enums::Align::Inside | fltk::enums::Align::Clip,
            );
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
                plugin_id: info.map_or(Value::Null, |v| v["plugin_id"].clone()),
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
        let luminance = |hex: &str| {
            let (r, g, b) = rgb(hex).unwrap().to_rgb();
            let lin = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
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
    fn choosing_a_theme_fills_its_own_appearance_slot() {
        let gallery = Gallery(catalog());
        let cfg = serde_json::json!({"appearance": "dark"});
        let light = gallery.choose(&cfg, "ayu-light");
        assert_eq!(light["theme_light"], "ayu-light");
        assert_eq!(light["appearance"], "light");
        let dark = gallery.choose(&light, "ayu-dark");
        assert_eq!(dark["theme_dark"], "ayu-dark");
        assert_eq!(dark["theme_light"], "ayu-light");
        assert_eq!(gallery.current(&dark), "ayu-dark");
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
    fn dialog_text_keeps_percent_and_escapes_symbols() {
        assert_eq!(safe_dialog_text("100% a@b"), "100% a@@b");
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
