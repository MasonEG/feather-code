//! The widget that shows a chat: a column of messages with its own selection and scrolling.
//! Only what changed is laid out again, and only right before it is drawn.
use crate::chat_layout::{fit, Deco, Face, Laid, Layouter, Line, Rect, Run, Widths};
use crate::chat_layout::{IMAGE_H, IMAGE_W};
use crate::doc::{Doc, Part, Progress, Spot, FILE, H1, H2, SMALL, UI, UI_BOLD};
use crate::file_icons::{self, FileKind};
use crate::markdown::{ERROR, GOOD, INLINE, LINK};
use crate::theme::{contrast, mix, Theme};
use crate::thumbs::Thumb;
use crate::{icons, paint, preview, transcript};
use fltk::{
    app,
    draw::*,
    enums::{Align, Color, Cursor, Damage, Event, Font, FrameType, Key},
    frame::Frame,
    group::Group,
    prelude::*,
    text::TextAttr,
    valuator::{Scrollbar, ScrollbarType},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

const MARGIN: i32 = 14;
/// Seconds per frame of the icon of a running step.
const SPIN: f64 = 1. / icons::SPINNER.len() as f64;
/// Pictures kept decoded. Each takes up to 0.7 MB.
const PICTURES: usize = 16;

/// A place in the text: the message and the byte in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub item: usize,
    pub at: usize,
}

struct Item {
    doc: Doc,
    bubble: bool,
    /// Space above, in tenths of the text size.
    gap: i32,
    laid: Option<Laid>,
    y: i32,
    h: i32,
}

#[derive(Clone, Copy)]
struct Colors {
    bg: Color,
    text: Color,
    dim: Color,
    sel: Color,
    bubble: Color,
    bubble_line: Color,
    card: Color,
    card_head: Color,
    line: Color,
    pill: Color,
    bad: Color,
    hover: Color,
    menu: Color,
    menu_fg: Color,
}

struct Picture {
    thumb: Result<Thumb, &'static str>,
    size: (i32, i32),
    used: u64,
}

struct State {
    items: Vec<Item>,
    /// Items from here on need a new place.
    dirty: usize,
    width: i32,
    view: i32,
    total: i32,
    top: i32,
    follow: bool,
    reveal: Option<Pos>,
    /// The line at the top of the view, when its message changed since the last layout, and where it was.
    place: Option<(Pos, i32)>,
    sel: Option<(Pos, Pos)>,
    faces: Vec<Face>,
    kinds: HashMap<FileKind, Color>,
    colors: Colors,
    size: i32,
    widths: Widths,
    sizes: HashMap<String, (i32, i32)>,
    pictures: HashMap<String, Picture>,
    clock: u64,
    loading: bool,
    hover: Option<(usize, usize)>,
    pressed: Option<Spot>,
    /// The pointer is on the button that leads to the end, and the mouse button went down there.
    on_jump: bool,
    jump_pressed: bool,
    dragging: bool,
    /// How far the pointer is outside while selecting.
    beyond: i32,
    copied: Option<(usize, usize)>,
    cost: Duration,
    /// The chat's agent is in a turn, so the pending steps of that turn are running.
    live: bool,
    /// Where the canvas shows running steps.
    spinning: Vec<Rect>,
    /// The timer that turns their icons is set.
    ticking: bool,
    frame: usize,
}

pub struct ChatView {
    pub group: Group,
    canvas: Frame,
    bar: Scrollbar,
    state: Rc<RefCell<State>>,
}

fn measure(widths: &mut Widths, text: &str, face: &Face) -> f32 {
    widths.get(text, face, |s| {
        set_font(face.font, face.size);
        width(s) as f32
    })
}

/// `base` moved towards `text` until it is readable on `back`.
fn readable(base: Color, back: Color, text: Color) -> Color {
    (0..=10)
        .map(|step| mix(base, text, 1.0 - step as f64 / 10.0))
        .find(|c| contrast(*c, back) >= 4.5)
        .unwrap_or(text)
}

impl State {
    fn new(theme: &Theme) -> Self {
        let mut s = Self::unstyled();
        s.set_theme(theme);
        s
    }

    /// A state without fonts or theme colors. `set_theme` measures fonts, which needs a display; this does not.
    fn unstyled() -> Self {
        Self {
            items: vec![],
            dirty: 0,
            width: 0,
            view: 0,
            total: 0,
            top: 0,
            follow: true,
            reveal: None,
            place: None,
            sel: None,
            faces: vec![],
            kinds: HashMap::new(),
            colors: Colors {
                bg: Color::Background,
                text: Color::Foreground,
                dim: Color::Foreground,
                sel: Color::Selection,
                bubble: Color::Background,
                bubble_line: Color::Background,
                card: Color::Background,
                card_head: Color::Background,
                line: Color::Foreground,
                pill: Color::Background,
                bad: Color::Red,
                hover: Color::Background,
                menu: Color::Background,
                menu_fg: Color::Foreground,
            },
            size: 14,
            widths: Widths::default(),
            sizes: HashMap::new(),
            pictures: HashMap::new(),
            clock: 0,
            loading: false,
            hover: None,
            pressed: None,
            on_jump: false,
            jump_pressed: false,
            dragging: false,
            beyond: 0,
            copied: None,
            cost: Duration::ZERO,
            live: false,
            spinning: vec![],
            ticking: false,
            frame: 0,
        }
    }

