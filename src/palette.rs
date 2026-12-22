//! Modal searchable list: the command palette (Ctrl+K, or `/` in an empty composer),
//! the compare picker and the theme picker. Rows are drawn by hand so they can carry
//! group headings, key chips and color swatches.
use crate::{paint, theme::Theme};
use fltk::{
    app,
    draw::*,
    enums::{Align, CallbackTrigger, Color, Event, Font, FrameType, Key},
    frame::Frame,
    input::Input,
    prelude::*,
    window::Window,
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
pub struct Entry {
    pub title: String,
    pub group: String,
    pub shortcut: String,
    pub tag: String,
}

/// A theme's background, panel, accent and text colors, shown beside its name.
pub type Swatches = [Color; 4];

#[derive(Default)]
pub struct Options<'a> {
    /// Tag of the choice already in effect: it gets a check mark and the initial cursor.
    pub current: Option<&'a str>,
    /// One per entry, or empty.
    pub swatches: Vec<Swatches>,
}

fn matches_query(entry: &Entry, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let hay = format!("{} {} {}", entry.group, entry.title, entry.shortcut).to_lowercase();
    q.split_whitespace().all(|w| hay.contains(w))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Line {
    Heading(usize),
    Item(usize),
}

/// Matching entries gathered under one heading per group, groups in order of first appearance.
fn lines(entries: &[Entry], query: &str) -> Vec<Line> {
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        if !matches_query(e, query) {
            continue;
        }
        match groups.iter_mut().find(|(g, _)| *g == e.group) {
            Some((_, items)) => items.push(i),
            None => groups.push((&e.group, vec![i])),
        }
    }
    let mut out = Vec::new();
    for (group, items) in groups {
        if !group.is_empty() {
            out.push(Line::Heading(items[0]));
        }
        out.extend(items.into_iter().map(Line::Item));
    }
    out
}

/// The keys of a shortcut such as `Ctrl+Shift+F`, or None when the text is not a key combination
/// (tab entries use the same field for a folder path).
fn key_chips(shortcut: &str) -> Option<Vec<&str>> {
    let is_key = |k: &str| {
        matches!(
            k,
            "Ctrl" | "Shift" | "Alt" | "Super" | "Esc" | "Enter" | "Tab" | "Menu"
        ) || k.chars().count() == 1
            || k.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok())
    };
    // A trailing "+" is the plus key itself (`Ctrl++`).
    let (head, plus) = match shortcut.strip_suffix("++") {
        Some(head) => (head, true),
        None => (shortcut, false),
    };
    let mut keys: Vec<&str> = head.split('+').collect();
    if plus {
        keys.push("+");
    }
    (!shortcut.is_empty() && keys.iter().all(|k| is_key(k))).then_some(keys)
}

struct State {
    entries: Vec<Entry>,
    swatches: Vec<Swatches>,
    current: Option<usize>,
    lines: Vec<Line>,
    /// Index into `lines`; always an item when any item matches.
    cursor: usize,
    offset: usize,
    visible: usize,
    theme: Theme,
    done: Option<String>,
}

impl State {
    fn highlighted(&self) -> Option<usize> {
        match self.lines.get(self.cursor) {
            Some(Line::Item(i)) => Some(*i),
            _ => None,
        }
    }

    fn filter(&mut self, query: &str) {
        self.lines = lines(&self.entries, query);
        self.cursor = self
            .lines
            .iter()
            .position(|l| matches!(l, Line::Item(_)))
            .unwrap_or(0);
        self.offset = 0;
    }

    fn reveal(&mut self) {
        let visible = self.visible.max(1);
        self.offset = self
            .offset
            .min(self.cursor)
            .max((self.cursor + 1).saturating_sub(visible));
        // Keep a group's heading on screen with its first item.
        if self.offset > 0
            && self.offset == self.cursor
            && matches!(self.lines.get(self.offset - 1), Some(Line::Heading(_)))
        {
            self.offset -= 1;
        }
    }

