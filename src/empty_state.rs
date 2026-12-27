//! What a view shows in place of its contents while it has none: an icon, a title, a sentence and up to two buttons.
use crate::{icons, paint, theme::Theme};
use fltk::{
    button::Button,
    draw,
    enums::{Align, Font, FrameType},
    frame::Frame,
    prelude::*,
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    /// One of [`crate::icons`].
    pub icon: &'static str,
    pub title: &'static str,
    pub body: String,
    /// Labels of the buttons. An empty one has no button.
    pub primary: &'static str,
    pub secondary: &'static str,
}

/// Belongs to the group that is open when it is made.
pub struct EmptyState {
    art: Frame,
    pub primary: Button,
    pub secondary: Button,
    content: Rc<RefCell<Content>>,
    theme: Option<Theme>,
}

const PAD: i32 = 12;
const GAP: i32 = 8;
const ICON: i32 = 30;
/// Longer lines are hard to read.
const MAX_TEXT_W: i32 = 360;

/// Height of `text` wrapped at `w` in the font of the sentence.
fn body_height(text: &str, w: i32, t: &Theme) -> i32 {
    if text.is_empty() {
        return 0;
    }
    draw::set_font(Font::Helvetica, paint::control_size(t));
    draw::wrap_measure(text, w, false).1 + 4
}

/// Where the parts go, from the top of the whole block.
fn stack(body_h: i32, title_h: i32, buttons_h: i32) -> (i32, i32, i32, i32) {
    let title = ICON + GAP;
    let body = title + title_h + 2;
    let buttons = body + body_h + if buttons_h > 0 { GAP + 4 } else { 0 };
    (title, body, buttons, buttons + buttons_h)
}

impl EmptyState {
    pub fn new() -> Self {
        let mut s = Self {
            art: Frame::default(),
            primary: Button::default(),
            secondary: Button::default(),
            content: Default::default(),
            theme: None,
        };
        s.art.set_frame(FrameType::NoBox);
        s.hide();
        s
    }

    /// `back` is the colour that the view lies on.
    pub fn apply_theme(&mut self, t: &Theme, back: &'static str) {
        self.theme = Some(t.clone());
        paint::button(&mut self.primary, t, true);
        paint::button(&mut self.secondary, t, false);
        let (content, t) = (self.content.clone(), t.clone());
        self.art.draw(move |f| {
            let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
            draw::draw_rect_fill(x, y, w, h, t.color(back));
            let c = content.borrow();
            let text_w = (w - 2 * PAD).clamp(20, MAX_TEXT_W);
            let left = x + (w - text_w) / 2;
            let title_h = t.size + 9;
            let body_h = body_height(&c.body, text_w, &t);
            let has_button = !(c.primary.is_empty() && c.secondary.is_empty());
            let buttons = if has_button { paint::row_height(&t) } else { 0 };
            let (title, body, _, total) = stack(body_h, title_h, buttons);
            let top = y + top_margin(h, total);
            draw::push_clip(x, y, w, h);
            icons::draw(c.icon, x + (w - ICON) / 2, top, ICON, t.color("dim"));
            draw::set_font(Font::HelveticaBold, t.size.max(13));
            paint::label(
                &paint::truncate(c.title, text_w),
                left,
                top + title,
                text_w,
                title_h,
                t.color("heading"),
                Align::Center,
            );
            draw::set_font(Font::Helvetica, paint::control_size(&t));
            paint::label(
                &c.body,
                left,
                top + body,
                text_w,
                body_h,
                t.color("dim"),
                Align::Top | Align::Wrap,
            );
            draw::pop_clip();
        });
    }

    /// True if this differs from what it showed. Call [`Self::place`] then.
    pub fn set(&mut self, content: Content) -> bool {
        if *self.content.borrow() == content {
            return false;
        }
        self.primary.set_label(content.primary);
        self.secondary.set_label(content.secondary);
        *self.content.borrow_mut() = content;
        true
    }

    pub fn hide(&mut self) {
        self.art.hide();
        self.primary.hide();
        self.secondary.hide();
    }

    /// Shows it in this rectangle, a little above the middle.
    pub fn place(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let Some(t) = &self.theme else { return };
        self.art.resize(x, y, w, h);
        self.art.show();
        self.art.redraw();
        let c = self.content.borrow();
        let row = paint::row_height(t);
        let mut shown: Vec<(&mut Button, i32)> = Vec::new();
        for (b, label, primary) in [
            (&mut self.primary, c.primary, true),
            (&mut self.secondary, c.secondary, false),
        ] {
            if label.is_empty() {
                b.hide();
            } else {
                shown.push((b, paint::button_width(label, t, primary, 90)));
            }
        }
        let text_w = (w - 2 * PAD).clamp(20, MAX_TEXT_W);
        let all: i32 =
            shown.iter().map(|b| b.1).sum::<i32>() + GAP * (shown.len() as i32 - 1).max(0);
        let below = all > w - 2 * PAD;
        let buttons_h = match shown.len() as i32 {
            0 => 0,
            n if below => n * row + (n - 1) * GAP,
            _ => row,
        };
        let body_h = body_height(&c.body, text_w, t);
        let (_, _, at, total) = stack(body_h, t.size + 9, buttons_h);
        // The drawing centers a block with one row of buttons; a second row only hangs below it.
        let total = total - (buttons_h - row).max(0);
        let mut by = y + top_margin(h, total) + at;
        let mut bx = x + (w - all) / 2;
        for (b, bw) in shown {
            if below {
                let bw = bw.min(w - 2 * PAD);
                b.resize(x + (w - bw) / 2, by, bw, row);
                by += row + GAP;
            } else {
                b.resize(bx, by, bw, row);
                bx += bw + GAP;
            }
            b.show();
        }
    }
}

fn top_margin(h: i32, total: i32) -> i32 {
    ((h - total) * 2 / 5).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_follow_each_other() {
        let (title, body, buttons, total) = stack(40, 22, 24);
        assert!(ICON < title && title + 22 <= body && body + 40 < buttons);
        assert_eq!(buttons + 24, total);
        let (_, body, buttons, total) = stack(40, 22, 0);
        assert_eq!((buttons, total), (body + 40, body + 40));
        assert_eq!(top_margin(50, 100), 0);
    }
}
