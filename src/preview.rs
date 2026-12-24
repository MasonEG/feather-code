//! Shows an image over the dimmed window when its link or thumbnail is clicked. A click beside it
//! or Escape closes it. Supports zoom, pan, fit (0 / double-click), 100% (1), prev/next (←/→),
//! copy path (c) and open (o).
use crate::{chat_layout::Rect, paint, theme::Theme};
use fltk::{
    app,
    draw::*,
    enums::{Align, Color, ColorDepth, Cursor, Event, Font, Key},
    frame::Frame,
    image::{RgbImage, SharedImage},
    prelude::*,
    surface::ImageSurface,
    window::Window,
};
use std::{
    cell::RefCell,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    rc::Rc,
};

/// Decoding takes about 4 bytes per pixel, so 64 MP is already 256 MB.
pub const MAX_PIXELS: u64 = 64_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Png,
    Jpeg,
    Gif,
    Bmp,
}

/// Reads a few header bytes to learn the format and size without decoding.
fn dimensions(r: &mut (impl Read + Seek)) -> Option<(Kind, u32, u32)> {
    fn bytes<const N: usize>(r: &mut impl Read) -> Option<[u8; N]> {
        let mut b = [0; N];
        r.read_exact(&mut b).ok()?;
        Some(b)
    }
    fn skip(r: &mut impl Seek, n: i64) -> Option<()> {
        r.seek(SeekFrom::Current(n)).ok().map(drop)
    }
    fn le16(r: &mut impl Read) -> Option<u32> {
        bytes::<2>(r).map(|b| u16::from_le_bytes(b) as u32)
    }
    let magic: [u8; 2] = bytes(r)?;
    match magic {
        [0x89, b'P'] => {
            let head: [u8; 22] = bytes(r)?;
            if head[..6] != *b"NG\r\n\x1a\n" || head[10..14] != *b"IHDR" {
                return None;
            }
            let be =
                |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
            Some((Kind::Png, be(14), be(18)))
        }
        [0xff, 0xd8] => {
            // Walk the segments up to the frame header.
            for _ in 0..1024 {
                if bytes::<1>(r)? != [0xff] {
                    return None;
                }
                let mut marker = 0xff;
                for _ in 0..64 {
                    marker = bytes::<1>(r)?[0];
                    if marker != 0xff {
                        break;
                    }
                }
                match marker {
                    0x01 | 0xd0..=0xd8 => continue,
                    0xd9 | 0xda | 0xff => return None,
                    _ => {}
                }
                let len = u16::from_be_bytes(bytes(r)?) as i64;
                if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                    let f: [u8; 5] = bytes(r)?;
                    let h = u16::from_be_bytes([f[1], f[2]]) as u32;
                    let w = u16::from_be_bytes([f[3], f[4]]) as u32;
                    return Some((Kind::Jpeg, w, h));
                }
                skip(r, (len - 2).max(0))?;
            }
            None
        }
        [b'G', b'I'] => {
            let head: [u8; 4] = bytes(r)?;
            if head != *b"F87a" && head != *b"F89a" {
                return None;
            }
            let (mut w, mut h) = (le16(r)?, le16(r)?);
            let [flags, _, _] = bytes(r)?;
            if flags & 0x80 != 0 {
                skip(r, 3 << ((flags & 7) + 1))?;
            }
            // The first frame may be larger than the screen it declares.
            for _ in 0..4096 {
                match bytes::<1>(r)?[0] {
                    0x2c => {
                        skip(r, 4)?;
                        w = w.max(le16(r)?);
                        h = h.max(le16(r)?);
                        return Some((Kind::Gif, w, h));
                    }
                    0x21 => {
                        skip(r, 1)?;
                        let mut ended = false;
                        for _ in 0..4096 {
                            let n = bytes::<1>(r)?[0];
                            if n == 0 {
                                ended = true;
                                break;
                            }
                            skip(r, n as i64)?;
                        }
                        if !ended {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
            None
        }
        [b'B', b'M'] => {
            skip(r, 12)?;
            if u32::from_le_bytes(bytes(r)?) == 12 {
                return Some((Kind::Bmp, le16(r)?, le16(r)?));
            }
            let w = i32::from_le_bytes(bytes(r)?);
            let h = i32::from_le_bytes(bytes(r)?);
            Some((Kind::Bmp, w.unsigned_abs(), h.unsigned_abs()))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    TooLarge(u32, u32),
    Unreadable,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::TooLarge(w, h) => write!(
                f,
                "Image too large to preview: {w} × {h} pixels (limit {} MP). Open it in another app.",
                MAX_PIXELS / 1_000_000
            ),
            Refused::Unreadable => write!(f, "Not a readable PNG, JPEG, GIF or BMP image."),
        }
    }
}

/// Call before handing any file to an image decoder.
pub fn check_image(path: &Path) -> Result<Kind, Refused> {
    // Opening a pipe would block the window.
    if !path.is_file() {
        return Err(Refused::Unreadable);
    }
    let mut file =
        std::io::BufReader::with_capacity(512, File::open(path).map_err(|_| Refused::Unreadable)?);
    match dimensions(&mut file) {
        Some((_, w, h)) if w as u64 * h as u64 > MAX_PIXELS => Err(Refused::TooLarge(w, h)),
        Some((kind, w, h)) if w > 0 && h > 0 => Ok(kind),
        _ => Err(Refused::Unreadable),
    }
}

/// The size of an image that can be shown, from its header.
pub fn image_size(path: &Path) -> Option<(i32, i32)> {
    check_image(path).ok()?;
    let mut file = std::io::BufReader::with_capacity(512, File::open(path).ok()?);
    let (_, w, h) = dimensions(&mut file)?;
    Some((w.try_into().ok()?, h.try_into().ok()?))
}

fn load_checked(path: &Path) -> Result<SharedImage, String> {
    check_image(path).map_err(|e| e.to_string())?;
    SharedImage::load(path).map_err(|e| format!("Cannot preview {}: {e}", path.display()))
}

/// What a click on the overlay hits.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Beside,
    Image,
    Close,
    Previous,
    Next,
}

struct State {
    paths: Vec<PathBuf>,
    index: usize,
    image: SharedImage,
    iw: i32,
    ih: i32,
    zoom: f64,
    fit_mode: bool,
    x: i32,
    y: i32,
}

const BUTTON: i32 = 36;

fn button_at(which: Target, w: i32, h: i32) -> Rect {
    let middle = (h - BUTTON) / 2;
    match which {
        Target::Previous => Rect::new(14, middle, BUTTON, BUTTON),
        Target::Next => Rect::new(w - 14 - BUTTON, middle, BUTTON, BUTTON),
        _ => Rect::new(w - 14 - BUTTON, 14, BUTTON, BUTTON),
    }
}

/// Where an image of `size` lies in a window, moved by `pan`.
fn place(size: (i32, i32), zoom: f64, fit: bool, pan: (i32, i32), w: i32, h: i32) -> Rect {
    let (iw, ih) = (size.0 as f64, size.1 as f64);
    let fit = if fit {
        let (rw, rh) = ((w - 128).max(80) as f64, (h - 120).max(80) as f64);
        (rw / iw).min(rh / ih).min(1.)
    } else {
        1.
    };
    let width = (iw * fit * zoom).round().max(1.) as i32;
    let height = (ih * fit * zoom).round().max(1.) as i32;
    Rect::new(
        (w - width) / 2 + pan.0,
        (h - height) / 2 + pan.1,
        width,
        height,
    )
}

impl State {
    fn caption(&self) -> String {
        let p = &self.paths[self.index];
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let nav = if self.paths.len() > 1 {
            format!("   {} of {}", self.index + 1, self.paths.len())
        } else {
            String::new()
        };
        format!("{name}   {} × {}{nav}", self.iw, self.ih)
    }

    fn reset(&mut self, fit: bool) {
        (self.zoom, self.fit_mode, self.x, self.y) = (1., fit, 0, 0);
    }

    fn load_index(&mut self, idx: usize) {
        let Some(img) = self.paths.get(idx).and_then(|p| load_checked(p).ok()) else {
            return;
        };
        self.iw = img.data_w().max(1);
        self.ih = img.data_h().max(1);
        self.image = img;
        self.index = idx;
        self.reset(true);
    }

    fn step(&mut self, forward: bool) {
        let n = self.paths.len();
        if n > 1 {
            self.load_index((self.index + if forward { 1 } else { n - 1 }) % n);
        }
    }

    fn rect(&self, w: i32, h: i32) -> Rect {
        let pan = (self.x, self.y);
        place((self.iw, self.ih), self.zoom, self.fit_mode, pan, w, h)
    }

    fn target(&self, x: i32, y: i32, w: i32, h: i32) -> Target {
        let mut buttons = vec![Target::Close];
        if self.paths.len() > 1 {
            buttons.extend([Target::Previous, Target::Next]);
        }
        for b in buttons {
            if button_at(b, w, h).has(x, y) {
                return b;
            }
        }
        if self.rect(w, h).has(x, y) {
            Target::Image
        } else {
            Target::Beside
        }
    }

    fn draw(&mut self, w: i32, h: i32, over: Target, t: &Theme) {
        let r = self.rect(w, h);
        // Behind images that are partly transparent.
        draw_rect_fill(r.x, r.y, r.w, r.h, t.color("bg"));
        self.image.scale(r.w, r.h, true, true);
        self.image.draw(r.x, r.y, r.w, r.h);

        let (back, ink) = (t.color("menu"), t.color("menu_fg"));
        let line = t.color("outline");
        set_font(Font::Helvetica, paint::control_size(t));
        let text = paint::truncate(&self.caption(), w - 80);
        let tw = width(&text) as i32 + 28;
        let (x, y) = ((w - tw) / 2, h - 46);
        paint::surface(x, y, tw, 30, back, line, 15);
        paint::label(&text, x + 14, y, tw - 14, 30, ink, Align::Left);

        let mut signs = vec![(Target::Close, [(0, 0), (10, 10), (5, 5), (10, 0), (0, 10)])];
        if self.paths.len() > 1 {
            signs.push((
                Target::Previous,
                [(7, 0), (2, 5), (7, 10), (7, 10), (7, 10)],
            ));
            signs.push((Target::Next, [(3, 0), (8, 5), (3, 10), (3, 10), (3, 10)]));
        }
        for (which, points) in signs {
            let b = button_at(which, w, h);
            let fill = if over == which {
                crate::theme::mix(ink, back, 0.2)
            } else {
                back
            };
            paint::surface(b.x, b.y, b.w, b.h, fill, line, BUTTON / 2);
            set_draw_color(ink);
            set_line_style(LineStyle::Solid | LineStyle::CapRound, 2);
            begin_line();
            for (px, py) in points {
                vertex((b.x + 13 + px) as f64, (b.y + 13 + py) as f64);
            }
            end_line();
            set_line_style(LineStyle::Solid, 0);
        }
    }
}

/// The window as it looks now, darkened by `shade` of 255.
pub fn backdrop(win: &Window, shade: u8) -> Option<SharedImage> {
    let (w, h) = (win.w(), win.h());
    let surface = ImageSurface::new(w, h, true);
    ImageSurface::push_current(&surface);
    surface.draw(win, 0, 0);
    if let Ok(mut shade) = RgbImage::new(&[0, 0, 0, shade].repeat(4), 2, 2, ColorDepth::Rgba8) {
        shade.scale(w, h, false, true);
        shade.draw(0, 0, w, h);
    }
    ImageSurface::pop_current();
    let mut image = surface.highres_image()?;
    image.scale(w, h, false, true);
    Some(image)
}

pub fn show_gallery(path: &Path, all: &[String]) -> Result<(), String> {
    let image = load_checked(path)?;
    let (iw, ih) = (image.data_w().max(1), image.data_h().max(1));

    let mut paths: Vec<PathBuf> = Vec::new();
    for s in all {
        let p = PathBuf::from(s);
        // Leave out what cannot be shown, so ←/→ never gets stuck on it.
        if !paths.contains(&p) && check_image(&p).is_ok() {
            paths.push(p);
        }
    }
    let current = path.to_path_buf();
    let index = if let Some(i) = paths.iter().position(|p| p == &current) {
        i
    } else {
        paths.push(current);
        paths.len() - 1
    };

    let first = app::first_window().ok_or("No window to show the image in")?;
    // SAFETY: the topmost parent of a window is a window.
    let parent = match first.top_window() {
        Some(top) => unsafe { Window::from_widget_ptr(top.as_widget_ptr() as _) },
        None => unsafe { Window::from_widget_ptr(first.as_widget_ptr() as _) },
    };
    let (w, h) = (parent.w(), parent.h());
    let mut back = backdrop(&parent, 170);
    let focused = Rc::new(RefCell::new(app::focus()));

    let state = Rc::new(RefCell::new(State {
        paths,
        index,
        image,
        iw,
        ih,
        zoom: 1.,
        fit_mode: true,
        x: 0,
        y: 0,
    }));

    // A window of its own inside the main one: what goes on below is never drawn over it.
    parent.begin();
    let mut win = Window::new(0, 0, w, h, None);
    let mut canvas = Frame::new(0, 0, w, h, None);
    win.end();
    parent.end();

    let theme = Theme::current();
    let over = Rc::new(std::cell::Cell::new(Target::Beside));
    let (draw_state, draw_over) = (state.clone(), over.clone());
    canvas.draw(move |f| {
        draw_rect_fill(0, 0, f.w(), f.h(), Color::Black);
        if let Some(back) = &mut back {
            back.draw(0, 0, f.w(), f.h());
        }
        let mut s = draw_state.borrow_mut();
        s.draw(f.w(), f.h(), draw_over.get(), &theme);
    });

    let close = {
        let win = win.clone();
        move || {
            let mut win = win.clone();
            if win.was_deleted() || !win.shown() {
                return;
            }
            win.hide();
            app::delete_widget(win);
            if let Some(mut f) = focused.borrow_mut().take() {
                if !f.was_deleted() {
                    f.take_focus().ok();
                }
            }
        }
    };
    let on_resize = close.clone();

    let mut last = (0, 0);
    let mut pressed = None;
    canvas.handle(move |f, e| {
        let (x, y) = app::event_coords();
        let (w, h) = (f.w(), f.h());
        let mut s = state.borrow_mut();
        match e {
            Event::Focus | Event::Unfocus => return true,
            Event::Enter | Event::Move => {
                let now = s.target(x, y, w, h);
                set_cursor(match now {
                    Target::Beside => Cursor::Default,
                    Target::Image => Cursor::Move,
                    _ => Cursor::Hand,
                });
                if over.replace(now) == now {
                    return true;
                }
            }
            Event::Push => {
                last = (x, y);
                let target = s.target(x, y, w, h);
                pressed = Some(target);
                if app::event_clicks() && target == Target::Image {
                    s.reset(true);
                }
            }
            Event::Drag => {
                if pressed != Some(Target::Image) {
                    return true;
                }
                s.x += x - last.0;
                s.y += y - last.1;
                last = (x, y);
            }
            Event::Released => match pressed.take() {
                Some(target) if target == s.target(x, y, w, h) => match target {
                    Target::Image => return true,
                    Target::Previous => s.step(false),
                    Target::Next => s.step(true),
                    Target::Close | Target::Beside => {
                        drop(s);
                        set_cursor(Cursor::Default);
                        close();
                        return true;
                    }
                },
                _ => return true,
            },
            Event::MouseWheel => {
                let old = s.zoom;
                let zoom = (old * 1.2_f64.powi(-app::event_dy_value())).clamp(0.2, 8.);
                let anchor =
                    |p: i32, offset: i32| p - ((p - offset) as f64 * zoom / old).round() as i32;
                s.x = anchor(x - w / 2, s.x);
                s.y = anchor(y - h / 2, s.y);
                s.zoom = zoom;
            }
            Event::KeyDown | Event::Shortcut => match app::event_key() {
                Key::Escape => {
                    drop(s);
                    close();
                    return true;
                }
                Key::Left => s.step(false),
                Key::Right => s.step(true),
                _ => match app::event_text().as_str() {
                    "0" => s.reset(true),
                    "1" => s.reset(false),
                    "+" | "=" => s.zoom = (s.zoom * 1.25).clamp(0.2, 8.),
                    "-" => s.zoom = (s.zoom / 1.25).clamp(0.2, 8.),
                    "c" | "C" => app::copy(&s.paths[s.index].to_string_lossy()),
                    "o" | "O" => {
                        let cmd = crate::platform::open_command(crate::transcript::not_an_option(
                            &s.paths[s.index],
                        ));
                        let _ = crate::sys::spawn_detached(cmd);
                    }
                    _ => return false,
                },
            },
            _ => return false,
        }
        drop(s);
        f.redraw();
        true
    });

    win.show();
    canvas.take_focus().ok();
    // The picture of the window behind no longer fits another size.
    win.resize_callback(move |_, _, _, w1, h1| {
        if (w1, h1) != (w, h) {
            on_resize();
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn dims(data: &[u8]) -> Option<(Kind, u32, u32)> {
        dimensions(&mut Cursor::new(data))
    }

    #[test]
    fn reads_sizes_from_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(70_000u32.to_be_bytes());
        png.extend(3u32.to_be_bytes());
        assert_eq!(dims(&png), Some((Kind::Png, 70_000, 3)));

        // An APP1 segment (with its own fake frame marker) precedes the frame header.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe1, 0, 6, 0xff, 0xc0, 9, 9, 0xff, 0xff, 0xc2, 0, 11, 8, 1, 2, 3, 4,
        ];
        assert_eq!(dims(&jpeg), Some((Kind::Jpeg, 0x304, 0x102)));

        // 1×1 screen, then an extension and a much larger first frame.
        let gif = [
            b'G', b'I', b'F', b'8', b'9', b'a', 1, 0, 1, 0, 0, 0, 0, 0x21, 0xf9, 2, 0, 0, 0, 0x2c,
            0, 0, 0, 0, 0xff, 0xff, 2, 0,
        ];
        assert_eq!(dims(&gif), Some((Kind::Gif, 0xffff, 2)));

        let mut bmp = vec![0; 26];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14] = 40;
        bmp[18..22].copy_from_slice(&640i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-480i32).to_le_bytes());
        assert_eq!(dims(&bmp), Some((Kind::Bmp, 640, 480)));

        assert_eq!(dims(b"<svg width='1'/>"), None);
        assert_eq!(dims(&[0xff, 0xd8, 0xff]), None);
    }

    #[test]
    fn large_images_fit_and_small_ones_keep_their_size() {
        let r = place((4000, 1000), 1., true, (0, 0), 1128, 800);
        assert_eq!((r.x, r.w, r.h), (64, 1000, 250));
        let r = place((100, 50), 1., true, (5, 0), 1128, 800);
        assert_eq!((r.x, r.w, r.h), (519, 100, 50));
        assert_eq!(place((4000, 1000), 1., false, (0, 0), 1128, 800).w, 4000);
    }

    #[test]
    fn refuses_decode_bombs_and_unknown_files() {
        let dir = std::env::temp_dir().join(format!("fc-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(30_000u32.to_be_bytes());
        png.extend(30_000u32.to_be_bytes());
        let path = dir.join("bomb.png");
        std::fs::write(&path, &png).unwrap();
        assert_eq!(check_image(&path), Err(Refused::TooLarge(30_000, 30_000)));
        assert!(load_checked(&path).unwrap_err().contains("too large"));
        std::fs::write(&path, b"text").unwrap();
        assert_eq!(check_image(&path), Err(Refused::Unreadable));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
