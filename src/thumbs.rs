//! Compact inline thumbnail & attachment chip strip above the composer.
//! Decodes each attached image at thumbnail size (44×44) once and caches it.
use crate::{backends::Attachment, paint, theme::Theme, Action, Sender};
use fltk::{
    app,
    draw::*,
    enums::{Align, Event, Font},
    frame::Frame,
    image::SharedImage,
    prelude::*,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

const THUMB_SIZE: i32 = 44;
const CHIP_H: i32 = 46;
const GAP: i32 = 6;

#[derive(Clone)]
struct Item {
    path: String,
    name: String,
    is_image: bool,
    x: i32,
    w: i32,
}

#[derive(Default)]
struct State {
    items: Vec<Item>,
    cache: HashMap<String, SharedImage>,
}

pub struct ThumbStrip {
    pub frame: Frame,
    state: Rc<RefCell<State>>,
}

impl ThumbStrip {
    pub fn new(tx: Sender) -> Self {
        let mut frame = Frame::default();
        let state = Rc::new(RefCell::new(State::default()));
        let click_state = state.clone();
        frame.handle(move |f, ev| {
            if ev == Event::Released && app::event_button() == 1 {
                let (mx, my) = app::event_coords();
                let rx = mx - f.x();
                let ry = my - f.y();
                let s = click_state.borrow();
                for (i, item) in s.items.iter().enumerate() {
                    if rx >= item.x && rx < item.x + item.w && ry >= 2 && ry < 2 + CHIP_H {
                        // Top-right 16×16 corner removes the attachment.
                        if rx >= item.x + item.w - 18 && ry <= 18 {
                            tx.send(Action::RemoveAttachment(i));
                        } else {
                            tx.send(Action::PreviewAttachment(i));
                        }
                        return true;
                    }
                }
            }
            false
        });
        frame.hide();
        Self { frame, state }
    }

    pub fn style(&mut self, t: &Theme) {
        let state = self.state.clone();
        let theme = t.clone();
        self.frame.draw(move |f| {
            let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
            push_clip(fx, fy, fw, fh);
            draw_rect_fill(fx, fy, fw, fh, theme.color("bg"));
            let mut s = state.borrow_mut();
            let items = s.items.clone();
            for item in &items {
                let x = fx + item.x;
                let y = fy + 2;
                paint::surface(
                    x,
                    y,
                    item.w,
                    CHIP_H,
                    theme.color("panel"),
                    theme.color("outline"),
                    theme.radius,
                );
                if item.is_image {
                    if let Some(img) = s.cache.get_mut(&item.path) {
                        let iw = img.w().min(THUMB_SIZE);
                        let ih = img.h().min(THUMB_SIZE);
                        img.draw(x + (THUMB_SIZE - iw) / 2 + 1, y + (CHIP_H - ih) / 2, iw, ih);
                    } else {
                        set_font(Font::Helvetica, theme.size - 2);
                        paint::label(
                            &paint::truncate(&item.name, item.w - 22),
                            x + 6,
                            y,
                            item.w - 22,
                            CHIP_H,
                            theme.color("dim"),
                            Align::Left,
                        );
                    }
                } else {
                    set_font(Font::Helvetica, theme.size - 2);
                    paint::label(
                        &paint::truncate(&item.name, item.w - 24),
                        x + 8,
                        y,
                        item.w - 24,
                        CHIP_H,
                        theme.color("text"),
                        Align::Left,
                    );
                }
                // Close button (×) in top-right corner
                set_font(Font::HelveticaBold, theme.size - 2);
                paint::label(
                    "×",
                    x + item.w - 16,
                    y + 2,
                    14,
                    14,
                    theme.color("dim"),
                    Align::Center,
                );
            }
            pop_clip();
        });
    }

    pub fn update(&mut self, atts: &[Attachment]) {
        let mut s = self.state.borrow_mut();
        s.items.clear();
        let mut x = 0;
        for a in atts {
            let is_image = matches!(
                a.mime.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
            );
            if is_image && !s.cache.contains_key(&a.path) {
                if s.cache.len() >= 24 {
                    s.cache.clear();
                }
                if let Ok(mut img) = SharedImage::load(&a.path) {
                    img.scale(THUMB_SIZE, THUMB_SIZE, true, true);
                    s.cache.insert(a.path.clone(), img);
                }
            }
            let w = if is_image {
                THUMB_SIZE + 18
            } else {
                (a.name.len() as i32 * 7 + 30).clamp(72, 180)
            };
            s.items.push(Item {
                path: a.path.clone(),
                name: a.name.clone(),
                is_image,
                x,
                w,
            });
            x += w + GAP;
        }
        // Evict cached thumbnails no longer attached to keep memory low.
        if atts.is_empty() {
            s.cache.clear();
        }
    }
}