    fn set_theme(&mut self, t: &Theme) {
        let (bg, text) = (t.color("bg"), t.color("text"));
        let bubble = mix(mix(t.color("accent"), text, 0.5), bg, 0.13);
        self.colors = Colors {
            bg,
            text,
            dim: t.color("dim"),
            sel: t.color("sel_bg"),
            bubble,
            bubble_line: mix(text, bubble, 0.06),
            card: t.color("row_alt"),
            card_head: mix(text, t.color("row_alt"), 0.05),
            line: t.color("outline"),
            pill: mix(text, bg, 0.11),
            bad: t.color("bad"),
            hover: mix(text, bg, 0.07),
            menu: t.color("menu"),
            menu_fg: t.color("menu_fg"),
        };
        self.size = t.chat_size;
        let card = self.colors.card;
        self.faces = transcript::style_table(t)
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let style = b'A' + i as u8;
                let (mut font, mut size, mut color) = (e.font, e.size, e.color);
                match style as char {
                    H1 => (font, size) = (Font::TimesBold, t.chat_size * 3 / 2),
                    H2 => (font, size) = (Font::TimesBold, t.chat_size * 5 / 4),
                    SMALL => (font, size, color) = (Font::Times, t.chat_size - 1, t.color("dim")),
                    FILE => (font, size, color) = (Font::Times, t.chat_size, t.color("accent")),
                    INLINE => color = readable(t.color("code"), self.colors.pill, text),
                    LINK => {
                        let link = t.color("link");
                        // Some themes have links in the color of the text.
                        let link = if link.to_rgb() == text.to_rgb() {
                            t.color("media")
                        } else {
                            link
                        };
                        color = readable(link, bg, text);
                    }
                    _ => {}
                }
                if matches!(style as char, H1 | H2) {
                    color = t.color("heading");
                }
                set_font(font, size);
                let height = height();
                Face {
                    font,
                    size,
                    color,
                    fill: (e.attr == TextAttr::BgColorExt && e.bgcolor != card)
                        .then_some(e.bgcolor),
                    strike: e.attr == TextAttr::StrikeThrough,
                    ascent: height - descent(),
                    height,
                }
            })
            .collect();
        let size = (t.chat_size - 1).max(10);
        for (style, font, key) in [
            (UI, Font::Helvetica, "dim"),
            (UI_BOLD, Font::HelveticaBold, "text"),
        ] {
            debug_assert_eq!(self.faces.len(), style as usize - 'A' as usize);
            set_font(font, size);
            let height = height();
            self.faces.push(Face {
                font,
                size,
                color: t.color(key),
                fill: None,
                strike: false,
                ascent: height - descent(),
                height,
            });
        }
        self.kinds.clear();
        self.widths = Widths::default();
        self.width = 0;
        self.dirty = 0;
    }

    fn ink(&self, style: char) -> Color {
        self.faces[style as usize - 'A' as usize].color
    }

    fn kind_color(&mut self, kind: FileKind, t: &Colors) -> Color {
        *self.kinds.entry(kind).or_insert_with(|| {
            let base = Theme::current().color(kind.theme_key());
            readable(base, t.bg, t.text)
        })
    }

    /// The column's left edge and width.
    fn column(&self) -> (i32, i32) {
        let room = (self.width - 2 * MARGIN).max(60);
        let w = room.min(self.size * 62);
        (MARGIN + (room - w) / 2, w)
    }

    /// Brings every place up to date.
    fn settle(&mut self, width: i32, view: i32) {
        let narrower = width != self.width;
        if !narrower && view == self.view && self.dirty >= self.items.len() && self.reveal.is_none()
        {
            return;
        }
        let started = Instant::now();
        // What is at the top of the view stays there.
        let first = self.items.partition_point(|i| i.y + i.h <= self.top);
        let anchor = self
            .items
            .get(first)
            .map(|i| ((self.top - i.y) as f64, i.h.max(1) as f64));
        self.width = width;
        self.view = view;
        if narrower {
            self.dirty = 0;
            for item in &mut self.items {
                item.laid = None;
            }
        }
        let (_, column) = self.column();
        let from = self.dirty.min(self.items.len());
        let mut y = match from {
            0 => 0,
            n => self.items[n - 1].y + self.items[n - 1].h,
        };
        for i in from..self.items.len() {
            let Self {
                items,
                faces,
                widths,
                sizes,
                ..
            } = self;
            let item = &mut items[i];
            if item.laid.is_none() {
                let layouter = Layouter {
                    faces,
                    width: &mut |text, face| measure(widths, text, face),
                    picture: &mut |path| picture_size(sizes, path),
                    doc: &item.doc,
                    index: i,
                    out: Laid::default(),
                };
                let laid = if item.bubble {
                    layouter.bubble(column)
                } else {
                    layouter.feed(column)
                };
                item.h = laid.height;
                item.laid = Some(laid);
            }
            y += if i == 0 {
                MARGIN
            } else {
                item.gap * self.size / 10
            };
            item.y = y;
            y += item.h;
        }
        self.dirty = self.items.len();
        self.total = y + self.size + 4;
        self.cost = started.elapsed();
        if self.follow {
            self.top = i32::MAX;
        } else if let (Some((offset, old)), Some(item)) = (anchor, self.items.get(first)) {
            let k = if narrower { item.h as f64 / old } else { 1. };
            self.top = match self.place.filter(|_| !narrower).and_then(|(pos, was)| {
                let laid = self.items.get(pos.item)?;
                let mut lines = laid.laid.as_ref()?.lines.iter();
                // Where a long word is split, a line starts where the one above it ends.
                let line =
                    lines.rfind(|l| (l.start as usize..=l.end as usize).contains(&pos.at))?;
                Some(self.top + laid.y + line.y - was)
            }) {
                Some(top) => top,
                None => item.y + (offset * k) as i32,
            };
        }
        self.place = None;
        if let Some(pos) = self.reveal.take() {
            if let Some((y, h)) = self.line_at(pos) {
                if y < self.top.min(self.last()) + 10
                    || y + h > self.top.min(self.last()) + view - 10
                {
                    self.top = y - view / 3;
                }
            }
            self.follow = false;
        }
        self.clamp();
        if self.selection().is_none() {
            self.follow = self.top >= self.last() - 3;
        }
        self.hover = None;
    }

    /// Remembers the line at the top of the view before `new` replaces message `i`, if that is where the line is.
    /// The steps of a subagent, for one, lose their oldest ones while someone reads the later ones.
    fn keep_place(&mut self, i: usize, new: &Doc) {
        let top = self.top;
        let Some(item) = self.items.get(i) else {
            return;
        };
        let old = match &item.laid {
            Some(laid) => {
                if !(item.y..item.y + item.h).contains(&top) {
                    return;
                }
                let line = laid.lines.iter().find(|l| item.y + l.y + l.h > top);
                line.map(|l| (l.start as usize, item.y + l.y))
            }
            // Changed again before it was laid out.
            None => {
                let place = self.place.filter(|p| p.0.item == i);
                if place.is_none() {
                    return;
                }
                place.map(|(pos, was)| (pos.at, was))
            }
        };
        self.place = old.and_then(|(at, was)| {
            let at = crate::util::find_again(&item.doc.text, at, &new.text)?;
            Some((Pos { item: i, at }, was))
        });
    }

    fn last(&self) -> i32 {
        (self.total - self.view).max(0)
    }

    fn clamp(&mut self) {
        self.top = self.top.clamp(0, self.last());
    }

    fn scroll_to(&mut self, top: i32) -> bool {
        let old = self.top;
        self.top = top;
        self.clamp();
        self.follow = self.top >= self.last() - 3;
        self.top != old
    }

    /// The round button that leads back to the end, in the canvas. Only there when the end is out of view.
    fn jump_button(&self) -> Option<Rect> {
        let size = self.size + 18;
        let away = self.last() - self.top > self.size * 4;
        (away && self.view > size * 3)
            .then(|| Rect::new((self.width - size) / 2, self.view - size - 10, size, size))
    }

    /// Notes whether the pointer, at a place in the canvas, is on that button. Returns whether that changed.
    fn point_at_jump(&mut self, x: i32, y: i32) -> bool {
        let on = self.jump_button().is_some_and(|r| r.has(x, y));
        std::mem::replace(&mut self.on_jump, on) != on
    }

    fn jump_to_end(&mut self) {
        // A selection would keep the view from following new text.
        self.sel = None;
        self.on_jump = false;
        self.scroll_to(self.last());
    }

    fn draw_jump_button(&self, x: i32, y: i32) {
        let Some(r) = self.jump_button() else {
            return;
        };
        let c = &self.colors;
        let (x, y) = (x + r.x, y + r.y);
        let press = if self.jump_pressed { 0.2 } else { 0.1 };
        let fill = if self.on_jump {
            mix(c.menu_fg, c.menu, press)
        } else {
            c.menu
        };
        set_draw_color(fill);
        draw_pie(x, y, r.w, r.h, 0., 360.);
        set_draw_color(c.line);
        draw_arc(x, y, r.w, r.h, 0., 360.);
        let icon = self.size + 3;
        let gap = (r.w - icon) / 2;
        icons::draw(icons::DOWN, x + gap, y + gap, icon, c.menu_fg);
    }

    fn line_at(&self, pos: Pos) -> Option<(i32, i32)> {
        let item = self.items.get(pos.item)?;
        let lines = &item.laid.as_ref()?.lines;
        let line = lines
            .iter()
            .find(|l| (l.start as usize..=l.end as usize).contains(&pos.at))?;
        Some((item.y + line.y, line.h))
    }

    /// The text position nearest to a point of the document.
    fn pos_at(&mut self, x: i32, y: i32) -> Option<Pos> {
        let last = self.items.len().checked_sub(1)?;
        let i = self.items.partition_point(|i| i.y + i.h <= y).min(last);
        let y = y - self.items[i].y;
        let Self {
            items,
            faces,
            widths,
            ..
        } = self;
        let item = &items[i];
        let laid = item.laid.as_ref()?;
        let runs = |l: &Line| &laid.runs[l.runs.start as usize..l.runs.end as usize];
        let away = |l: &Line| {
            let dy = (l.y - y).max(y - (l.y + l.h - 1)).max(0);
            let left = runs(l).first().map_or(0., |r| r.x);
            let right = runs(l).last().map_or(0., |r| r.x + r.w);
            let dx = (left - x as f32).max(x as f32 - right).max(0.);
            (dy, dx as i32)
        };
        let Some(line) = laid.lines.iter().min_by_key(|l| away(l)) else {
            return Some(Pos { item: i, at: 0 });
        };
        let mut at = line.start as usize;
        for run in runs(line) {
            if (x as f32) < run.x {
                break;
            }
            let text = &item.doc.text[run.start as usize..run.end as usize];
            let face = &faces[usize::from(run.style - b'A')];
            let (mut len, mut before) = (0, 0.);
            for cluster in crate::emoji::clusters(text) {
                let next = len + cluster.len();
                let w = measure(widths, &text[..next], face);
                if (x as f32) < run.x + (before + w) / 2. {
                    break;
                }
                (len, before) = (next, w);
            }
            at = run.start as usize + len;
        }
        // The space a line was wrapped at belongs to its end.
        Some(Pos { item: i, at })
    }

    fn area_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        let i = self.items.partition_point(|i| i.y + i.h <= y);
        let item = self.items.get(i)?;
        let areas = &item.laid.as_ref()?.areas;
        let n = areas.iter().position(|(r, _)| r.has(x, y - item.y))?;
        Some((i, n))
    }

    fn spot(&self, at: (usize, usize)) -> Option<&Spot> {
        let laid = self.items.get(at.0)?.laid.as_ref()?;
        laid.areas.get(at.1).map(|a| &a.1)
    }

    fn selection(&self) -> Option<(Pos, Pos)> {
        let (a, b) = self.sel?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    /// The selected bytes of a message.
    fn selected_in(&self, i: usize) -> Range<usize> {
        let Some((a, b)) = self.selection() else {
            return 0..0;
        };
        if i < a.item || i > b.item {
            return 0..0;
        }
        let len = self.items[i].doc.text.len();
        let from = if i == a.item { a.at } else { 0 };
        let to = if i == b.item { b.at } else { len };
        from.min(len)..to.min(len)
    }

    fn selected_text(&self) -> String {
        let Some((a, b)) = self.selection() else {
            return String::new();
        };
        let mut out: Vec<&str> = vec![];
        for i in a.item..=b.item.min(self.items.len().saturating_sub(1)) {
            let text = self.items[i]
                .doc
                .text
                .get(self.selected_in(i))
                .unwrap_or("");
            if !text.is_empty() {
                out.push(text);
            }
        }
        out.join("\n\n")
    }

    /// Grows a click to the word (`lines` false) or line around it.
    fn around(&self, pos: Pos, lines: bool) -> (Pos, Pos) {
        let text = &self.items[pos.item].doc.text;
        let at = pos.at.min(text.len());
        let inside = |c: char| {
            if lines {
                c != '\n'
            } else {
                c.is_alphanumeric() || c == '_'
            }
        };
        let left = text[..at].trim_end_matches(inside).len();
        let right = text.len() - text[at..].trim_start_matches(inside).len();
        let place = |at| Pos { item: pos.item, at };
        (place(left), place(right))
    }

    fn draw(&mut self, f: &Frame) -> bool {
        let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
        self.settle(fw, fh);
        let c = self.colors;
        push_clip(fx, fy, fw, fh);
        draw_rect_fill(fx, fy, fw, fh, c.bg);
        let (cx, _) = self.column();
        let from = self.items.partition_point(|i| i.y + i.h < self.top);
        let turn = self.turn_start();
        self.spinning.clear();
        let mut missing = false;
        for i in from..self.items.len() {
            if self.items[i].y > self.top + fh {
                break;
            }
            // Taken out while it is drawn, so that caches in `self` stay reachable.
            let Some(laid) = self.items[i].laid.take() else {
                continue;
            };
            let origin = (fx + cx, fy + self.items[i].y - self.top);
            if i >= turn {
                let rects = running_steps(&laid, origin);
                self.spinning
                    .extend(rects.filter(|r| r.y + r.h > fy && r.y < fy + fh));
            }
            if not_clipped(fx, origin.1, fw, self.items[i].h.max(1)) {
                missing |= self.draw_item(i, &laid, origin, (fx, fw));
            }
            self.items[i].laid = Some(laid);
        }
        self.draw_target(fx, fy + fh, fw);
        self.draw_jump_button(fx, fy);
        pop_clip();
        missing
    }

    /// The first message whose pending steps are running.
    fn turn_start(&self) -> usize {
        running_from(self.live, self.items.iter().map(|i| i.bubble))
    }

    /// Where the link under the pointer leads.
    fn draw_target(&self, x: i32, bottom: i32, w: i32) {
        let Some(Spot::Link(target)) = self.hover.and_then(|at| self.spot(at)) else {
            return;
        };
        if crate::doc::is_picture(Path::new(target)) {
            return;
        }
        let c = &self.colors;
        set_font(Font::Helvetica, (self.size - 2).max(10));
        let text = paint::truncate(target, w * 3 / 4);
        let (tw, th) = (width(&text) as i32 + 18, height() + 8);
        paint::surface(x + 6, bottom - th - 6, tw, th, c.menu, c.line, 6);
        paint::label(
            &text,
            x + 15,
            bottom - th - 6,
            tw,
            th,
            c.menu_fg,
            Align::Left,
        );
    }

    fn draw_item(&mut self, i: usize, laid: &Laid, (ox, oy): (i32, i32), view: (i32, i32)) -> bool {
        let c = self.colors;
        let bubble = self.items[i].bubble;
        // A turn of an icon asks for a few pixels only: what is outside them is not drawn.
        let shown = |y: i32, h: i32| not_clipped(view.0, oy + y, view.1, h.max(1));
        let hover = self.hover.filter(|h| h.0 == i).map(|h| h.1);
        let hovered = hover.and_then(|n| laid.areas.get(n));
        let turn = self.turn_start();
        let mut missing = false;
        if let Some((r, Spot::Fold(_))) = hovered {
            set_draw_color(c.hover);
            draw_rounded_rectf(ox + r.x, oy + r.y, r.w, r.h, 7);
        }
        for deco in &laid.decos {
            match deco {
                Deco::Bubble(r) => {
                    let radius = 16.min(r.h / 2);
                    paint::surface(
                        ox + r.x,
                        oy + r.y,
                        r.w,
                        r.h,
                        c.bubble,
                        c.bubble_line,
                        radius,
                    );
                }
                Deco::Card(r) => paint::surface(ox + r.x, oy + r.y, r.w, r.h, c.card, c.line, 9),
                Deco::CardHead(r, open) => {
                    let over = matches!(hovered, Some((at, Spot::Fold(_) | Spot::FoldCode(..))) if at == r);
                    let shade = if over { 0.95 } else { 1. };
                    set_draw_color(mix(c.card_head, c.text, shade));
                    draw_rounded_rectf(ox + r.x + 1, oy + r.y + 1, r.w - 2, r.h - 2, 8);
                    if *open {
                        draw_rectf(ox + r.x + 1, oy + r.y + r.h - 9, r.w - 2, 9);
                        set_draw_color(c.line);
                        let y = oy + r.y + r.h - 1;
                        draw_line(ox + r.x + 1, y, ox + r.x + r.w - 2, y);
                    }
                }
                Deco::Callout(r) => {
                    let (back, line) = (mix(c.bad, c.bg, 0.10), mix(c.bad, c.bg, 0.35));
                    paint::surface(ox + r.x, oy + r.y, r.w, r.h, back, line, 9);
                }
                Deco::Fill(r, style) if shown(r.y, r.h) => {
                    let fill = self.faces[usize::from(style - b'A')].fill.unwrap_or(c.card);
                    draw_rect_fill(ox + r.x, oy + r.y, r.w, r.h, fill);
                }
                Deco::Pill(r) if shown(r.y, r.h) => {
                    let back = if bubble {
                        mix(c.text, c.bubble, 0.12)
                    } else {
                        c.pill
                    };
                    set_draw_color(back);
                    draw_rounded_rectf(ox + r.x, oy + r.y, r.w, r.h, 5);
                }
                Deco::Bar(r) => {
                    set_draw_color(c.line);
                    draw_rounded_rectf(ox + r.x, oy + r.y, r.w, r.h, 1);
                }
                Deco::Rule(r) => draw_rect_fill(ox + r.x, oy + r.y, r.w, r.h, c.line),
                Deco::Chevron { x, y, size, closed } if shown(*y, *size) => {
                    chevron(ox + x, oy + y, *size, *closed, c.dim);
                }
                Deco::Icon(kind, x, y, size) if shown(*y, *size) => {
                    let color = self.kind_color(*kind, &c);
                    file_icons::draw(*kind, ox + x, oy + y, *size, color);
                }
                Deco::Progress(progress, x, y, size) if shown(*y, *size) => {
                    let (icon, color) = match progress {
                        Progress::Done => (icons::DONE, self.ink(GOOD)),
                        Progress::Failed => (icons::FAILED, self.ink(ERROR)),
                        Progress::Pending if i >= turn => (icons::SPINNER[self.frame], c.dim),
                        Progress::Pending => (icons::PENDING, c.dim),
                    };
                    icons::draw(icon, ox + x, oy + y, *size, color);
                }
                Deco::Inset(r) => {
                    // Darker than the input, with the round corners of the card.
                    set_draw_color(c.bg);
                    draw_rounded_rectf(ox + r.x + 1, oy + r.y + 1, r.w - 2, r.h - 2, 8);
                    draw_rectf(ox + r.x + 1, oy + r.y, r.w - 2, 9);
                    set_draw_color(c.line);
                    draw_line(ox + r.x + 1, oy + r.y, ox + r.x + r.w - 2, oy + r.y);
                }
                Deco::Title(text, r) if shown(r.y, r.h) => {
                    set_font(Font::HelveticaBold, (self.size - 2).max(10));
                    paint::label(text, ox + r.x, oy + r.y, r.w, r.h, c.text, Align::Left);
                }
                Deco::Label(text, r) if shown(r.y, r.h) => {
                    set_font(Font::Helvetica, (self.size - 2).max(10));
                    let text = paint::truncate(text, r.w);
                    paint::label(&text, ox + r.x, oy + r.y, r.w, r.h, c.dim, Align::Left);
                }
                Deco::Copy(r) if shown(r.y, r.h) => {
                    let over = hovered.is_some_and(|(at, _)| at == r);
                    let number = laid.areas.iter().find_map(|(at, spot)| match spot {
                        Spot::CopyCode(_, n) if at == r => Some(*n),
                        _ => None,
                    });
                    let done = self.copied.is_some() && self.copied == number.map(|n| (i, n));
                    if over {
                        set_draw_color(mix(c.text, c.card_head, 0.12));
                        draw_rounded_rectf(ox + r.x, oy + r.y, r.w, r.h, 6);
                    }
                    set_font(Font::Helvetica, (self.size - 2).max(10));
                    let text = if done { "Copied" } else { "Copy" };
                    let ink = if over || done { c.text } else { c.dim };
                    paint::label(text, ox + r.x, oy + r.y, r.w, r.h, ink, Align::Center);
                }
                Deco::Image(path, r) if shown(r.y, r.h) => {
                    let back = if bubble { c.bg } else { c.card };
                    missing |= self.draw_picture(path, ox + r.x, oy + r.y, r.w, r.h, back);
                    if hovered.is_some_and(|(at, _)| at == r) {
                        set_draw_color(c.dim);
                        draw_rounded_rect(ox + r.x, oy + r.y, r.w, r.h, 9);
                    }
                }
                _ => {}
            }
        }
        let selected = self.selected_in(i);
        for line in &laid.lines {
            if !shown(line.y, line.h) {
                continue;
            }
            for run in &laid.runs[line.runs.start as usize..line.runs.end as usize] {
                self.draw_run(i, line, run, &selected, (ox, oy), hovered);
            }
            if let Some(x) = line.cut {
                set_font(Font::Times, self.size);
                set_draw_color(c.dim);
                draw_text_n("…", ox + x, oy + line.y + line.base);
            }
        }
        missing
    }

    fn draw_run(
        &mut self,
        i: usize,
        line: &Line,
        run: &Run,
        selected: &Range<usize>,
        (ox, oy): (i32, i32),
        hovered: Option<&(Rect, Spot)>,
    ) {
        let mut face = self.faces[usize::from(run.style - b'A')];
        if let Some(kind) = run.file {
            let colors = self.colors;
            face.color = self.kind_color(kind, &colors);
        }
        let (start, end) = (run.start as usize, run.end as usize);
        let Self {
            items,
            widths,
            colors,
            ..
        } = self;
        let doc = &items[i].doc;
        let (x, base) = (ox as f32 + run.x, oy + line.y + line.base);
        set_font(face.font, face.size);
        set_draw_color(face.color);
        draw_text_n(&doc.text[start..end], x.round() as i32, base);

        let from = selected.start.clamp(start, end);
        let to = selected.end.clamp(start, end);
        if from < to {
            // The selected part is drawn again, on the selection's color.
            let left = x + measure(widths, &doc.text[start..from], &face);
            let right = x + measure(widths, &doc.text[start..to], &face);
            let (l, r) = (left.round() as i32, right.round() as i32);
            draw_rect_fill(l, oy + line.y, r - l, line.h, colors.sel);
            push_clip(l, oy + line.y, r - l, line.h);
            set_font(face.font, face.size);
            set_draw_color(readable(face.color, colors.sel, colors.text));
            draw_text_n(&doc.text[start..end], x.round() as i32, base);
            pop_clip();
            set_draw_color(face.color);
        }
        let over = matches!(hovered, Some((_, Spot::Link(url)))
            if doc.links.iter().any(|(r, u)| r.contains(&start) && u == url));
        let (l, w) = (x.round() as i32, run.w.round() as i32);
        if over {
            draw_line(l, base + 2, l + w, base + 2);
        }
        if face.strike {
            let y = base - face.ascent / 3;
            draw_line(l, y, l + w, y);
        }
    }

    /// Returns whether the picture still has to be loaded.
    fn draw_picture(&mut self, path: &str, x: i32, y: i32, w: i32, h: i32, back: Color) -> bool {
        let c = self.colors;
        self.clock += 1;
        let clock = self.clock;
        let entry = self.pictures.get_mut(path).filter(|p| p.size == (w, h));
        paint::surface(x, y, w, h, back, c.line, 9);
        let mut why = "";
        let missing = entry.is_none();
        if let Some(picture) = entry {
            picture.used = clock;
            match &mut picture.thumb {
                Ok(thumb) => {
                    (thumb.draw)(x + (w - thumb.w) / 2, y + (h - thumb.h) / 2);
                    if (thumb.w, thumb.h) == (w, h) {
                        paint::round_corners(x, y, w, h, 9, c.bg);
                    }
                    set_draw_color(c.line);
                    draw_rounded_rect(x, y, w, h, 9);
                    return false;
                }
                Err(e) => why = e,
            }
        }
        let name = Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let text = match (missing, why) {
            (false, why) if !why.is_empty() => format!("{name} · {why}"),
            _ => name.into_owned(),
        };
        let color = self.kind_color(FileKind::Image, &c);
        let icon = self.size + 1;
        file_icons::draw(FileKind::Image, x + 9, y + (h - icon) / 2, icon, color);
        set_font(Font::Helvetica, (self.size - 2).max(10));
        let room = w - icon - 24;
        let text = paint::truncate(&text, room);
        paint::label(&text, x + icon + 15, y, room, h, c.dim, Align::Left);
        missing
    }

    /// Decodes the first visible picture that is missing.
    fn load_picture(&mut self) -> bool {
        let (top, bottom) = (self.top, self.top + self.view);
        let from = self.items.partition_point(|i| i.y + i.h < top);
        let wanted = self.items[from..]
            .iter()
            .take_while(|i| i.y <= bottom)
            .flat_map(|i| i.laid.iter().flat_map(|l| &l.decos).map(move |d| (i.y, d)))
            .find_map(|(y, d)| match d {
                Deco::Image(path, r) if y + r.y <= bottom && y + r.y + r.h >= top => {
                    let ready = self
                        .pictures
                        .get(path)
                        .is_some_and(|p| p.size == (r.w, r.h));
                    (!ready).then(|| (path.clone(), (r.w, r.h)))
                }
                _ => None,
            });
        let Some((path, size)) = wanted else {
            return false;
        };
        if self.pictures.len() >= PICTURES {
            let oldest = self.pictures.iter().min_by_key(|(_, p)| p.used);
            if let Some(oldest) = oldest.map(|(k, _)| k.clone()) {
                self.pictures.remove(&oldest);
            }
        }
        let thumb = crate::thumbs::load_thumb(Path::new(&path), size.0, size.1);
        let used = self.clock;
        self.pictures.insert(path, Picture { thumb, size, used });
        true
    }
}

