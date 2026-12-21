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
    path::{Path, PathBuf},
    rc::Rc,
};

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
            format!(" [{}/{}]   ·   ←/→ switch   ·  ", self.index + 1, self.paths.len())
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
        let Ok(img) = SharedImage::load(path) else {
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
    let image =
        SharedImage::load(path).map_err(|e| format!("Cannot preview {}: {e}", path.display()))?;
    let (iw, ih) = (image.data_w().max(1), image.data_h().max(1));

    let mut paths: Vec<PathBuf> = Vec::new();
    for s in all {
        let p = PathBuf::from(s);
        if p.is_file() && !paths.contains(&p) {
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
                            let mut cmd = std::process::Command::new("xdg-open");
                            cmd.arg(&s.paths[s.index]);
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
