//! The attachments at the top of the message box: pictures as tiles, other files as an icon and a
//! name. Decodes each picture at tile size once and caches it.
use crate::{
    backends::Attachment,
    chat_layout::fit,
    file_icons::{self, FileKind},
    icons, paint, preview,
    theme::{mix, Theme},
    Action, Sender,
};
use fltk::{
    app,
    draw::*,
    enums::{Align, Event, Font},
    frame::Frame,
    image::{BmpImage, GifImage, JpegImage, PngImage, RgbImage, RgbScaling},
    prelude::*,
};
use std::{cell::RefCell, path::Path, rc::Rc};

/// Height of a tile.
pub const TILE_H: i32 = 58;
const TILE_W: i32 = 84;
const GAP: i32 = 8;
/// The button that removes a tile, in its corner.
const CLOSE: i32 = 16;
const CACHE: usize = 24;

/// A small private copy of an image; the full-size pixels are released.
pub struct Thumb {
    /// Display size.
    pub w: i32,
    pub h: i32,
    /// Size of the pixels kept, twice the display size for sharp HiDPI drawing.
    #[cfg(test)]
    pixels: (i32, i32),
    pub draw: Box<dyn FnMut(i32, i32)>,
}

fn shrink<I: ImageExt + 'static>(full: I, max_w: i32, max_h: i32) -> Thumb {
    let (fw, fh) = (full.data_w(), full.data_h());
    let (pw, ph) = fit(fw, fh, max_w * 2, max_h * 2);
    let mut small = full.copy_sized(pw, ph);
    drop(full);
    let (w, h) = fit(fw, fh, max_w, max_h);
    small.scale(w, h, false, true);
    Thumb {
        w,
        h,
        #[cfg(test)]
        pixels: (small.data_w(), small.data_h()),
        draw: Box::new(move |x, y| small.draw(x, y, w, h)),
    }
}

/// Decodes a picture to fit in `w` by `h`.
/// Uses the format loaders directly: `SharedImage` would share pixels with the preview.
pub fn load_thumb(path: &Path, w: i32, h: i32) -> Result<Thumb, &'static str> {
    let kind = preview::check_image(path).map_err(|e| match e {
        preview::Refused::TooLarge(..) => "Too large",
        preview::Refused::Unreadable => "",
    })?;
    RgbImage::set_scaling_algorithm(RgbScaling::Bilinear);
    match kind {
        preview::Kind::Png => PngImage::load(path).map(|i| shrink(i, w, h)),
        preview::Kind::Jpeg => JpegImage::load(path).map(|i| shrink(i, w, h)),
        preview::Kind::Gif => GifImage::load(path).map(|i| shrink(i, w, h)),
        preview::Kind::Bmp => BmpImage::load(path).map(|i| shrink(i, w, h)),
    }
    .map_err(|_| "")
}

/// A picture that covers a tile, or nearly so where it is very long.
fn load_tile(path: &Path) -> Result<Thumb, &'static str> {
    let (w, h) = preview::image_size(path).unwrap_or((TILE_W, TILE_H));
    let (w, h) = cover(w, h);
    load_thumb(path, w, h)
}

fn cover(w: i32, h: i32) -> (i32, i32) {
    let scale = (TILE_W as f64 / w as f64).max(TILE_H as f64 / h as f64);
    let side = |v: i32, max: i32| ((v as f64 * scale).ceil() as i32).min(max);
    (side(w, TILE_W * 8), side(h, TILE_H * 8))
}

/// Holds up to `CACHE` thumbnails (and failures), dropping the oldest unused one.
struct Cache<T>(Vec<(String, T)>);

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Cache<T> {
    fn get_mut(&mut self, key: &str) -> Option<&mut T> {
        self.0.iter_mut().find(|e| e.0 == key).map(|e| &mut e.1)
    }

    fn add(&mut self, key: &str, in_use: &[Attachment], load: impl FnOnce() -> T) {
        if self.0.iter().any(|e| e.0 == key) {
            return;
        }
        if self.0.len() >= CACHE {
            // When every entry is attached, the rest show their names instead.
            let Some(old) = self
                .0
                .iter()
                .position(|e| !in_use.iter().any(|a| a.path == e.0))
            else {
                return;
            };
            self.0.remove(old);
        }
        self.0.push((key.into(), load()));
    }
}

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
    cache: Cache<Result<Thumb, &'static str>>,
    /// How far the tiles are scrolled to the left, when they do not all fit.
    offset: i32,
}

impl State {
    /// The tile at a point of the strip, and whether it is on the button that removes it.
    fn at(&self, x: i32, y: i32) -> Option<(usize, bool)> {
        let x = x + self.offset;
        let i = self
            .items
            .iter()
            .position(|t| (t.x..t.x + t.w).contains(&x))?;
        let edge = self.items[i].x + self.items[i].w;
        (0..TILE_H)
            .contains(&y)
            .then_some((i, x >= edge - CLOSE - 6 && y < CLOSE + 6))
    }