fn picture_size(sizes: &mut HashMap<String, (i32, i32)>, path: &str) -> Option<(i32, i32)> {
    if let Some(size) = sizes.get(path) {
        return Some(*size);
    }
    let size = preview::image_size(Path::new(path))?;
    let size = fit(size.0, size.1, IMAGE_W * 8, IMAGE_H * 8);
    sizes.insert(path.into(), size);
    Some(size)
}

fn chevron(x: i32, y: i32, size: i32, closed: bool, color: Color) {
    set_draw_color(color);
    set_line_style(
        LineStyle::Solid | LineStyle::CapRound | LineStyle::JoinRound,
        2,
    );
    let (s, third) = (size, size / 4);
    let points = if closed {
        [(third, 0), (third + s / 2, s / 2), (third, s)]
    } else {
        [(0, third), (s / 2, third + s / 2), (s, third)]
    };
    let [a, b, c] = points.map(|(px, py)| (x + px, y + py));
    draw_line2(a.0, a.1, b.0, b.1, c.0, c.1);
    set_line_style(LineStyle::Solid, 0);
}

fn draw_line2(x: i32, y: i32, x1: i32, y1: i32, x2: i32, y2: i32) {
    begin_line();
    for (x, y) in [(x, y), (x1, y1), (x2, y2)] {
        vertex(x as f64, y as f64);
    }
    end_line();
}

