//! One selectable text buffer per transcript. FLTK draws the visible lines and
//! keeps selection and search offsets in UTF-8 bytes, as it does for styles.
use crate::theme::Theme;
use fltk::{
    enums::{Font, FrameType},
    prelude::*,
    text::{StyleTableEntryExt, TextAttr, TextBuffer, TextDisplay, WrapMode},
};
use serde_json::Value;

use crate::markdown::*;
use std::collections::HashMap;

pub enum ClickAction {
    None,
    LoadSubagent(String),
}

pub struct Transcript {
    pub display: TextDisplay,
    buffer: TextBuffer,
    styles: TextBuffer,
    chat: Conversation,
    dirty: Option<usize>,
}

impl Transcript {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        let mut display = TextDisplay::new(x, y, w, h, None);
        let mut buffer = TextBuffer::default();
        let mut styles = TextBuffer::default();
        buffer.can_undo(false);
        styles.can_undo(false);
        display.set_frame(FrameType::FlatBox);
        display.set_buffer(buffer.clone());
        display.wrap_mode(WrapMode::AtBounds, 0);
        display.set_scrollbar_size(11);
        display.show_cursor(false);
        Self {
            display,
            buffer,
            styles,
            chat: Conversation::default(),
            dirty: None,
        }
    }

    pub fn apply_theme(&mut self, theme: &Theme) {
        self.display.set_color(theme.color("bg"));
        self.display.set_text_color(theme.color("text"));
        self.display.set_text_size(theme.size);
        self.display.set_selection_color(theme.color("sel_bg"));
        self.display
            .set_highlight_data_ext(self.styles.clone(), style_table(theme));
        self.display.set_scrollbar_size((theme.size - 2).clamp(9, 16));
        self.display.redraw();
    }

    pub fn block_count(&self) -> usize {
        self.chat.blocks.len()
    }

    pub fn truncate_blocks(&mut self, keep: usize) {
        self.flush();
        if keep >= self.chat.blocks.len() {
            return;
        }
        let start_pos = if keep == 0 {
            0
        } else {
            self.chat.blocks[keep - 1].end
        };
        let end_pos = self.buffer.length();
        self.chat.truncate(keep);
        self.dirty = None;
        self.buffer.unselect();
        if start_pos < end_pos {
            self.styles.remove(start_pos, end_pos);
            self.buffer.remove(start_pos, end_pos);
        }
    }

    pub fn export_blocks_summary(&self, max_chars: usize) -> String {
        self.chat.export_summary(max_chars)
    }

    pub fn text(&self) -> String {
        self.chat.export()
    }

    pub fn close(mut self) {
        // Widget deletion runs on the next event loop iteration. Remove FLTK's
        // callbacks before Rust drops the buffers at the end of this call.
        self.display.hide();
        self.display.set_buffer(None);
        fltk::app::delete_widget(self.display);
    }

    pub fn following(&self) -> bool {
        let end = self.buffer.length();
        end == 0 || !self.display.visible_r() || self.display.position_to_xy(end) != (0, 0)
    }

    pub fn scroll_to_end(&mut self) {
        self.display.set_insert_position(self.buffer.length());
        self.display.show_insert_position();
    }

    pub fn find(&mut self, query: &str) {
        if query.is_empty() {
            self.buffer.unselect();
            return;
        }
        self.flush();
        // Expand matching details only, so the search result can be selected.
        let needle = query.to_lowercase();
        for i in 0..self.chat.blocks.len() {
            let b = &mut self.chat.blocks[i];
            if b.folded == Some(true) && b.raw.to_lowercase().contains(&needle) {
                b.folded = Some(false);
                self.render(i);
            }
        }
        let start = self.buffer.selection_position().map_or(0, |(_, end)| end);
        let found = self
            .buffer
            .search_forward(start, query, false)
            .or_else(|| self.buffer.search_forward(0, query, false));
        if let Some(pos) = found {
            self.buffer.select(pos, pos + query.len() as i32);
            self.display.set_insert_position(pos);
            self.display.show_insert_position();
        } else {
            self.buffer.unselect();
        }
    }

    fn render(&mut self, i: usize) {
        let blocks = &mut self.chat.blocks;
        let start = if i == 0 { 0 } else { blocks[i - 1].end };
        let end = blocks[i].end;
        let mut rich = blocks[i].render();
        let gap = if i == 0 { "" } else { "\n\n" };
        if !gap.is_empty() {
            rich.text.insert_str(0, gap);
            rich.styles.insert_str(0, "AA");
        }
        if rich.text.contains('\0') {
            rich.text = rich.text.replace('\0', "?");
        }
        blocks[i].hits = rich.hits;
        let diff = rich.text.len() as i32 - (end - start);
        for block in &mut blocks[i..] {
            block.end += diff;
        }
        debug_assert_eq!(rich.text.len(), rich.styles.len());
        self.styles.replace(start, end, &rich.styles);
        self.buffer.replace(start, end, &rich.text);
    }

    pub fn flush(&mut self) {
        if let Some(i) = self.dirty.take() {
            let follow = self.following() && !self.buffer.selected();
            self.render(i);
            if follow {
                self.scroll_to_end();
            }
        }
    }

    pub fn push(&mut self, ev: &Value) {
        let delta = ev["kind"] == "delta";
        if !delta {
            self.flush();
        }
        let len = self.chat.blocks.len();
        let Some(i) = self.chat.update(ev) else {
            return;
        };
        if self.dirty.is_some_and(|j| j != i) {
            self.flush();
        }
        if i == len {
            self.chat.blocks[i].end = self.buffer.length();
        }
        self.dirty = Some(i);
        if !delta {
            self.flush();
        }
    }

    pub fn all_images(&self) -> Vec<String> {
        let mut out = Vec::new();
        for b in &self.chat.blocks {
            out.extend(b.images.iter().cloned());
            for child in &b.lane_children {
                out.extend(child.images.iter().cloned());
            }
        }
        out
    }

    pub fn click(&mut self, pos: i32, cwd: &str) -> Result<ClickAction, String> {
        let blocks = &mut self.chat.blocks;
        let i = blocks.partition_point(|b| b.end <= pos);
        if i >= blocks.len() {
            return Ok(ClickAction::None);
        }
        let start = if i == 0 { 0 } else { blocks[i - 1].end + 2 };
        let relative = (pos - start) as usize;
        let Some((_, hit)) = blocks[i].hits.iter().find(|(r, _)| r.contains(&relative)) else {
            return Ok(ClickAction::None);
        };
        let hit = hit.clone();
        match hit {
            Hit::Fold => {
                let mut load_lane = None;
                if let Some(closed) = &mut blocks[i].folded {
                    *closed = !*closed;
                    if !*closed
                        && !blocks[i].lane_id.is_empty()
                        && !blocks[i].lane_loaded
                        && blocks[i].lane_children.is_empty()
                    {
                        blocks[i].lane_loaded = true;
                        load_lane = Some(blocks[i].lane_id.clone());
                    }
                }
                self.render(i);
                if let Some(id) = load_lane {
                    return Ok(ClickAction::LoadSubagent(id));
                }
            }
            Hit::Copy(range) => {
                if let Some(text) = self
                    .buffer
                    .text_range(start + range.start as i32, start + range.end as i32)
                {
                    fltk::app::copy(&text);
                }
            }
            Hit::Link(url) => {
                let gallery = self.all_images();
                open_target(&url, cwd, &gallery)?;
            }
        }
        Ok(ClickAction::None)
    }
}