    fn scroll(&mut self, by: i32, room: i32) {
        let end = self.items.last().map_or(0, |t| t.x + t.w);
        self.offset = (self.offset + by).clamp(0, (end - room).max(0));
    }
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
        let mut pushed = None;
        frame.handle(move |f, ev| {
            let (mx, my) = app::event_coords();
            let mut s = click_state.borrow_mut();
            let at = s.at(mx - f.x(), my - f.y());
            match ev {
                Event::Push if app::event_button() == 1 => {
                    pushed = at;
                    at.is_some()
                }
                Event::Released if pushed.is_some() => {
                    if pushed.take() == at {
                        match at {
                            Some((i, true)) => tx.send(Action::RemoveAttachment(i)),
                            Some((i, false)) => tx.send(Action::PreviewAttachment(i)),
                            None => {}
                        }
                    }
                    true
                }
                Event::Drag => pushed.is_some(),
                Event::MouseWheel => {
                    let by = app::event_dy_value() + app::event_dx_value();
                    s.scroll(by * 30, f.w());
                    f.redraw();
                    true
                }
                _ => false,
            }
        });
        frame.hide();
        Self { frame, state }
    }

    pub fn style(&mut self, t: &Theme) {
        let state = self.state.clone();
        let theme = t.clone();
        self.frame.draw(move |f| {
            let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
            let back = theme.color("field");
            let (text, line) = (theme.color("text"), theme.color("outline"));
            push_clip(fx, fy, fw, fh);
            draw_rect_fill(fx, fy, fw, fh, back);
            let mut s = state.borrow_mut();
            s.scroll(0, fw);
            let offset = s.offset;
            for item in &s.items.clone() {
                let (x, y, w) = (fx + item.x - offset, fy, item.w);
                let r = theme.radius + 2;
                let fill = mix(text, back, 0.06);
                paint::surface(x, y, w, TILE_H, fill, line, r);
                let entry = s.cache.get_mut(&item.path).filter(|_| item.is_image);
                if let Some(Ok(thumb)) = entry {
                    push_clip(x, y, w, TILE_H);
                    (thumb.draw)(x + (w - thumb.w) / 2, y + (TILE_H - thumb.h) / 2);
                    pop_clip();
                    paint::round_corners(x, y, w, TILE_H, r, back);
                    set_draw_color(line);
                    draw_rounded_rect(x, y, w, TILE_H, r);
                } else {
                    let kind = FileKind::of(&item.name);
                    let color = theme.color(kind.theme_key());
                    file_icons::draw(kind, x + 11, y + (TILE_H - 22) / 2, 22, color);
                    let what = match entry {
                        Some(Err(why)) if !why.is_empty() => why,
                        _ if item.is_image => "Image",
                        _ => "File",
                    };
                    let (left, room) = (x + 42, w - 42 - CLOSE - 8);
                    set_font(Font::Helvetica, paint::control_size(&theme));
                    let name = paint::truncate(&item.name, room);
                    let middle = y + TILE_H / 2;
                    paint::label(&name, left, middle - 18, room, 18, text, Align::Left);
                    set_font(Font::Helvetica, paint::hint_size(&theme));
                    let dim = theme.color("dim");
                    paint::label(what, left, middle, room, 17, dim, Align::Left);
                }
                let (cx, cy) = (x + w - CLOSE - 4, y + 4);
                set_draw_color(theme.color("menu"));
                draw_pie(cx, cy, CLOSE, CLOSE, 0., 360.);
                icons::draw(
                    icons::CLOSE,
                    cx + 3,
                    cy + 3,
                    CLOSE - 6,
                    theme.color("menu_fg"),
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
            if is_image {
                s.cache.add(&a.path, atts, || load_tile(Path::new(&a.path)));
            }
            let shown = is_image && matches!(s.cache.get_mut(&a.path), Some(Ok(_)));
            let w = if shown { TILE_W } else { 190 };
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
            s.cache.0.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp(w: i32, h: i32) -> Vec<u8> {
        let row = (w as usize * 3).next_multiple_of(4);
        let size = 54 + row * h as usize;
        let mut b = vec![0x55; size];
        b[..54].fill(0);
        b[..2].copy_from_slice(b"BM");
        b[2..6].copy_from_slice(&(size as u32).to_le_bytes());
        b[10] = 54;
        b[14] = 40;
        b[18..22].copy_from_slice(&w.to_le_bytes());
        b[22..26].copy_from_slice(&h.to_le_bytes());
        b[26] = 1;
        b[28] = 24;
        b
    }

    #[test]
    fn pictures_cover_their_tile() {
        assert_eq!(cover(840, 580), (TILE_W, TILE_H));
        assert_eq!(cover(1160, 580), (2 * TILE_H, TILE_H));
        assert_eq!(cover(10, 5000), (TILE_W, TILE_H * 8));
    }

    #[test]
    fn keeps_only_small_pixels() {
        let path = std::env::temp_dir().join(format!("fc-thumb-{}.bmp", std::process::id()));
        std::fs::write(&path, bmp(600, 300)).unwrap();
        let thumb = load_thumb(&path, 44, 44).unwrap();
        assert_eq!((thumb.w, thumb.h), (44, 22));
        assert_eq!(thumb.pixels, (88, 44));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn evicts_one_unused_entry_at_a_time() {
        let att = |path: &str| Attachment {
            path: path.into(),
            name: path.into(),
            mime: "image/png".into(),
        };
        let mut cache = Cache::default();
        for i in 0..CACHE {
            cache.add(&i.to_string(), &[], || i);
        }
        cache.add("new", &[att("0")], || 99);
        assert_eq!(cache.0.len(), CACHE);
        assert!(cache.get_mut("0").is_some() && cache.get_mut("new").is_some());
        assert!(cache.get_mut("1").is_none() && cache.get_mut("2").is_some());
        let all: Vec<_> = cache.0.iter().map(|e| att(&e.0)).collect();
        cache.add("extra", &all, || 1);
        assert!(cache.get_mut("extra").is_none());
    }
}
