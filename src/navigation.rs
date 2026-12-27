//! The sidebar and strip share hit testing with their drawing code.
use crate::{
    app,
    paint::{label, truncate},
    Action, Sender, Theme,
};
use fltk::{
    draw::*,
    enums::{Align, Cursor, Event, Font, Key},
    frame::Frame,
    prelude::*,
    valuator::{Scrollbar, ScrollbarType},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CStr, CString},
    rc::Rc,
};

/// Interns dynamic tooltip text into a `&'static CStr` for `Fl_Tooltip::enter_area`,
/// bounded to avoid unbounded growth if many transient paths are ever hovered.
fn intern_tooltip(cache: &mut HashMap<String, &'static CStr>, text: &str) -> Option<&'static CStr> {
    if let Some(&c) = cache.get(text) {
        return Some(c);
    }
    if cache.len() >= 512 {
        return None;
    }
    let clean: String = text.chars().filter(|&c| c != '\0').collect();
    let cstr: &'static CStr = Box::leak(CString::new(clean).ok()?.into_boxed_c_str());
    cache.insert(text.to_string(), cstr);
    Some(cstr)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Open,
    Pinned,
    Folder(String),
    Saved(String),
    Tab(usize),
    BgTask(usize, String),
    Strip,
    Plus,
    Close(usize),
    Body,
    Right,
}
use Target::*;

#[derive(Clone)]
pub enum Gesture {
    Click(Target),
    Menu(Target),
    Middle(Target),
    Double(Target),
    Drop(Target, Target, bool),
    Files(Target, String),
    ResizeSide(i32, bool),
}

#[derive(Clone)]
pub struct Row {
    pub target: Target,
    pub title: String,
    pub subtitle: String,
    pub tooltip: String,
    pub count: usize,
    pub folded: bool,
    pub active: bool,
    pub running: bool,
    pub waiting: bool,
    pub unread: bool,
}
impl Row {
    pub fn new(target: Target, title: String) -> Self {
        Self {
            target,
            title,
            subtitle: String::new(),
            tooltip: String::new(),
            count: 0,
            folded: false,
            active: false,
            running: false,
            waiting: false,
            unread: false,
        }
    }
    pub fn header(&self) -> bool {
        matches!(self.target, Folder(_) | Open | Pinned)
    }
}

/// Returns the theme color key for a row/tab status dot, prioritizing
/// waiting (pending permission) > running > unread.
pub fn row_dot_color_key(row: &Row) -> Option<&'static str> {
    if row.waiting {
        Some("bad")
    } else if row.running {
        Some("good")
    } else if row.unread {
        Some("accent")
    } else {
        None
    }
}

#[derive(Clone, Copy, Default)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl Rect {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}
#[derive(Default)]
struct State {
    rows: Vec<Row>,
    note: &'static str,
    tabs: Vec<Row>,
    side: Rect,
    strip: Rect,
    row: i32,
    tab_width: i32,
    offset: usize,
    cursor: Option<usize>,
    first: usize,
    active: usize,
    peer: Option<usize>,
    hovered: Option<(bool, Target)>,
    /// What the button went down on, where, and the place it has on screen.
    pressed: Option<(Target, i32, i32, Rect)>,
    dragging: bool,
    marker: Option<(Target, bool, Rect)>,
    resizing: bool,
    resize_hover: bool,
    side_total_w: i32,
    sb_w: i32,
}

/// Space left of the sidebar's rows, and between the sidebar and the first chat tab.
pub const MARGIN: i32 = 8;

/// The right end of the sidebar's rows. Like in the inspector, the scrollbar has the margin beside them to itself.
pub fn sidebar_right(total_w: i32, sb_w: i32) -> i32 {
    total_w - sb_w - 7
}

impl State {
    fn visible(&self) -> usize {
        (self.side.h / self.row.max(1)).max(1) as usize
    }
    fn capacity(&self) -> usize {
        ((self.strip.w - 38) / self.tab_width.max(1)).max(1) as usize
    }
    fn scroll(&mut self, side: bool, dy: i32) {
        if side {
            self.offset = self
                .offset
                .saturating_add_signed(dy as isize)
                .min(self.rows.len().saturating_sub(self.visible()))
        } else {
            self.first = self
                .first
                .saturating_add_signed(dy as isize)
                .min(self.tabs.len().saturating_sub(self.capacity()))
        }
    }
    /// Takes new rows for the sidebar. Rows that come and go above the view, such as those of subagents, do not
    /// move what is in it.
    fn set_rows(&mut self, rows: Vec<Row>) {
        if self.offset > 0 {
            let seen = self.offset..(self.offset + self.visible()).min(self.rows.len());
            let seen = self.rows.get(seen).unwrap_or_default();
            self.offset = self
                .offset
                .saturating_add_signed(moved(seen, self.offset, &rows));
        }
        if let Some(at) = self.cursor.filter(|&i| i < self.rows.len()) {
            let by = moved(&self.rows[at..=at], at, &rows);
            self.cursor = Some(at.saturating_add_signed(by));
        }
        self.rows = rows;
    }
    fn side_row_at(&self, x: i32, y: i32) -> Option<(&Row, Rect)> {
        if !self.side.contains(x, y) {
            return None;
        }
        let row_h = self.row.max(1);
        let idx = (y - self.side.y) / row_h;
        let row = self.rows.get(self.offset + idx as usize)?;
        let rect = Rect {
            y: self.side.y + idx * row_h,
            h: row_h,
            ..self.side
        };
        Some((row, rect))
    }