impl ChatView {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        let mut group = Group::new(x, y, w, h, None);
        group.set_frame(FrameType::NoBox);
        let canvas = Frame::new(x, y, w, h, None);
        let mut bar = Scrollbar::new(x + w, y, 0, h, None);
        bar.set_type(ScrollbarType::Vertical);
        group.end();
        let state = Rc::new(RefCell::new(State::new(&Theme::current())));
        let mut view = Self {
            group,
            canvas,
            bar,
            state,
        };
        view.wire();
        view
    }

    fn wire(&mut self) {
        let state = self.state.clone();
        let mut bar = self.bar.clone();
        self.canvas.draw(move |f| {
            let mut s = state.borrow_mut();
            let missing = s.draw(f);
            sync_bar(&mut bar, &s);
            if !s.ticking && !s.spinning.is_empty() {
                s.ticking = true;
                spin(state.clone(), f.clone());
            }
            if missing && !s.loading {
                s.loading = true;
                let (state, mut canvas) = (state.clone(), f.clone());
                app::add_timeout3(0.01, move |_| {
                    if canvas.was_deleted() {
                        return;
                    }
                    let mut s = state.borrow_mut();
                    s.loading = false;
                    if s.load_picture() {
                        canvas.redraw();
                    }
                });
            }
        });
        let state = self.state.clone();
        let mut canvas = self.canvas.clone();
        self.bar.set_callback(move |b| {
            if let Ok(mut s) = state.try_borrow_mut() {
                s.scroll_to(b.value() as i32);
            }
            canvas.redraw();
        });
        self.on_event(|_| false, |_| {});
    }

    /// `first` sees every event before the view does. `click` gets what was clicked.
    pub fn on_event(
        &mut self,
        mut first: impl FnMut(Event) -> bool + 'static,
        mut click: impl FnMut(Spot) + 'static,
    ) {
        let state = self.state.clone();
        self.canvas.handle(move |f, e| {
            if first(e) {
                return true;
            }
            let handled = handle(f, e, &state);
            if e == Event::Released {
                let spot = state
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut s| s.pressed.take());
                if let Some(spot) = spot {
                    click(spot);
                }
            }
            handled
        });
    }

    pub fn apply_theme(&mut self, theme: &Theme) {
        self.state.borrow_mut().set_theme(theme);
        paint::scrollbar(&mut self.bar, theme.color("bg"));
        let (x, y, w, h) = (
            self.group.x(),
            self.group.y(),
            self.group.w(),
            self.group.h(),
        );
        self.resize(x, y, w, h);
        self.group.redraw();
    }

    pub fn resize(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.group.resize(x, y, w, h);
        let bar = paint::scrollbar_size(&Theme::current());
        self.canvas.resize(x, y, w - bar, h);
        self.bar.resize(x + w - bar, y, bar, h);
    }

    /// Shows `doc` as message `i`, which may be the next new one.
    pub fn set(&mut self, i: usize, doc: Doc, bubble: bool, gap: i32) {
        let mut s = self.state.borrow_mut();
        if !s.follow {
            s.keep_place(i, &doc);
        }
        let old = s.items.get(i).map(|i| (i.y, i.h));
        let (y, h) = old.unwrap_or((s.total, 0));
        let item = Item {
            doc,
            bubble,
            gap,
            laid: None,
            y,
            h,
        };
        if i < s.items.len() {
            s.items[i] = item;
        } else {
            s.items.push(item);
        }
        // Following would move what is being selected.
        if s.selection().is_some() {
            s.follow = false;
        }
        s.dirty = s.dirty.min(i);
        drop(s);
        self.canvas.redraw();
    }

    pub fn truncate(&mut self, keep: usize) {
        let mut s = self.state.borrow_mut();
        s.items.truncate(keep);
        s.place = None;
        s.sel = None;
        s.hover = None;
        // Forces a pass: the total has changed.
        s.dirty = keep;
        s.view = -1;
        drop(s);
        self.canvas.redraw();
    }

    pub fn scroll_to_end(&mut self) {
        let mut s = self.state.borrow_mut();
        s.follow = true;
        s.top = s.last();
        drop(s);
        self.canvas.redraw();
    }

    /// Keeps the view where it is while something is opened or closed.
    pub fn hold(&mut self) {
        self.state.borrow_mut().follow = false;
    }

    pub fn select(&mut self, from: Pos, to: Pos) {
        let mut s = self.state.borrow_mut();
        s.sel = Some((from, to));
        s.reveal = Some(from);
        s.follow = false;
        drop(s);
        self.canvas.redraw();
    }

    pub fn unselect(&mut self) {
        self.state.borrow_mut().sel = None;
        self.canvas.redraw();
    }

    pub fn selection(&self) -> Option<(Pos, Pos)> {
        self.state.borrow().selection()
    }

    /// The text of all messages in one string, and where each starts.
    pub fn all_text(&self) -> (String, Vec<usize>) {
        let s = self.state.borrow();
        let (mut out, mut starts) = (String::new(), vec![]);
        for item in &s.items {
            starts.push(out.len());
            out.push_str(&item.doc.text);
            out.push_str("\n\n");
        }
        (out, starts)
    }

    /// Copies a code block and says so on its button for a moment.
    pub fn copy_code(&mut self, i: usize, number: usize) {
        let mut s = self.state.borrow_mut();
        let Some(item) = s.items.get(i) else { return };
        let seg = item
            .doc
            .segs
            .iter()
            .find(|s| matches!(s.part, Part::Code { number: n, .. } | Part::Section { number: n, .. } if n == number));
        let Some(seg) = seg else { return };
        app::copy(&item.doc.text[seg.range.clone()]);
        s.copied = Some((i, number));
        drop(s);
        self.canvas.redraw();
        let (state, mut canvas) = (self.state.clone(), self.canvas.clone());
        app::add_timeout3(1.5, move |_| {
            if !canvas.was_deleted() {
                state.borrow_mut().copied = None;
                canvas.redraw();
            }
        });
    }

    /// Whether the chat's agent is in a turn.
    pub fn set_live(&mut self, live: bool) {
        let mut s = self.state.borrow_mut();
        if s.live != live {
            s.live = live;
            self.canvas.redraw();
        }
    }

    /// How long the last layout took.
    pub fn cost(&self) -> Duration {
        self.state.borrow().cost
    }

    pub fn close(mut self) {
        self.group.hide();
        self.canvas.draw(|_| {});
        self.canvas.handle(|_, _| false);
        let mut s = self.state.borrow_mut();
        s.items.clear();
        s.pictures.clear();
        drop(s);
        app::delete_widget(self.group);
    }
}

