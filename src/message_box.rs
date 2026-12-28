//! The field a message is typed in. Commands, files and folders in it look like links and are deleted as a whole.
use crate::{
    file_icons::{self, FileKind},
    icons,
    links::{self, Kind, Link},
    paint,
    theme::{mix, Theme},
    Action, Sender,
};
use fltk::{
    app, draw,
    enums::{Align, CallbackTrigger, Color, Font, FrameType, Key},
    prelude::*,
    text::{Cursor, StyleTableEntryExt, TextAttr, TextBuffer, TextEditor, WrapMode},
};
use std::{
    cell::RefCell,
    collections::HashSet,
    ops::{Deref, DerefMut},
    rc::Rc,
};

const PLACEHOLDER: &str = "Message the agent, / for commands, @ for files";

#[derive(Default)]
struct State {
    links: Vec<Link>,
    commands: HashSet<String>,
    cwd: String,
}

/// Clones are the same field.
#[derive(Clone)]
pub struct MessageBox {
    editor: TextEditor,
    text: TextBuffer,
    styles: TextBuffer,
    state: Rc<RefCell<State>>,
}

impl Deref for MessageBox {
    type Target = TextEditor;
    fn deref(&self) -> &TextEditor {
        &self.editor
    }
}

impl DerefMut for MessageBox {
    fn deref_mut(&mut self) -> &mut TextEditor {
        &mut self.editor
    }
}

fn style_of(kind: Kind) -> u8 {
    match kind {
        Kind::Command => b'B',
        Kind::File | Kind::Folder => b'C',
    }
}

/// Where the word before `caret` starts, or the one after it ends.
fn word_edge(text: &str, caret: usize, forward: bool) -> usize {
    if forward {
        let rest = &text[caret..];
        let word = rest.trim_start();
        let gap = rest.len() - word.len();
        caret + gap + word.find(char::is_whitespace).unwrap_or(word.len())
    } else {
        let word = text[..caret].trim_end();
        word.char_indices()
            .rev()
            .take_while(|(_, c)| !c.is_whitespace())
            .last()
            .map_or(0, |(i, _)| i)
    }
}

impl MessageBox {
    pub fn new(tx: Sender) -> Self {
        let mut editor = TextEditor::default();
        let text = TextBuffer::default();
        let styles = TextBuffer::default();
        editor.set_buffer(text.clone());
        editor.wrap_mode(WrapMode::AtBounds, 0);
        editor.set_scrollbar_align(Align::Center);
        editor.set_cursor_style(Cursor::Simple);
        // Tab goes on to the next widget.
        editor.set_tab_nav(true);
        editor.set_trigger(CallbackTrigger::Changed);
        let new = Self {
            editor,
            text,
            styles,
            state: Default::default(),
        };
        let mut field = new.clone();
        new.editor.clone().set_callback(move |_| {
            field.relink();
            tx.send(Action::ComposeChanged);
        });
        new
    }

    pub fn style(&mut self, t: &Theme) {
        let (field, ink) = (t.color("field"), t.color("field_fg"));
        let e = &mut self.editor;
        e.set_frame(FrameType::FlatBox);
        e.set_color(field);
        e.set_text_font(Font::Times);
        e.set_text_size(t.chat_size);
        e.set_text_color(ink);
        e.set_cursor_color(t.color("cursor"));
        e.set_selection_color(t.color("sel_bg"));
        paint::text_scrollbars(e, t, field);
        let back = move |color| mix(color, field, 0.16);
        let entry = |color, back: Option<Color>| StyleTableEntryExt {
            color,
            font: Font::Times,
            size: t.chat_size,
            attr: back.map_or(TextAttr::None, |_| TextAttr::BgColor),
            bgcolor: back.unwrap_or(field),
        };
        let (command, link) = (t.color("accent"), t.color("link"));
        e.set_highlight_data_ext(
            self.styles.clone(),
            vec![
                entry(ink, None),
                entry(command, Some(back(command))),
                entry(link, Some(back(link))),
            ],
        );
        let (field_of, t) = (self.clone(), t.clone());
        self.editor.draw(move |e| {
            draw::push_clip(e.x(), e.y(), e.w(), e.h());
            if field_of.text.length() == 0 {
                draw::set_font(Font::Times, t.chat_size);
                let ink = Color::color_average(t.color("dim"), field, 0.8);
                let (x, w) = (e.x() + 5, e.w() - 10);
                let hint = paint::truncate(PLACEHOLDER, w);
                let row = draw::height() + 2;
                paint::label(&hint, x, e.y(), w, row, ink, Align::Left);
            }
            field_of.draw_links(&t, field, back(link));
            draw::pop_clip();
        });
    }