    fn hit(&self, x: i32, y: i32) -> (Target, Rect) {
        if self.side.contains(x, y) {
            let idx = (y - self.side.y) / self.row;
            let rect = Rect {
                y: self.side.y + idx * self.row,
                h: self.row,
                ..self.side
            };
            return (
                self.rows
                    .get(self.offset + idx as usize)
                    .map(|r| r.target.clone())
                    .unwrap_or(Open),
                rect,
            );
        }
        if self.strip.contains(x, y) {
            let idx = ((x - self.strip.x) / self.tab_width) as usize;
            let rect = Rect {
                x: self.strip.x + idx as i32 * self.tab_width,
                w: self.tab_width,
                ..self.strip
            };
            let n = self.capacity().min(self.tabs.len() - self.first);
            if idx < n {
                let target = self.tabs[self.first + idx].target.clone();
                if let Tab(id) = target {
                    if x >= rect.x + rect.w - 23 {
                        return (Close(id), rect);
                    }
                }
                return (target, rect);
            }
            return (
                if x < self.strip.x + n as i32 * self.tab_width + 36 {
                    Plus
                } else {
                    Strip
                },
                rect,
            );
        }
        (
            if x > self.strip.x
                + if self.peer.is_some() {
                    self.strip.w / 2
                } else {
                    self.strip.w * 2 / 3
                }
            {
                Right
            } else {
                Body
            },
            Rect::default(),
        )
    }

    /// Whether the pointer has moved an entry away. A hand that shakes during a click stays on it, or close by.
    fn drags(&self, x: i32, y: i32) -> bool {
        self.pressed.as_ref().is_some_and(|(source, px, py, on)| {
            matches!(source, Folder(_) | Saved(_) | Tab(_))
                && !on.contains(x, y)
                && (x - px).abs() + (y - py).abs() > 10
        })
    }

    /// What a click that ends here is for, if it began on the same entry.
    fn clicked(&self, x: i32, y: i32) -> Option<Target> {
        let source = &self.pressed.as_ref()?.0;
        let same = match source {
            Folder(_) | Saved(_) | Tab(_) => !self.drags(x, y),
            _ => self.hit(x, y).0 == *source,
        };
        same.then(|| source.clone())
    }

    /// Scrolls the strip as little as it takes to show this tab, so that tabs do not move under the pointer.
    fn reveal(&mut self, tab: usize) {
        let last = (tab + 1).saturating_sub(self.capacity());
        self.first = self.first.clamp(last, tab.max(last));
    }