/// Where the running turn starts, given which messages are the user's. Pending steps of earlier turns were cut off.
fn running_from(
    live: bool,
    mut users: impl ExactSizeIterator<Item = bool> + DoubleEndedIterator,
) -> usize {
    if live {
        users.rposition(|user| user).unwrap_or(0)
    } else {
        users.len()
    }
}

/// The icons of the pending steps of a message drawn at `(ox, oy)`.
fn running_steps(laid: &Laid, (ox, oy): (i32, i32)) -> impl Iterator<Item = Rect> + '_ {
    laid.decos.iter().filter_map(move |deco| match deco {
        Deco::Progress(Progress::Pending, x, y, size) => Some(Rect {
            x: ox + x,
            y: oy + y,
            w: *size,
            h: *size,
        }),
        _ => None,
    })
}

/// Turns the icons of running steps, and redraws nothing else. The timer ends with the last icon in sight; the next
/// draw that has one sets it again.
fn spin(state: Rc<RefCell<State>>, mut canvas: Frame) {
    app::add_timeout3(SPIN, move |handle| {
        if canvas.was_deleted() {
            return;
        }
        let mut s = state.borrow_mut();
        if s.spinning.is_empty() || !canvas.visible_r() {
            s.ticking = false;
            return;
        }
        s.frame = (s.frame + 1) % icons::SPINNER.len();
        for r in &s.spinning {
            canvas.set_damage_area(Damage::User1, r.x, r.y, r.w, r.h);
        }
        app::repeat_timeout3(SPIN, handle);
    });
}

