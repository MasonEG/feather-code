//! The list above the message box that completes `/commands` and `@files` while they are typed. The message box
//! keeps the focus: it hands over the few keys the list needs.
use crate::{
    chat_layout::Rect,
    file_icons::{self, FileKind},
    files, icons, paint,
    theme::{mix, Theme},
    Action, Sender,
};
use fltk::{
    app, draw,
    enums::{Align, Event, Font, Key},
    frame::Frame,
    prelude::*,
    window::Window,
};
use std::{cell::RefCell, collections::BTreeSet, ops::Range, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    File,
}

/// The `/command` or `@file` the caret is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    /// All of it, also what follows the caret.
    pub range: Range<usize>,
    /// From behind the sign to the caret.
    pub query: String,
}

pub fn token(text: &str, caret: usize) -> Option<Token> {
    let caret = text.floor_char_boundary(caret);
    let before = text[..caret].char_indices().rev();
    let from = before
        .take_while(|(_, c)| !c.is_whitespace())
        .last()
        .map_or(caret, |(i, _)| i);
    let word_end = text[caret..]
        .find(char::is_whitespace)
        .map_or(text.len(), |i| caret + i);
    // A path in quotes goes on behind its spaces.
    let quoted = text[from..]
        .strip_prefix("@\"")
        .filter(|_| caret > from + 1);
    let closed = quoted.and_then(|q| q.find(['"', '\n']).filter(|&i| q[i..].starts_with('"')));
    let end = closed.map_or(word_end, |i| (from + i + 3).max(word_end));
    let kind = match text[from..caret].chars().next()? {
        '/' => Kind::Command,
        '@' => Kind::File,
        _ => return None,
    };
    Some(Token {
        kind,
        range: from..end,
        query: text[from + 1..caret].trim_matches('"').into(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    /// Replaces the token.
    pub text: String,
    pub title: String,
    pub detail: String,
}

/// The commands (with their slash, and what they do) that fit, best first.
pub fn commands(all: &[(String, String)], query: &str) -> Vec<Item> {
    let query = query.to_lowercase();
    let rank = |(name, about): &(String, String)| {
        let name = name.trim_start_matches('/').to_lowercase();
        if name.starts_with(&query) {
            Some(0)
        } else if name
            .split([':', '-', '_', '/'])
            .any(|p| p.starts_with(&query))
        {
            Some(1)
        } else if name.contains(&query) {
            Some(2)
        } else {
            let about = query.len() > 2 && about.to_lowercase().contains(&query);
            about.then_some(3)
        }
    };
    let mut found: Vec<_> = all.iter().filter_map(|c| Some((rank(c)?, c))).collect();
    if !query.is_empty() {
        found.sort_by_key(|(rank, c)| (*rank, c.0.len()));
    }
    let item = |(_, (name, about)): (i32, &(String, String))| Item {
        kind: Kind::Command,
        text: name.clone(),
        title: name.clone(),
        detail: about.lines().next().unwrap_or("").trim().into(),
    };
    found.into_iter().map(item).collect()
}

/// Adds the folders the files are in, each with a slash at its end.
pub fn with_folders(files: Vec<String>) -> Vec<String> {
    let mut folders = BTreeSet::new();
    for f in &files {
        for (i, _) in f.trim_end_matches('/').match_indices('/').rev() {
            // The folders above it are there too, then.
            if !folders.insert(f[..=i].to_owned()) {
                break;
            }
        }
    }
    let mut all = files;
    all.extend(folders);
    all.sort_by_key(|p| p.matches('/').count() - usize::from(p.ends_with('/')));
    all
}

const MAX_FILES: usize = 100;

pub fn files(all: &[String], query: &str) -> Vec<Item> {
    let item = |(_, path): (i32, String)| {
        let slash = path.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1);
        Item {
            kind: Kind::File,
            text: files::format_at_mention(&path),
            title: path[slash..].into(),
            detail: path[..slash].trim_end_matches('/').into(),
        }
    };
    let found = files::fuzzy_match_files(all, query, MAX_FILES);
    found.into_iter().map(item).collect()
}

/// The text to put in place of the token, before `after`, and where the caret goes from the start of it. A folder stays open, to
/// go on with what is in it.
pub fn insertion(item: &Item, after: &str) -> (String, usize) {
    let mut text = item.text.clone();
    if item.kind == Kind::File && text.ends_with('/') {
        let caret = text.len();
        return (text, caret);
    }
    let caret = text.len() + 1;
    if !after.starts_with([' ', '\n']) {
        text.push(' ');
    }
    (text, caret)
}

const MAX_ROWS: usize = 8;
const PAD: i32 = 5;

#[derive(Default)]
struct State {
    items: Vec<Item>,
    /// Shown instead of rows. It takes no keys but Escape.
    note: String,
    at: usize,
    top: usize,
    rows: usize,
}

impl State {
    fn select(&mut self, at: usize) {
        self.at = at.min(self.items.len().saturating_sub(1));
        self.scroll(self.top as i64);
        let first = (self.at + 1).saturating_sub(self.rows.max(1));
        self.top = self.top.clamp(first, self.at);
    }

    fn step(&mut self, by: i64) {
        let n = self.items.len() as i64;
        if n == 0 {
            return;
        }
        let to = self.at as i64 + by;
        // One step goes around the ends, a page stops there.
        let to = if by.abs() == 1 {
            to.rem_euclid(n)
        } else {
            to.clamp(0, n - 1)
        };
        self.select(to as usize);
    }

    fn scroll(&mut self, top: i64) {
        let last = self.items.len().saturating_sub(self.rows);
        self.top = top.clamp(0, last as i64) as usize;
    }
}

/// What the message box does with a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Step(i64),
    Pick,
    Close,
    Pass,
}

fn use_of(key: Key, plain: bool, rows: usize) -> Use {
    match key {
        _ if !plain => Use::Pass,
        Key::Escape => Use::Close,
        _ if rows == 0 => Use::Pass,
        Key::Up => Use::Step(-1),
        Key::Down => Use::Step(1),
        Key::PageUp => Use::Step(-(MAX_ROWS as i64)),
        Key::PageDown => Use::Step(MAX_ROWS as i64),
        Key::Enter | Key::KPEnter | Key::Tab => Use::Pick,
        _ => Use::Pass,
    }
}

fn line_height(t: &Theme) -> i32 {
    paint::control_size(t) + 12
}

/// Clones show the same list.
#[derive(Clone)]
pub struct Suggest {
    // A window of its own inside the main one: a chat that goes on below is never drawn over it.
    win: Window,
    canvas: Frame,
    state: Rc<RefCell<State>>,
}

impl Suggest {
    /// To be called while the main window takes children.
    pub fn new(tx: Sender) -> Self {
        let mut win = Window::new(0, 0, 10, 10, None);
        let canvas = Frame::new(0, 0, 10, 10, None);
        win.end();
        win.hide();
        let mut new = Self {
            win,
            canvas,
            state: Default::default(),
        };
        let state = new.state.clone();
        new.canvas.handle(move |f, e| {
            let mut s = state.borrow_mut();
            let row = (f.h() - 2 * PAD) / s.rows.max(1) as i32;
            let hit = (app::event_y() - PAD).max(0) / row.max(1);
            let hit = (s.top + hit as usize).min(s.items.len().saturating_sub(1));
            match e {
                Event::Enter | Event::Move if !s.items.is_empty() => s.at = hit,
                Event::Push if !s.items.is_empty() => {
                    s.at = hit;
                    tx.send(Action::SuggestPick(None));
                }
                Event::Enter | Event::Move | Event::Leave => {}
                Event::Push | Event::Drag | Event::Released => {}
                Event::MouseWheel => {
                    let by = match app::event_dy() {
                        app::MouseWheel::Up => -1,
                        app::MouseWheel::Down => 1,
                        _ => 0,
                    };
                    let top = s.top as i64 + by;
                    s.scroll(top);
                }
                _ => return false,
            }
            f.redraw();
            true
        });
        new
    }

    pub fn style(&mut self, t: &Theme) {
        let (state, t) = (self.state.clone(), t.clone());
        self.win.set_color(t.color("bg"));
        self.canvas
            .draw(move |f| paint_list(&state.borrow(), f, &t));
    }

    pub fn shown(&self) -> bool {
        self.win.visible()
    }

    pub fn hide(&mut self) {
        if self.shown() {
            self.win.hide();
        }
        *self.state.borrow_mut() = State::default();
    }

    /// Shows these rows, or `note` when there are none, and nothing without either.
    pub fn set(&mut self, items: Vec<Item>, note: &str) {
        let mut s = self.state.borrow_mut();
        if s.items == items && s.note == note {
            return;
        }
        *s = State {
            items,
            note: note.into(),
            rows: s.rows,
            ..State::default()
        };
    }

    /// Puts the list on top of `anchor`, the message box, but not above `top`.
    pub fn place(&mut self, anchor: Rect, top: i32, t: &Theme) {
        let mut s = self.state.borrow_mut();
        let wanted = match s.items.len() {
            0 if s.note.is_empty() => 0,
            n => n.clamp(1, MAX_ROWS),
        };
        let room = (anchor.y - 4 - top - 2 * PAD) / line_height(t);
        s.rows = wanted.min(room.max(0) as usize);
        let h = s.rows as i32 * line_height(t) + 2 * PAD;
        let (none, at) = (s.rows == 0, s.at);
        s.select(at);
        drop(s);
        if none {
            return self.hide();
        }
        self.win.resize(anchor.x, anchor.y - 4 - h, anchor.w, h);
        self.canvas.resize(0, 0, anchor.w, h);
        if !self.shown() {
            // The last child gets the mouse first, and a chat may have been added since.
            if let Some(mut parent) = self.win.parent() {
                parent.add(&self.win);
            }
            self.win.show();
        }
        self.win.redraw();
    }

    pub fn selected(&self) -> Option<Item> {
        let s = self.state.borrow();
        s.items.get(s.at).cloned()
    }

    /// A key pressed in the message box. True when it was for the list.
    pub fn key(&mut self, tx: Sender) -> bool {
        if !self.shown() {
            return false;
        }
        let key = app::event_key();
        let plain = !app::is_event_ctrl() && !app::is_event_alt() && !app::is_event_shift();
        let rows = self.state.borrow().items.len();
        match use_of(key, plain, rows) {
            Use::Step(by) => {
                self.state.borrow_mut().step(by);
                self.canvas.redraw();
            }
            Use::Pick => tx.send(Action::SuggestPick(Some(key))),
            Use::Close => tx.send(Action::SuggestClose),
            Use::Pass => return false,
        }
        true
    }
}

fn paint_list(s: &State, f: &Frame, t: &Theme) {
    let (w, h) = (f.w(), f.h());
    draw::draw_rect_fill(0, 0, w, h, t.color("bg"));
    let panel = t.color("panel");
    paint::surface(0, 0, w, h, panel, t.color("outline"), t.radius + 4);
    let (row, size) = (line_height(t), paint::control_size(t));
    let (text, dim) = (t.color("text"), t.color("dim"));
    if s.items.is_empty() {
        draw::set_font(Font::Helvetica, size);
        let note = paint::truncate(&s.note, w - 2 * (PAD + 8));
        paint::label(&note, PAD + 8, PAD, w, row, dim, Align::Left);
        return;
    }
    let bar = if s.items.len() > s.rows { 9 } else { 0 };
    let right = w - PAD - bar;
    let shown = s.items.iter().enumerate().skip(s.top).take(s.rows);
    // Descriptions start in one column.
    draw::set_font(Font::HelveticaBold, size);
    let names = shown
        .clone()
        .map(|(_, i)| draw::width(&i.title).ceil() as i32)
        .max();
    let names = names.unwrap_or(0).min((right - PAD) * 11 / 20);
    for (i, item) in shown {
        let y = PAD + (i - s.top) as i32 * row;
        let on = i == s.at;
        let (ink, soft) = if on {
            let fill = t.color("sel_bg");
            paint::surface(PAD, y, right - PAD, row, fill, fill, t.radius);
            let ink = t.color("sel_fg");
            (ink, mix(ink, fill, 0.75))
        } else {
            (text, dim)
        };
        let mut x = PAD + 8;
        if item.kind == Kind::File {
            let side = size + 2;
            let top = y + (row - side) / 2;
            if item.title.ends_with('/') {
                icons::draw(icons::FOLDER, x, top, side, soft);
            } else {
                let kind = FileKind::of(&item.title);
                let color = if on { ink } else { t.color(kind.theme_key()) };
                file_icons::draw(kind, x, top, side, color);
            }
            x += side + 7;
        }
        draw::set_font(Font::HelveticaBold, size);
        let title = paint::truncate(&item.title, names);
        paint::label(&title, x, y, names + 4, row, ink, Align::Left);
        x += names + 14;
        draw::set_font(Font::Helvetica, size);
        let detail = paint::truncate(&item.detail, right - 8 - x);
        paint::label(&detail, x, y, right - x, row, soft, Align::Left);
    }
    if bar > 0 {
        let (n, all) = (s.items.len() as i32, h - 2 * PAD);
        let len = (all * s.rows as i32 / n).max(16);
        let at = (all - len) * s.top as i32 / (n - s.rows as i32).max(1);
        paint::thumb(w - PAD - 6, PAD + at, 7, len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, caret: usize) -> Option<(Kind, Range<usize>, String)> {
        token(text, caret).map(|t| (t.kind, t.range, t.query))
    }

    #[test]
    fn the_token_at_the_caret_is_found() {
        use Kind::*;
        assert_eq!(found("/", 1), Some((Command, 0..1, "".into())));
        assert_eq!(found("/plan it", 3), Some((Command, 0..5, "pl".into())));
        assert_eq!(found("\n /pl", 5), Some((Command, 2..5, "pl".into())));
        assert_eq!(found("see /pl", 7), Some((Command, 4..7, "pl".into())));
        // Before the sign, or behind the word.
        assert_eq!(found("/plan it", 0), None);
        assert_eq!(found("/plan it", 6), None);
        assert_eq!(found("src/plan", 8), None);
        assert_eq!(found("see @", 5), Some((File, 4..5, "".into())));
        assert_eq!(found("@src/ma x", 5), Some((File, 0..7, "src/".into())));
        assert_eq!(found("a@b.c", 5), None);
        // Bytes that are no character boundary, and wide spaces.
        assert_eq!(found("é\u{3000}@é", 8), Some((File, 5..8, "é".into())));
        assert_eq!(found("é\u{3000}@é", 7), Some((File, 5..8, "".into())));
        assert_eq!(found("@a", 99), Some((File, 0..2, "a".into())));
        assert_eq!(found("", 0), None);
        // All of a path in quotes.
        let quoted = "see @\"my docs/a b.md\" x";
        assert_eq!(found(quoted, 8), Some((File, 4..21, "my".into())));
        assert_eq!(found("@\"my x", 4), Some((File, 0..4, "my".into())));
    }

    #[test]
    fn commands_that_start_with_the_text_come_first() {
        let all: Vec<(String, String)> = [
            ("/init", "Set up the project"),
            ("/teamwork:review", "Look at it again"),
            ("/preview", ""),
            ("/review-all", "Everything"),
            ("/review", "Look at a change\nmore"),
        ]
        .map(|(a, b)| (a.into(), b.into()))
        .into();
        let names = |q| -> Vec<String> { commands(&all, q).into_iter().map(|i| i.title).collect() };
        assert_eq!(names("").len(), 5);
        assert_eq!(names("")[0], "/init");
        assert_eq!(
            names("REV"),
            ["/review", "/review-all", "/teamwork:review", "/preview"]
        );
        assert_eq!(names("project"), ["/init"]);
        assert!(names("etc/hosts").is_empty());
        assert_eq!(commands(&all, "review")[0].detail, "Look at a change");
    }

    #[test]
    fn files_come_with_their_folders() {
        let all = with_folders(vec![
            "src/ui/a b.rs".into(),
            "src/main.rs".into(),
            "x".into(),
        ]);
        assert_eq!(
            all,
            ["x", "src/", "src/main.rs", "src/ui/", "src/ui/a b.rs"]
        );
        let main = &files(&all, "main")[0];
        assert_eq!((&*main.title, &*main.detail), ("main.rs", "src"));
        assert_eq!(insertion(main, ""), ("@src/main.rs ".into(), 13));
        assert_eq!(insertion(main, " and"), ("@src/main.rs".into(), 13));
        let folder = &files(&all, "src/")[0];
        assert_eq!((&*folder.title, &*folder.detail), ("src/", ""));
        assert_eq!(insertion(folder, ""), ("@src/".into(), 5));
        let spaced = &files(&all, "ab")[0];
        assert_eq!(insertion(spaced, "").0, "@\"src/ui/a b.rs\" ");
    }

    #[test]
    fn the_selection_stays_in_view() {
        let item = |i: usize| Item {
            kind: Kind::Command,
            text: i.to_string(),
            title: String::new(),
            detail: String::new(),
        };
        let mut s = State {
            items: (0..20).map(item).collect(),
            rows: 8,
            ..Default::default()
        };
        s.step(-1);
        assert_eq!((s.at, s.top), (19, 12));
        s.step(1);
        assert_eq!((s.at, s.top), (0, 0));
        s.step(8);
        assert_eq!((s.at, s.top), (8, 1));
        s.step(80);
        assert_eq!((s.at, s.top), (19, 12));
        // A hidden list has no rows.
        s.rows = 0;
        s.step(-1);
        assert_eq!((s.at, s.top), (18, 18));
        State::default().select(3);
    }

    #[test]
    fn a_note_leaves_the_keys_to_the_message_box() {
        assert_eq!(use_of(Key::Enter, true, 0), Use::Pass);
        assert_eq!(use_of(Key::Escape, true, 0), Use::Close);
        assert_eq!(use_of(Key::Enter, true, 1), Use::Pick);
        // Shift+Enter is a new line and Ctrl+Enter sends, list or not.
        assert_eq!(use_of(Key::Enter, false, 1), Use::Pass);
        assert_eq!(use_of(Key::Up, true, 3), Use::Step(-1));
    }
}