    fn drop_at(&self, x: i32, y: i32) -> Option<(Target, bool, Rect)> {
        let source = &self.pressed.as_ref()?.0;
        let (target, rect) = self.hit(x, y);
        if self.side.contains(x, y) {
            let mut after = y > rect.y + rect.h / 2;
            if matches!(source, Folder(_)) {
                let index = self.offset + ((y - self.side.y) / self.row) as usize;
                let (i, r) = self
                    .rows
                    .iter()
                    .enumerate()
                    .take(index + 1)
                    .rev()
                    .find(|(_, r)| matches!(r.target, Folder(_)))?;
                after |= i != index;
                let at = if after {
                    self.rows
                        .iter()
                        .enumerate()
                        .skip(i + 1)
                        .find(|(_, r)| matches!(r.target, Folder(_)))
                        .map_or(self.rows.len(), |(j, _)| j)
                } else {
                    i
                };
                let y = self.side.y + (at as i32 - self.offset as i32) * self.row;
                return Some((
                    r.target.clone(),
                    after,
                    Rect {
                        x: rect.x + 6,
                        y: y.clamp(self.side.y, self.side.y + self.side.h - 2),
                        w: rect.w - 12,
                        h: 2,
                    },
                ));
            }
            if !matches!(target, Saved(_) | Pinned | Tab(_) | Open) {
                return None;
            }
            if matches!(target, Saved(_)) {
                let idx = self.offset + ((y - self.side.y) / self.row) as usize;
                if !self.rows[..idx]
                    .iter()
                    .rev()
                    .find(|r| r.header())
                    .is_some_and(|r| r.target == Pinned)
                {
                    return None;
                }
            }
            if matches!(target, Open | Pinned) {
                after = true
            }
            return Some((
                target,
                after,
                Rect {
                    x: rect.x + 6,
                    y: rect.y + if after { rect.h - 2 } else { 0 },
                    w: rect.w - 12,
                    h: 2,
                },
            ));
        }
        if matches!(source, Folder(_)) {
            return None;
        }
        if self.strip.contains(x, y) {
            let target = match target {
                Close(id) => Tab(id),
                Plus => Strip,
                t => t,
            };
            let after = matches!(target, Tab(_)) && x > rect.x + rect.w / 2;
            let x = if target == Strip {
                self.strip.x + self.tab_width * self.capacity().min(self.tabs.len()) as i32
            } else {
                rect.x + if after { rect.w - 2 } else { 0 }
            };
            return Some((target, after, Rect { x, w: 2, ..rect }));
        }
        if x < self.strip.x
            || x >= self.strip.x + self.strip.w
            || y < self.strip.y + self.strip.h
            || y >= self.side.y + self.side.h
        {
            return None;
        }
        let right = x > self.strip.x
            + if self.peer.is_some() {
                self.strip.w / 2
            } else {
                self.strip.w * 2 / 3
            };
        let w = if right || self.peer.is_some() {
            self.strip.w / 2
        } else {
            self.strip.w
        };
        Some((
            if right { Right } else { Body },
            false,
            Rect {
                x: self.strip.x + if right { w } else { 0 },
                y: self.strip.y + self.strip.h - 3,
                w,
                h: 3,
            },
        ))
    }

    /// The line between the sidebar and the chat, which is also the handle to resize the sidebar.
    fn draw_edge(&self, right: i32, y: i32, h: i32, t: &Theme) {
        if self.resize_hover || self.resizing {
            draw_rect_fill(right - 2, y, 2, h, t.color("accent"));
        } else {
            draw_rect_fill(right - 1, y, 1, h, t.color("grid"));
        }
    }