    /// Move by `delta` items, skipping headings and stopping at the ends.
    fn step(&mut self, delta: i32) {
        let items: Vec<usize> = (0..self.lines.len())
            .filter(|&i| matches!(self.lines[i], Line::Item(_)))
            .collect();
        let Some(at) = items.iter().position(|&i| i == self.cursor) else {
            return;
        };
        let next = (at as i32 + delta).clamp(0, items.len() as i32 - 1);
        self.cursor = items[next as usize];
        self.reveal();
    }

    fn scroll(&mut self, delta: i32) {
        let max = self.lines.len().saturating_sub(self.visible) as i32;
        self.offset = (self.offset as i32 + delta).clamp(0, max) as usize;
    }

    fn row_height(&self) -> i32 {
        self.theme.size + 15
    }

    fn line_at(&self, top: i32, y: i32) -> Option<usize> {
        let i = self.offset as i32 + (y - top - 4) / self.row_height();
        (y >= top + 4 && i >= 0 && (i as usize) < self.lines.len()).then_some(i as usize)
    }

    fn draw(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let row = self.row_height();
        self.visible = ((h - 8) / row).max(1) as usize;
        let t = &self.theme;
        let size = t.size;
        push_clip(x, y, w, h);
        draw_rect_fill(x, y, w, h, t.color("bg"));
        paint::surface(x, y, w, h, t.color("menu"), t.color("outline"), t.radius);
        let scrolls = self.lines.len() > self.visible;
        let right = x + w - if scrolls { 14 } else { 6 };
        let shown = self.lines.iter().enumerate().skip(self.offset);
        for (slot, (index, line)) in shown.take(self.visible).enumerate() {
            let top = y + 4 + slot as i32 * row;
            match *line {
                Line::Heading(i) => {
                    set_font(Font::HelveticaBold, size - 2);
                    paint::label(
                        &self.entries[i].group.to_uppercase(),
                        x + 14,
                        top + 3,
                        w - 28,
                        row - 3,
                        t.color("dim"),
                        Align::Left,
                    );
                }
                Line::Item(i) => {
                    let selected = index == self.cursor;
                    let fill = if selected {
                        t.color("sel_bg")
                    } else {
                        t.color("menu")
                    };
                    let ink = t.color(if selected { "sel_fg" } else { "menu_fg" });
                    let muted = if selected { ink } else { t.color("dim") };
                    if selected {
                        paint::surface(x + 6, top, right - x - 6, row, fill, fill, t.radius);
                    }
                    if self.current == Some(i) {
                        set_draw_color(if selected { ink } else { t.color("accent") });
                        set_line_style(LineStyle::Solid, 2);
                        let cy = top + row / 2;
                        draw_line(x + 13, cy, x + 16, cy + 3);
                        draw_line(x + 16, cy + 3, x + 22, cy - 3);
                        set_line_style(LineStyle::Solid, 0);
                    }
                    let entry = &self.entries[i];
                    let mut edge = right - 8;
                    if let Some(swatches) = self.swatches.get(i) {
                        let side = (row - 14).max(8);
                        for c in swatches.iter().rev() {
                            edge -= side;
                            paint::surface(edge, top + (row - side) / 2, side, side, *c, muted, 2);
                            edge -= 4;
                        }
                    } else if let Some(keys) = key_chips(&entry.shortcut) {
                        set_font(Font::Helvetica, size - 2);
                        for key in keys.iter().rev() {
                            let chip = (width(key) as i32 + 12).max(row - 10);
                            edge -= chip;
                            let back = Color::color_average(fill, ink, 0.9);
                            paint::surface(
                                edge,
                                top + 4,
                                chip,
                                row - 8,
                                back,
                                Color::color_average(fill, ink, 0.75),
                                t.radius.min(4),
                            );
                            set_font(Font::Helvetica, size - 2);
                            paint::label(key, edge, top + 4, chip, row - 8, ink, Align::Center);
                            edge -= 3;
                        }
                    } else if !entry.shortcut.is_empty() {
                        set_font(Font::Helvetica, size - 2);
                        let room = (w * 2 / 5).min(width(&entry.shortcut) as i32 + 4);
                        edge -= room;
                        let text = paint::truncate(&entry.shortcut, room);
                        paint::label(&text, edge, top, room, row, muted, Align::Right);
                    }
                    set_font(Font::Helvetica, size);
                    let room = edge - (x + 30) - 8;
                    let text = paint::truncate(&entry.title, room);
                    paint::label(&text, x + 30, top, room, row, ink, Align::Left);
                }
            }
        }
        if self.lines.is_empty() {
            set_font(Font::Helvetica, size);
            paint::label(
                "No results",
                x,
                y + 4,
                w,
                row,
                t.color("dim"),
                Align::Center,
            );
        }
        if scrolls {
            let track = h - 8;
            let count = self.lines.len() as i32;
            let thumb = (track * self.visible as i32 / count).max(20);
            let max = count - self.visible as i32;
            let at = (track - thumb) * self.offset as i32 / max.max(1);
            draw_rect_fill(x + w - 9, y + 4 + at, 4, thumb, t.color("scroll"));
        }
        pop_clip();
    }
}

