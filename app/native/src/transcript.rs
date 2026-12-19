//! One selectable text buffer per transcript. FLTK draws the visible lines and
//! keeps selection and search offsets in UTF-8 bytes, as it does for styles.
use crate::theme::Theme;
use fltk::{
    enums::{Font, FrameType},
    prelude::*,
    text::{StyleTableEntry, TextBuffer, TextDisplay, WrapMode},
};
use serde_json::Value;

const BODY: char = 'A';
const HEADING: char = 'B';
const USER: char = 'C';
const CODE: char = 'D';
const DIM: char = 'E';
const ERROR: char = 'F';
const TOOL: char = 'G';

pub struct Transcript {
    pub display: TextDisplay,
    buffer: TextBuffer,
    styles: TextBuffer,
    stream: Option<String>,
    markdown: Markdown,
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
            stream: None,
            markdown: Markdown::default(),
        }
    }

    pub fn apply_theme(&mut self, theme: &Theme) {
        let style = |key, font| StyleTableEntry {
            color: theme.color(key),
            font,
            size: theme.size,
        };
        self.display.set_color(theme.color("bg"));
        self.display.set_text_color(theme.color("text"));
        self.display.set_text_size(theme.size);
        self.display.set_selection_color(theme.color("sel_bg"));
        self.display.set_highlight_data(
            self.styles.clone(),
            vec![
                style("text", Font::Helvetica),
                style("heading", Font::HelveticaBold),
                style("accent", Font::HelveticaBold),
                style("code", Font::Courier),
                style("dim", Font::Helvetica),
                style("bad", Font::Helvetica),
                style("exec", Font::CourierBold),
            ],
        );
        self.display.redraw();
    }

    pub fn text(&self) -> String {
        self.buffer.text()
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

    fn append(&mut self, text: &str, style: char) {
        if text.is_empty() {
            return;
        }
        // Embedded NUL bytes cannot pass through FLTK's C strings.
        let cleaned;
        let text = if text.contains('\0') {
            cleaned = text.replace('\0', "�");
            &cleaned
        } else {
            text
        };
        if style == BODY {
            self.styles.append(&self.markdown.styles(text));
        } else {
            self.styles.append(&style.to_string().repeat(text.len()));
        }
        self.buffer.append(text);
    }

    fn start(&mut self, label: &str, style: char) {
        self.stream = None;
        self.markdown = Markdown::default();
        if self.buffer.length() > 0 {
            self.append("\n\n", DIM);
        }
        if !label.is_empty() {
            self.append(label, style);
            self.append("\n", DIM);
        }
    }

    pub fn push(&mut self, ev: &Value) {
        let kind = ev["kind"].as_str().unwrap_or_default();
        let text = ev["text"].as_str().unwrap_or_default();
        let failed = ev["is_error"] == true;
        // Don't drag a reader back down when they've scrolled up to older turns.
        let follow = self.following();
        match kind {
            "delta" | "block" => {
                let key = ev["key"].as_str().unwrap_or_default();
                let thinking = ev["block"] == "thinking";
                if kind == "block" || self.stream.as_deref() != Some(key) {
                    let label = if thinking {
                        "Thinking"
                    } else if !ev["parent"].is_null() {
                        "Subagent"
                    } else {
                        "Assistant"
                    };
                    self.start(label, if thinking { DIM } else { HEADING });
                    if kind == "delta" {
                        self.stream = Some(key.to_owned());
                    }
                }
                self.append(text, if thinking { DIM } else { BODY });
            }
            "user" => {
                self.start("You", USER);
                self.append(text, BODY);
            }
            "tool" | "permission" => {
                let name = ev["name"]
                    .as_str()
                    .or_else(|| ev["tool"].as_str())
                    .unwrap_or("Tool");
                self.start(name, TOOL);
                let input = &ev["input"];
                let summary = [
                    "command",
                    "file_path",
                    "path",
                    "query",
                    "description",
                    "prompt",
                ]
                .iter()
                .find_map(|key| input[*key].as_str());
                if let Some(summary) = summary {
                    self.append(&preview(summary), CODE);
                } else if !input.is_null() {
                    self.append(&preview(&input.to_string()), CODE);
                }
            }
            "tool_result" => {
                self.start(
                    if failed { "Tool failed" } else { "Output" },
                    if failed { ERROR } else { DIM },
                );
                self.append(
                    &preview(ev["content"].as_str().unwrap_or_default()),
                    if failed { ERROR } else { CODE },
                );
            }
            "plan" => {
                self.start("Plan", HEADING);
                for item in ev["entries"].as_array().into_iter().flatten() {
                    let mark = match item["status"].as_str() {
                        Some("completed") => "[x]",
                        Some("in_progress") => "[>]",
                        _ => "[ ]",
                    };
                    self.append(
                        &format!(
                            "{} {}\n",
                            mark,
                            item["content"].as_str().unwrap_or_default()
                        ),
                        DIM,
                    );
                }
            }
            "result" => {
                self.start("", DIM);
                let mut status = String::from(if failed { "Failed" } else { "Done" });
                if let Some(ms) = ev["duration_ms"].as_f64() {
                    status.push_str(&format!(" · {:.1}s", ms / 1000.0));
                }
                if let Some(cost) = ev["cost"].as_f64() {
                    status.push_str(&format!(" · ${cost:.4} total"));
                }
                self.append(&status, if failed { ERROR } else { DIM });
                if failed && !text.is_empty() {
                    self.append("\n", DIM);
                    self.append(text, ERROR);
                }
            }
            "stderr" | "error" | "note" => {
                if kind == "stderr" {
                    let lower = text.to_lowercase();
                    if !["error", "fatal", "denied", "not found", "failed"]
                        .iter()
                        .any(|p| lower.contains(p))
                    {
                        return;
                    }
                }
                self.start("", DIM);
                self.append(text, if kind == "note" { DIM } else { ERROR });
            }
            _ => return,
        }
        for image in ev["images"].as_array().into_iter().flatten() {
            if let Some(path) = image["path"].as_str() {
                self.append(&format!("\nImage · {path}"), DIM);
            }
        }
        if follow && !self.buffer.selected() {
            self.scroll_to_end();
        }
    }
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

// Style Markdown source in place so copying preserves fences and indentation.
// Only the line prefix and current formatting survive between streamed chunks.
#[derive(Default)]
struct Markdown {
    prefix: String,
    fenced: bool,
    inline: bool,
}

impl Markdown {
    fn styles(&mut self, text: &str) -> String {
        let mut styles = String::with_capacity(text.len());
        for c in text.chars() {
            if self.prefix.len() < 3 {
                self.prefix.push(c);
            }
            let fence = self.prefix == "```" || self.prefix == "~~~";
            let style = if self.fenced || fence || self.inline || c == '`' {
                CODE
            } else if self.prefix.starts_with('#') {
                HEADING
            } else if self.prefix.starts_with('>') {
                DIM
            } else {
                BODY
            };
            styles.extend(std::iter::repeat_n(style, c.len_utf8()));
            if c == '\n' {
                self.fenced ^= fence;
                self.prefix.clear();
                self.inline = false;
            } else if c == '`' {
                self.inline = !self.inline;
            }
        }
        styles
    }
}
