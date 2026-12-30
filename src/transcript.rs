//! The messages of one chat, kept as their source text. `Block::render` turns a message into a
//! document and `chat_view.rs` shows it.
use crate::chat_view::{ChatView, Pos};
use crate::doc::{Doc, Part, Progress, Spot, SMALL, UI, UI_BOLD};
use crate::highlight;
use crate::theme::Theme;
use fltk::{
    enums::Font,
    text::{StyleTableEntryExt, TextAttr},
};
use serde_json::Value;

use crate::markdown::*;
use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    time::{Duration, Instant},
};

/// Shortest time between redraws of a streaming block.
const FRAME: Duration = Duration::from_millis(40);
// Memory limits per tab; the agent's own saved history keeps everything.
const MAX_TEXT: usize = 512 * 1024;
const MAX_CHILD_TEXT: usize = 16 * 1024;
const MAX_CHILDREN: usize = 200;
const CUT_NOTE: &str = "… earlier text is not shown here; the agent's saved history has it";

pub enum ClickAction {
    None,
    LoadSubagent(String),
}

pub struct Transcript {
    pub view: ChatView,
    /// The folder that relative links start from.
    pub cwd: String,
    chat: Conversation,
    dirty: Option<usize>,
    rendered: Option<Instant>,
    cost: Duration,
}

impl Transcript {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            view: ChatView::new(x, y, w, h),
            cwd: String::new(),
            chat: Conversation::default(),
            dirty: None,
            rendered: None,
            cost: Duration::ZERO,
        }
    }

    pub fn apply_theme(&mut self, theme: &Theme) {
        self.view.apply_theme(theme);
    }

    pub fn block_count(&self) -> usize {
        self.chat.blocks.len()
    }

    pub fn truncate_blocks(&mut self, keep: usize) {
        self.flush_now();
        if keep < self.chat.blocks.len() {
            self.chat.truncate(keep);
            self.dirty = None;
            self.view.truncate(keep);
        }
    }

    pub fn export_blocks_summary(&self, max_chars: usize) -> String {
        self.chat.export_summary(max_chars)
    }

    pub fn text(&self) -> String {
        self.chat.export()
    }

    pub fn close(self) {
        self.view.close();
    }

    pub fn scroll_to_end(&mut self) {
        self.view.scroll_to_end();
    }

    /// Selects the next match after the selection, wrapping around.
    pub fn find_next(&mut self, query: &str) {
        self.select_match(query, false);
    }

    /// Selects the match before the selection, wrapping around.
    pub fn find_prev(&mut self, query: &str) {
        self.select_match(query, true);
    }

    fn select_match(&mut self, query: &str, backward: bool) {
        if query.is_empty() {
            self.view.unselect();
            return;
        }
        self.flush_now();
        // Expand matching details only, so the search result can be selected.
        for i in 0..self.chat.blocks.len() {
            let b = &mut self.chat.blocks[i];
            let hidden = b.folded == Some(true) || !b.closed.is_empty();
            if hidden && b.contains(query) {
                b.folded = b.folded.map(|_| false);
                b.closed.clear();
                self.render(i);
            }
        }
        let (text, starts) = self.view.all_text();
        let from = match self.view.selection() {
            Some((start, end)) => {
                let p = if backward { start } else { end };
                starts[p.item] + p.at
            }
            None if backward => text.len(),
            None => 0,
        };
        if let Some(m) = search(&text, query, from, backward) {
            let place = |at: usize| {
                let item = starts.partition_point(|s| *s <= at) - 1;
                Pos {
                    item,
                    at: at - starts[item],
                }
            };
            self.view.select(place(m.start), place(m.end));
        } else {
            self.view.unselect();
        }
    }

    fn render(&mut self, i: usize) {
        let blocks = &self.chat.blocks;
        let b = &blocks[i];
        // The steps of a turn form a compact list.
        let step = |b: &Block| b.folded.is_some();
        let gap = match i.checked_sub(1).map(|i| &blocks[i]) {
            // An open one ends in a card.
            Some(above) if above.folded == Some(true) && step(b) => 4,
            _ if b.is_from_user() => 18,
            Some(above) if above.is_from_user() => 14,
            _ => 9,
        };
        self.view.set(i, b.render(&self.cwd), b.is_from_user(), gap);
    }

    /// Draws streamed text, at a limited rate: every redraw re-parses the whole block.
    /// The caller's event loop retries, so nothing stays pending.
    pub fn flush(&mut self) {
        let cost = self.cost + self.view.cost();
        if due(self.rendered.map(|t| t.elapsed()), cost) {
            self.flush_now();
        }
    }

    fn flush_now(&mut self) {
        if let Some(i) = self.dirty.take() {
            let started = Instant::now();
            self.render(i);
            self.cost = started.elapsed();
            self.rendered = Some(Instant::now());
        }
    }

    pub fn push(&mut self, ev: &Value) {
        let delta = ev["kind"] == "delta";
        if !delta {
            self.flush_now();
        }
        let Some(i) = self.chat.update(ev) else {
            return;
        };
        if self.dirty.is_some_and(|j| j != i) {
            self.flush_now();
        }
        self.dirty = Some(i);
        if !delta {
            self.flush_now();
        }
        if ev["kind"] == "user" {
            self.view.scroll_to_end();
        }
    }

    /// The pictures of the chat, in the order they are shown.
    pub fn all_images(&self) -> Vec<String> {
        let mut out = Vec::new();
        for b in &self.chat.blocks {
            if b.markdown {
                for seg in b.render(&self.cwd).segs {
                    if let Part::Images(paths) = seg.part {
                        out.extend(paths);
                    }
                }
            } else {
                out.extend(b.images.iter().cloned());
            }
            for child in &b.lane_children {
                out.extend(child.images.iter().cloned());
            }
        }
        out
    }

    pub fn click(&mut self, spot: Spot, cwd: &str) -> Result<ClickAction, String> {
        match spot {
            Spot::Fold(i) => {
                let Some(b) = self.chat.blocks.get_mut(i) else {
                    return Ok(ClickAction::None);
                };
                let mut load_lane = None;
                if let Some(closed) = &mut b.folded {
                    *closed = !*closed;
                    if !*closed
                        && !b.lane_id.is_empty()
                        && !b.lane_loaded
                        && b.lane_children.is_empty()
                    {
                        b.lane_loaded = true;
                        load_lane = Some(b.lane_id.clone());
                    }
                }
                self.view.hold();
                self.render(i);
                if let Some(id) = load_lane {
                    return Ok(ClickAction::LoadSubagent(id));
                }
            }
            Spot::FoldCode(i, number) => {
                let Some(b) = self.chat.blocks.get_mut(i) else {
                    return Ok(ClickAction::None);
                };
                match b.closed.iter().position(|n| *n == number) {
                    Some(at) => {
                        b.closed.remove(at);
                    }
                    None => b.closed.push(number),
                }
                self.view.hold();
                self.render(i);
            }
            Spot::CopyCode(i, number) => self.view.copy_code(i, number),
            Spot::Link(url) => {
                let gallery = self.all_images();
                open_target(&url, cwd, &gallery)?;
            }
        }
        Ok(ClickAction::None)
    }
}

pub fn style_table(theme: &Theme) -> Vec<StyleTableEntryExt> {
    style_table_on(theme, "row_alt")
}