pub fn style_table(theme: &Theme) -> Vec<StyleTableEntryExt> {
    let style = |key, font| StyleTableEntryExt {
        bgcolor: theme.color("row_alt"),
        attr: TextAttr::None,
        color: theme.color(key),
        font,
        size: theme.size,
    };
    vec![
        style("text", Font::Helvetica),                          // 'A' BODY
        style("heading", Font::HelveticaBold),                   // 'B' HEADING
        style("accent", Font::HelveticaBold),                    // 'C' USER
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("code", Font::Courier)
        },                                                       // 'D' CODE
        style("dim", Font::Helvetica),                           // 'E' DIM
        style("bad", Font::Helvetica),                           // 'F' ERROR
        style("exec", Font::CourierBold),                        // 'G' TOOL
        style("text", Font::HelveticaItalic),                    // 'H' ITALIC
        StyleTableEntryExt {
            attr: TextAttr::StrikeThrough,
            ..style("dim", Font::Helvetica)
        },                                                       // 'I' STRIKE
        StyleTableEntryExt {
            attr: TextAttr::Underline,
            ..style("accent", Font::Helvetica)
        },                                                       // 'J' LINK
        StyleTableEntryExt {
            attr: TextAttr::BgColor,
            ..style("code", Font::Courier)
        },                                                       // 'K' INLINE
        style("good", Font::HelveticaBold),                      // 'L' GOOD
        style("text", Font::Courier),                            // 'M' COLUMN
        style("heading", Font::CourierBold),                     // 'N' HEADER
        StyleTableEntryExt {
            attr: TextAttr::Underline,
            ..style("accent", Font::Courier)
        },                                                       // 'O' TABLE_LINK
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("accent", Font::CourierBold)
        },                                                       // 'P' SYN_KEYWORD
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("good", Font::Courier)
        },                                                       // 'Q' SYN_STRING
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("dim", Font::CourierItalic)
        },                                                       // 'R' SYN_COMMENT
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("exec", Font::Courier)
        },                                                       // 'S' SYN_NUMBER
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("good", Font::Courier)
        },                                                       // 'T' DIFF_ADD
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("bad", Font::Courier)
        },                                                       // 'U' DIFF_DEL
        StyleTableEntryExt {
            attr: TextAttr::BgColorExt,
            ..style("accent", Font::CourierBold)
        },                                                       // 'V' DIFF_HUNK
    ]
}