    /// Rounds the links and puts the icon of a file in place of the `@`, and of the quotes around the path.
    fn draw_links(&self, t: &Theme, field: Color, back: Color) {
        let state = self.state.borrow();
        if state.links.is_empty() {
            return;
        }
        let text = self.value();
        let selected = self.text.selection_position();
        draw::set_font(Font::Times, t.chat_size);
        let row = draw::height();
        for link in &state.links {
            let (start, end) = (link.range.start as i32, link.range.end as i32);
            if selected.is_some_and(|(a, b)| a < end && start < b) {
                continue;
            }
            let Some(word) = text.get(link.range.clone()) else {
                continue;
            };
            // A link can go on in the next row.
            let mut parts: Vec<(i32, i32, i32)> = Vec::new();
            for (i, c) in word.char_indices() {
                let (x, y) = self.editor.position_to_xy(start + i as i32);
                if (x, y) == (0, 0) {
                    continue;
                }
                match parts.last_mut() {
                    Some(p) if p.1 == y => p.2 = x,
                    _ => parts.push((x, y, x)),
                }
                let width = draw::width(c.encode_utf8(&mut [0; 4])).round() as i32;
                if let Some(p) = parts.last_mut() {
                    p.2 += width;
                }
            }
            // Where the text after it starts is exact, unlike the sum of rounded widths.
            let (x, y) = self.editor.position_to_xy(end);
            if let Some(p) = parts.last_mut().filter(|p| p.1 == y && x > p.0) {
                p.2 = x;
            }
            let last = parts.len().saturating_sub(1);
            if link.kind != Kind::Command {
                let (x, y) = self.editor.position_to_xy(start);
                if (x, y) != (0, 0) {
                    let quoted = word.starts_with("@\"");
                    let w = draw::width(if quoted { "@\"" } else { "@" }) as i32;
                    let side = (w - 2).min(row - 4);
                    draw::draw_rect_fill(x, y, w, row, back);
                    let (ix, iy) = (x + (w - side) / 2, y + (row - side) / 2);
                    // The quotes only tell the agent where the path ends.
                    let (qx, qy) = self.editor.position_to_xy(end - 1);
                    if let Some(p) = parts.last().filter(|p| quoted && p.1 == qy) {
                        draw::draw_rect_fill(qx, qy, p.2 - qx, row, back);
                    }
                    if link.kind == Kind::Folder {
                        icons::draw(icons::FOLDER, ix, iy, side, t.color("link"));
                    } else {
                        let kind = FileKind::of(word.trim_end_matches('"'));
                        file_icons::draw(kind, ix, iy, side, t.color(kind.theme_key()));
                    }
                }
            }
            for (i, (x, y, right)) in parts.into_iter().enumerate() {
                // Only the outer ends are round.
                paint::round_ends(x, y, right - x, row, 4, field, (i == 0, i == last));
            }
        }
    }

    /// Looks for links again and styles them.
    fn relink(&mut self) {
        let text = self.value();
        let mut s = self.state.borrow_mut();
        s.links = links::find(&text, &s.cwd, |name| s.commands.contains(name));
        let mut styles = vec![b'A'; text.len()];
        for link in &s.links {
            styles[link.range.clone()].fill(style_of(link.kind));
        }
        drop(s);
        let styles = String::from_utf8(styles).unwrap_or_default();
        if self.styles.text() != styles {
            self.styles.set_text(&styles);
        }
        self.editor.redraw();
    }

    /// The commands of the chat, without their slash, and the folder that paths start from.
    pub fn set_known(&mut self, commands: HashSet<String>, cwd: &str) {
        let mut s = self.state.borrow_mut();
        s.commands = commands;
        s.cwd = cwd.into();
        drop(s);
        self.relink();
    }

    pub fn value(&self) -> String {
        self.text.text()
    }

    /// Shows another text with the caret at its end. Undo does not go back to the one before, which can be of
    /// another chat.
    pub fn set_value(&mut self, text: &str) {
        if self.value() != text {
            self.text.can_undo(false);
            self.text.set_text(text);
            self.text.can_undo(true);
        }
        self.relink();
        self.set_position(text.len() as i32);
    }

    pub fn position(&self) -> i32 {
        self.editor.insert_position()
    }

    /// The end of the selection the caret is not at, or the caret.
    pub fn mark(&self) -> i32 {
        let at = self.position();
        match self.text.selection_position() {
            Some((a, b)) if a != b => {
                if at == a {
                    b
                } else {
                    a
                }
            }
            _ => at,
        }
    }

    pub fn set_position(&mut self, at: i32) {
        self.text.unselect();
        self.editor.set_insert_position(at);
        self.editor.show_insert_position();
    }

    /// Replaces a part of the text, which can be undone, and puts the caret behind it.
    pub fn replace(&mut self, a: i32, b: i32, new: &str) {
        let (a, b) = (a.min(b), a.max(b));
        self.text.replace(a, b, new);
        self.relink();
        self.set_position(a + new.len() as i32);
        self.editor.set_changed();
    }

    /// Puts a link at the caret, apart from the words around it.
    pub fn insert_word(&mut self, word: &str) {
        let (a, b) = (self.position(), self.mark());
        let text = self.value();
        let before = text.get(..a.min(b) as usize).unwrap_or("");
        let gap = !before.is_empty() && !before.ends_with(char::is_whitespace);
        self.replace(a, b, &format!("{}{word}", if gap { " " } else { "" }));
    }

    /// Backspace and Delete take a link away as a whole, and a word with Ctrl. True when that happened.
    pub fn delete_key(&mut self) -> bool {
        let forward = match app::event_key() {
            Key::BackSpace => false,
            Key::Delete => true,
            _ => return false,
        };
        let shift_cut = forward && app::is_event_shift();
        if shift_cut || app::is_event_alt() || self.position() != self.mark() {
            return false;
        }
        let caret = self.position() as usize;
        let link = links::hit(&self.state.borrow().links, caret, forward).map(|l| l.range.clone());
        let range = match link {
            Some(range) => range,
            None if app::is_event_ctrl() => {
                let edge = word_edge(&self.value(), caret, forward);
                edge.min(caret)..edge.max(caret)
            }
            None => return false,
        };
        if !range.is_empty() {
            self.replace(range.start as i32, range.end as i32, "");
            self.editor.do_callback();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_ends_at_the_space_around_it() {
        let text = "one  zwölf\nthree";
        assert_eq!(word_edge(text, text.len(), false), 12);
        assert_eq!(word_edge(text, 12, false), 5);
        assert_eq!(word_edge(text, 5, false), 0);
        assert_eq!(word_edge(text, 0, false), 0);
        assert_eq!(word_edge(text, 0, true), 3);
        assert_eq!(word_edge(text, 3, true), 11);
        assert_eq!(word_edge(text, text.len(), true), text.len());
    }
}