/// The style table for a view whose code sits on the theme color `back`.
pub fn style_table_on(theme: &Theme, back: &str) -> Vec<StyleTableEntryExt> {
    let code_bg = theme.color(back);
    let chat_style = |key, font| StyleTableEntryExt {
        bgcolor: code_bg,
        attr: TextAttr::None,
        color: theme.color(key),
        font,
        size: theme.chat_size,
    };
    let mono_style = |key, font| StyleTableEntryExt {
        bgcolor: code_bg,
        attr: TextAttr::None,
        color: theme.color(key),
        font,
        size: theme.mono_size,
    };
    let tint = |key| fltk::enums::Color::color_average(theme.color(key), code_bg, 0.16);
    let mut table = vec![
        chat_style("text", Font::Times),        // 'A' BODY
        chat_style("heading", Font::TimesBold), // 'B' HEADING
        chat_style("accent", Font::TimesBold),  // 'C' USER
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("code", Font::Courier)
        }, // 'D' CODE
        chat_style("dim", Font::Times),         // 'E' DIM
        chat_style("bad", Font::Times),         // 'F' ERROR
        mono_style("exec", Font::CourierBold),  // 'G' TOOL
        chat_style("text", Font::TimesItalic),  // 'H' ITALIC
        StyleTableEntryExt {
            attr: TextAttr::StrikeThrough,
            ..chat_style("dim", Font::Times)
        }, // 'I' STRIKE
        StyleTableEntryExt {
            attr: TextAttr::Underline,
            ..chat_style("accent", Font::Times)
        }, // 'J' LINK
        StyleTableEntryExt {
            attr: TextAttr::BgColor,
            ..mono_style("code", Font::Courier)
        }, // 'K' INLINE
        chat_style("good", Font::TimesBold),    // 'L' GOOD
        mono_style("text", Font::Courier),      // 'M' COLUMN
        mono_style("heading", Font::CourierBold), // 'N' HEADER
        StyleTableEntryExt {
            attr: TextAttr::Underline,
            ..mono_style("accent", Font::Courier)
        }, // 'O' TABLE_LINK
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("accent", Font::CourierBold)
        }, // 'P' SYN_KEYWORD
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("good", Font::Courier)
        }, // 'Q' SYN_STRING
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("dim", Font::CourierItalic)
        }, // 'R' SYN_COMMENT
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("exec", Font::Courier)
        }, // 'S' SYN_NUMBER
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            bgcolor: tint("good"),
            ..mono_style("good", Font::Courier)
        }, // 'T' DIFF_ADD
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            bgcolor: tint("bad"),
            ..mono_style("bad", Font::Courier)
        }, // 'U' DIFF_DEL
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..mono_style("accent", Font::CourierBold)
        }, // 'V' DIFF_HUNK
    ];
    // 'W' on: the syntax roles on the plain, added and removed backgrounds.
    for bgcolor in [code_bg, tint("good"), tint("bad")] {
        table.extend(highlight::ROLES.iter().map(|&role| StyleTableEntryExt {
            color: theme.syntax(role),
            font: match role {
                "keyword" => Font::CourierBold,
                "comment" => Font::CourierItalic,
                _ => Font::Courier,
            },
            size: theme.mono_size,
            attr: TextAttr::BgColorExt,
            bgcolor,
        }));
    }
    table
}

/// The same styles for a side panel's field, in the interface font and at its size.
pub fn panel_style_table(theme: &Theme) -> Vec<StyleTableEntryExt> {
    let mut table = style_table_on(theme, "field");
    for entry in &mut table {
        let font = match entry.font {
            Font::Times => Font::Helvetica,
            Font::TimesBold => Font::HelveticaBold,
            Font::TimesItalic => Font::HelveticaItalic,
            _ => {
                entry.size = (theme.mono_size - 1).max(10);
                continue;
            }
        };
        entry.font = font;
        entry.size = crate::paint::control_size(theme);
    }
    table[0].color = theme.color("field_fg");
    // Tool lines line up with the other lines of a log.
    let tool = &mut table[(TOOL as u8 - b'A') as usize];
    tool.font = Font::HelveticaBold;
    tool.size = crate::paint::control_size(theme);
    table
}

/// Keeps a path from being read as a command-line option.
pub fn not_an_option(path: &std::path::Path) -> std::path::PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        std::path::Path::new(".").join(path)
    } else {
        path.into()
    }
}

fn due(since: Option<Duration>, cost: Duration) -> bool {
    // Slow blocks are redrawn less often.
    since.is_none_or(|s| s >= (cost * 4).clamp(FRAME, Duration::from_millis(500)))
}

/// Case-insensitive search by whole characters, so a match never splits one even when
/// the other case has a different length in UTF-8. Wraps around.
fn search(text: &str, query: &str, from: usize, backward: bool) -> Option<Range<usize>> {
    fn fold(c: char) -> char {
        c.to_lowercase().next().unwrap_or(c)
    }
    let needle: Vec<char> = query.chars().map(fold).collect();
    if needle.is_empty() {
        return None;
    }
    let at = |(start, _): (usize, char)| {
        let mut chars = text[start..].chars();
        let mut end = start;
        for &wanted in &needle {
            let c = chars.next().filter(|&c| fold(c) == wanted)?;
            end += c.len_utf8();
        }
        Some(start..end)
    };
    let starts = || text.char_indices();
    if backward {
        let before = starts().rev().filter(|&(i, _)| i < from);
        before
            .filter_map(at)
            .next()
            .or_else(|| starts().rev().find_map(at))
    } else {
        let after = starts().skip_while(|&(i, _)| i < from);
        after
            .filter_map(at)
            .next()
            .or_else(|| starts().find_map(at))
    }
}

pub(crate) fn open_target(url: &str, cwd: &str, gallery: &[String]) -> Result<(), String> {
    use std::path::Path;
    if url.starts_with('-') {
        return Err(format!(
            "Not opening {url}: it looks like a command option."
        ));
    }
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
        if crate::prompt::confirm(&format!("Open this link?\n{url}"), "Cancel", "Open") {
            crate::sys::spawn_detached(crate::platform::open_command(url))
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    let mut path = if let Some(rest) = path.strip_prefix("~/") {
        crate::backends::home().join(rest)
    } else {
        Path::new(cwd).join(path)
    };
    for _ in 0..2 {
        if path.exists() {
            break;
        }
        let Some((file, line)) = path.to_str().and_then(|s| s.rsplit_once(':')) else {
            break;
        };
        if line.parse::<u32>().is_err() {
            break;
        }
        path = file.into();
    }
    if !path.exists() {
        return Err(format!("No local file found for {url}"));
    }
    if path.is_file()
        && matches!(
            crate::sys::mime_of(&path),
            "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
        )
    {
        return crate::preview::show_gallery(&path, gallery);
    }
    crate::sys::reveal(&path)
}

/// Removes terminal escape sequences and lets `\r` overwrite the line, as progress
/// bars expect.
pub(crate) fn clean(text: &str) -> Cow<'_, str> {
    if !text.contains(['\x1b', '\r']) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let (mut line, mut returned) = (0, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next_if(|&c| c != '\n') {
                Some('[') => {
                    while chars.next_if(|c| (' '..='?').contains(c)).is_some() {}
                    chars.next_if(|c| ('@'..='~').contains(c));
                }
                Some(']') => {
                    while let Some(c) = chars.next_if(|&c| c != '\n') {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some(' '..='/') => {
                    chars.next_if(|c| ('0'..='~').contains(c));
                }
                _ => {}
            },
            '\r' => returned = true,
            '\n' => {
                out.push(c);
                (line, returned) = (out.len(), false);
            }
            c => {
                if returned {
                    out.truncate(line);
                    returned = false;
                }
                out.push(c);
            }
        }
    }
    out.into()
}

fn preview(text: &str) -> Cow<'_, str> {
    match clean(text) {
        Cow::Borrowed(t) => shorten(t),
        Cow::Owned(t) => shorten(&t).into_owned().into(),
    }
}

