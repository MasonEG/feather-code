//! Load an image only when its link is clicked. Keep zoom and pan state in
//! the preview window so closing it releases the decoded pixels.
use fltk::{
    app,
    enums::{Event, Key},
    frame::Frame,
    image::SharedImage,
    prelude::*,
    window::Window,
};
use std::{cell::Cell, path::Path, rc::Rc};

#[derive(Default, Clone, Copy)]
struct View {
    zoom: f64,
    x: i32,
    y: i32,
}

pub fn show(path: &Path) -> Result<(), String> {
    let mut image =
        SharedImage::load(path).map_err(|e| format!("Cannot preview {}: {e}", path.display()))?;
    let (iw, ih) = (image.data_w().max(1), image.data_h().max(1));
    let (sw, sh) = app::screen_size();
    let w = iw.max(440).min((sw * 0.84) as i32);
    let h = ih.max(280).min((sh * 0.84) as i32);
    let mut win = Window::new(0, 0, w, h, None).center_screen();
    win.set_label(&format!(
        "{}   ·   {} × {}   ·   Scroll to zoom, drag to pan, double-click to fit",
        path.file_name().unwrap_or_default().to_string_lossy(),
        iw,
        ih
    ));
    let mut canvas = Frame::new(0, 0, w, h, None);
    let view = Rc::new(Cell::new(View {
        zoom: 1.,
        ..Default::default()
    }));
    let state = view.clone();
    canvas.draw(move |f| {
        let v = state.get();
        let fit = (f.w() as f64 / iw as f64)
            .min(f.h() as f64 / ih as f64)
            .min(1.);
        let width = (iw as f64 * fit * v.zoom).round().max(1.) as i32;
        let height = (ih as f64 * fit * v.zoom).round().max(1.) as i32;
        image.scale(width, height, true, true);
        fltk::draw::draw_rect_fill(0, 0, f.w(), f.h(), fltk::enums::Color::Black);
        image.draw(
            (f.w() - width) / 2 + v.x,
            (f.h() - height) / 2 + v.y,
            width,
            height,
        );
    });
    let mut last = (0, 0);
    canvas.handle(move |f, e| {
        let mut v = view.get();
        let (x, y) = app::event_coords();
        match e {
            Event::Push => {
                last = (x, y);
                if app::event_clicks() {
                    v = View {
                        zoom: 1.,
                        ..Default::default()
                    };
                }
            }
            Event::Drag => {
                v.x += x - last.0;
                v.y += y - last.1;
                last = (x, y);
            }
            Event::MouseWheel => {
                let zoom = (v.zoom * 1.2_f64.powi(-app::event_dy_value())).clamp(0.2, 8.);
                let anchor =
                    |p: i32, offset: i32| p - ((p - offset) as f64 * zoom / v.zoom).round() as i32;
                v.x = anchor(x - f.w() / 2, v.x);
                v.y = anchor(y - f.h() / 2, v.y);
                v.zoom = zoom;
            }
            Event::Shortcut if app::event_key() == Key::Escape => {
                f.window().unwrap().do_callback();
                return true;
            }
            _ => return false,
        }
        view.set(v);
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