    fn draw(&self, side: bool, t: &Theme) {
        let area = if side { self.side } else { self.strip };
        let Rect { x, y, w, h } = area;
        let (clip_x, clip_w, back) = if side {
            (x, self.side_total_w.max(w), "panel")
        } else {
            (x - MARGIN, w + MARGIN, "bg")
        };
        push_clip(clip_x, y, clip_w, h);
        if side && self.side.w < self.side_total_w {
            // The scrollbar is a widget of its own. Painted over, it stays away until something else redraws it.
            let after = self.side.w + self.sb_w;
            draw_rect_fill(x, y, self.side.w, h, t.color(back));
            draw_rect_fill(x + after, y, clip_w - after, h, t.color(back));
        } else {
            draw_rect_fill(clip_x, y, clip_w, h, t.color(back));
        }
        let left = x + MARGIN;
        let w = if side {
            sidebar_right(self.side_total_w, self.sb_w) - MARGIN
        } else {
            w
        };
        if side {
            if !self.note.is_empty() {
                let top = y + (self.rows.len() - self.offset) as i32 * self.row + 8;
                set_font(Font::Helvetica, t.size - 2);
                let (at, room) = (left + 18, w - 24);
                let align = Align::Left | Align::Top | Align::Wrap;
                label(
                    self.note,
                    at,
                    top,
                    room,
                    4 * self.row,
                    t.color("faint"),
                    align,
                );
            }
            for (index, r) in self
                .rows
                .iter()
                .skip(self.offset)
                .take(self.visible() + 1)
                .enumerate()
            {
                let top = y + index as i32 * self.row;
                let hovered = self.hovered.as_ref() == Some(&(true, r.target.clone()));
                let selected = self.cursor.map_or(r.active, |i| i == index + self.offset);
                let height = self.row;
                if r.header() {
                    if index > 0 {
                        set_draw_color(t.color("grid"));
                        draw_line(left, top, left + w - 1, top);
                    }
                    set_font(Font::HelveticaBold, t.size - 1);
                    let cy = top + height / 2;
                    set_draw_color(t.color("faint"));
                    if r.folded {
                        draw_line(left + 5, cy - 4, left + 9, cy);
                        draw_line(left + 9, cy, left + 5, cy + 4)
                    } else {
                        draw_line(left + 3, cy - 2, left + 7, cy + 2);
                        draw_line(left + 7, cy + 2, left + 11, cy - 2)
                    }
                    let avail_w = (w - 58).max(20);
                    let title_text = truncate(&r.title, avail_w);
                    label(
                        &title_text,
                        left + 18,
                        top,
                        avail_w,
                        height,
                        t.color(if hovered { "accent" } else { "heading" }),
                        Align::Left,
                    );
                    if !r.subtitle.is_empty() {
                        let title_w = width(&title_text).ceil() as i32;
                        let gap = 6;
                        let rem_w = avail_w - title_w - gap;
                        if rem_w > 24 {
                            set_font(Font::Helvetica, t.size - 2);
                            let sub_text = truncate(&r.subtitle, rem_w);
                            label(
                                &sub_text,
                                left + 18 + title_w + gap,
                                top,
                                rem_w,
                                height,
                                t.color("faint"),
                                Align::Left,
                            );
                        }
                    }
                    set_font(Font::Helvetica, t.size - 2);
                    label(
                        &r.count.to_string(),
                        left + w - 36,
                        top,
                        30,
                        height,
                        t.color("faint"),
                        Align::Right,
                    );
                } else {
                    if selected || hovered {
                        let fill = t.color(if selected { "sel_bg" } else { "section" });
                        let line = if selected {
                            fltk::enums::Color::color_average(fill, t.color("accent"), 0.6)
                        } else {
                            fill
                        };
                        crate::paint::surface(left, top + 1, w, height - 1, fill, line, t.radius);
                    }
                    if let Some(col_key) = row_dot_color_key(r) {
                        draw_circle_fill(left + 6, top + height / 2 - 3, 6, t.color(col_key));
                    }
                    set_font(Font::Helvetica, t.size - 1);
                    label(
                        &truncate(&r.title, w - 26),
                        left + 18,
                        top,
                        w - 24,
                        height,
                        t.color(if selected { "sel_fg" } else { "text" }),
                        Align::Left,
                    );
                }
            }
            self.draw_edge(x + self.side_total_w, y, h, t);
        } else {
            let mut left = x;
            for r in self.tabs.iter().skip(self.first).take(self.capacity()) {
                let Tab(id) = r.target else { continue };
                let hover = matches!(&self.hovered,Some((false,Tab(i)|Close(i))) if *i==id);
                let active = self.active == id;
                let tw = self.tab_width;
                crate::paint::tab(left, y + 2, tw - 4, h - 4, active, hover, t);
                if self.peer == Some(id) {
                    let inset = t.radius + 3;
                    draw_rect_fill(
                        left + inset,
                        y + h - 5,
                        tw - 4 - 2 * inset,
                        2,
                        t.color("faint"),
                    );
                }
                let dot_col = row_dot_color_key(r);
                let start = if dot_col.is_some() { 22 } else { 11 };
                if let Some(col_key) = dot_col {
                    draw_circle_fill(left + 10, y + h / 2 - 3, 6, t.color(col_key));
                }
                set_font(Font::Helvetica, t.size - 1);
                label(
                    &truncate(&r.title, tw - start - 26),
                    left + start,
                    y,
                    tw - start - 24,
                    h,
                    t.color(if active || hover { "text" } else { "dim" }),
                    Align::Left,
                );
                if active || hover {
                    let cx = left + tw - 16;
                    let cy = y + h / 2;
                    set_draw_color(t.color(if self.hovered == Some((false, Close(id))) {
                        "bad"
                    } else {
                        "faint"
                    }));
                    draw_line(cx - 4, cy - 4, cx + 4, cy + 4);
                    draw_line(cx + 4, cy - 4, cx - 4, cy + 4);
                }
                left += tw;
            }
            set_draw_color(t.color(if self.hovered == Some((false, Plus)) {
                "accent"
            } else {
                "dim"
            }));
            draw_line(left + 11, y + h / 2, left + 23, y + h / 2);
            draw_line(left + 17, y + h / 2 - 6, left + 17, y + h / 2 + 6);
        }
        if let Some((_, _, m)) = &self.marker {
            draw_rect_fill(m.x, m.y, m.w, m.h, t.color("accent"));
        }
        pop_clip();
    }
}

/// How far most of the rows `seen`, which began at `from`, have moved in `rows`. One alone can have gone elsewhere,
/// as a chat does that was just used.
fn moved(seen: &[Row], from: usize, rows: &[Row]) -> isize {
    let mut votes: Vec<(isize, usize)> = Vec::new();
    for (old, row) in (from..).zip(seen).take(12) {
        let places = rows.iter().enumerate();
        let same = places.filter(|(_, r)| r.target == row.target);
        // A pinned chat is there twice.
        let by = same.map(|(new, _)| new as isize - old as isize);
        let Some(by) = by.min_by_key(|by| by.abs()) else {
            continue;
        };
        match votes.iter_mut().find(|v| v.0 == by) {
            Some(v) => v.1 += 1,
            None => votes.push((by, 1)),
        }
    }
    let most = votes.iter().map(|v| v.1).max();
    votes.iter().find(|v| Some(v.1) == most).map_or(0, |v| v.0)
}