/// Drops the start of an oversized text, keeping code fences paired.
fn trim_front(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    // Cut well below the limit so a stream is not trimmed on every delta.
    let mut from = text.ceil_char_boundary(text.len() - max / 4 * 3);
    if let Some(n) = text[from..].find('\n').filter(|&n| n < max / 4) {
        from += n + 1;
    }
    let fences = text[..from]
        .lines()
        .filter(|l| l.trim_start().starts_with("```"))
        .count();
    text.replace_range(..from, if fences % 2 == 1 { "```\n" } else { "" });
    text.shrink_to(max);
    true
}

// Tool output can include entire source trees. Keep both ends of long results
// so errors at the bottom survive without retaining megabytes in every tab.
fn shorten(text: &str) -> Cow<'_, str> {
    if text.len() <= 8192 {
        return text.into();
    }
    let head = &text[..text.floor_char_boundary(6144)];
    let tail = &text[text.ceil_char_boundary(text.len() - 2048)..];
    format!("{head}\n… output shortened …\n{tail}").into()
}

#[derive(Default)]
struct Block {
    name: String,
    raw: String,
    style: char,
    markdown: bool,
    folded: Option<bool>,
    elapsed: Option<f64>,
    images: Vec<String>,
    lane_id: String,
    lane_status: String,
    lane_tools: usize,
    lane_loaded: bool,
    lane_children: Vec<Block>,
    lane_streams: HashMap<String, usize>,
    lane_tool_map: HashMap<String, usize>,
    /// Children dropped from the front; the maps above count them.
    lane_dropped: usize,
    /// The start of `raw` was dropped to save memory.
    cut: bool,
    /// The code blocks that are folded, by number.
    closed: Vec<usize>,
    /// How to colour `raw`, for tool calls and their results.
    code: Option<Code>,
}

/// The parts of a tool block's `raw`, in order: a heading such as the file's
/// path, the call's input, then its output.
#[derive(Default)]
struct Code {
    head: usize,
    input_lang: &'static str,
    /// The input is `-`/`+` lines of `input_lang`.
    input_diff: bool,
    /// Where the output starts, once there is one.
    output_at: Option<usize>,
    /// The language of the file the call reads, or `""`.
    output_lang: &'static str,
}

const OUTPUT_RULE: &str = "\n────────\n";

/// The state that the name of a step starts with, and the rest of the name.
fn progress_of(name: &str) -> (Progress, &str) {
    if let Some(rest) = name.strip_prefix("✓  ") {
        (Progress::Done, rest)
    } else if let Some(rest) = name.strip_prefix("Failed · ") {
        (Progress::Failed, rest.trim_start())
    } else {
        (Progress::Pending, name)
    }
}

impl Block {
    fn append(&mut self, text: &str, max: usize) {
        self.raw.push_str(text);
        self.cut |= trim_front(&mut self.raw, max);
    }

    fn contains(&self, query: &str) -> bool {
        let found = |text: &str| search(text, query, 0, false).is_some();
        found(&self.raw)
            || self
                .lane_children
                .iter()
                .any(|c| found(&c.name) || found(&c.raw) || c.images.iter().any(|i| found(i)))
    }

    /// One style per byte of `raw`, when it is shown as code.
    fn code_styles(&self) -> Option<String> {
        let code = self.code.as_ref()?;
        let len = self.raw.len();
        let cut = |i: usize| self.raw.floor_char_boundary(i.min(len));
        let output = code.output_at.map_or(len, cut);
        // The rule between input and output, when there is any input.
        let input_end = if self.raw[..output].ends_with(OUTPUT_RULE) {
            output - OUTPUT_RULE.len()
        } else {
            output
        };
        let head = cut(code.head).min(input_end);
        let dim = |n: usize| std::iter::repeat_n(DIM, n);
        let mut styles = String::with_capacity(len);
        styles.extend(dim(head));
        let input = &self.raw[head..input_end];
        styles.push_str(&if code.input_diff {
            highlight::diff_lang(code.input_lang, input)
        } else {
            highlight::code(code.input_lang, input)
        });
        styles.extend(dim(output - input_end));
        let result = &self.raw[output..];
        if self.style == ERROR {
            styles.extend(std::iter::repeat_n(ERROR, result.len()));
        } else {
            let path = (!code.output_lang.is_empty()).then_some(code.output_lang);
            // `auto` takes a path, and an extension alone names the language.
            let path = path.map(|lang| format!(".{lang}"));
            styles.push_str(&highlight::auto(result, path.as_deref()));
        }
        Some(styles)
    }

    fn is_from_user(&self) -> bool {
        self.style == USER
    }

    fn export(&self, out: &mut String) {
        out.push_str(&self.name);
        if !self.name.is_empty() && !self.raw.is_empty() {
            out.push('\n');
        }
        if self.cut {
            out.push_str(CUT_NOTE);
            out.push('\n');
        }
        out.push_str(&self.raw);
        if self.lane_dropped > 0 {
            out.push_str(&format!("\n  │ {}", dropped_note(self.lane_dropped)));
        }
        for child in &self.lane_children {
            out.push_str("\n  │ ");
            out.push_str(&child.name);
            if child.cut {
                out.push_str("\n  │   ");
                out.push_str(CUT_NOTE);
            }
            for line in child.raw.lines() {
                out.push_str("\n  │   ");
                out.push_str(line);
            }
            for image in &child.images {
                out.push_str("\n  │   Image · ");
                out.push_str(image);
            }
        }
        for image in &self.images {
            out.push_str("\nImage · ");
            out.push_str(image);
        }
    }

    fn render(&self, cwd: &str) -> Doc {
        let mut d = Doc::new(cwd, &self.closed);
        if self.is_from_user() {
            d.typed(&self.raw);
            d.images(&self.images);
            return d;
        }
        if let Some(closed) = self.folded {
            self.render_row(&mut d, closed);
            if closed {
                d.images(&self.images);
                return d;
            }
        } else if self.name.starts_with("Done") {
            d.line(&self.name, SMALL);
        } else if !self.name.is_empty() && self.name != "Assistant" {
            let style = if self.style == ERROR { ERROR } else { HEADING };
            d.line(&self.name, style);
        }
        if self.cut {
            d.line(CUT_NOTE, SMALL);
        }
        if self.raw.is_empty() {
        } else if self.markdown {
            d.markdown(&self.raw);
        } else if self.code.is_some() {
            self.render_code(&mut d);
        } else if self.name == "Plan" {
            for line in self.raw.lines() {
                let (mark, rest) = line.split_at(line.find(' ').unwrap_or(0));
                let (tint, ink) = match mark {
                    "✓" => (GOOD, DIM),
                    "→" => (TOOL, HEADING),
                    _ => (DIM, BODY),
                };
                let mark = format!("{mark} ");
                let seg = d.line(&mark, tint);
                (seg.marker, seg.indent, seg.tight) = (mark.len(), 1, true);
                d.extend(rest.trim_start(), ink);
            }
        } else if self.style == ERROR {
            d.callout(&self.raw);
        } else {
            let quoted = usize::from(self.folded.is_some());
            d.line(self.raw.trim(), DIM).quote = quoted;
        }
        self.render_children(&mut d);
        d.images(&self.images);
        d
    }

