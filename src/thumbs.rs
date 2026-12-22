//! Compact inline thumbnail & attachment chip strip above the composer.
//! Decodes each attached image at thumbnail size (44×44) once and caches it.
use crate::{backends::Attachment, paint, preview, theme::Theme, Action, Sender};
use fltk::{
    app,
    draw::*,
    enums::{Align, Event, Font},
    frame::Frame,
    image::{BmpImage, GifImage, JpegImage, PngImage, RgbImage, RgbScaling},
    prelude::*,
};
use std::{cell::RefCell, path::Path, rc::Rc};

const THUMB_SIZE: i32 = 44;
const CHIP_H: i32 = 46;
const GAP: i32 = 6;
const CACHE: usize = 24;

/// A small private copy of an image; the full-size pixels are released.
struct Thumb {
    /// Display size.
    w: i32,
    h: i32,
    /// Size of the pixels kept, twice the display size for sharp HiDPI drawing.
    #[cfg(test)]
    pixels: (i32, i32),
    draw: Box<dyn FnMut(i32, i32)>,
}

fn fit(w: i32, h: i32, max: i32) -> (i32, i32) {
    let (w, h) = (w.max(1) as i64, h.max(1) as i64);
    let long = w.max(h);
    let max = (max as i64).min(long);
    (
        (w * max / long).max(1) as i32,
        (h * max / long).max(1) as i32,
    )
}

fn shrink<I: ImageExt + 'static>(full: I) -> Thumb {
    let (pw, ph) = fit(full.data_w(), full.data_h(), THUMB_SIZE * 2);
    let mut small = full.copy_sized(pw, ph);
    drop(full);
    let (w, h) = fit(pw, ph, THUMB_SIZE);
    small.scale(w, h, false, true);
    Thumb {
        w,
        h,
        #[cfg(test)]
        pixels: (small.data_w(), small.data_h()),
        draw: Box::new(move |x, y| small.draw(x, y, w, h)),
    }
}

/// Uses the format loaders directly: `SharedImage` would share pixels with the preview.
fn load_thumb(path: &Path) -> Result<Thumb, &'static str> {
    let kind = preview::check_image(path).map_err(|e| match e {
        preview::Refused::TooLarge(..) => "Too large",
        preview::Refused::Unreadable => "",
    })?;
    RgbImage::set_scaling_algorithm(RgbScaling::Bilinear);
    match kind {
        preview::Kind::Png => PngImage::load(path).map(shrink),
        preview::Kind::Jpeg => JpegImage::load(path).map(shrink),
        preview::Kind::Gif => GifImage::load(path).map(shrink),
        preview::Kind::Bmp => BmpImage::load(path).map(shrink),
    }
    .map_err(|_| "")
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
                    if rx >= item.x && rx < item.x + item.w && (2..2 + CHIP_H).contains(&ry) {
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
                    let entry = s.cache.get_mut(&item.path);
                    if let Some(Ok(thumb)) = entry {
                        (thumb.draw)(
                            x + (THUMB_SIZE - thumb.w) / 2 + 1,
                            y + (CHIP_H - thumb.h) / 2,
                        );
                    } else {
                        let why = match entry {
                            Some(Err(why)) if !why.is_empty() => *why,
                            _ => &item.name,
                        };
                        set_font(Font::Helvetica, theme.size - 2);
                        paint::label(
                            &paint::truncate(why, item.w - 8),
                            x + 4,
                            y,
                            item.w - 8,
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
            if is_image {
                s.cache
                    .add(&a.path, atts, || load_thumb(Path::new(&a.path)));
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
    fn keeps_only_small_pixels() {
        let path = std::env::temp_dir().join(format!("fc-thumb-{}.bmp", std::process::id()));
        std::fs::write(&path, bmp(600, 300)).unwrap();
        let thumb = load_thumb(&path).unwrap();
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