fn style_window(win: &mut Window, input: &mut Input, theme: &Theme) {
    win.set_color(theme.color("bg"));
    input.set_text_size(theme.size);
    input.set_color(theme.color("field"));
    input.set_text_color(theme.color("field_fg"));
    input.set_cursor_color(theme.color("cursor"));
    input.set_selection_color(theme.color("sel_bg"));
    win.redraw();
}

pub fn pick(title: &str, entries: &[Entry], theme: &Theme) -> Option<String> {
    pick_with(title, entries, theme, Options::default(), &mut |_| None)
}

/// Like [`pick`], calling `highlight` with the tag under the cursor whenever it changes.
/// A returned theme restyles the picker too, which is how theme preview works.
pub fn pick_with(
    title: &str,
    entries: &[Entry],
    theme: &Theme,
    options: Options,
    highlight: &mut dyn FnMut(&str) -> Option<Theme>,
) -> Option<String> {
    let mut win = Window::new(0, 0, 580, 440, None).center_screen();
    win.set_label(title);
    win.make_modal(true);

    let mut input = Input::new(10, 10, 560, theme.size + 19, None);
    input.set_frame(FrameType::ThinDownBox);
    input.set_trigger(CallbackTrigger::Changed);

    let top = 10 + theme.size + 19 + 8;
    let mut list = Frame::new(10, top, 560, 430 - top, None);
    win.resizable(&list);
    win.size_range(360, 240, 900, 900);
    win.end();

    let current = options
        .current
        .and_then(|tag| entries.iter().position(|e| e.tag == tag));
    let state = Rc::new(RefCell::new(State {
        entries: entries.to_vec(),
        swatches: options.swatches,
        current,
        lines: Vec::new(),
        cursor: 0,
        offset: 0,
        visible: ((430 - top - 8) / (theme.size + 15)).max(1) as usize,
        theme: theme.clone(),
        done: None,
    }));
    {
        let mut s = state.borrow_mut();
        s.filter("");
        if let Some(i) = current {
            if let Some(line) = s.lines.iter().position(|l| *l == Line::Item(i)) {
                s.cursor = line;
                // Open with the current choice mid-list, neighbours on both sides.
                s.offset = line.saturating_sub(s.visible / 2);
                s.scroll(0);
                s.reveal();
            }
        }
    }
    style_window(&mut win, &mut input, theme);

    {
        let state = state.clone();
        list.draw(move |f| state.borrow_mut().draw(f.x(), f.y(), f.w(), f.h()));
    }
    {
        let state = state.clone();
        let mut list = list.clone();
        input.set_callback(move |inp| {
            state.borrow_mut().filter(&inp.value());
            list.redraw();
        });
    }
    {
        let state = state.clone();
        let mut list = list.clone();
        let mut win = win.clone();
        input.handle(move |_, ev| {
            if ev != Event::KeyDown {
                return false;
            }
            let mut s = state.borrow_mut();
            let page = s.visible.max(2) as i32 - 1;
            match app::event_key() {
                Key::Down => s.step(1),
                Key::Up => s.step(-1),
                Key::PageDown => s.step(page),
                Key::PageUp => s.step(-page),
                Key::Enter | Key::KPEnter => {
                    s.done = s.highlighted().map(|i| s.entries[i].tag.clone());
                    win.hide();
                }
                Key::Escape => win.hide(),
                _ => return false,
            }
            list.redraw();
            true
        });
    }
    {
        let state = state.clone();
        let mut win = win.clone();
        let mut dragging = false;
        list.handle(move |f, ev| {
            let mut s = state.borrow_mut();
            let (x, y) = app::event_coords();
            let scrollbar = x >= f.x() + f.w() - 14 && s.lines.len() > s.visible;
            let jump = |s: &mut State| {
                let max = s.lines.len().saturating_sub(s.visible) as i32;
                s.offset = (max * (y - f.y()).clamp(0, f.h()) / f.h().max(1)) as usize;
            };
            match ev {
                Event::Enter => return true,
                Event::Move => match s.line_at(f.y(), y) {
                    Some(line) if matches!(s.lines[line], Line::Item(_)) && !scrollbar => {
                        if s.cursor == line {
                            return true;
                        }
                        s.cursor = line;
                    }
                    _ => return true,
                },
                Event::MouseWheel => s.scroll(app::event_dy_value() * 3),
                Event::Push if scrollbar => {
                    dragging = true;
                    jump(&mut s);
                }
                Event::Push => {}
                Event::Drag if dragging => jump(&mut s),
                Event::Released if dragging => dragging = false,
                Event::Released => {
                    if let Some(Line::Item(i)) = s.line_at(f.y(), y).map(|l| s.lines[l]) {
                        s.done = Some(s.entries[i].tag.clone());
                        win.hide();
                    }
                }
                _ => return false,
            }
            f.redraw();
            true
        });
    }

    win.set_callback(|w| w.hide());
    win.show();
    input.take_focus().ok();
    let mut previewed = state.borrow().highlighted();
    while win.shown() {
        app::wait();
        let next = state.borrow().highlighted();
        if next != previewed && win.shown() {
            previewed = next;
            let tag = next.map(|i| state.borrow().entries[i].tag.clone());
            if let Some(theme) = tag.and_then(|tag| highlight(&tag)) {
                style_window(&mut win, &mut input, &theme);
                state.borrow_mut().theme = theme;
                win.redraw();
            }
        }
    }
    let result = state.borrow_mut().done.take();
    app::delete_widget(win);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(group: &str, title: &str) -> Entry {
        Entry {
            title: title.into(),
            group: group.into(),
            shortcut: String::new(),
            tag: title.into(),
        }
    }

    #[test]
    fn word_filter_matches_title_and_group() {
        let e = Entry {
            title: "Switch light and dark".into(),
            group: "view".into(),
            shortcut: "Ctrl+Shift+L".into(),
            tag: "theme".into(),
        };
        assert!(matches_query(&e, ""));
        assert!(matches_query(&e, "view dark"));
        assert!(matches_query(&e, "LIGHT"));
        assert!(!matches_query(&e, "session dark"));
    }

    #[test]
    fn groups_gather_under_one_heading_each() {
        let entries = [entry("a", "one"), entry("b", "two"), entry("a", "three")];
        use Line::*;
        assert_eq!(
            lines(&entries, ""),
            [Heading(0), Item(0), Item(2), Heading(1), Item(1)]
        );
        assert_eq!(lines(&entries, "two"), [Heading(1), Item(1)]);
        assert!(lines(&entries, "nothing").is_empty());
    }

    #[test]
    fn only_key_combinations_become_chips() {
        assert_eq!(key_chips("Ctrl+Shift+F"), Some(vec!["Ctrl", "Shift", "F"]));
        assert_eq!(key_chips("Ctrl++"), Some(vec!["Ctrl", "+"]));
        assert_eq!(key_chips("Ctrl+\\"), Some(vec!["Ctrl", "\\"]));
        assert_eq!(key_chips("Esc"), Some(vec!["Esc"]));
        assert_eq!(key_chips("/home/me/project"), None);
        assert_eq!(key_chips("Turn 3"), None);
        assert_eq!(key_chips(""), None);
    }
}