type ScrollbarLayout = Option<(i32, i32, i32, i32, i32, i32, i32)>;

fn compute_side_scrollbar(s: &mut State) -> ScrollbarLayout {
    let count = s.rows.len();
    let vis = s.visible();
    let total_w = s.side_total_w;
    if total_w <= 0 || s.side.h <= 0 || count <= vis {
        s.side.w = total_w;
        return None;
    }
    let sb_w = s.sb_w;
    // Leaves the edge free for resizing the sidebar.
    let edge_gap = 3;
    let sx = (total_w - sb_w - edge_gap).max(0);
    s.side.w = sx;
    Some((
        sx,
        s.side.y,
        sb_w,
        s.side.h,
        s.offset as i32,
        vis as i32,
        count as i32,
    ))
}

fn apply_side_scrollbar(scroll: &mut Scrollbar, layout: ScrollbarLayout) {
    match layout {
        None => scroll.hide(),
        Some((sx, sy, sb_w, sh, offset, vis, count)) => {
            scroll.resize(sx, sy, sb_w, sh);
            scroll.scroll_value(offset, vis, 0, count);
            scroll.show();
        }
    }
}

pub struct Navigation {
    /// What the filter field lies on: the top of the sidebar.
    head: Frame,
    side: Frame,
    side_scroll: Scrollbar,
    strip: Frame,
    state: Rc<RefCell<State>>,
}
impl Navigation {
    pub fn new(tx: Sender) -> Self {
        let state = Rc::new(RefCell::new(State::default()));
        let head = Frame::default();
        let mut side = Frame::default();
        let mut side_scroll = Scrollbar::default();
        side_scroll.set_type(ScrollbarType::Vertical);
        side_scroll.hide();
        {
            let data = state.clone();
            let mut side_ref = side.clone();
            side_scroll.set_callback(move |sb| {
                let Ok(mut s) = data.try_borrow_mut() else {
                    return;
                };
                let max_off = s.rows.len().saturating_sub(s.visible());
                s.offset = (sb.value().max(0.0) as usize).min(max_off);
                drop(s);
                side_ref.redraw();
            });
        }
        let mut strip = Frame::default();
        for (is_side, frame) in [(true, &mut side), (false, &mut strip)] {
            let data = state.clone();
            let mut sb_ref = side_scroll.clone();
            let mut files = crate::ui::file_drop(tx);
            let mut last_tip: Option<(Target, String)> = None;
            let mut tip_cache: HashMap<String, &'static CStr> = HashMap::new();
            frame.handle(move |f, e| {
                if files(e) {
                    return true;
                }
                // FLTK offers a wheel turn over a short chat to every other widget.
                if e == Event::MouseWheel && !app::event_inside_widget(f) {
                    return true;
                }
                let (x, y) = app::event_coords();
                let send = |g| tx.send(Action::Navigate(g));
                let mut cursor: Option<Cursor> = None;
                let mut sb_layout: Option<ScrollbarLayout> = None;
                let mut tip_update: Option<Option<(Rect, String)>> = None;
                let mut redraw_win = false;
                let mut redraw_self = false;
                let mut handled = true;
                {
                    let Ok(mut s) = data.try_borrow_mut() else {
                        return false;
                    };
                    let (target, on) = s.hit(x, y);
                    match e {
                        Event::Enter | Event::Move => {
                            if is_side {
                                let on_edge = s.side_total_w > 0 && x >= s.side_total_w - 5;
                                if on_edge != s.resize_hover {
                                    s.resize_hover = on_edge;
                                    // The line goes on beside the filter field.
                                    redraw_win = true;
                                    if !s.resizing {
                                        cursor = Some(if on_edge {
                                            Cursor::WE
                                        } else {
                                            Cursor::Default
                                        });
                                    }
                                    redraw_self = true;
                                }
                                let tip_entry = s
                                    .side_row_at(x, y)
                                    .filter(|(row, _)| !row.tooltip.is_empty())
                                    .map(|(row, rect)| {
                                        (row.target.clone(), row.tooltip.clone(), rect)
                                    });
                                if let Some((tgt, tip, rect)) = tip_entry {
                                    let key = (tgt, tip);
                                    if last_tip.as_ref() != Some(&key) {
                                        tip_update = Some(Some((rect, key.1.clone())));
                                        last_tip = Some(key);
                                    }
                                } else if last_tip.take().is_some() {
                                    tip_update = Some(None);
                                }
                            }
                            let next_hover = Some((is_side, target));
                            if e != Event::Move || s.hovered != next_hover {
                                s.hovered = next_hover;
                                redraw_self = true;
                            }
                        }
                        Event::Leave => {
                            if is_side && s.resize_hover {
                                s.resize_hover = false;
                                // The line goes on beside the filter field.
                                redraw_win = true;
                                if !s.resizing {
                                    cursor = Some(Cursor::Default);
                                }
                            }
                            if last_tip.take().is_some() {
                                tip_update = Some(None);
                            }
                            s.hovered = None;
                            redraw_self = true;
                        }
                        Event::MouseWheel => {
                            if last_tip.take().is_some() {
                                tip_update = Some(None);
                            }
                            s.scroll(is_side, app::event_dy_value() * if is_side { 3 } else { 1 });
                            if is_side {
                                sb_layout = Some(compute_side_scrollbar(&mut s));
                            }
                            redraw_self = true;
                        }
                        Event::Push => {
                            if last_tip.take().is_some() {
                                tip_update = Some(None);
                            }
                            s.cursor = None;
                            match app::event_button() {
                                3 => send(Gesture::Menu(target)),
                                2 => send(Gesture::Middle(target)),
                                _ if is_side && x >= s.side_total_w - 5 => {
                                    s.resizing = true;
                                    cursor = Some(Cursor::WE);
                                }
                                _ if app::event_clicks() => send(Gesture::Double(target)),
                                _ => s.pressed = Some((target, x, y, on)),
                            }
                            redraw_self = true;
                        }
                        Event::Drag if s.resizing => {
                            send(Gesture::ResizeSide(x, false));
                            redraw_self = true;
                        }
                        Event::Released if s.resizing => {
                            s.resizing = false;
                            if !s.resize_hover {
                                cursor = Some(Cursor::Default);
                            }
                            send(Gesture::ResizeSide(x, true));
                            redraw_self = true;
                        }
                        Event::Drag => {
                            s.dragging |= s.drags(x, y);
                            if s.dragging {
                                if s.side.contains(x, y) {
                                    if y < s.side.y + 14 {
                                        s.scroll(true, -1);
                                        sb_layout = Some(compute_side_scrollbar(&mut s));
                                    } else if y > s.side.y + s.side.h - 14 {
                                        s.scroll(true, 1);
                                        sb_layout = Some(compute_side_scrollbar(&mut s));
                                    }
                                } else if s.strip.contains(x, y) {
                                    if x < s.strip.x + 14 {
                                        s.scroll(false, -1)
                                    } else if x > s.strip.x + s.strip.w - 14 {
                                        s.scroll(false, 1)
                                    }
                                }
                                s.marker = s.drop_at(x, y);
                                redraw_win = true;
                            }
                            redraw_self = true;
                        }
                        Event::Released => {
                            let (drop, click) = (s.drop_at(x, y), s.clicked(x, y));
                            if let Some((from, ..)) = s.pressed.take() {
                                if !s.dragging {
                                    if let Some(target) = click {
                                        send(Gesture::Click(target));
                                    }
                                } else if let Some((to, after, _)) = drop {
                                    send(Gesture::Drop(from, to, after));
                                }
                            }
                            s.dragging = false;
                            s.marker = None;
                            redraw_win = true;
                            redraw_self = true;
                        }
                        Event::KeyDown if app::event_key() == Key::Escape => {
                            s.pressed = None;
                            s.dragging = false;
                            s.marker = None;
                            redraw_win = true;
                            redraw_self = true;
                        }
                        Event::Focus | Event::Unfocus => {}
                        _ => handled = false,
                    }
                }
                if let Some(c) = cursor {
                    if let Some(mut w) = f.window() {
                        w.set_cursor(c);
                    }
                }
                if let Some(update) = tip_update {
                    match update {
                        Some((rect, tip)) => {
                            if let Some(cstr) = intern_tooltip(&mut tip_cache, &tip) {
                                fltk::misc::Tooltip::enter_area(
                                    f,
                                    rect.x - f.x(),
                                    rect.y - f.y(),
                                    rect.w,
                                    rect.h,
                                    cstr,
                                );
                            } else {
                                f.set_tooltip(&tip);
                            }
                        }
                        None => {
                            fltk::misc::Tooltip::enter_area(f, 0, 0, 0, 0, c"");
                            f.set_tooltip("");
                        }
                    }
                }
                if let Some(layout) = sb_layout {
                    apply_side_scrollbar(&mut sb_ref, layout);
                }
                if redraw_win {
                    if let Some(mut w) = f.window() {
                        w.redraw();
                    }
                }
                if redraw_self {
                    f.redraw();
                }
                handled
            });
        }
        Self {
            head,
            side,
            side_scroll,
            strip,
            state,
        }
    }

