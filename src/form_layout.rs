//! Places the rows of a long form in a scroll, again whenever the scroll changes size.
//!
//! FLTK only moves the children of a scroll when it is resized; it never makes them wider or narrower. A form here
//! is one column, or two once there is room for both.

use crate::model_picker::ModelField;
use crate::{paint, theme::Theme};
use fltk::{draw, enums::Font, frame::Frame, group::Scroll, prelude::*, widget::Widget};

const PAD: i32 = 14;
const GAP: i32 = 8;
/// Between two columns.
const GUTTER: i32 = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    Fixed(i32),
    /// Shares what is left, but is never narrower than this.
    Fill(i32),
}

enum Part {
    Plain(Widget),
    Model(ModelField),
    /// One below the other.
    Stack(Vec<Widget>),
}

pub struct Cell {
    part: Part,
    width: Width,
}

impl Cell {
    pub fn new<W: WidgetExt>(w: &W, width: Width) -> Self {
        Self {
            part: Part::Plain(w.as_base_widget()),
            width,
        }
    }

    pub fn model(w: &ModelField, min: i32) -> Self {
        Self {
            part: Part::Model(w.clone()),
            width: Width::Fill(min),
        }
    }

    pub fn stack<W: WidgetExt>(all: &[&W], width: i32) -> Self {
        Self {
            part: Part::Stack(all.iter().map(|w| w.as_base_widget()).collect()),
            width: Width::Fixed(width),
        }
    }

    fn place(&mut self, x: i32, y: i32, w: i32, h: i32) {
        match &mut self.part {
            Part::Plain(p) => p.resize(x, y, w, h),
            Part::Model(m) => m.resize(x, y, w, h),
            Part::Stack(all) => {
                let n = all.len().max(1) as i32;
                let each = (h - (n - 1) * 4) / n;
                for (i, p) in all.iter_mut().enumerate() {
                    p.resize(x, y + i as i32 * (each + 4), w, each);
                }
            }
        }
    }