    /// The line of a tool call or another step: its state, its name and what it works on.
    fn render_row(&self, d: &mut Doc, closed: bool) {
        let mut name = self.name.as_str();
        let card = self.code.is_some();
        let (bold, small) = if card {
            (UI_BOLD, UI)
        } else {
            (HEADING, SMALL)
        };
        let mut pieces: Vec<(&str, char)> = vec![];
        let mut progress = None;
        if card {
            let (state, rest) = progress_of(name);
            (progress, name) = (Some(state), rest);
        }
        match name.split_once("  ") {
            Some((tool, about)) => {
                pieces.push((tool, bold));
                pieces.push(("  ", BODY));
                pieces.push((about, small));
            }
            None => pieces.push((name, if card { bold } else { DIM })),
        }
        let mut more = String::new();
        if self.lane_tools > 0 {
            more.push_str(&format!(" · {} tools", self.lane_tools));
        }
        if !self.lane_status.is_empty() {
            more.push_str(&format!(" · {}", self.lane_status));
        }
        if let Some(secs) = self.elapsed {
            more.push_str(&format!(" · {secs:.0}s"));
        }
        pieces.push((&more, small));
        d.row(&pieces, closed, card).progress = progress;
    }

    /// The input and the output of a tool call: sections of its card, or cards of their own where
    /// it cannot be folded.
    fn render_code(&self, d: &mut Doc) {
        let (Some(code), Some(styles)) = (&self.code, self.code_styles()) else {
            return;
        };
        let len = self.raw.len();
        let cut = |i: usize| self.raw.floor_char_boundary(i.min(len));
        let output = code.output_at.map_or(len, cut);
        let before = &self.raw[..output];
        let input_end = before.strip_suffix(OUTPUT_RULE).unwrap_or(before).len();
        let head = cut(code.head).min(input_end);
        // The line above names the file already, unless it was cut there.
        let about = self.raw[..head].trim_end();
        if about.contains("  (") || about.len() > 90 {
            if self.folded.is_some() {
                d.note(about);
            } else {
                d.line(about, SMALL).tight = true;
            }
        }
        let parts = [
            ("Input", code.input_lang, head..input_end),
            ("Output", code.output_lang, output..len),
        ];
        for (title, lang, range) in parts {
            let text = &self.raw[range.clone()];
            if text.trim().is_empty() {
                continue;
            }
            let styles = &styles[range];
            if self.folded.is_some() {
                d.section(title, lang, text, styles);
            } else {
                d.code(if lang.is_empty() { title } else { lang }, text, styles);
            }
        }
    }

    /// The steps of a subagent, beside a bar.
    fn render_children(&self, d: &mut Doc) {
        if self.lane_dropped > 0 {
            d.line(&dropped_note(self.lane_dropped), SMALL).quote = 1;
        }
        for child in &self.lane_children {
            let first = d.segs.len();
            let mut step = 0;
            if !child.name.is_empty() {
                let (progress, name) = progress_of(&child.name);
                let seg = d.line(name, child.style);
                seg.tight = child.folded.is_some();
                if child.style != DIM && (child.code.is_some() || progress != Progress::Pending) {
                    seg.progress = Some(progress);
                    step = 1;
                }
            }
            if child.cut {
                d.line(CUT_NOTE, SMALL);
            }
            let raw = child.raw.trim_end();
            if !raw.is_empty() {
                let styles = child.code_styles().filter(|_| child.style != ERROR);
                let seg = match styles {
                    Some(styles) => d.styled(raw, &styles[..raw.len()]),
                    None => d.line(
                        raw,
                        match child.style {
                            ERROR => ERROR,
                            TOOL | GOOD => CODE,
                            DIM => DIM,
                            _ => BODY,
                        },
                    ),
                };
                seg.tight = true;
            }
            d.images(&child.images);
            for seg in &mut d.segs[first..] {
                seg.quote = 1;
                seg.indent += step;
            }
        }
    }

    fn push_child(&mut self, ev: &Value) {
        let field = |key: &str| ev[key].as_str().unwrap_or("");
        let kind = field("kind");
        let text = field("text");
        let failed = ev["is_error"] == true;
        let id = field("id");
        match kind {
            "delta" | "block" => {
                let key = field("key");
                let idx = if !key.is_empty() {
                    if let Some(&i) = self.lane_streams.get(key) {
                        i - self.lane_dropped
                    } else {
                        let i = self.lane_children.len();
                        self.lane_streams.insert(key.into(), self.lane_dropped + i);
                        let is_think = field("block") == "thinking";
                        self.lane_children.push(Block {
                            name: if is_think {
                                "Thinking".into()
                            } else {
                                "Subagent".into()
                            },
                            style: if is_think { DIM } else { HEADING },
                            ..Default::default()
                        });
                        i
                    }
                } else {
                    let i = self.lane_children.len();
                    self.lane_children.push(Block {
                        name: "Subagent".into(),
                        style: HEADING,
                        ..Default::default()
                    });
                    i
                };
                let c = &mut self.lane_children[idx];
                if kind == "block" {
                    c.raw.clear();
                    c.cut = false;
                }
                c.append(text, MAX_CHILD_TEXT);
            }
            "tool" => {
                self.lane_tools += 1;
                let name = ev["name"]
                    .as_str()
                    .unwrap_or("Tool")
                    .trim_start_matches("mcp__")
                    .replace("__", ":");
                let input = &ev["input"];
                let (shown, mut code) = tool_input(&name, input);
                // A lane shows one line of each call: the first after any heading.
                let line = summary(shown[code.head..].trim_start_matches('\n'));
                code.head = 0;
                let arg = argument(input).unwrap_or(&line).to_string();
                let idx = self.lane_children.len();
                if !id.is_empty() {
                    self.lane_tool_map
                        .insert(id.into(), self.lane_dropped + idx);
                }
                self.lane_children.push(Block {
                    name: format!("{name}  {}", summary(&arg)),
                    raw: line,
                    code: Some(code),
                    style: TOOL,
                    ..Default::default()
                });
            }
            "tool_result" => {
                let content = value_text(&ev["content"]);
                if let Some(idx) = self.lane_tool_map.remove(id) {
                    let c = &mut self.lane_children[idx - self.lane_dropped];
                    c.style = if failed { ERROR } else { GOOD };
                    c.name = format!("{}  {}", if failed { "Failed ·" } else { "✓" }, c.name);
                    if failed && !content.is_empty() {
                        c.raw = summary(&content);
                        c.code = None;
                    }
                    c.images.extend(
                        ev["images"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|img| img["path"].as_str().map(String::from)),
                    );
                }
            }
            _ => {}
        }
        if self.lane_children.len() > MAX_CHILDREN {
            // A chunk at a time, so the indices are not rebuilt on every event.
            let n = MAX_CHILDREN / 4;
            self.lane_children.drain(..n);
            self.lane_dropped += n;
            let first = self.lane_dropped;
            self.lane_streams.retain(|_, i| *i >= first);
            self.lane_tool_map.retain(|_, i| *i >= first);
        }
    }
}

