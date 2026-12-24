//! Gives the parts of a chat message their places in a column of a given width.
//! It measures text through a function, so tests need no display.
use crate::doc::{Doc, Part, Progress, Seg, Spot, FILE, SMALL};
use crate::file_icons::FileKind;
use crate::markdown::{BODY, CODE, DIFF_ADD, DIFF_DEL, INLINE};
use fltk::enums::{Color, Font};
use std::{collections::HashMap, ops::Range};

/// One text style with the metrics of its font.
#[derive(Clone, Copy)]
pub struct Face {
    pub font: Font,
    pub size: i32,
    pub color: Color,
    /// Set for the lines of a diff.
    pub fill: Option<Color>,
    pub strike: bool,
    pub ascent: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn has(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
}

/// Text of one style within a line.
#[derive(Clone, Copy)]
pub struct Run {
    pub start: u32,
    pub end: u32,
    pub x: f32,
    pub w: f32,
    pub style: u8,
    pub file: Option<FileKind>,
}

pub struct Line {
    pub start: u32,
    pub end: u32,
    pub y: i32,
    pub h: i32,
    /// Baseline, from `y`.
    pub base: i32,
    pub runs: Range<u32>,
    /// The text goes on but there is no room: ends in an ellipsis at this x.
    pub cut: Option<i32>,
}

/// Everything that is not text, in drawing order.
#[derive(Debug, PartialEq)]
pub enum Deco {
    Bubble(Rect),
    Card(Rect),
    /// The top of a card, and whether anything lies below it.
    CardHead(Rect, bool),
    Callout(Rect),
    Fill(Rect, u8),
    Pill(Rect),
    Bar(Rect),
    Rule(Rect),
    Chevron {
        x: i32,
        y: i32,
        size: i32,
        closed: bool,
    },
    Icon(FileKind, i32, i32, i32),
    Progress(Progress, i32, i32, i32),
    /// Behind the output of a tool call. The card ends with it.
    Inset(Rect),
    Label(String, Rect),
    Title(&'static str, Rect),
    Copy(Rect),
    Image(String, Rect),
}

#[derive(Default)]
pub struct Laid {
    pub height: i32,
    pub lines: Vec<Line>,
    pub runs: Vec<Run>,
    pub decos: Vec<Deco>,
    pub areas: Vec<(Rect, Spot)>,
}

type Width<'a> = &'a mut dyn FnMut(&str, &Face) -> f32;

/// Widths of words, which repeat a lot.
#[derive(Default)]
pub struct Widths {
    words: HashMap<(i32, i32), HashMap<Box<str>, f32>>,
    count: usize,
}

impl Widths {
    pub fn get(&mut self, text: &str, face: &Face, measure: impl FnOnce(&str) -> f32) -> f32 {
        if text.len() > 64 {
            return measure(text);
        }
        let key = (face.font.bits(), face.size);
        if let Some(w) = self.words.get(&key).and_then(|m| m.get(text)) {
            return *w;
        }
        if self.count > 20_000 {
            *self = Self::default();
        }
        let w = measure(text);
        self.words.entry(key).or_default().insert(text.into(), w);
        self.count += 1;
        w
    }
}

const PILL: f32 = 4.;
const CARD_PAD: i32 = 12;
const BUBBLE_X: i32 = 14;
const BUBBLE_Y: i32 = 9;
const CELL_X: i32 = 10;
const CELL_Y: i32 = 6;
pub const IMAGE_W: i32 = 280;
pub const IMAGE_H: i32 = 200;

pub struct Layouter<'a> {
    pub faces: &'a [Face],
    pub width: Width<'a>,
    /// The size of a picture file, when it can be shown.
    pub picture: &'a mut dyn FnMut(&str) -> Option<(i32, i32)>,
    pub doc: &'a Doc,
    /// The number of the message, for its actions.
    pub index: usize,
    pub out: Laid,
}

/// How the lines of one stretch of text are placed.
#[derive(Clone, Copy)]
struct Flow {
    x: i32,
    y: i32,
    w: i32,
    /// Extra space between lines.
    lead: i32,
}

pub fn fit(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    let (w, h) = (w.max(1) as f64, h.max(1) as f64);
    let k = (max_w as f64 / w).min(max_h as f64 / h).min(1.);
    (
        (w * k).round().max(1.) as i32,
        (h * k).round().max(1.) as i32,
    )
}

fn breaks_anywhere(c: char) -> bool {
    matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef)
}