    fn show(&mut self, on: bool) {
        let set = |w: &mut Widget| if on { w.show() } else { w.hide() };
        match &mut self.part {
            Part::Plain(p) => set(p),
            Part::Model(m) if on => m.show(),
            Part::Model(m) => m.hide(),
            Part::Stack(all) => all.iter_mut().for_each(set),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Height {
    Fixed(i32),
    /// As many lines as the text of the first cell needs.
    Text,
    /// At least this; takes the height that is left over in its column.
    Rest(i32),
}

struct Row<K> {
    key: Option<K>,
    caption: Option<Widget>,
    /// Where the cells start.
    indent: i32,
    cells: Vec<Cell>,
    height: Height,
    above: i32,
    hidden: bool,
}

/// `K` names the rows that are changed later.
pub struct Form<K> {
    scroll: Scroll,
    /// As high as all rows with the space around them, which the scroll would leave out: it measures its children.
    extent: Frame,
    /// Sections in the order of a single column; `true` for those in the second of two.
    sections: Vec<(bool, Vec<Row<K>>)>,
    caption_w: i32,
    row_h: i32,
    hint_size: i32,
    line_h: i32,
}

impl<K: PartialEq + Copy> Form<K> {
    /// Call this while the scroll is the current group.
    pub fn new(scroll: &Scroll, caption_w: i32, theme: &Theme) -> Self {
        Self {
            scroll: scroll.clone(),
            extent: Frame::new(scroll.x(), scroll.y(), 1, 1, None),
            sections: Vec::new(),
            caption_w,
            row_h: paint::row_height(theme),
            hint_size: paint::hint_size(theme),
            line_h: theme.size + 8,
        }
    }

    pub fn section(&mut self, second_column: bool) {
        self.sections.push((second_column, Vec::new()));
    }

    fn push(&mut self, row: Row<K>) -> &mut Self {
        if self.sections.is_empty() {
            self.section(false);
        }
        if let Some((_, rows)) = self.sections.last_mut() {
            rows.push(row);
        }
        self
    }

    fn row(caption: Option<Widget>, indent: i32, cells: Vec<Cell>, height: Height) -> Row<K> {
        Row {
            key: None,
            caption,
            indent,
            cells,
            height,
            above: GAP,
            hidden: false,
        }
    }

    /// A caption and what belongs to it.
    pub fn field<W: WidgetExt>(&mut self, caption: &W, cells: Vec<Cell>) -> &mut Self {
        let row = Self::row(
            Some(caption.as_base_widget()),
            self.caption_w,
            cells,
            Height::Fixed(self.row_h),
        );
        self.push(row)
    }

    /// Over the whole width, or from `indent` on.
    pub fn line(&mut self, indent: i32, cells: Vec<Cell>) -> &mut Self {
        let row = Self::row(None, indent, cells, Height::Fixed(self.row_h));
        self.push(row)
    }

    pub fn heading(&mut self, cells: Vec<Cell>) -> &mut Self {
        self.line(0, cells);
        self.last(|r| r.above = PAD + 4);
        self
    }

    pub fn hint<W: WidgetExt>(&mut self, hint: &W, under_fields: bool) -> &mut Self {
        let indent = if under_fields { self.caption_w } else { 0 };
        let cells = vec![Cell::new(hint, Width::Fill(100))];
        self.push(Self::row(None, indent, cells, Height::Text));
        self.last(|r| r.above = 4);
        self
    }

    fn last(&mut self, change: impl FnOnce(&mut Row<K>)) {
        if let Some(r) = self
            .sections
            .last_mut()
            .and_then(|(_, rows)| rows.last_mut())
        {
            change(r);
        }
    }

    pub fn tall(&mut self, h: i32) -> &mut Self {
        self.last(|r| r.height = Height::Fixed(h));
        self
    }

    pub fn takes_rest(&mut self, min: i32) -> &mut Self {
        self.last(|r| r.height = Height::Rest(min));
        self
    }

    pub fn key(&mut self, key: K) -> &mut Self {
        self.last(|r| r.key = Some(key));
        self
    }

    fn keyed(&mut self, key: K) -> impl Iterator<Item = &mut Row<K>> {
        self.sections
            .iter_mut()
            .flat_map(|(_, rows)| rows)
            .filter(move |r| r.key == Some(key))
    }

    pub fn set_visible(&mut self, key: K, on: bool) {
        for r in self.keyed(key) {
            r.hidden = !on;
            if let Some(c) = &mut r.caption {
                if on {
                    c.show();
                } else {
                    c.hide();
                }
            }
            r.cells.iter_mut().for_each(|c| c.show(on));
        }
    }

    pub fn set_height(&mut self, key: K, h: i32) {
        self.keyed(key).for_each(|r| r.height = Height::Fixed(h));
    }

    /// The narrowest column that cuts nothing off.
    fn min_column(&self) -> i32 {
        self.sections
            .iter()
            .flat_map(|(_, rows)| rows)
            .map(|r| {
                let cells: i32 = r
                    .cells
                    .iter()
                    .map(|c| match c.width {
                        Width::Fixed(w) | Width::Fill(w) => w,
                    })
                    .sum();
                r.indent + cells + (r.cells.len() as i32 - 1).max(0) * GAP
            })
            .max()
            .unwrap_or(0)
    }

    fn around(&self) -> i32 {
        2 * PAD
            + self
                .scroll
                .scrollbar_size()
                .max(self.scroll.scrollbar().w())
    }

    /// The narrowest scroll that cuts nothing off.
    pub fn min_width(&self) -> i32 {
        self.min_column() + self.around()
    }

    /// Puts every row where it belongs for the scroll's present size, and keeps the place it is scrolled to.
    pub fn place(&mut self) {
        let min = self.min_column();
        let room = self.scroll.w() - self.around();
        let two = room >= 2 * min + GUTTER;
        let col_w = if two {
            (room - GUTTER) / 2
        } else {
            room.max(min)
        };
        let heights: Vec<Vec<i32>> = self
            .sections
            .iter()
            .map(|(_, rows)| rows.iter().map(|r| self.height_of(r, col_w)).collect())
            .collect();

        // The whole height of each column, for the rows that take what is left.
        let mut used = [0; 2];
        for ((second, rows), heights) in self.sections.iter().zip(&heights) {
            for (r, h) in rows.iter().zip(heights).filter(|(r, _)| !r.hidden) {
                used[usize::from(two && *second)] += r.above + h;
            }
        }
        let edge = self.scroll.frame().dy();
        let view = self.scroll.h() - 2 * edge - PAD;
        let total = used[0].max(used[1]);
        let scrolled = self.scroll.yposition().min((total - view).max(0)).max(0);
        self.scroll.scroll_to(0, scrolled);

        let left = self.scroll.x() + PAD;
        let top = self.scroll.y() + edge - scrolled;
        self.extent.resize(left, top, 1, total + PAD);
        let mut at = [top; 2];
        for ((second, rows), heights) in self.sections.iter_mut().zip(&heights) {
            let col = usize::from(two && *second);
            let x = left + col as i32 * (col_w + GUTTER);
            for (r, h) in rows.iter_mut().zip(heights).filter(|(r, _)| !r.hidden) {
                let y = at[col] + r.above;
                let h = match r.height {
                    Height::Rest(_) => h + (view - used[col]).max(0),
                    _ => *h,
                };
                if let Some(c) = &mut r.caption {
                    c.resize(x, y, self.caption_w - GAP, self.row_h);
                }
                let widths: Vec<Width> = r.cells.iter().map(|c| c.width).collect();
                let spans = spread(&widths, x + r.indent, col_w - r.indent);
                for (c, (x, w)) in r.cells.iter_mut().zip(spans) {
                    c.place(x, y, w, h);
                }
                at[col] = y + h;
            }
        }
        self.scroll.redraw();
    }

    fn height_of(&self, r: &Row<K>, col_w: i32) -> i32 {
        match r.height {
            Height::Fixed(h) | Height::Rest(h) => h,
            Height::Text => {
                let Some(Part::Plain(w)) = r.cells.first().map(|c| &c.part) else {
                    return self.line_h;
                };
                draw::set_font(Font::Helvetica, self.hint_size);
                // Slightly narrower, since the label is drawn with a small margin.
                let (_, h) = draw::wrap_measure(&w.label(), (col_w - r.indent - 8).max(1), false);
                (h + 4).max(self.line_h)
            }
        }
    }
}

/// Where each cell starts and how wide it is.
fn spread(widths: &[Width], x: i32, room: i32) -> Vec<(i32, i32)> {
    let gaps = (widths.len() as i32 - 1).max(0) * GAP;
    let least: i32 = widths
        .iter()
        .map(|w| match w {
            Width::Fixed(n) | Width::Fill(n) => *n,
        })
        .sum();
    let fills = widths
        .iter()
        .filter(|w| matches!(w, Width::Fill(_)))
        .count() as i32;
    let mut spare = (room - gaps - least).max(0);
    let mut left = fills;
    let mut at = x;
    widths
        .iter()
        .map(|w| {
            let w = match w {
                Width::Fixed(n) => *n,
                Width::Fill(n) => {
                    let share = spare / left;
                    spare -= share;
                    left -= 1;
                    n + share
                }
            };
            let start = at;
            at += w + GAP;
            (start, w)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Width::*, *};

    #[test]
    fn cells_fill_the_row_exactly_and_never_get_too_narrow() {
        for room in [300, 301, 747] {
            let spans = spread(&[Fill(50), Fixed(80), Fill(60)], 10, room);
            assert_eq!(spans[0].0, 10);
            assert_eq!(spans[1].1, 80);
            for pair in spans.windows(2) {
                assert_eq!(pair[0].0 + pair[0].1 + GAP, pair[1].0);
            }
            assert_eq!(spans[2].0 + spans[2].1, 10 + room);
        }
        let tight = spread(&[Fill(50), Fixed(80)], 0, 20);
        assert_eq!(tight, [(0, 50), (58, 80)]);
        assert!(spread(&[], 0, 20).is_empty());
    }
}