fn dropped_note(n: usize) -> String {
    format!("… {n} earlier steps are not shown here; the agent's saved history has them")
}

#[derive(Default)]
struct Conversation {
    blocks: Vec<Block>,
    streams: HashMap<(String, String), usize>,
    tools: HashMap<String, usize>,
    /// Every tool call. One can go on in the background after its result.
    calls: HashMap<String, usize>,
    tasks: HashMap<String, usize>,
    /// The calls that running tasks belong to, by task.
    commands: HashMap<String, usize>,
    lanes: HashMap<String, usize>,
}

fn value_text(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else if let Some(s) = v.as_str() {
        preview(s).into_owned()
    } else {
        preview(&serde_json::to_string_pretty(v).unwrap_or_default()).into_owned()
    }
}
/// The part of a tool call's input that names what it works on.
fn argument(input: &Value) -> Option<&str> {
    [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ]
    .iter()
    .find_map(|k| input[*k].as_str())
}

/// The file a simple command such as `cat src/main.rs` prints.
fn printed_file(command: &str) -> Option<&str> {
    let mut words = command.split_whitespace();
    let (program, file) = (words.next()?, words.next_back()?);
    let plain = !command.contains(['|', ';', '&', '>', '<', '$', '`', '\n']);
    (matches!(program, "cat" | "head" | "tail" | "nl") && plain).then_some(file)
}

/// The keys of `input` that are not among `shown`, so nothing is hidden from view.
fn other_keys(input: &Value, shown: &[&str]) -> String {
    let rest: Vec<String> = input
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !shown.contains(&k.as_str()))
        .map(|(k, v)| format!("{k}: {}", summary(&v.to_string())))
        .collect();
    rest.join(", ")
}