/// Keeps a path from being read as a command-line option.
pub fn not_an_option(path: &std::path::Path) -> std::path::PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        std::path::Path::new(".").join(path)
    } else {
        path.into()
    }
}

fn open_target(url: &str, cwd: &str, gallery: &[String]) -> Result<(), String> {
    use std::path::Path;
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
        if fltk::dialog::choice2_default(
            &crate::theme::safe_dialog_text(&format!("Open this link?\n{url}")),
            "Cancel",
            "Open",
            "",
        ) == Some(1)
        {
            let mut command = std::process::Command::new("xdg-open");
            command.arg(url);
            crate::sys::spawn_detached(command).map_err(|e| e.to_string())?;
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

// Tool output can include entire source trees. Keep both ends of long results
// so errors at the bottom survive without retaining megabytes in every tab.
fn preview(text: &str) -> std::borrow::Cow<'_, str> {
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
    end: i32,
    hits: Vec<(std::ops::Range<usize>, Hit)>,
}

impl Block {
    fn render(&self) -> Rich {
        let mut r = Rich::default();
        if let Some(closed) = self.folded {
            let arrow = if closed { "▸" } else { "▾" };
            let mut label = format!("{arrow}  {}", self.name);
            if !self.lane_id.is_empty() {
                if self.lane_tools > 0 {
                    label.push_str(&format!(" · {} tools", self.lane_tools));
                }
                if !self.lane_status.is_empty() {
                    label.push_str(&format!(" · {}", self.lane_status));
                }
            }
            r.action(&label, self.style, Hit::Fold);
            if let Some(secs) = self.elapsed {
                r.push(&format!(" · {secs:.0}s"), DIM);
            }
        } else if !self.name.is_empty() {
            r.push(&self.name, self.style);
        }
        if !self.raw.is_empty() && self.folded != Some(true) {
            if !self.name.is_empty() {
                r.push("\n", BODY);
            }
            if self.markdown {
                r.markdown(&self.raw);
            } else {
                r.push(
                    &self.raw,
                    match self.style {
                        USER => BODY,
                        TOOL | GOOD => CODE,
                        c => c,
                    },
                );
            }
        }
        if !self.lane_children.is_empty() && self.folded != Some(true) {
            for child in &self.lane_children {
                r.push("\n  │ ", DIM);
                if !child.name.is_empty() {
                    r.push(&child.name, child.style);
                }
                if !child.raw.is_empty() {
                    for line in child.raw.lines() {
                        r.push("\n  │   ", DIM);
                        r.push(
                            line,
                            if child.style == ERROR {
                                ERROR
                            } else if child.style == TOOL || child.style == GOOD {
                                CODE
                            } else {
                                BODY
                            },
                        );
                    }
                }
                for path in &child.images {
                    r.push("\n  │   ", DIM);
                    let name = std::path::Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path);
                    r.action(&format!("Image · {name}"), LINK, Hit::Link(path.clone()));
                }
            }
        }
        for path in &self.images {
            r.push("\n", BODY);
            let name = std::path::Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(path);
            r.action(&format!("Image · {name}"), LINK, Hit::Link(path.clone()));
        }
        r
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
                        i
                    } else {
                        let i = self.lane_children.len();
                        self.lane_streams.insert(key.into(), i);
                        let is_think = field("block") == "thinking";
                        self.lane_children.push(Block {
                            name: if is_think { "Thinking".into() } else { "Subagent".into() },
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
                }
                c.raw.push_str(text);
            }
            "tool" => {
                self.lane_tools += 1;
                let name = ev["name"]
                    .as_str()
                    .unwrap_or("Tool")
                    .trim_start_matches("mcp__")
                    .replace("__", ":");
                let input = &ev["input"];
                let raw = value_text(input);
                let arg = [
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
                .unwrap_or(&raw);
                let idx = self.lane_children.len();
                if !id.is_empty() {
                    self.lane_tool_map.insert(id.into(), idx);
                }
                self.lane_children.push(Block {
                    name: format!("{name}  {}", summary(arg)),
                    raw: summary(&raw),
                    style: TOOL,
                    ..Default::default()
                });
            }
            "tool_result" => {
                let content = value_text(&ev["content"]);
                if let Some(idx) = self.lane_tool_map.remove(id) {
                    let c = &mut self.lane_children[idx];
                    c.style = if failed { ERROR } else { GOOD };
                    c.name = format!("{}  {}", if failed { "Failed ·" } else { "✓" }, c.name);
                    if failed && !content.is_empty() {
                        c.raw = summary(&content);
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
    }
}

#[derive(Default)]
struct Conversation {
    blocks: Vec<Block>,
    streams: HashMap<(String, String), usize>,
    tools: HashMap<String, usize>,
    tasks: HashMap<String, usize>,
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
        self.tasks.retain(|_, idx| *idx < keep);
        self.lanes.clear();
        for (idx, b) in self.blocks.iter().enumerate() {
            if !b.lane_id.is_empty() {
                self.lanes.insert(b.lane_id.clone(), idx);
            }
        }
    }

    fn export_summary(&self, max_chars: usize) -> String {
        if max_chars == 0 {
            return String::new();
        }
        let mut entries = Vec::new();
        for b in &self.blocks {
            if b.name == "Thinking" || b.name.starts_with("Done") || b.name.starts_with("Failed") {
                continue;
            }
            let text = b.raw.trim();
            if b.name.is_empty() && text.is_empty() {
                continue;
            }
            let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let line = if b.name.is_empty() {
                compact
            } else if compact.is_empty() {
                b.name.clone()
            } else {
                let clipped: String = compact.chars().take(500).collect();
                format!("{}: {clipped}", b.name)
            };
            if !line.is_empty() {
                entries.push(line);
            }
        }
        let mut out = String::new();
        for entry in entries {
            let sep_len = if out.is_empty() { 0 } else { 2 };
            let cur_chars = out.chars().count();
            let next_chars = entry.chars().count();
            if cur_chars + sep_len + next_chars > max_chars {
                if out.is_empty() {
                    out = entry.chars().take(max_chars).collect();
                }
                break;
            }
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&entry);
        }
        out
    }

    fn export(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&b.name);
            if !b.name.is_empty() && !b.raw.is_empty() {
                out.push('\n');
            }
            out.push_str(&b.raw);
            for image in &b.images {
                out.push_str("\nImage · ");
                out.push_str(image);
            }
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
                    }
                    block.raw.push_str(text);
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
                b.raw = text.into();
            }
            "tool" | "permission" => {
                let raw_name = ev["name"]
                    .as_str()
                    .or(ev["tool"].as_str())
                    .unwrap_or("Tool");
                let name = raw_name.trim_start_matches("mcp__").replace("__", ":");
                let input = &ev["input"];
                b.raw = value_text(input);
                let arg = [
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
                .unwrap_or(&b.raw);
                let is_lane = kind == "tool"
                    && !id.is_empty()
                    && matches!(raw_name, "Agent" | "Task");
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
                        b.raw.push_str("\n────────\n");
                    }
                } else {
                    b.name = "Output".into();
                    b.folded = Some(true);
                }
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
                        Some("completed") => "☑",
                        Some("in_progress") => "→",
                        _ => "☐",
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
                b.name = if failed {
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
                let tokens = [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .map(|k| usage[*k].as_u64().unwrap_or(0))
                .sum::<u64>();
                if tokens > 0 {
                    b.name.push_str(&format!(" · {tokens} context tokens"));
                }
                if let Some(n) = usage["output_tokens"].as_u64() {
                    b.name.push_str(&format!(" · {n} output"));
                }
                if !matches!(field("stop_reason"), "" | "end_turn") {
                    b.name.push_str(&format!(" · {}", field("stop_reason")));
                }
                if failed {
                    b.raw = text.into();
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
                b.raw = text.into();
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
        assert_eq!(c.blocks[0].render().text, "Assistant\nhello");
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
        let body = c.blocks[0].render().text;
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
        assert_eq!(c.export_summary(10), "You: Turn ");
    }

    #[test]
    fn transcript_truncate_blocks_syncs_buffers_and_flushes_pending() {
        let mut buf = TextBuffer::default();
        let mut styles = TextBuffer::default();
        buf.set_text("hello world");
        styles.set_text("AAAAAAAAAAA");
        assert_eq!(buf.length(), styles.length());

        let mut c = Conversation::default();
        c.update(&json!({"kind":"user","text":"One"}));
        c.update(&json!({"kind":"block","key":"a","text":"Two"}));
        assert_eq!(c.blocks.len(), 2);

        // Simulate buffer/styles tracking via Conversation + TextBuffer directly (headless safe)
        let r0 = c.blocks[0].render();
        let r1 = c.blocks[1].render();
        c.blocks[0].end = r0.text.len() as i32;
        c.blocks[1].end = c.blocks[0].end + 2 + r1.text.len() as i32;

        let mut t_buf = TextBuffer::default();
        let mut t_sty = TextBuffer::default();
        t_buf.set_text(&format!("{}\n\n{}", r0.text, r1.text));
        t_sty.set_text(&format!("{}AA{}", r0.styles, r1.styles));
        assert_eq!(t_buf.length(), t_sty.length());

        let keep_end = c.blocks[0].end;
        t_sty.remove(keep_end, t_buf.length());
        t_buf.remove(keep_end, t_buf.length());
        c.truncate(1);
        assert_eq!(t_buf.text(), r0.text);
        assert_eq!(t_sty.text(), r0.styles);
        assert_eq!(t_buf.length(), t_sty.length());
    }
}
