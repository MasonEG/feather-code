//! Native controls share the theme's metrics, border and focus treatment.
use crate::Theme;
use fltk::{
    app,
    button::Button,
    draw::*,
    enums::{Align, Color, Event, Font, FrameType},
    menu::Choice,
    prelude::*,
};
use std::cell::Cell;

pub fn scrollbar_size(t: &Theme) -> i32 {
    (t.size - 2).clamp(9, 16)
}

/// Measures single-line text width in pixels for `font` at `size`.
pub fn measure_text(text: &str, font: Font, size: i32) -> i32 {
    set_font(font, size);
    width(text).ceil() as i32
}

/// Computes a safe button width that never clips `text` at `theme.size`.
pub fn button_width(text: &str, theme: &Theme, primary: bool, min_w: i32) -> i32 {
    let font = if primary {
        Font::HelveticaBold
    } else {
        Font::Helvetica
    };
    (measure_text(text, font, theme.size) + 24).max(min_w)
}

/// Computes a safe `CheckButton` width (accounting for the checkbox indicator + padding).
pub fn check_width(text: &str, size: i32) -> i32 {
    measure_text(text, Font::Helvetica, size) + 34
}

/// Computes a safe single-line label width with modest horizontal padding.
pub fn label_width(text: &str, size: i32) -> i32 {
    measure_text(text, Font::Helvetica, size) + 12
}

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
    app::set_scrollbar_size(scrollbar_size(t));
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
    for cluster in crate::emoji::clusters(text) {
        used += width(cluster);
        if used > w as f64 {
            break;
        }
        out.push_str(cluster);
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
    let ring = t.color("ring");
    let r = t.radius;
    let size = t.size;
    b.set_frame(FrameType::NoBox);
    b.super_draw(false);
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
            ring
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
            "≡" | "≡•" => {
                draw_line(cx - 6, cy - 4, cx + 6, cy - 4);
                draw_line(cx - 6, cy, cx + 6, cy);
                draw_line(cx - 6, cy + 4, cx + 6, cy + 4);
                if b.label() == "≡•" {
                    draw_circle_fill(x + w - 8, y + 4, 5, accent);
                }
            }
            text => {
                let font = if primary {
                    Font::HelveticaBold
                } else {
                    Font::Helvetica
                };
                let max_text_w = (w - 10).max(16);
                let mut font_sz = size.min((h - 6).max(10));
                set_font(font, font_sz);
                // Gracefully step down 1-3pt when a button is tightly constrained (e.g. narrow inspector).
                while font_sz > 10 && width(text) > max_text_w as f64 {
                    font_sz -= 1;
                    set_font(font, font_sz);
                }
                let shown = if width(text) > max_text_w as f64 {
                    truncate(text, max_text_w)
                } else {
                    text.to_string()
                };
                label(&shown, x + 5, y, max_text_w, h, ink, Align::Center);
            }
        }
    });
}

/// Subtle floating icon button inside the top-right corner of the composer box.
/// Draws an outward expand icon in normal mode and an inward collapse icon in text edit mode.
pub fn expand_button(b: &mut Button, t: &Theme, edit_mode: std::rc::Rc<std::cell::Cell<bool>>) {
    let field = t.color("field");
    let fg = t.color("field_fg");
    let dim = t.color("dim");
    let border = t.color("outline");
    let accent = t.color("accent");
    let ring = t.color("ring");
    let r = t.radius.min(4);
    b.set_frame(FrameType::NoBox);
    b.super_draw(false);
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
        let active = edit_mode.get();
        // Always clear with field background so hover/leave leaves no artifacts.
        draw_rect_fill(x, y, w, h, field);
        if hover || active || b.value() || b.has_focus() {
            let fill = if b.value() {
                Color::color_average(field, accent, 0.72)
            } else if active {
                Color::color_average(field, accent, if hover { 0.78 } else { 0.87 })
            } else if hover {
                Color::color_average(field, fg, 0.90)
            } else {
                field
            };
            let stroke = if b.has_focus() {
                ring
            } else if active {
                Color::color_average(field, accent, 0.55)
            } else if hover {
                Color::color_average(field, border, 0.45)
            } else {
                fill
            };
            surface(x, y, w, h, fill, stroke, r);
        }
        let ink = if active {
            accent
        } else if hover {
            fg
        } else {
            Color::color_average(dim, field, 0.72)
        };
        set_draw_color(ink);
        let (cx, cy) = (x + w / 2, y + h / 2);
        if active {
            // Inward collapse arrows
            draw_line(cx + 5, cy - 5, cx + 1, cy - 1);
            draw_line(cx + 1, cy - 1, cx + 5, cy - 1);
            draw_line(cx + 1, cy - 1, cx + 1, cy - 5);
            draw_line(cx - 5, cy + 5, cx - 1, cy + 1);
            draw_line(cx - 5, cy + 1, cx - 1, cy + 1);
            draw_line(cx - 1, cy + 1, cx - 1, cy + 5);
        } else {
            // Outward expand arrows
            draw_line(cx + 1, cy - 5, cx + 5, cy - 5);
            draw_line(cx + 5, cy - 5, cx + 5, cy - 1);
            draw_line(cx + 5, cy - 5, cx + 1, cy - 1);
            draw_line(cx - 5, cy + 5, cx - 1, cy + 5);
            draw_line(cx - 5, cy + 1, cx - 5, cy + 5);
            draw_line(cx - 5, cy + 5, cx - 1, cy + 1);
        }
    });
}