impl Layouter<'_> {
    fn face(&self, style: u8) -> Face {
        self.faces[usize::from(style.saturating_sub(b'A')).min(self.faces.len() - 1)]
    }

    fn em(&self) -> i32 {
        self.face(BODY as u8).size
    }

    /// `range` cut where the style, or the file link, changes.
    fn pieces(&self, range: Range<usize>) -> Vec<(Range<usize>, u8, Option<FileKind>)> {
        let styles = self.doc.styles.as_bytes();
        let mut out = Vec::new();
        let mut at = range.start;
        while at < range.end {
            let style = styles[at];
            let mut end = at + 1;
            while end < range.end && styles[end] == style {
                end += 1;
            }
            let mut file = None;
            if style == FILE as u8 {
                let i = self.doc.files.partition_point(|(r, _)| r.end <= at);
                if let Some((r, kind)) = self.doc.files.get(i) {
                    end = end.min(r.end);
                    file = Some(*kind);
                }
            }
            out.push((at..end, style, file));
            at = end;
        }
        out
    }

    fn is_file_start(&self, at: usize) -> bool {
        self.doc
            .files
            .binary_search_by(|(r, _)| r.start.cmp(&at))
            .is_ok()
    }

    fn icon_size(&self) -> i32 {
        self.em() + 1
    }

    fn piece_width(&mut self, piece: &(Range<usize>, u8, Option<FileKind>)) -> f32 {
        let face = self.face(piece.1);
        let mut w = (self.width)(&self.doc.text[piece.0.clone()], &face);
        if piece.1 == FILE as u8 && self.is_file_start(piece.0.start) {
            w += self.icon_size() as f32 + 4.;
        }
        w
    }

    fn text_width(&mut self, range: Range<usize>) -> f32 {
        let pieces = self.pieces(range);
        let pills = pieces.iter().filter(|p| p.1 == INLINE as u8).count();
        pieces.iter().map(|p| self.piece_width(p)).sum::<f32>() + pills as f32 * 2. * PILL
    }

    /// Ends a line: its height and the shapes behind and beside its text.
    fn close(&mut self, first_run: usize, range: Range<usize>, y: i32, lead: i32) -> i32 {
        let body = self.face(
            *self
                .doc
                .styles
                .as_bytes()
                .get(range.start)
                .unwrap_or(&(BODY as u8)),
        );
        let (mut ascent, mut below) = (body.ascent, body.height - body.ascent);
        for run in &self.out.runs[first_run..] {
            let face = self.face(run.style);
            ascent = ascent.max(face.ascent);
            below = below.max(face.height - face.ascent);
        }
        let h = ascent + below + lead;
        let base = lead / 2 + ascent;
        let icon = self.icon_size();
        for run in &self.out.runs[first_run..] {
            let face = self.faces[usize::from(run.style - b'A').min(self.faces.len() - 1)];
            if run.style == INLINE as u8 {
                let x = (run.x - PILL).floor() as i32;
                self.out.decos.push(Deco::Pill(Rect::new(
                    x,
                    y + base - face.ascent - 1,
                    (run.x + run.w + PILL).ceil() as i32 - x,
                    face.height + 2,
                )));
            }
            if let Some(kind) = run.file {
                if self
                    .doc
                    .files
                    .binary_search_by(|(r, _)| r.start.cmp(&(run.start as usize)))
                    .is_ok()
                {
                    let x = run.x.round() as i32 - icon - 4;
                    let top = y + base - (face.ascent * 4 / 5 + icon) / 2;
                    self.out.decos.push(Deco::Icon(kind, x, top, icon));
                }
            }
        }
        self.out.lines.push(Line {
            start: range.start as u32,
            end: range.end as u32,
            y,
            h,
            base,
            runs: first_run as u32..self.out.runs.len() as u32,
            cut: None,
        });
        y + h
    }

    /// Places a word, or a part of one. Returns the new x.
    fn place(&mut self, range: Range<usize>, first_run: usize, mut x: f32) -> f32 {
        for piece in self.pieces(range) {
            let mut w = self.piece_width(&piece);
            let (range, style, file) = piece;
            let starts = file.is_some() && self.is_file_start(range.start);
            let line_has_runs = self.out.runs.len() > first_run;
            let last = self.out.runs.last_mut().filter(|_| line_has_runs);
            let pill = style == INLINE as u8;
            if let Some(last) = last {
                if last.style == style && !starts && last.end as usize == range.start {
                    last.end = range.end as u32;
                    last.w += w;
                    x += w;
                    continue;
                }
                if last.style == INLINE as u8 {
                    x += PILL;
                }
            }
            if pill {
                x += PILL;
            }
            if starts {
                let icon = self.icon_size() as f32 + 4.;
                x += icon;
                w -= icon;
            }
            self.out.runs.push(Run {
                start: range.start as u32,
                end: range.end as u32,
                x,
                w,
                style,
                file,
            });
            x += w;
        }
        x
    }

    /// Wraps text into lines. Returns the y below them.
    fn flow(&mut self, range: Range<usize>, f: Flow) -> i32 {
        let doc = self.doc;
        let mut y = f.y;
        let (left, right) = (f.x as f32, (f.x + f.w.max(20)) as f32);
        let mut at = range.start;
        loop {
            let hard = doc.text[at..range.end]
                .find('\n')
                .map_or(range.end, |n| at + n);
            let mut line = at;
            let mut first_run = self.out.runs.len();
            let mut x = left;
            while at < hard {
                // A tab goes to the next stop.
                if doc.text.as_bytes()[at] == b'\t' {
                    let face = self.face(CODE as u8);
                    let cell = (self.width)("    ", &face).max(1.);
                    x = left + (((x - left) / cell).floor() + 1.) * cell;
                    at += 1;
                    continue;
                }
                let (word, end) = next_word(&doc.text[at..hard]);
                let (word, end) = (at + word, at + end);
                let w = self.text_width(at..word);
                if x > left && x + w > right {
                    y = self.close(first_run, line..at, y, f.lead);
                    (line, first_run, x) = (at, self.out.runs.len(), left);
                }
                if x + w <= right {
                    x = self.place(at..end, first_run, x);
                    at = end;
                    continue;
                }
                // Longer than a line: fill lines with as many characters as fit.
                while at < word {
                    let n = self.fitting(at..word, right - x);
                    x = self.place(at..at + n, first_run, x);
                    at += n;
                    if at < word {
                        y = self.close(first_run, line..at, y, f.lead);
                        (line, first_run, x) = (at, self.out.runs.len(), left);
                    }
                }
                if end > word {
                    x = self.place(word..end, first_run, x);
                    at = end;
                }
            }
            y = self.close(first_run, line..hard, y, f.lead);
            if hard >= range.end {
                return y;
            }
            at = hard + 1;
        }
    }

    /// Bytes of `range` that fit in `room`, at least one character.
    fn fitting(&mut self, range: Range<usize>, room: f32) -> usize {
        let text = &self.doc.text[range.clone()];
        let ends: Vec<usize> = crate::emoji::clusters(text)
            .scan(0, |end, c| {
                *end += c.len();
                Some(*end)
            })
            .collect();
        let (mut lo, mut hi) = (0, ends.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.text_width(range.start..range.start + ends[mid]) <= room {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        ends.get(lo.saturating_sub(1))
            .copied()
            .unwrap_or(text.len())
    }

    /// Right end of the text placed since `first_line`.
    fn extent(&self, first_line: usize) -> i32 {
        self.out.lines[first_line..]
            .iter()
            .filter_map(|l| {
                let r = self.out.runs[l.runs.start as usize..l.runs.end as usize].last()?;
                let pad = if r.style == INLINE as u8 { PILL } else { 0. };
                Some((r.x + r.w + pad).ceil() as i32)
            })
            .max()
            .unwrap_or(0)
    }

    fn shift(&mut self, dx: i32, lines: usize, decos: usize, areas: usize) {
        for i in lines..self.out.lines.len() {
            let runs = self.out.lines[i].runs.clone();
            for run in &mut self.out.runs[runs.start as usize..runs.end as usize] {
                run.x += dx as f32;
            }
        }
        for deco in &mut self.out.decos[decos..] {
            match deco {
                Deco::Bubble(r)
                | Deco::Card(r)
                | Deco::CardHead(r, _)
                | Deco::Callout(r)
                | Deco::Fill(r, _)
                | Deco::Pill(r)
                | Deco::Bar(r)
                | Deco::Rule(r)
                | Deco::Inset(r)
                | Deco::Label(_, r)
                | Deco::Title(_, r)
                | Deco::Copy(r)
                | Deco::Image(_, r) => r.x += dx,
                Deco::Chevron { x, .. } | Deco::Icon(_, x, ..) | Deco::Progress(_, x, ..) => {
                    *x += dx
                }
            }
        }
        for (r, _) in &mut self.out.areas[areas..] {
            r.x += dx;
        }
    }

    /// A message that spans the column.
    pub fn feed(mut self, width: i32) -> Laid {
        self.out.height = self.parts(0, 0, width, |_| true);
        self.finish()
    }

    /// A message in a bubble on the right side, with its pictures above it.
    pub fn bubble(mut self, width: i32) -> Laid {
        let most = (width * 4 / 5).max(120.min(width));
        let picture = |s: &Seg| matches!(s.part, Part::Images(_));
        let mut y = self.parts(0, 0, most, picture);
        let used = self.out.decos.iter().filter_map(|d| match d {
            Deco::Image(_, r) => Some(r.x + r.w),
            _ => None,
        });
        let used = used.max().unwrap_or(0);
        self.shift(width - used, 0, 0, 0);
        if self.doc.segs.iter().any(|s| !picture(s)) {
            if y > 0 {
                y += 8;
            }
            let (lines, decos, areas) = (
                self.out.lines.len(),
                self.out.decos.len(),
                self.out.areas.len(),
            );
            self.out.decos.push(Deco::Bubble(Rect::default()));
            let inner = most - 2 * BUBBLE_X;
            let end = self.parts(BUBBLE_X, y + BUBBLE_Y, inner, |s| !picture(s)) + BUBBLE_Y;
            let wide = self
                .doc
                .segs
                .iter()
                .any(|s| matches!(s.part, Part::Code { .. }));
            let w = if wide {
                most
            } else {
                (self.extent(lines) + BUBBLE_X).clamp(2 * BUBBLE_X + 8, most)
            };
            self.out.decos[decos] = Deco::Bubble(Rect::new(0, y, w, end - y));
            self.shift(width - w, lines, decos, areas);
            y = end;
        }
        self.out.height = y;
        self.finish()
    }

    /// Links can be clicked wherever their text lies.
    fn finish(mut self) -> Laid {
        let icon = self.icon_size() + 4;
        for line in &self.out.lines {
            for run in &self.out.runs[line.runs.start as usize..line.runs.end as usize] {
                let i = self
                    .doc
                    .links
                    .partition_point(|(r, _)| r.end <= run.start as usize);
                let Some((range, url)) = self.doc.links.get(i) else {
                    continue;
                };
                if range.start > run.start as usize {
                    continue;
                }
                let before = if run.file.is_some() && range.start == run.start as usize {
                    icon
                } else {
                    0
                };
                let x = run.x as i32 - before;
                let r = Rect::new(x, line.y, (run.x + run.w).ceil() as i32 - x, line.h);
                self.out.areas.push((r, Spot::Link(url.clone())));
            }
        }
        self.out
    }

    fn parts(&mut self, x: i32, mut y: i32, width: i32, wanted: impl Fn(&Seg) -> bool) -> i32 {
        let doc = self.doc;
        let em = self.em();
        let lead = (em * 2 / 5).max(3);
        let mut first = true;
        let mut card = 0;
        for seg in doc.segs.iter().filter(|s| wanted(s)) {
            let joined = matches!(seg.part, Part::Note | Part::Section { .. });
            if !first && !joined {
                y += if seg.tight { em / 4 } else { em * 4 / 5 };
            }
            let heading = matches!(
                doc.styles.as_bytes().get(seg.range.start),
                Some(&c) if c == crate::doc::H1 as u8 || c == crate::doc::H2 as u8
            );
            if heading && !first {
                y += em / 2;
            }
            first = false;
            let step = em * 8 / 5;
            let quote = seg.quote as i32 * (em + 2);
            let left = x + quote + seg.indent as i32 * step;
            let w = (x + width - left).max(em * 4);
            let top = y;
            let start = seg.range.start + seg.marker;
            match &seg.part {
                Part::Text => {
                    if seg.marker > 0 {
                        let mark = seg.range.start..start;
                        let mw = self.text_width(mark.clone());
                        let first_run = self.out.runs.len();
                        self.place(mark, first_run, (left as f32 - mw - 2.).max(x as f32));
                    }
                    if let Some(progress) = seg.progress {
                        let icon = self.icon_size();
                        let face = self.face(self.doc.styles.as_bytes()[seg.range.start]);
                        let top = y + (face.height + lead - icon) / 2;
                        self.out
                            .decos
                            .push(Deco::Progress(progress, left - icon - 6, top, icon));
                    }
                    let marked = self.out.runs.len();
                    let line = self.out.lines.len();
                    y = self.flow(
                        start..seg.range.end,
                        Flow {
                            x: left,
                            y,
                            w,
                            lead,
                        },
                    );
                    if seg.marker > 0 {
                        // The marker belongs to the first line.
                        let first = marked as u32 - self.marker_runs(seg);
                        let l = &mut self.out.lines[line];
                        l.start = seg.range.start as u32;
                        l.runs.start = first;
                    }
                }
                Part::Row {
                    closed,
                    card: false,
                } => y = self.row(seg, *closed, left, y, w),
                Part::Row { closed, .. } => {
                    card = self.out.decos.len();
                    y = self.card_row(seg, *closed, left, y, w);
                }
                Part::Note => {
                    let flow = Flow {
                        x: left + CARD_PAD,
                        y: y + 8,
                        w: w - 2 * CARD_PAD,
                        lead: 3,
                    };
                    y = self.flow(seg.range.clone(), flow);
                }
                Part::Section {
                    title,
                    lang,
                    number,
                } => {
                    let at = Rect::new(left, y, w, 0);
                    y = self.section(seg, title, lang, *number, at);
                }
                Part::Code {
                    title,
                    number,
                    closed,
                } => y = self.code(seg, title, *number, *closed, Rect::new(left, y, w, 0)),
                Part::Table(rows) => y = self.table(rows, left, y, w, lead),
                Part::Images(paths) => y = self.images(paths, left, y, w),
                Part::Callout => {
                    let at = self.out.decos.len();
                    self.out.decos.push(Deco::Callout(Rect::default()));
                    let flow = Flow {
                        x: left + CARD_PAD + 2,
                        y: y + 8,
                        w: w - 2 * CARD_PAD,
                        lead,
                    };
                    let end = self.flow(seg.range.clone(), flow) + 8;
                    self.out.decos[at] = Deco::Callout(Rect::new(left, y, w, end - y));
                    y = end;
                }
                Part::Rule => {
                    self.out
                        .decos
                        .push(Deco::Rule(Rect::new(left, y + em / 2, w, 1)));
                    y += em;
                }
            }
            if joined {
                if let Some(Deco::Card(r)) = self.out.decos.get_mut(card) {
                    r.h = y - r.y;
                }
            }
            for level in 0..seg.quote as i32 {
                let bar = Rect::new(x + level * (em + 2) + 2, top, 3, y - top);
                // Parts of one quote share a bar.
                match self.out.decos.iter_mut().rev().find_map(|d| match d {
                    Deco::Bar(r) if r.x == bar.x => Some(r),
                    _ => None,
                }) {
                    Some(r) if top - (r.y + r.h) <= em && r.y + r.h > 0 => r.h = y - r.y,
                    _ => self.out.decos.push(Deco::Bar(bar)),
                }
            }
        }
        y
    }

    fn marker_runs(&self, seg: &Seg) -> u32 {
        self.pieces(seg.range.start..seg.range.start + seg.marker)
            .len() as u32
    }

    fn row(&mut self, seg: &Seg, closed: bool, x: i32, y: i32, w: i32) -> i32 {
        let em = self.em();
        self.headline(seg, closed, Rect::new(x, y, w, em + 13), 4);
        y + em + 13
    }

    /// The head of a card, with the text of `seg` in it.
    fn card_row(&mut self, seg: &Seg, closed: bool, x: i32, y: i32, w: i32) -> i32 {
        let head = Rect::new(x, y, w, self.em() + 17);
        self.out.decos.push(Deco::Card(head));
        self.out.decos.push(Deco::CardHead(head, !closed));
        self.headline(seg, closed, head, CARD_PAD);
        // The whole head can be clicked.
        if let Some((r, _)) = self.out.areas.last_mut() {
            *r = head;
        }
        y + head.h
    }

    fn headline(&mut self, seg: &Seg, closed: bool, at: Rect, pad: i32) {
        let Rect { x, y, w, h } = at;
        let size = self.em() * 3 / 5;
        self.out.decos.push(Deco::Chevron {
            x: x + pad,
            y: y + (h - size) / 2,
            size,
            closed,
        });
        let mut left = x + pad + size + 8;
        if let Some(progress) = seg.progress {
            let icon = self.icon_size();
            let top = y + (h - icon) / 2;
            self.out
                .decos
                .push(Deco::Progress(progress, left, top, icon));
            left += icon + 7;
        }
        let small = self.face(SMALL as u8);
        let ellipsis = (self.width)("…", &small);
        let room = (x + w - left) as f32 - ellipsis - 6.;
        let mut end = seg.range.end;
        if self.text_width(seg.range.clone()) > room {
            end = seg.range.start + self.fitting(seg.range.clone(), room);
        }
        let first_run = self.out.runs.len();
        let right = self.place(seg.range.start..end, first_run, left as f32);
        self.close(first_run, seg.range.start..end, y, 0);
        let line = self.out.lines.last_mut().unwrap();
        line.y = y + (h - line.h) / 2;
        if end < seg.range.end {
            line.cut = Some(right.ceil() as i32);
        }
        let area = Rect::new(x, y, (right + ellipsis) as i32 + 8 - x, h);
        self.out.areas.push((area, Spot::Fold(self.index)));
    }

    /// A label with its copy button, and the text below them.
    fn section(
        &mut self,
        seg: &Seg,
        title: &'static str,
        lang: &str,
        number: usize,
        at: Rect,
    ) -> i32 {
        let em = self.em();
        let Rect { x, y, w, .. } = at;
        let head = em + 13;
        let back = self.out.decos.len();
        if title == "Output" {
            self.out.decos.push(Deco::Inset(Rect::default()));
        }
        let copy = Rect::new(x + w - em * 5 - 6, y + 6, em * 5, head - 7);
        let label = Rect::new(x + CARD_PAD, y + 5, em * 9 / 2, head - 5);
        let left = label.x + label.w;
        let room = (copy.x - left - 6).max(0);
        self.out.decos.push(Deco::Title(title, label));
        self.out.decos.push(Deco::Label(
            lang.into(),
            Rect::new(left, label.y, room, label.h),
        ));
        self.out.decos.push(Deco::Copy(copy));
        self.out
            .areas
            .push((copy, Spot::CopyCode(self.index, number)));
        let end = self.code_lines(seg, x, y + head + 3, w) + 10;
        if let Some(Deco::Inset(r)) = self.out.decos.get_mut(back) {
            *r = Rect::new(x, y, w, end - y);
        }
        end
    }

    /// The lines of a code block. Returns the y below them.
    fn code_lines(&mut self, seg: &Seg, x: i32, y: i32, w: i32) -> i32 {
        let line = self.out.lines.len();
        let flow = Flow {
            x: x + CARD_PAD,
            y,
            w: w - 2 * CARD_PAD,
            lead: 3,
        };
        let end = self.flow(seg.range.clone(), flow);
        // Added and removed lines are filled from edge to edge.
        for l in &self.out.lines[line..] {
            let Some(run) = self.out.runs.get(l.runs.start as usize) else {
                continue;
            };
            let colored = matches!(run.style as char, DIFF_ADD | DIFF_DEL)
                || self.faces[usize::from(run.style - b'A').min(self.faces.len() - 1)]
                    .fill
                    .is_some();
            if !l.runs.is_empty() && colored {
                let r = Rect::new(x + 1, l.y, w - 2, l.h);
                self.out.decos.push(Deco::Fill(r, run.style));
            }
        }
        end
    }

    fn code(&mut self, seg: &Seg, title: &str, number: usize, closed: bool, at: Rect) -> i32 {
        let em = self.em();
        let head = em + 15;
        let Rect { x, y, w, .. } = at;
        let card = self.out.decos.len();
        self.out.decos.push(Deco::Card(Rect::default()));
        self.out
            .decos
            .push(Deco::CardHead(Rect::new(x, y, w, head), !closed));
        let size = em * 3 / 5;
        self.out.decos.push(Deco::Chevron {
            x: x + CARD_PAD,
            y: y + (head - size) / 2,
            size,
            closed,
        });
        let copy = Rect::new(x + w - em * 5 - 6, y + 4, em * 5, head - 8);
        let left = x + CARD_PAD + size + 8;
        let mut label = title.to_string();
        if closed {
            let lines = self.doc.text[seg.range.clone()].lines().count();
            let s = if lines == 1 { "" } else { "s" };
            label.push_str(&format!("  ·  {lines} line{s}"));
        }
        let room = (copy.x - left - 6).max(0);
        self.out
            .decos
            .push(Deco::Label(label, Rect::new(left, y, room, head)));
        self.out.decos.push(Deco::Copy(copy));
        self.out
            .areas
            .push((copy, Spot::CopyCode(self.index, number)));
        self.out
            .areas
            .push((Rect::new(x, y, w, head), Spot::FoldCode(self.index, number)));
        let mut end = y + head;
        if !closed {
            end = self.code_lines(seg, x, end + 9, w) + 9;
        }
        self.out.decos[card] = Deco::Card(Rect::new(x, y, w, end - y));
        end
    }

    fn table(&mut self, rows: &[Vec<Range<usize>>], x: i32, y: i32, w: i32, lead: i32) -> i32 {
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return y;
        }
        let limit = (self.em() * 9) as f32;
        let mut wish = vec![0f32; columns];
        let mut least = vec![24f32; columns];
        for (n, cell) in rows.iter().flat_map(|r| r.iter().enumerate()) {
            wish[n] = wish[n].max(self.text_width(cell.clone()) + 1.);
            let mut at = cell.start;
            while at < cell.end {
                let (word, end) = next_word(&self.doc.text[at..cell.end]);
                let ww = self.text_width(at..at + word) + 1.;
                least[n] = least[n].max(ww.min(limit));
                at += end;
            }
        }
        let room = (w - 2 * CELL_X * columns as i32) as f32;
        let (all, floor): (f32, f32) = (wish.iter().sum(), least.iter().sum());
        let widths: Vec<i32> = (0..columns)
            .map(|n| {
                let v = if all <= room {
                    wish[n]
                } else if floor < room {
                    least[n] + (wish[n] - least[n]).max(0.) * (room - floor) / (all - floor).max(1.)
                } else {
                    least[n] * room / floor
                };
                (v.ceil() as i32).max(8)
            })
            .collect();
        let total = (widths.iter().sum::<i32>() + 2 * CELL_X * columns as i32).min(w);
        let card = self.out.decos.len();
        self.out.decos.push(Deco::Card(Rect::default()));
        let mut top = y;
        for (n, row) in rows.iter().enumerate() {
            let mut bottom = top;
            let mut left = x + CELL_X;
            let decos = self.out.decos.len();
            for (cell, cw) in row.iter().zip(&widths) {
                let flow = Flow {
                    x: left,
                    y: top + CELL_Y,
                    w: *cw,
                    lead,
                };
                bottom = bottom.max(self.flow(cell.clone(), flow) + CELL_Y);
                left += cw + 2 * CELL_X;
            }
            if n == 0 {
                let r = Rect::new(x, top, total, bottom - top);
                self.out
                    .decos
                    .insert(decos, Deco::CardHead(r, rows.len() > 1));
            } else if n + 1 < rows.len() {
                self.out
                    .decos
                    .push(Deco::Rule(Rect::new(x + 1, bottom, total - 2, 1)));
            }
            top = bottom;
        }
        self.out.decos[card] = Deco::Card(Rect::new(x, y, total, top - y));
        top
    }

    fn images(&mut self, paths: &[String], x: i32, y: i32, w: i32) -> i32 {
        let (mut left, mut top, mut bottom) = (x, y, y);
        for path in paths {
            let (iw, ih) = match (self.picture)(path) {
                Some((iw, ih)) => {
                    let (iw, ih) = fit(iw, ih, IMAGE_W.min(w), IMAGE_H);
                    // A tiny picture still needs something to click.
                    (iw.max(32), ih.max(32))
                }
                None => ((self.em() * 14).min(w), self.em() + 18),
            };
            if left > x && left + iw > x + w {
                (left, top) = (x, bottom + 8);
            }
            let r = Rect::new(left, top, iw, ih);
            self.out.decos.push(Deco::Image(path.clone(), r));
            self.out.areas.push((r, Spot::Link(path.clone())));
            left += iw + 8;
            bottom = bottom.max(top + ih);
        }
        bottom
    }
}