    pub fn cancel_drag(&mut self) -> bool {
        let mut s = self.state.borrow_mut();
        if s.pressed.take().is_none() && !s.resizing {
            return false;
        }
        s.dragging = false;
        s.resizing = false;
        s.marker = None;
        self.side.redraw();
        self.strip.redraw();
        true
    }

    pub fn style(&mut self, t: &Theme) {
        self.state.borrow_mut().sb_w = crate::paint::scrollbar_size(t);
        crate::paint::scrollbar(&mut self.side_scroll, t.color("panel"));
        // Its box would cover the scrollbar, which lies on it, each time a row is drawn again.
        self.side.set_frame(fltk::enums::FrameType::NoBox);
        let (data, theme) = (self.state.clone(), t.clone());
        self.head.draw(move |f| {
            draw_rect_fill(f.x(), f.y(), f.w(), f.h(), theme.color("panel"));
            if let Ok(s) = data.try_borrow() {
                s.draw_edge(f.x() + f.w(), f.y(), f.h(), &theme);
            }
        });
        for (side, f) in [(true, &mut self.side), (false, &mut self.strip)] {
            let data = self.state.clone();
            let theme = t.clone();
            f.draw(move |_| {
                if let Ok(s) = data.try_borrow() {
                    s.draw(side, &theme);
                }
            });
        }
    }
    /// `note` is shown below the last row.
    pub fn rows(&mut self, rows: Vec<Row>, reset: bool, note: &'static str) {
        let mut s = self.state.borrow_mut();
        s.set_rows(rows);
        s.note = note;
        if reset {
            s.cursor = None;
            s.offset = 0
        }
        s.scroll(true, 0);
        let sb = compute_side_scrollbar(&mut s);
        drop(s);
        apply_side_scrollbar(&mut self.side_scroll, sb);
        self.side.redraw();
    }
    pub fn filter_target(&mut self, key: Key) -> Option<Target> {
        let mut s = self.state.borrow_mut();
        let cursor = s
            .cursor
            .filter(|&i| s.rows.get(i).is_some_and(|r| !r.header()));
        let mut indices = s
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| (!r.header()).then_some(i));
        let next = match (cursor, key) {
            (Some(i), Key::Up) => indices.rfind(|&j| j < i).unwrap_or(i),
            (Some(i), Key::Down) => indices.find(|&j| j > i).unwrap_or(i),
            (Some(i), _) => i,
            _ => indices.next()?,
        };
        s.cursor = matches!(key, Key::Up | Key::Down).then_some(next);
        s.offset = s
            .offset
            .min(next)
            .max((next + 1).saturating_sub(s.visible()));
        let sb = compute_side_scrollbar(&mut s);
        let target = s.rows[next].target.clone();
        drop(s);
        apply_side_scrollbar(&mut self.side_scroll, sb);
        self.side.redraw();
        Some(target)
    }

    pub fn layout(
        &mut self,
        tabs: &[crate::Tab],
        active: usize,
        peer: Option<usize>,
        (x, y, w, h): (i32, i32, i32, i32),
        t: &Theme,
    ) {
        let bar = t.size + 15;
        if x == 0 {
            self.head.hide();
            self.side.hide();
            self.side_scroll.hide();
        } else {
            self.head.show();
            self.head.resize(0, y, x, bar);
            self.side.show();
            self.side.resize(0, y + bar, x, h - bar);
        }
        self.strip.resize(x, y, w - x, bar);
        let mut s = self.state.borrow_mut();
        s.sb_w = crate::paint::scrollbar_size(t);
        s.side_total_w = x;
        s.strip = Rect {
            x: x + MARGIN,
            y,
            w: w - x - MARGIN,
            h: bar,
        };
        s.side = Rect {
            x: 0,
            y: y + bar,
            w: x,
            h: h - bar,
        };
        s.row = t.size + 9;
        s.tabs = tabs
            .iter()
            .map(|tab| {
                let mut r = Row::new(Tab(tab.id), tab.title());
                let has_waiting = tab
                    .session
                    .orchestrator
                    .as_ref()
                    .is_some_and(|o| !o.pending_permissions().is_empty())
                    || !tab.session.pending_main_perms.is_empty();
                r.waiting = has_waiting;
                r.running = tab.session.running || tab.session.running_bg() > 0;
                r.unread = tab.unread;
                r
            })
            .collect();
        s.tab_width = ((w - x - MARGIN - 38) / tabs.len() as i32).clamp(t.size * 7, t.size * 14);
        s.peer = peer;
        s.reveal(active);
        s.active = tabs[active].id;
        s.scroll(false, 0);
        s.scroll(true, 0);
        let sb = compute_side_scrollbar(&mut s);
        drop(s);
        apply_side_scrollbar(&mut self.side_scroll, sb);
    }
    pub fn target(&self, x: i32, y: i32) -> Target {
        self.state.borrow().hit(x, y).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State {
            side: Rect {
                x: 0,
                y: 30,
                w: 200,
                h: 400,
            },
            strip: Rect {
                x: 200,
                y: 0,
                w: 600,
                h: 30,
            },
            row: 25,
            tab_width: 150,
            pressed: Some((
                Tab(8),
                210,
                10,
                Rect {
                    x: 200,
                    y: 0,
                    w: 150,
                    h: 30,
                },
            )),
            tabs: vec![Row::new(Tab(8), "a".into()), Row::new(Tab(9), "b".into())],
            ..Default::default()
        }
    }

    #[test]
    fn split_drop_boundary_matches_file_and_chat_targets() {
        let mut s = state();
        assert_eq!(s.hit(560, 100).0, Body);
        assert_eq!(s.drop_at(650, 100).unwrap().0, Right);
        s.peer = Some(9);
        assert_eq!(s.hit(560, 100).0, Right);
        assert_eq!(s.drop_at(560, 100).unwrap().0, Right);
        assert!(s.drop_at(804, 100).is_none());
    }

    #[test]
    fn rows_that_come_and_go_above_leave_the_sidebar_in_place() {
        let saved = |n: usize| Row::new(Saved(n.to_string()), String::new());
        let task = |n: usize| Row::new(BgTask(1, n.to_string()), String::new());
        let chats = || (0..60).map(saved);
        let mut s = state();
        s.set_rows(chats().collect());
        s.offset = 20;
        s.cursor = Some(25);
        s.set_rows((0..3).map(task).chain(chats()).collect());
        assert_eq!((s.offset, s.cursor), (23, Some(28)));
        s.set_rows((0..1).map(task).chain(chats()).collect());
        assert_eq!((s.offset, s.cursor), (21, Some(26)));
        // The first row in view goes to the top, as the latest chat.
        let latest = [task(0), saved(20)].into_iter();
        s.set_rows(
            latest
                .chain(chats().filter(|r| r.target != saved(20).target))
                .collect(),
        );
        // Those after it are as far down as before.
        assert_eq!(s.offset, 21);
        s.set_rows(vec![]);
        s.scroll(true, 0);
        assert_eq!(s.offset, 0);
        // At the top it stays at the top.
        s.set_rows(chats().collect());
        s.set_rows((0..3).map(task).chain(chats()).collect());
        assert_eq!(s.offset, 0);
    }

    #[test]
    fn a_shaky_click_is_no_drag() {
        let s = state();
        // Far along the same tab, also onto its close icon, and just off it.
        for (x, y) in [(215, 14), (300, 10), (340, 10), (210, 10)] {
            assert!(!s.drags(x, y), "{x}");
            assert_eq!(s.clicked(x, y), Some(Tab(8)), "{x}");
        }
        assert!(!State {
            pressed: s.pressed.clone().map(|p| (p.0, 348, 10, p.3)),
            ..state()
        }
        .drags(352, 12));
        assert!(s.drags(360, 10));
        assert_eq!(s.clicked(360, 10), None);
        // The button has to go up on the icon it went down on.
        let close = State {
            pressed: s.pressed.clone().map(|p| (Close(8), 340, 10, p.3)),
            ..state()
        };
        assert_eq!(close.clicked(341, 10), Some(Close(8)));
        assert_eq!(close.clicked(300, 10), None);
    }

    #[test]
    fn showing_a_tab_moves_the_strip_only_when_it_is_out_of_view() {
        let mut s = state();
        s.tab_width = 100;
        assert_eq!(s.capacity(), 5);
        let mut first = |tab| {
            s.reveal(tab);
            s.first
        };
        assert_eq!([0, 4, 5, 2, 1, 0].map(&mut first), [0, 0, 1, 1, 1, 0]);
        assert_eq!([9, 6, 4].map(&mut first), [5, 5, 4]);
    }

    #[test]
    fn dropping_on_close_icon_inserts_after_tab() {
        let s = state();
        assert_eq!(s.hit(493, 10).0, Close(9));
        let (target, after, _) = s.drop_at(493, 10).unwrap();
        assert_eq!(target, Tab(9));
        assert!(after);
    }

    #[test]
    fn only_the_pinned_copy_accepts_pin_reordering() {
        let mut s = state();
        let chat = Row::new(Saved("id".into()), "Saved".into());
        s.rows = vec![
            Row::new(Pinned, "Pinned".into()),
            chat.clone(),
            Row::new(Folder("/tmp".into()), "tmp".into()),
            chat,
        ];
        assert!(s.drop_at(30, 60).is_some());
        assert!(s.drop_at(30, 110).is_none());
    }

    #[test]
    fn row_dot_distinguishes_waiting_running_and_unread() {
        let mut r = Row::new(Tab(1), "T1".into());
        assert_eq!(row_dot_color_key(&r), None);

        r.unread = true;
        assert_eq!(row_dot_color_key(&r), Some("accent"));

        r.running = true;
        assert_eq!(row_dot_color_key(&r), Some("good"));

        r.waiting = true;
        assert_eq!(row_dot_color_key(&r), Some("bad"));
    }
}
