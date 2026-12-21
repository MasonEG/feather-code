//! Native controls share the theme's metrics, border and focus treatment.
use crate::Theme;
use fltk::{
    app,
    button::Button,
    draw::*,
    enums::{Align, Color, Event, Font, FrameType},
    prelude::*,
};
use std::cell::Cell;

// FLTK box callbacks are function pointers. Keep only the active drawing parameters.
thread_local! {
    static BORDER: Cell<(Color,i32)> = const { Cell::new((Color::Foreground, 4)) };
}

fn field(x: i32, y: i32, w: i32, h: i32, c: Color) {
    let (line, r) = BORDER.get();
    surface(x, y, w, h, c, line, r);
}

pub fn install(t: &Theme) {
    BORDER.set((t.color("outline"), t.radius));
    for frame in [
        FrameType::ThinDownBox,
        FrameType::ThinUpBox,
        FrameType::UpBox,
        FrameType::DownBox,
    ] {
        app::set_frame_type_cb(frame, field, 5, 2, 10, 4);
    }
    app::set_scrollbar_size(11);
}

pub fn surface(x: i32, y: i32, w: i32, h: i32, bg: Color, line: Color, r: i32) {
    if w < 2 || h < 2 {
        return;
    }
    set_draw_color(bg);
    draw_rounded_rectf(x, y, w, h, r);
    set_draw_color(line);
    draw_rounded_rect(x, y, w, h, r);
}

pub fn label(text: &str, x: i32, y: i32, w: i32, h: i32, c: Color, align: Align) {
    if w <= 0 {
        return;
    }
    set_draw_color(c);
    draw_text2(
        &text.replace('@', "@@"),
        x,
        y,
        w,
        h,
        align | Align::Inside | Align::Clip,
    );
}

pub fn truncate(text: &str, w: i32) -> String {
    let text = text.lines().next().unwrap_or("").trim();
    if width(text) <= w as f64 {
        return text.into();
    }
    let mut out = String::new();
    let mut used = width("…");
    for c in text.chars() {
        used += width(&c.to_string());
        if used > w as f64 {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

pub fn button(b: &mut Button, t: &Theme, primary: bool) {
    let (normal, fg) = if primary {
        ("accent_bg", "accent_fg")
    } else {
        ("button", "button_fg")
    };
    let bg = t.color(normal);
    let fg = t.color(fg);
    let border = t.color("outline");
    let accent = t.color("accent");
    let r = t.radius;
    let size = t.size;
    b.set_frame(FrameType::NoBox);
    b.handle(|w, e| {
        if matches!(
            e,
            Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
        ) {
            w.redraw();
        }
        false
    });
    b.draw(move |b| {
        let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
        let hover = app::event_inside_widget(b) && b.active();
        let fill = if b.value() {
            Color::color_average(bg, fg, 0.78)
        } else if hover {
            Color::color_average(bg, fg, 0.91)
        } else {
            bg
        };
        let stroke = if b.has_focus() {
            accent
        } else if primary {
            fill
        } else if hover {
            Color::color_average(border, fg, 0.65)
        } else {
            border
        };
        surface(x, y, w, h, fill, stroke, r);
        let ink = if b.active() {
            fg
        } else {
            Color::color_average(fg, bg, 0.6)
        };
        set_draw_color(ink);
        let (cx, cy) = (x + w / 2, y + h / 2);
        match b.label().as_str() {
            "◧" => {
                draw_rounded_rect(cx - 8, cy - 6, 17, 13, 2);
                draw_line(cx - 3, cy - 5, cx - 3, cy + 5);
            }
            "…" => {
                draw_line(cx - 8, cy - 5, cx - 2, cy - 5);
                draw_line(cx - 2, cy - 5, cx, cy - 3);
                draw_line(cx - 8, cy - 5, cx - 8, cy);
                draw_rounded_rect(cx - 8, cy - 3, 17, 10, 2);
            }
            text => {
                set_font(
                    if primary {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    size.min(h - 6),
                );
                label(text, x, y, w, h, ink, Align::Center);
            }
        }
    });
}
