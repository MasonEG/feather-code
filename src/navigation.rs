//! The sidebar and strip share hit testing with their drawing code.
use crate::{
    app,
    paint::{label, truncate},
    Action, Sender, Theme,
};
use fltk::{
    draw::*,
    enums::{Align, Event, Font, Key},
    frame::Frame,
    prelude::*,
};
use std::{cell::RefCell, rc::Rc};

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
    fn of<W: WidgetExt>(w: &W) -> Self {
        Self {
            x: w.x(),
            y: w.y(),
            w: w.w(),
            h: w.h(),
        }
    }
}
#[derive(Default)]
struct State {
    rows: Vec<Row>,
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
    pressed: Option<(Target, i32, i32)>,
    dragging: bool,
    marker: Option<(Target, bool, Rect)>,
    scrolling: bool,
    resizing: bool,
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

    fn drop_at(&self, x: i32, y: i32) -> Option<(Target, bool, Rect)> {
        let (source, _, _) = self.pressed.as_ref()?;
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

    fn draw(&self, side: bool, t: &Theme) {
        let area = if side { self.side } else { self.strip };
        let Rect { x, y, w, h } = area;
        push_clip(x, y, w, h);
        draw_rect_fill(x, y, w, h, t.color("panel"));
        if side {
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
                    draw_rect_fill(x, top, w, height, t.color("row_alt"));
                    set_draw_color(t.color("grid"));
                    draw_line(x, top, x + w, top);
                    set_font(Font::HelveticaBold, t.size - 1);
                    let cy = top + height / 2;
                    set_draw_color(t.color("faint"));
                    if r.folded {
                        draw_line(x + 10, cy - 4, x + 14, cy);
                        draw_line(x + 14, cy, x + 10, cy + 4)
                    } else {
                        draw_line(x + 8, cy - 2, x + 12, cy + 2);
                        draw_line(x + 12, cy + 2, x + 16, cy - 2)
                    }
                    label(
                        &truncate(&r.title, w - 67),
                        x + 23,
                        top,
                        w - 60,
                        height,
                        t.color(if hovered { "accent" } else { "heading" }),
                        Align::Left,
                    );
                    set_font(Font::Helvetica, t.size - 2);
                    label(
                        &r.count.to_string(),
                        x + w - 43,
                        top,
                        30,
                        height,
                        t.color("faint"),
                        Align::Right,
                    );
                } else {
                    if selected || hovered {
                        let fill = t.color(if selected { "sel_bg" } else { "section" });
                        if t.radius > 0 {
                            let line = if selected {
                                fltk::enums::Color::color_average(fill, t.color("accent"), 0.6)
                            } else {
                                fill
                            };
                            crate::paint::surface(
                                x + 3,
                                top + 1,
                                w - 7,
                                height - 1,
                                fill,
                                line,
                                t.radius,
                            );
                        } else {
                            draw_rect_fill(x, top, w, height, fill);
                            if selected {
                                draw_rect_fill(x, top, 2, height, t.color("accent"));
                            }
                        }
                    }
                    if let Some(col_key) = row_dot_color_key(r) {
                        draw_circle_fill(x + 10, top + height / 2 - 3, 6, t.color(col_key));
                    }
                    set_font(Font::Helvetica, t.size - 1);
                    label(
                        &truncate(&r.title, w - 36),
                        x + 23,
                        top,
                        w - 34,
                        height,
                        t.color(if selected { "sel_fg" } else { "text" }),
                        Align::Left,
                    );
                }
            }
            let count = self.rows.len();
            if count > self.visible() {
                let thumb = (h * self.visible() as i32 / count as i32).max(15);
                let top = (h - thumb) * self.offset as i32 / (count - self.visible()) as i32;
                draw_rect_fill(x + w - 10, y + top, 4, thumb, t.color("scroll"));
            }
            draw_rect_fill(x + w - 1, y, 1, h, t.color("grid"));
        } else {
            let mut left = x;
            for r in self.tabs.iter().skip(self.first).take(self.capacity()) {
                let Tab(id) = r.target else { continue };
                let hover = matches!(&self.hovered,Some((false,Tab(i)|Close(i))) if *i==id);
                let active = self.active == id;
                let tw = self.tab_width;
                let fill = if active {
                    "bg"
                } else if hover {
                    "section"
                } else {
                    "panel"
                };
                draw_rect_fill(left, y, tw - 1, h, t.color(fill));
                draw_rect_fill(left + tw - 1, y, 1, h, t.color("grid"));
                if active || self.peer == Some(id) {
                    draw_rect_fill(
                        left,
                        y + h - 2,
                        tw - 1,
                        2,
                        t.color(if active { "accent" } else { "faint" }),
                    );
                }
                let dot_col = row_dot_color_key(r);
                let start = if dot_col.is_some() { 22 } else { 11 };
                if let Some(col_key) = dot_col {
                    draw_circle_fill(left + 9, y + h / 2 - 3, 6, t.color(col_key));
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
                    let cx = left + tw - 13;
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

pub struct Navigation {
    side: Frame,
    strip: Frame,
    state: Rc<RefCell<State>>,
}
impl Navigation {
    pub fn new(tx: Sender) -> Self {
        let state = Rc::new(RefCell::new(State::default()));
        let mut side = Frame::default();
        let mut strip = Frame::default();
        for (is_side, frame) in [(true, &mut side), (false, &mut strip)] {
            let data = state.clone();
            let mut files = crate::ui::file_drop(tx);
            frame.handle(move |f, e| {
                if files(e) {
                    return true;
                }
                let (x, y) = app::event_coords();
                let mut s = data.borrow_mut();
                let (target, _) = s.hit(x, y);
                let send = |g| tx.send(Action::Navigate(g));
                match e {
                    Event::Enter | Event::Move => s.hovered = Some((is_side, target)),
                    Event::Leave => s.hovered = None,
                    Event::MouseWheel => {
                        s.scroll(is_side, app::event_dy_value() * if is_side { 3 } else { 1 })
                    }
                    Event::Push => {
                        s.cursor = None;
                        match app::event_button() {
                            3 => send(Gesture::Menu(target)),
                            2 => send(Gesture::Middle(target)),
                            _ if is_side && x >= s.side.w - 5 => s.resizing = true,
                            _ if is_side && x >= s.side.w - 13 => s.scrolling = true,
                            _ if app::event_clicks() => send(Gesture::Double(target)),
                            _ => s.pressed = Some((target, x, y)),
                        }
                    }
                    Event::Drag if s.resizing => send(Gesture::ResizeSide(x, false)),
                    Event::Released if s.resizing => {
                        s.resizing = false;
                        send(Gesture::ResizeSide(x, true));
                    }
                    Event::Drag if s.scrolling => {
                        let n = s.rows.len().saturating_sub(s.visible());
                        s.offset = (n as i32 * (y - s.side.y).clamp(0, s.side.h) / s.side.h.max(1))
                            as usize;
                    }
                    Event::Drag => {
                        if let Some((ref source, px, py)) = s.pressed {
                            if matches!(source, Folder(_) | Saved(_) | Tab(_))
                                && (x - px).abs() + (y - py).abs() > 5
                            {
                                s.dragging = true;
                            }
                        }
                        if s.dragging {
                            if s.side.contains(x, y) {
                                if y < s.side.y + 14 {
                                    s.scroll(true, -1)
                                } else if y > s.side.y + s.side.h - 14 {
                                    s.scroll(true, 1)
                                }
                            } else if s.strip.contains(x, y) {
                                if x < s.strip.x + 14 {
                                    s.scroll(false, -1)
                                } else if x > s.strip.x + s.strip.w - 14 {
                                    s.scroll(false, 1)
                                }
                            }
                            s.marker = s.drop_at(x, y);
                            f.window().unwrap().redraw();
                        }
                    }
                    Event::Released => {
                        let drop = s.drop_at(x, y);
                        if let Some((from, _, _)) = s.pressed.take() {
                            if s.dragging {
                                if let Some((to, after, _)) = drop {
                                    send(Gesture::Drop(from, to, after));
                                }
                            } else if from == target {
                                send(Gesture::Click(target));
                            }
                        }
                        s.scrolling = false;
                        s.dragging = false;
                        s.marker = None;
                        f.window().unwrap().redraw();
                    }
                    Event::KeyDown if app::event_key() == Key::Escape => {
                        s.pressed = None;
                        s.dragging = false;
                        s.marker = None;
                        f.window().unwrap().redraw();
                    }
                    Event::Focus | Event::Unfocus => return true,
                    _ => return false,
                }
                f.redraw();
                true
            });
        }
        Self { side, strip, state }
    }

    pub fn cancel_drag(&mut self) -> bool {
        let mut s = self.state.borrow_mut();
        if s.pressed.take().is_none() && !s.scrolling && !s.resizing {
            return false;
        }
        s.dragging = false;
        s.scrolling = false;
        s.resizing = false;
        s.marker = None;
        self.side.redraw();
        self.strip.redraw();
        true
    }

    pub fn style(&mut self, t: &Theme) {
        for (side, f) in [(true, &mut self.side), (false, &mut self.strip)] {
            let data = self.state.clone();
            let theme = t.clone();
            f.draw(move |_| data.borrow().draw(side, &theme));
        }
    }
    pub fn rows(&mut self, rows: Vec<Row>, reset: bool) {
        let mut s = self.state.borrow_mut();
        s.rows = rows;
        if reset {
            s.cursor = None;
            s.offset = 0
        }
        s.scroll(true, 0);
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
        self.side.redraw();
        Some(s.rows[next].target.clone())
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
            self.side.hide()
        } else {
            self.side.show();
            self.side.resize(0, y + bar, x, h - bar);
        }
        self.strip.resize(x, y, w - x, bar);
        let mut s = self.state.borrow_mut();
        s.strip = Rect::of(&self.strip);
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
        s.tab_width = ((w - x - 38) / tabs.len() as i32).clamp(t.size * 7, t.size * 14);
        s.peer = peer;
        if s.active != tabs[active].id || active < s.first || active >= s.first + s.capacity() {
            s.first = active.saturating_sub(s.capacity() / 2);
        }
        s.active = tabs[active].id;
        s.scroll(false, 0);
        s.scroll(true, 0);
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
            pressed: Some((Tab(8), 210, 10)),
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