fn sync_bar(bar: &mut Scrollbar, s: &State) {
    let (last, total) = (s.last(), s.total.max(1));
    let size = if last == 0 {
        1.
    } else {
        s.view as f32 / total as f32
    };
    if (bar.slider_size() - size).abs() > 1e-6 {
        bar.set_slider_size(size);
    }
    if bar.maximum() != last as f64 {
        bar.set_bounds(0., last as f64);
        bar.set_step(1., 1);
    }
    if bar.value() != s.top as f64 {
        bar.set_value(s.top as f64);
    }
    bar.set_linesize(s.size * 3);
    if last == 0 && bar.visible() {
        bar.hide();
    } else if last > 0 && !bar.visible() {
        bar.show();
    }
}

fn handle(f: &mut Frame, e: Event, state: &Rc<RefCell<State>>) -> bool {
    let (ex, ey) = app::event_coords();
    // Showing or hiding the scrollbar while drawing makes FLTK send events right then.
    let Ok(mut s) = state.try_borrow_mut() else {
        return false;
    };
    let (cx, _) = s.column();
    let point = |s: &State| (ex - f.x() - cx, ey - f.y() + s.top);
    match e {
        Event::Enter | Event::Move => {
            let (x, y) = point(&s);
            let jump_changed = s.point_at_jump(ex - f.x(), ey - f.y());
            let hover = s.area_at(x, y).filter(|_| !s.on_jump);
            let cursor = match hover {
                _ if s.on_jump => Cursor::Hand,
                Some(_) => Cursor::Hand,
                None => {
                    let i = s.items.partition_point(|i| i.y + i.h <= y);
                    let over = s.items.get(i).and_then(|i| {
                        let l = i.laid.as_ref()?;
                        l.lines
                            .iter()
                            .find(|l| (l.y..l.y + l.h).contains(&(y - i.y)))
                    });
                    if over.is_some() {
                        Cursor::Insert
                    } else {
                        Cursor::Default
                    }
                }
            };
            set_cursor(cursor);
            if s.hover != hover || jump_changed {
                s.hover = hover;
                f.redraw();
            }
            true
        }
        Event::Leave => {
            set_cursor(Cursor::Default);
            let left = std::mem::take(&mut s.on_jump);
            if s.hover.take().is_some() || left {
                f.redraw();
            }
            true
        }
        Event::Focus | Event::Unfocus => true,
        Event::Push => {
            s.pressed = None;
            if app::event_button() != 1 {
                return false;
            }
            s.point_at_jump(ex - f.x(), ey - f.y());
            if s.on_jump {
                s.jump_pressed = true;
                f.redraw();
                return true;
            }
            let (x, y) = point(&s);
            let clicks = app::event_clicks_num();
            s.pressed = s
                .area_at(x, y)
                .and_then(|a| s.spot(a).cloned())
                .filter(|_| !app::event_state().contains(fltk::enums::Shortcut::Shift));
            if let Some(pos) = s.pos_at(x, y) {
                s.sel = Some(if s.pressed.is_some() {
                    (pos, pos)
                } else if clicks > 0 {
                    s.around(pos, clicks > 1)
                } else if app::event_state().contains(fltk::enums::Shortcut::Shift) {
                    (s.sel.map_or(pos, |sel| sel.0), pos)
                } else {
                    (pos, pos)
                });
            }
            s.dragging = true;
            s.beyond = 0;
            drop(s);
            f.take_focus().ok();
            f.redraw();
            true
        }
        Event::Drag if s.dragging => {
            // A hand that shakes while it clicks selects nothing.
            if app::event_is_click() {
                return true;
            }
            s.pressed = None;
            let (x, y) = point(&s);
            if let (Some(pos), Some((from, _))) = (s.pos_at(x, y), s.sel) {
                s.sel = Some((from, pos));
            }
            let idle = s.beyond == 0;
            s.beyond = (ey - (f.y() + f.h())).max(0) + (ey - f.y()).min(0);
            if s.beyond != 0 && idle {
                let (state, mut canvas, x) = (state.clone(), f.clone(), x);
                app::add_timeout3(0.03, move |handle| {
                    if canvas.was_deleted() {
                        return;
                    }
                    let mut s = state.borrow_mut();
                    if !s.dragging || s.beyond == 0 {
                        s.beyond = 0;
                        return;
                    }
                    let top = s.top + s.beyond.clamp(-60, 60) / 2 + s.beyond.signum();
                    s.scroll_to(top);
                    let y = if s.beyond > 0 {
                        s.top + s.view - 1
                    } else {
                        s.top
                    };
                    if let (Some(pos), Some((from, _))) = (s.pos_at(x, y), s.sel) {
                        s.sel = Some((from, pos));
                    }
                    canvas.redraw();
                    app::repeat_timeout3(0.03, handle);
                });
            }
            f.redraw();
            true
        }
        Event::Drag if s.jump_pressed => {
            if s.point_at_jump(ex - f.x(), ey - f.y()) {
                f.redraw();
            }
            true
        }
        Event::Released if s.jump_pressed => {
            s.jump_pressed = false;
            s.point_at_jump(ex - f.x(), ey - f.y());
            if s.on_jump {
                s.jump_to_end();
            }
            f.redraw();
            true
        }
        Event::Released => {
            s.dragging = false;
            s.beyond = 0;
            let text = s.selected_text();
            drop(s);
            if !text.is_empty() {
                app::copy2(&text);
            }
            true
        }
        Event::MouseWheel => {
            let top = s.top + app::event_dy_value() * s.size * 3;
            s.scroll_to(top);
            s.hover = None;
            s.point_at_jump(ex - f.x(), ey - f.y());
            drop(s);
            f.redraw();
            true
        }
        Event::KeyDown => {
            let command = app::is_event_command() || app::is_event_ctrl();
            let page = (s.view - s.size * 3).max(20);
            let top = match app::event_key() {
                k if command && k == Key::from_char('c') => {
                    let text = s.selected_text();
                    if text.is_empty() {
                        return false;
                    }
                    app::copy(&text);
                    return true;
                }
                k if command && k == Key::from_char('a') => {
                    let Some(last) = s.items.len().checked_sub(1) else {
                        return true;
                    };
                    let at = s.items[last].doc.text.len();
                    s.sel = Some((Pos { item: 0, at: 0 }, Pos { item: last, at }));
                    f.redraw();
                    return true;
                }
                _ if command || app::is_event_alt() => return false,
                Key::Up => s.top - s.size * 3,
                Key::Down => s.top + s.size * 3,
                Key::PageUp => s.top - page,
                Key::PageDown => s.top + page,
                Key::Home => 0,
                Key::End => s.last(),
                _ => return false,
            };
            s.scroll_to(top);
            f.redraw();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_to_the_end_shows_only_away_from_it() {
        let mut s = State::unstyled();
        (s.width, s.view, s.total) = (600, 400, 2000);
        s.scroll_to(1600);
        assert!(s.follow && s.jump_button().is_none());
        // One notch of the wheel is no reason yet.
        s.scroll_to(1600 - 3 * s.size);
        assert!(!s.follow && s.jump_button().is_none());
        s.scroll_to(500);
        let r = s.jump_button().unwrap();
        assert!(s.point_at_jump(r.x + r.w / 2, r.y + r.h / 2) && s.on_jump);
        let at = Pos { item: 0, at: 0 };
        s.sel = Some((at, at));
        s.jump_to_end();
        assert_eq!((s.top, s.follow, s.on_jump), (1600, true, false));
        assert!(s.sel.is_none() && s.jump_button().is_none());
        // A chat that fits has no end to go to.
        s.total = 300;
        s.scroll_to(0);
        assert!(s.jump_button().is_none());
    }

    #[test]
    fn only_steps_of_the_running_turn_turn() {
        let users = [true, false, true, false, false];
        assert_eq!(running_from(true, users.into_iter()), 2);
        assert_eq!(running_from(false, users.into_iter()), 5);
        assert_eq!(running_from(true, [false, false].into_iter()), 0);

        let laid = Laid {
            decos: vec![
                Deco::Progress(Progress::Done, 1, 1, 9),
                Deco::Progress(Progress::Pending, 2, 30, 9),
            ],
            ..Default::default()
        };
        let at: Vec<_> = running_steps(&laid, (100, 200)).collect();
        assert_eq!(
            at,
            [Rect {
                x: 102,
                y: 230,
                w: 9,
                h: 9
            }]
        );
    }
}
