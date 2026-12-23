//! Load an image only when its link or thumbnail is clicked. Supports zoom, pan,
//! fit (0 / double-click), 100% (1), prev/next (←/→), copy path (c) and open (o).
use fltk::{
    app,
    enums::{Event, Key},
    frame::Frame,
    image::SharedImage,
    prelude::*,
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

fn load_checked(path: &Path) -> Result<SharedImage, String> {
    check_image(path).map_err(|e| e.to_string())?;
    SharedImage::load(path).map_err(|e| format!("Cannot preview {}: {e}", path.display()))
}

#[derive(Clone)]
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

impl State {
    fn title(&self) -> String {
        let p = &self.paths[self.index];
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let nav = if self.paths.len() > 1 {
            format!(
                " [{}/{}]   ·   ←/→ switch   ·  ",
                self.index + 1,
                self.paths.len()
            )
        } else {
            String::new()
        };
        format!(
            "{name}{nav} {} × {}   ·   Scroll zoom, drag pan, 0 fit, 1 100%, c copy, o open",
            self.iw, self.ih
        )
    }

    fn load_index(&mut self, idx: usize) -> bool {
        let Some(path) = self.paths.get(idx) else {
            return false;
        };
        let Ok(img) = load_checked(path) else {
            return false;
        };
        self.iw = img.data_w().max(1);
        self.ih = img.data_h().max(1);
        self.image = img;
        self.index = idx;
        self.zoom = 1.;
        self.fit_mode = true;
        self.x = 0;
        self.y = 0;
        true
    }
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

    let (sw, sh) = app::screen_size();
    let w = iw.max(440).min((sw * 0.84) as i32);
    let h = ih.max(280).min((sh * 0.84) as i32);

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

    let mut win = Window::new(0, 0, w, h, None).center_screen();
    win.set_label(&state.borrow().title());
    let mut canvas = Frame::new(0, 0, w, h, None);

    let draw_state = state.clone();
    canvas.draw(move |f| {
        let mut s = draw_state.borrow_mut();
        let fit = if s.fit_mode {
            (f.w() as f64 / s.iw as f64)
                .min(f.h() as f64 / s.ih as f64)
                .min(1.)
        } else {
            1.
        };
        let width = (s.iw as f64 * fit * s.zoom).round().max(1.) as i32;
        let height = (s.ih as f64 * fit * s.zoom).round().max(1.) as i32;
        s.image.scale(width, height, true, true);
        fltk::draw::draw_rect_fill(0, 0, f.w(), f.h(), fltk::enums::Color::Black);
        let (dx, dy) = (s.x, s.y);
        s.image.draw(
            (f.w() - width) / 2 + dx,
            (f.h() - height) / 2 + dy,
            width,
            height,
        );
    });

    let mut last = (0, 0);
    canvas.handle(move |f, e| {
        let (x, y) = app::event_coords();
        let mut s = state.borrow_mut();
        match e {
            Event::Push => {
                last = (x, y);
                if app::event_clicks() {
                    s.zoom = 1.;
                    s.fit_mode = true;
                    s.x = 0;
                    s.y = 0;
                }
            }
            Event::Drag => {
                s.x += x - last.0;
                s.y += y - last.1;
                last = (x, y);
            }
            Event::MouseWheel => {
                let old = s.zoom;
                let zoom = (old * 1.2_f64.powi(-app::event_dy_value())).clamp(0.2, 8.);
                let anchor =
                    |p: i32, offset: i32| p - ((p - offset) as f64 * zoom / old).round() as i32;
                s.x = anchor(x - f.w() / 2, s.x);
                s.y = anchor(y - f.h() / 2, s.y);
                s.zoom = zoom;
            }
            Event::KeyDown | Event::Shortcut => {
                let key = app::event_key();
                let txt = app::event_text();
                match key {
                    Key::Escape => {
                        drop(s);
                        f.window().unwrap().do_callback();
                        return true;
                    }
                    Key::Left if s.paths.len() > 1 => {
                        let n = s.paths.len();
                        let next = (s.index + n - 1) % n;
                        if s.load_index(next) {
                            let t = s.title();
                            if let Some(mut win) = f.window() {
                                win.set_label(&t);
                            }
                        }
                    }
                    Key::Right if s.paths.len() > 1 => {
                        let next = (s.index + 1) % s.paths.len();
                        if s.load_index(next) {
                            let t = s.title();
                            if let Some(mut win) = f.window() {
                                win.set_label(&t);
                            }
                        }
                    }
                    _ => match txt.as_str() {
                        "0" => {
                            s.zoom = 1.;
                            s.fit_mode = true;
                            s.x = 0;
                            s.y = 0;
                        }
                        "1" => {
                            s.zoom = 1.;
                            s.fit_mode = false;
                            s.x = 0;
                            s.y = 0;
                        }
                        "+" | "=" => {
                            s.zoom = (s.zoom * 1.25).clamp(0.2, 8.);
                        }
                        "-" => {
                            s.zoom = (s.zoom / 1.25).clamp(0.2, 8.);
                        }
                        "c" | "C" => {
                            app::copy(&s.paths[s.index].to_string_lossy());
                        }
                        "o" | "O" => {
                            let cmd = crate::platform::open_command(
                                crate::transcript::not_an_option(&s.paths[s.index]),
                            );
                            let _ = crate::sys::spawn_detached(cmd);
                        }
                        _ => return false,
                    },
                }
            }
            _ => return false,
        }
        drop(s);
        f.redraw();
        true
    });

    win.end();
    win.resizable(&canvas);
    win.set_callback(|w| {
        w.hide();
        app::delete_widget(w.clone());
    });
    win.show();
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