/// A tool call's input as text, and how to colour it.
fn tool_input(name: &str, input: &Value) -> (String, Code) {
    let text = |key: &str| input[key].as_str();
    let mut code = Code::default();

    let command = match &input["command"] {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|w| w.join(" ")),
        _ => None,
    };
    if let (Some(command), Some(lang)) = (command, highlight::shell_lang(name, input)) {
        code.input_lang = lang;
        code.output_lang = printed_file(&command).map_or("", highlight::lang_for_path);
        let mut shown = String::new();
        if let Some(about) = text("description").filter(|s| !s.is_empty()) {
            shown = format!("# {}\n", about.replace('\n', " "));
        }
        shown.push_str(&command);
        let rest = other_keys(input, &["command", "description"]);
        if !rest.is_empty() {
            shown.push_str(&format!("\n# {rest}"));
        }
        return (preview(&shown).into_owned(), code);
    }

    let path = ["file_path", "path", "absolute_path", "notebook_path"]
        .iter()
        .find_map(|k| text(k));
    if let Some(path) = path {
        let lang = highlight::lang_for_path(path);
        let lower = name.to_ascii_lowercase();
        if lower.contains("read") || lower.contains("view") {
            code.output_lang = lang;
        }
        let pair = |v: &Value| {
            let old = v["old_string"].as_str().or(v["old_text"].as_str())?;
            let new = v["new_string"].as_str().or(v["new_text"].as_str())?;
            let mut out = String::new();
            for (mark, side) in [('-', old), ('+', new)] {
                for line in side.lines() {
                    out.push(mark);
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out.pop();
            Some(out)
        };
        let edits = input["edits"]
            .as_array()
            .and_then(|a| a.iter().map(pair).collect::<Option<Vec<_>>>())
            .map(|a| a.join("\n@@\n"));
        let (body, shown_keys): (Option<String>, &[&str]) = if let Some(diff) = pair(input) {
            code.input_diff = true;
            (
                Some(diff),
                &["old_string", "new_string", "old_text", "new_text"],
            )
        } else if let Some(diff) = edits {
            code.input_diff = true;
            (Some(diff), &["edits"])
        } else {
            (text("content").map(String::from), &["content"])
        };
        if let Some(body) = body {
            code.input_lang = lang;
            let mut keys = vec!["file_path", "path", "absolute_path", "notebook_path"];
            keys.extend(shown_keys);
            let mut head = path.to_string();
            let rest = other_keys(input, &keys);
            if !rest.is_empty() {
                head.push_str(&format!("  ({rest})"));
            }
            head.push('\n');
            let head = clean(&head).into_owned();
            let body = preview(&body);
            code.head = head.len();
            return (head + &body, code);
        }
    }

    // A patch over several files, each with its own diff.
    if let Some(changes) = input["changes"].as_array() {
        let patch: Option<Vec<String>> = changes
            .iter()
            .map(|c| {
                let (path, diff) = (c["path"].as_str()?, c["diff"].as_str()?);
                Some(format!("--- {path}\n+++ {path}\n{}", diff.trim_end()))
            })
            .collect();
        if let Some(patch) = patch.filter(|p| !p.is_empty()) {
            code.input_lang = "diff";
            return (preview(&patch.join("\n")).into_owned(), code);
        }
    }

    if !input.is_string() {
        code.input_lang = "json";
    }
    (value_text(input), code)
}

fn summary(text: &str) -> String {
    let mut chars = text.lines().next().unwrap_or("").chars();
    let mut out: String = chars.by_ref().take(96).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

impl Conversation {
    fn truncate(&mut self, keep: usize) {
        if keep >= self.blocks.len() {
            return;
        }
        self.blocks.truncate(keep);
        self.streams.retain(|_, idx| *idx < keep);
        self.tools.retain(|_, idx| *idx < keep);
        self.calls.retain(|_, idx| *idx < keep);
        self.tasks.retain(|_, idx| *idx < keep);
        self.commands.retain(|_, idx| *idx < keep);
        self.lanes.clear();
        for (idx, b) in self.blocks.iter().enumerate() {
            if !b.lane_id.is_empty() {
                self.lanes.insert(b.lane_id.clone(), idx);
            }
        }
    }

    fn export_summary(&self, max_chars: usize) -> String {
        let entries: Vec<_> = self
            .blocks
            .iter()
            .filter(|b| {
                b.name != "Thinking" && !b.name.starts_with("Done") && !b.name.starts_with("Failed")
            })
            .map(|b| crate::handoff::Entry {
                who: b.name.clone(),
                text: b.raw.clone(),
                detail: !matches!(b.name.as_str(), "You" | "Assistant"),
            })
            .collect();
        crate::handoff::summary(&entries, max_chars)
    }

    fn export(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            b.export(&mut out);
        }
        out
    }

    fn update(&mut self, ev: &Value) -> Option<usize> {
        let field = |key: &str| ev[key].as_str().unwrap_or("");
        let kind = field("kind");
        let text = field("text");
        let failed = ev["is_error"] == true;
        let parent = field("parent");
        let id = field("id");
        // Route child events belonging to a subagent lane directly into that lane block.
        if !parent.is_empty() {
            if let Some(&lane_idx) = self.lanes.get(parent) {
                self.blocks[lane_idx].push_child(ev);
                return Some(lane_idx);
            }
        }
        let next = self.blocks.len();
        let mut i = next;
        let mut b = Block {
            style: DIM,
            ..Default::default()
        };
        match kind {
            "user" => {
                self.streams.clear();
                b.name = "You".into();
                b.style = USER;
                b.raw = text.into();
            }
            "delta" | "block" => {
                let key = field("key");
                if !key.is_empty() {
                    i = *self
                        .streams
                        .entry((parent.into(), key.into()))
                        .or_insert(next);
                }
                if i < next {
                    let block = &mut self.blocks[i];
                    if kind == "block" {
                        block.raw.clear();
                        block.cut = false;
                    }
                    block.append(text, MAX_TEXT);
                    return Some(i);
                }
                if field("block") == "thinking" {
                    b.name = "Thinking".into();
                    b.folded = Some(true);
                } else {
                    b.name = if parent.is_empty() {
                        "Assistant".into()
                    } else {
                        "Subagent".into()
                    };
                    b.style = HEADING;
                    b.markdown = true;
                }
                b.append(text, MAX_TEXT);
            }
            "tool" | "permission" => {
                let raw_name = ev["name"]
                    .as_str()
                    .or(ev["tool"].as_str())
                    .unwrap_or("Tool");
                let name = raw_name.trim_start_matches("mcp__").replace("__", ":");
                let input = &ev["input"];
                let (shown, code) = tool_input(&name, input);
                b.raw = shown;
                let arg = argument(input)
                    .map(String::from)
                    .unwrap_or_else(|| value_text(input));
                let arg = arg.as_str();
                b.code = Some(code);
                let is_lane =
                    kind == "tool" && !id.is_empty() && matches!(raw_name, "Agent" | "Task");
                if is_lane {
                    let sub_type = input["subagent_type"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&name);
                    b.name = format!("[{sub_type}]  {}", summary(arg));
                    b.lane_id = id.into();
                    b.lane_status = "running".into();
                    self.lanes.insert(id.into(), i);
                } else {
                    b.name = format!("{name}  {}", summary(arg));
                }
                b.style = TOOL;
                if kind == "permission" {
                    b.name = format!("Permission · {}", b.name);
                } else {
                    if !id.is_empty() {
                        self.tools.insert(id.into(), i);
                        self.calls.insert(id.into(), i);
                    }
                    b.folded = Some(true);
                }
            }
            "tool_progress" => {
                i = *self.tools.get(id)?;
                let block = &mut self.blocks[i];
                block.elapsed = ev["secs"].as_f64();
                return Some(i);
            }
            "tool_result" => {
                if let Some(idx) = self.tools.remove(id) {
                    i = idx;
                    b = std::mem::take(&mut self.blocks[i]);
                    b.elapsed = None;
                    if !b.raw.is_empty() && !ev["content"].as_str().unwrap_or("").is_empty() {
                        b.raw.push_str(OUTPUT_RULE);
                    }
                } else {
                    b.name = "Output".into();
                    b.folded = Some(true);
                    b.code = Some(Code::default());
                }
                let at = b.raw.len();
                b.code.get_or_insert_default().output_at = Some(at);
                b.raw.push_str(&value_text(&ev["content"]));
                if !b.lane_id.is_empty() {
                    b.lane_status = if failed { "failed" } else { "completed" }.into();
                }
                if failed {
                    b.name = format!("Failed · {}", b.name);
                    b.style = ERROR;
                    b.folded = Some(false);
                } else {
                    b.name = format!("✓  {}", b.name);
                    b.style = GOOD;
                }
            }
            "task" => {
                if ev["ambient"] == true {
                    return None;
                }
                let tuid = field("tool_use_id");
                if !tuid.is_empty() {
                    if let Some(&lane_idx) = self.lanes.get(tuid) {
                        let lane = &mut self.blocks[lane_idx];
                        let status = match field("op") {
                            "end" => field("status"),
                            "update" => ev["patch"]["status"].as_str().unwrap_or("running"),
                            _ => "running",
                        };
                        if !status.is_empty() {
                            lane.lane_status = status.into();
                        }
                        if let Some(n) = ev["tools"].as_u64() {
                            lane.lane_tools = lane.lane_tools.max(n as usize);
                        }
                        return Some(lane_idx);
                    }
                }
                let task = field("task_id");
                // A command: the call is in the chat already.
                let call = if tuid.is_empty() {
                    self.commands.get(task)
                } else {
                    self.calls.get(tuid)
                };
                if let Some(&at) = call {
                    if !task.is_empty() {
                        self.commands.insert(task.into(), at);
                    }
                    let status = &mut self.blocks[at].lane_status;
                    let moved = ev["background"] == true || ev["patch"]["is_backgrounded"] == true;
                    if field("op") == "end" {
                        self.commands.remove(task);
                        if status.is_empty() {
                            return None;
                        }
                        *status = format!("background, {}", field("status"));
                    } else if moved {
                        *status = "running in the background".into();
                    } else {
                        return None;
                    }
                    return Some(at);
                }
                if !task.is_empty() {
                    i = *self.tasks.entry(task.into()).or_insert(next);
                }
                if i < next {
                    b = std::mem::take(&mut self.blocks[i]);
                }
                let status = match field("op") {
                    "end" => {
                        self.tasks.remove(task);
                        field("status")
                    }
                    "update" => ev["patch"]["status"].as_str().unwrap_or("running"),
                    _ => "running",
                };
                let detail = ev["summary"]
                    .as_str()
                    .or(ev["description"].as_str())
                    .unwrap_or("");
                if !detail.is_empty() {
                    b.raw = preview(detail).into_owned();
                    b.code = None;
                }
                b.name = format!("Task · {status}  {}", summary(&b.raw));
                if let Some(n) = ev["tools"].as_u64() {
                    b.name.push_str(&format!(" · {n} tools"));
                }
                b.style = match status {
                    "failed" => ERROR,
                    "completed" => GOOD,
                    _ => TOOL,
                };
                b.folded = Some(b.style != ERROR);
            }
            "plan" => {
                b.name = "Plan".into();
                for item in ev["entries"].as_array().into_iter().flatten() {
                    let mark = match item["status"].as_str() {
                        Some("completed") => "✓",
                        Some("in_progress") => "→",
                        _ => "○",
                    };
                    if !b.raw.is_empty() {
                        b.raw.push('\n');
                    }
                    b.raw.push_str(&format!(
                        "{mark}  {}",
                        item["content"].as_str().unwrap_or("")
                    ));
                }
            }
            "result" => {
                self.streams.clear();
                b.style = if failed { ERROR } else { DIM };
                b.name = if ev["incomplete"] == true {
                    "Incomplete".into()
                } else if failed {
                    "Failed".into()
                } else {
                    "Done".into()
                };
                if let Some(ms) = ev["duration_ms"].as_f64() {
                    b.name.push_str(&format!(" · {:.1}s", ms / 1000.));
                }
                if let Some(cost) = ev["cost"].as_f64() {
                    b.name.push_str(&format!(" · ${cost:.4} total"));
                }
                let usage = &ev["usage"];
                let tokens = ev["context_tokens"].as_u64().unwrap_or_else(|| {
                    [
                        "input_tokens",
                        "cache_read_input_tokens",
                        "cache_creation_input_tokens",
                    ]
                    .iter()
                    .map(|k| usage[*k].as_u64().unwrap_or(0))
                    .sum::<u64>()
                });
                if tokens > 0 {
                    b.name.push_str(&format!(" · {tokens} context tokens"));
                }
                if let Some(n) = usage["output_tokens"].as_u64() {
                    b.name.push_str(&format!(" · {n} output"));
                }
                if !matches!(field("stop_reason"), "" | "end_turn") {
                    b.name
                        .push_str(&format!(" · {}", field("stop_reason").replace('_', " ")));
                }
                if failed {
                    b.raw = clean(text).into_owned();
                }
            }
            "stderr" | "error" | "note" => {
                if kind == "stderr"
                    && !["error", "fatal", "denied", "not found", "failed"]
                        .iter()
                        .any(|p| text.to_lowercase().contains(p))
                {
                    return None;
                }
                b.style = if kind == "note" { DIM } else { ERROR };
                b.raw = clean(text).into_owned();
            }
            _ => return None,
        }
        b.images.extend(
            ev["images"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|img| img["path"].as_str().map(String::from)),
        );
        if i == next {
            self.blocks.push(b);
        } else {
            self.blocks[i] = b;
        }
        Some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn a_command_in_the_background_stays_one_card() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool","id":"t1","name":"Bash","input":{"command":"sleep 9"}}));
        let task = |op: &str, more: Value| {
            let mut ev = json!({"kind":"task","op":op,"task_id":"k1"});
            ev.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            ev
        };
        // The turn waits for it: nothing to add.
        let start = task("start", json!({"tool_use_id":"t1","background":false}));
        assert_eq!(c.update(&start), None);
        let moved = task("update", json!({"patch":{"is_backgrounded":true}}));
        assert_eq!(c.update(&moved), Some(0));
        c.update(&json!({"kind":"tool_result","id":"t1","content":"Running in background"}));
        assert_eq!(c.blocks[0].lane_status, "running in the background");
        let end = task("end", json!({"tool_use_id":"t1","status":"completed"}));
        assert_eq!(c.update(&end), Some(0));
        assert_eq!(c.blocks[0].lane_status, "background, completed");
        assert_eq!(c.blocks.len(), 1);
    }

    #[test]
    fn interleaved_streams_keep_source_and_replace_final_blocks() {
        let mut c = Conversation::default();
        for e in [
            json!({"kind":"delta","key":"k","text":"**hel"}),
            json!({"kind":"delta","key":"k","parent":"agent","text":"another"}),
            json!({"kind":"delta","key":"k","text":"lo**"}),
        ] {
            c.update(&e);
        }
        assert_eq!(c.blocks.len(), 2);
        assert_eq!(c.blocks[0].render("").text, "hello");
        assert!(c.export().contains("**hello**"));
        c.update(&json!({"kind":"block","key":"k","text":"final"}));
        assert_eq!(c.blocks[0].raw, "final");
        assert_eq!(c.blocks[1].raw, "another");
    }
    #[test]
    fn errors_unfold_in_place_and_long_outputs_keep_their_tail() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool","id":"1","name":"Bash","input":{"command":"cargo test"}}));
        c.update(&json!({"kind":"tool","id":"2","name":"Read","input":{"path":"file"}}));
        c.update(&json!({"kind":"tool_result","id":"1","is_error":true,"content":format!("{}failed","🐈".repeat(5000))}));
        assert_eq!(c.blocks.len(), 2);
        let body = c.blocks[0].render("").text;
        assert!(body.ends_with("failed") && body.contains("output shortened") && body.len() < 8500);
        assert_eq!(c.blocks[1].folded, Some(true));
    }

    #[test]
    fn conversation_truncate_rebuilds_maps_and_exports_summary() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"user","text":"Turn 1"}));
        c.update(&json!({"kind":"block","key":"k1","text":"Answer 1"}));
        c.update(&json!({"kind":"result","duration_ms":100}));
        c.update(&json!({"kind":"user","text":"Turn 2"}));
        c.update(&json!({"kind":"tool","id":"t1","name":"Agent","input":{"prompt":"sub"}}));
        c.update(&json!({"kind":"tool","id":"t2","name":"Read","input":{"path":"a.rs"}}));

        assert_eq!(c.blocks.len(), 6);
        assert!(c.lanes.contains_key("t1"));
        assert!(c.tools.contains_key("t2"));

        let summary = c.export_summary(200);
        assert!(summary.contains("You: Turn 1"));
        assert!(summary.contains("Assistant: Answer 1"));

        c.truncate(3);
        assert_eq!(c.blocks.len(), 3);
        assert!(!c.lanes.contains_key("t1"));
        assert!(!c.tools.contains_key("t2"));
        assert!(c.streams.is_empty());
        assert!(c.export_summary(10).chars().count() <= 10);
    }

    #[test]
    fn messages_have_no_speaker_labels() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"user","text":"こんにちは 🐈"}));
        c.update(&json!({"kind":"block","key":"a","text":"漢字 [リンク](https://one.test)"}));
        let texts: Vec<_> = c.blocks.iter().map(|b| b.render("").text).collect();
        assert_eq!(texts, ["こんにちは 🐈", "漢字 リンク"]);
        assert!(c.blocks[0].is_from_user() && !c.blocks[1].is_from_user());
        // The saved text still tells who said what.
        assert!(c.export().starts_with("You\n") && c.export().contains("Assistant\n"));
    }

    #[test]
    fn tool_calls_show_input_and_output_apart() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool","id":"1","name":"Bash","input":{"command":"ls"}}));
        c.update(&json!({"kind":"tool_result","id":"1","content":"a\0b\n"}));
        let b = &mut c.blocks[0];
        assert_eq!(b.render("").text, "Bash  ls");
        assert_eq!(b.render("").segs[0].progress, Some(Progress::Done));
        b.folded = Some(false);
        let d = b.render("");
        assert_eq!(d.text, "Bash  ls\n\nls\n\na?b");
        assert_eq!(d.text.len(), d.styles.len());
        let titles: Vec<_> = d
            .segs
            .iter()
            .filter_map(|s| match &s.part {
                Part::Section { title, lang, .. } => Some((*title, lang.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(titles, [("Input", "bash"), ("Output", "")]);
    }

    #[test]
    fn plans_and_subagents_have_one_style_per_byte() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"plan","entries":[{"content":"é","status":"completed"},{"content":"b"}]}));
        c.update(&json!({"kind":"tool","id":"a","name":"Task","input":{"prompt":"look"}}));
        c.update(
            &json!({"kind":"tool","parent":"a","id":"b","name":"Bash","input":{"command":"ls é"}}),
        );
        for b in &mut c.blocks {
            b.folded = b.folded.map(|_| false);
            let d = b.render("");
            assert_eq!(d.text.len(), d.styles.len());
        }
        let plan = c.blocks[0].render("");
        assert_eq!(plan.segs.len(), 3);
        assert!(plan.text.contains("✓") && plan.text.contains('é'));
        assert!(c.blocks[1].render("").segs.iter().any(|s| s.quote == 1));
    }

    #[test]
    fn search_wraps_both_ways_and_keeps_characters_whole() {
        // Kelvin (3 bytes) folds to "k" (1 byte), "İ" (2) to "i".
        let text = "\u{212A}a İ ka KA";
        let all: Vec<_> = ["\u{212A}a", "ka", "KA"]
            .iter()
            .map(|m| {
                let start = text.find(m).unwrap();
                start..start + m.len()
            })
            .collect();
        let mut from = 0;
        for want in [&all[0], &all[1], &all[2], &all[0]] {
            let m = search(text, "kA", from, false).unwrap();
            assert_eq!(&m, want);
            from = m.end;
        }
        let mut from = text.len();
        for want in [&all[2], &all[1], &all[0], &all[2]] {
            let m = search(text, "ka", from, true).unwrap();
            assert_eq!(&m, want);
            from = m.start;
        }
        assert_eq!(&text[search(text, "i", 0, false).unwrap()], "İ");
        assert_eq!(search(text, "zz", 0, true), None);
        assert_eq!(search(text, "", 0, false), None);
    }

    #[test]
    fn export_and_find_include_subagent_work() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool","id":"a","name":"Task","input":{"prompt":"look"}}));
        c.update(&json!({"kind":"block","parent":"a","key":"k","text":"first\nNeedle"}));
        assert!(c.export().contains("  │   first\n  │   Needle"));
        assert!(c.blocks[0].contains("needle"));
    }

    #[test]
    fn terminal_codes_and_progress_lines_are_cleaned() {
        let raw = "\x1b[1;32mok\x1b[0m \x1b]8;;http://x\x07link\x1b]8;;\x1b\\\x1b(B\r\n 10%\r 55%\r100%\r\ndone\r";
        assert_eq!(clean(raw), "ok link\n100%\ndone");
        assert_eq!(clean("a\x1b]0;unterminated\nb"), "a\nb");
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool_result","id":"1","content":"\x1b[31mred\x1b[m"}));
        assert_eq!(c.blocks[0].raw, "red");
    }

    #[test]
    fn long_replies_and_busy_subagents_stay_bounded() {
        let mut c = Conversation::default();
        let line = format!("{}\n", "é".repeat(500));
        c.update(&json!({"kind":"delta","key":"k","text":"```\n"}));
        for _ in 0..1200 {
            c.update(&json!({"kind":"delta","key":"k","text":line}));
        }
        c.update(&json!({"kind":"delta","key":"k","text":"END"}));
        let b = &c.blocks[0];
        assert!(b.cut && b.raw.len() <= MAX_TEXT && b.raw.ends_with("END"));
        // The dropped opening fence is restored.
        assert!(b.raw.starts_with("```\né"));
        assert!(c.export().contains(CUT_NOTE));

        c.update(&json!({"kind":"tool","id":"a","name":"Agent","input":{}}));
        for i in 0..MAX_CHILDREN * 2 {
            let id = i.to_string();
            c.update(&json!({"kind":"tool","parent":"a","id":id,"name":"Read","input":{}}));
        }
        let last = (MAX_CHILDREN * 2 - 1).to_string();
        c.update(&json!({"kind":"tool_result","parent":"a","id":last,"content":""}));
        c.update(&json!({"kind":"tool_result","parent":"a","id":"0","content":""}));
        let lane = &c.blocks[1];
        assert!(lane.lane_children.len() <= MAX_CHILDREN);
        assert_eq!(
            lane.lane_dropped + lane.lane_children.len(),
            MAX_CHILDREN * 2
        );
        assert_eq!(lane.lane_children.last().unwrap().style, GOOD);
        assert!(c.export().contains("earlier steps"));
    }

    #[test]
    fn streaming_redraws_are_limited() {
        let ms = Duration::from_millis;
        assert!(due(None, ms(0)));
        assert!(!due(Some(ms(10)), ms(0)));
        assert!(due(Some(ms(40)), ms(0)));
        assert!(!due(Some(ms(40)), ms(50)));
        assert!(due(Some(ms(500)), ms(900)));
    }

    #[test]
    fn option_like_targets_are_refused() {
        assert!(open_target("-psn", "/", &[])
            .unwrap_err()
            .contains("option"));
        assert_eq!(
            not_an_option(std::path::Path::new("-a.png")),
            std::path::Path::new("./-a.png")
        );
    }

    #[test]
    fn tool_calls_are_coloured_by_tool_and_path() {
        let mut c = Conversation::default();
        c.update(&json!({"kind":"tool","id":"1","name":"Bash","input":{"command":"cargo test --locked","timeout":5}}));
        c.update(&json!({"kind":"tool_result","id":"1","content":"{\"ok\": true}"}));
        c.update(&json!({"kind":"tool","id":"2","name":"Read","input":{"file_path":"/é/a.rs"}}));
        c.update(&json!({"kind":"tool_result","id":"2","content":"     1→fn é() {}"}));
        c.update(&json!({"kind":"tool","id":"3","name":"Edit","input":{"file_path":"a.rs","old_string":"let a;","new_string":"let é;","replace_all":true}}));
        let of = |b: &Block, needle: &str| {
            let styles = b.code_styles().unwrap();
            assert_eq!(styles.len(), b.raw.len());
            styles.as_bytes()[b.raw.find(needle).unwrap()]
        };
        let normal = |role| highlight::NORMAL + role;
        let b = &c.blocks[0];
        assert!(b.raw.starts_with("cargo test --locked\n# timeout: 5\n────"));
        assert_eq!(of(b, "cargo"), normal(highlight::FUNCTION));
        assert_eq!(of(b, "\"ok\""), normal(highlight::PROPERTY));
        assert_eq!(of(&c.blocks[1], "fn"), normal(highlight::KEYWORD));
        let b = &c.blocks[2];
        assert!(b
            .raw
            .starts_with("a.rs  (replace_all: true)\n-let a;\n+let é;"));
        assert_eq!(of(b, "let a"), highlight::REMOVED + highlight::KEYWORD);
        assert_eq!(of(b, "let é"), highlight::ADDED + highlight::KEYWORD);
        for block in &mut c.blocks {
            block.folded = Some(false);
            let rich = block.render("");
            assert_eq!(rich.text.len(), rich.styles.len());
        }
    }

    #[test]
    fn incomplete_turn_is_distinct_from_failure_and_success() {
        let mut c = Conversation::default();
        c.update(
            &json!({"kind":"result", "is_error":true, "incomplete":true, "stop_reason":"length"}),
        );
        assert_eq!(c.blocks[0].name, "Incomplete · length");
    }

    #[test]
    fn result_prefers_explicit_context_tokens_over_cumulative_usage_sum() {
        let mut c = Conversation::default();
        c.update(&json!({
            "kind": "result",
            "duration_ms": 1500,
            "context_tokens": 54365,
            "usage": {
                "input_tokens": 32820,
                "cache_read_input_tokens": 779686,
                "output_tokens": 31394
            }
        }));
        assert!(c.blocks[0].name.contains("54365 context tokens"));
        assert!(!c.blocks[0].name.contains("812506"));
    }
}