/// Subtle floating emoji picker button inside the top-right corner of the composer box.
pub fn emoji_button(b: &mut Button, t: &Theme) {
    let field = t.color("field");
    let fg = t.color("field_fg");
    let dim = t.color("dim");
    let border = t.color("outline");
    let accent = t.color("accent");
    let ring = t.color("ring");
    let r = t.radius.min(4);
    b.set_frame(FrameType::NoBox);
    b.super_draw(false);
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
        draw_rect_fill(x, y, w, h, field);
        if hover || b.value() || b.has_focus() {
            let fill = if b.value() {
                Color::color_average(field, accent, 0.72)
            } else if hover {
                Color::color_average(field, fg, 0.90)
            } else {
                field
            };
            let stroke = if b.has_focus() {
                ring
            } else if hover {
                Color::color_average(field, border, 0.45)
            } else {
                fill
            };
            surface(x, y, w, h, fill, stroke, r);
        }
        let ink = if hover {
            fg
        } else {
            Color::color_average(dim, field, 0.72)
        };
        set_draw_color(ink);
        let (cx, cy) = (x + w / 2, y + h / 2);
        // Clean vector smiley icon (crisp at all DPIs and themes)
        draw_arc(cx - 6, cy - 6, 13, 13, 0.0, 360.0);
        draw_circle_fill(cx - 3, cy - 3, 2, ink);
        draw_circle_fill(cx + 2, cy - 3, 2, ink);
        draw_arc(cx - 3, cy - 2, 7, 6, 200.0, 340.0);
    });
}

/// Shared custom-drawn rounded dropdown surface used by `Choice` widgets across toolbars,
/// inspector cards, and modal dialogs so every dropdown looks consistent.
pub fn draw_choice_surface(w: &Choice, current_label: &str, t: &Theme) {
    let (x, y, bw, bh) = (w.x(), w.y(), w.w(), w.h());
    let active = w.active();
    let hover = active && app::event_inside_widget(w);
    let base_bg = t.color("button");
    let fg = t.color("text");
    let fill = if !active {
        t.color("panel")
    } else if hover {
        Color::color_average(base_bg, fg, 0.91)
    } else {
        base_bg
    };
    let stroke = if w.has_focus() {
        t.color("ring")
    } else if hover {
        Color::color_average(t.color("outline"), fg, 0.65)
    } else {
        t.color("outline")
    };
    surface(x, y, bw, bh, fill, stroke, t.radius);
    let text_sz = (t.size - 1).max(11);
    set_font(Font::Helvetica, text_sz);
    let text_w = (bw - 28).max(16);
    let shown = truncate(current_label, text_w);
    label(
        &shown,
        x + 8,
        y,
        text_w,
        bh,
        t.color(if active { "text" } else { "faint" }),
        Align::Left,
    );
    let cx = x + bw - 12;
    let cy = y + bh / 2;
    set_draw_color(t.color(if active { "dim" } else { "faint" }));
    draw_line(cx - 4, cy - 2, cx, cy + 2);
    draw_line(cx, cy + 2, cx + 4, cy - 2);
}

/// Styles a standard `Choice` widget with the unified rounded dropdown appearance.
pub fn choice(c: &mut Choice, t: &Theme) {
    c.set_frame(FrameType::NoBox);
    c.super_draw(false);
    c.set_color(t.color("button"));
    c.set_text_color(t.color("text"));
    c.set_text_size((t.size - 1).max(11));
    c.set_label_color(t.color("text"));
    c.set_label_size((t.size - 1).max(11));
    c.handle(|w, e| {
        if matches!(
            e,
            Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
        ) {
            w.redraw();
        }
        false
    });
    let theme = t.clone();
    c.draw(move |w| {
        let lbl = w.choice().unwrap_or_default();
        draw_choice_surface(w, &lbl, &theme);
    });
}