/// Bytes of the first word of `text`, without and with the space after it.
fn next_word(text: &str) -> (usize, usize) {
    let mut word = 0;
    for (i, c) in text.char_indices() {
        if c == ' ' {
            word = i;
            let spaces = text[i..].len() - text[i..].trim_start_matches(' ').len();
            return (word, i + spaces);
        }
        if c == '\t' || (i > 0 && breaks_anywhere(c)) {
            return (i, i);
        }
        word = i + c.len_utf8();
        if breaks_anywhere(c) {
            // Closing punctuation stays with the character before it.
            let next = text[word..].chars().next();
            if !next.is_some_and(|c| "、。，．！？）」』】：；,.!?)".contains(c)) {
                break;
            }
            word += next.map_or(0, char::len_utf8);
            break;
        }
    }
    let spaces = text[word..].len() - text[word..].trim_start_matches(' ').len();
    (word, word + spaces)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Every character is 10 wide and every line 10 high.
    pub fn faces() -> Vec<Face> {
        let face = Face {
            font: Font::Times,
            size: 10,
            color: Color::Black,
            fill: None,
            strike: false,
            ascent: 8,
            height: 10,
        };
        vec![face; 62]
    }

    fn lay(doc: &Doc, width: i32, bubble: bool) -> Laid {
        let l = Layouter {
            faces: &faces(),
            width: &mut |s, _| s.chars().count() as f32 * 10.,
            picture: &mut |_| Some((560, 200)),
            doc,
            index: 3,
            out: Laid::default(),
        };
        if bubble {
            l.bubble(width)
        } else {
            l.feed(width)
        }
    }

    fn lines<'a>(doc: &'a Doc, laid: &Laid) -> Vec<&'a str> {
        let text = |l: &Line| &doc.text[l.start as usize..l.end as usize];
        laid.lines.iter().map(text).collect()
    }

    fn typed(text: &str) -> Doc {
        let mut d = Doc::new("", &[]);
        d.typed(text);
        d
    }

    #[test]
    fn words_wrap_and_long_ones_are_split() {
        let d = typed("aaa bbb ccccccccccccc 漢字漢字漢字\n\nx");
        let laid = lay(&d, 80, false);
        assert_eq!(
            lines(&d, &laid),
            ["aaa bbb ", "cccccccc", "ccccc 漢字", "漢字漢字", "", "x"]
        );
        assert!(laid.height > 0);
        for l in &laid.lines {
            for r in &laid.runs[l.runs.start as usize..l.runs.end as usize] {
                assert!(r.x + r.w <= 90.);
            }
        }
    }

    #[test]
    fn bubbles_hug_the_right_side() {
        let d = typed("hey");
        let laid = lay(&d, 400, true);
        let Deco::Bubble(r) = laid.decos[0] else {
            panic!("no bubble")
        };
        assert_eq!((r.x + r.w, r.w), (400, 30 + 2 * BUBBLE_X));
        assert_eq!(laid.runs[0].x as i32, r.x + BUBBLE_X);

        let mut d = typed("hey");
        d.images(&["a.png".into()]);
        let laid = lay(&d, 400, true);
        let picture = laid
            .areas
            .iter()
            .find(|a| a.1 == Spot::Link("a.png".into()));
        let r = picture.unwrap().0;
        assert_eq!((r.x + r.w, r.y, r.w, r.h), (400, 0, 280, 100));
    }

    #[test]
    fn code_folds_and_copies() {
        let source = "```rust\nlet a;\nlet b;\n```";
        let mut d = Doc::new("", &[]);
        d.markdown(source);
        let open = lay(&d, 400, false);
        assert_eq!(lines(&d, &open), ["let a;", "let b;"]);
        let spots: Vec<_> = open.areas.iter().map(|a| a.1.clone()).collect();
        // The button lies on the header, so it comes first.
        assert_eq!(spots, [Spot::CopyCode(3, 0), Spot::FoldCode(3, 0)]);

        let mut d = Doc::new("", &[0]);
        d.markdown(source);
        let closed = lay(&d, 400, false);
        assert!(closed.lines.is_empty() && closed.height < open.height);
        assert!(closed
            .decos
            .iter()
            .any(|d| matches!(d, Deco::Label(l, _) if l.ends_with("2 lines"))));
    }

    #[test]
    fn list_markers_share_the_first_line() {
        let mut d = Doc::new("", &[]);
        d.markdown("1. one\n2. `x` two");
        let laid = lay(&d, 400, false);
        assert_eq!(lines(&d, &laid), ["1. one", "2. x two"]);
        let l = &laid.lines[1];
        let runs = &laid.runs[l.runs.start as usize..l.runs.end as usize];
        assert_eq!(&d.text[runs[0].start as usize..runs[0].end as usize], "2. ");
        assert!(runs[0].x < runs[1].x);
    }

    #[test]
    fn tables_fit_the_column() {
        let mut d = Doc::new("", &[]);
        d.markdown(&format!(
            "| a | b |\n|---|---|\n| x | {} |",
            "word ".repeat(30)
        ));
        let laid = lay(&d, 300, false);
        for l in &laid.lines {
            for r in &laid.runs[l.runs.start as usize..l.runs.end as usize] {
                assert!(r.x + r.w <= 300.);
            }
        }
        assert!(laid.lines.len() > 5);
    }

    #[test]
    fn a_tool_call_is_one_card() {
        let mut d = Doc::new("", &[]);
        d.row(&[("Bash", BODY)], false, true);
        d.section("Input", "bash", "ls", "DD");
        d.section("Output", "", "a", "D");
        let laid = lay(&d, 400, false);
        let cards: Vec<_> = laid
            .decos
            .iter()
            .filter_map(|d| match d {
                Deco::Card(r) => Some(*r),
                _ => None,
            })
            .collect();
        assert_eq!(cards, [Rect::new(0, 0, 400, laid.height)]);
        let inset = laid.decos.iter().find_map(|d| match d {
            Deco::Inset(r) => Some(r.y + r.h),
            _ => None,
        });
        assert_eq!(inset, Some(laid.height));
        let spots: Vec<_> = laid.areas.iter().map(|a| a.1.clone()).collect();
        assert_eq!(
            spots,
            [Spot::Fold(3), Spot::CopyCode(3, 0), Spot::CopyCode(3, 1)]
        );
    }

    #[test]
    fn rows_are_cut_to_one_line() {
        let mut d = Doc::new("", &[]);
        d.row(&[(&"long ".repeat(40), BODY)], true, false);
        let laid = lay(&d, 200, false);
        assert_eq!(laid.lines.len(), 1);
        assert!(laid.lines[0].cut.is_some_and(|x| x < 200));
        assert_eq!(laid.areas[0].1, Spot::Fold(3));
    }
}
