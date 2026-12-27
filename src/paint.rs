//! Native controls share the theme's metrics, border and focus treatment.
use crate::Theme;
use fltk::app::WindowPtr;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton, RadioRoundButton},
    draw::*,
    enums::{Align, Color, Event, Font, FrameType, Shortcut},
    frame::Frame,
    group::Scroll,
    menu::{Choice, MenuFlag},
    misc::{Spinner, Tooltip},
    prelude::*,
    valuator::Scrollbar,
    window::Window,
};
use std::cell::Cell;

/// Frame of menus, pickers and other borderless windows: square, because the window is.
pub const POPUP: FrameType = FrameType::PlasticUpBox;
/// [`POPUP`] for a window of its own color.
const POPUP_WINDOW: FrameType = FrameType::PlasticDownBox;
/// Small raised box with next to no inset, for the arrows of a spinner.
const MINI: FrameType = FrameType::PlasticThinUpBox;
/// The highlighted entry of a menu.
const MARK: FrameType = FrameType::GleamThinUpBox;
/// Track and thumb of every scrollbar. FLTK draws the arrow buttons with the thumb's frame.
const TRACK: FrameType = FrameType::GleamThinDownBox;
const THUMB: FrameType = FrameType::GleamUpBox;
const THUMB_DOWN: FrameType = FrameType::GleamDownBox;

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

/// Text size of controls: fields, lists, labels, tabs and menus.
pub fn control_size(t: &Theme) -> i32 {
    (t.size - 1).max(11)
}

/// Text size of hints and other secondary lines.
pub fn hint_size(t: &Theme) -> i32 {
    (t.size - 2).max(10)
}

/// Height of a button, field or dropdown in a dialog.
pub fn row_height(t: &Theme) -> i32 {
    (t.size + 15).max(28)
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
#[derive(Clone, Copy)]
struct Look {
    outline: Color,
    ring: Color,
    menu: Color,
    thumb: Color,
    radius: i32,
}

thread_local! {
    static LOOK: Cell<Look> = const {
        Cell::new(Look {
            outline: Color::Foreground,
            ring: Color::Foreground,
            menu: Color::Background,
            thumb: Color::Foreground,
            radius: 4,
        })
    };
    /// FLTK draws a scrollbar's track right before its thumb, and the arrow buttons after both.
    static TRACK_DRAWN: Cell<Option<(i32, i32, i32, i32)>> = const { Cell::new(None) };
    /// The scrollbar whose thumb is dragged: its address, its real thumb size and the drawn one.
    static GRABBED: Cell<Option<(usize, f32, f32)>> = const { Cell::new(None) };
}

/// Fields, lists and text views. The one that has the keyboard gets the focus ring.
fn field(x: i32, y: i32, w: i32, h: i32, c: Color) {
    let look = LOOK.get();
    let focused = app::focus().is_some_and(|f| {
        let hit = |fx, fy, fw, fh| (fx, fy, fw, fh) == (x, y, w, h);
        hit(f.x(), f.y(), f.w(), f.h())
    });
    surface(
        x,
        y,
        w,
        h,
        c,
        if focused { look.ring } else { look.outline },
        look.radius,
    );
}

fn mini(x: i32, y: i32, w: i32, h: i32, c: Color) {
    let look = LOOK.get();
    surface(x, y, w, h, c, look.outline, look.radius.min(3));
}

fn popup_window(x: i32, y: i32, w: i32, h: i32, c: Color) {
    draw_rect_fill(x, y, w, h, c);
    set_draw_color(LOOK.get().outline);
    draw_rect(x, y, w, h);
}

fn popup_box(x: i32, y: i32, w: i32, h: i32, _: Color) {
    popup_window(x, y, w, h, LOOK.get().menu);
}

fn mark(x: i32, y: i32, w: i32, h: i32, c: Color) {
    let look = LOOK.get();
    surface(x + 1, y, w - 2, h, c, c, look.radius);
}

fn track(x: i32, y: i32, w: i32, h: i32, c: Color) {
    draw_rect_fill(x, y, w, h, c);
    TRACK_DRAWN.set(Some((x, y, w, h)));
}

fn thumb_box(x: i32, y: i32, w: i32, h: i32, _: Color) {
    // Without a fresh track this is an arrow button. They stay clickable but are not drawn.
    let Some((tx, ty, tw, th)) = TRACK_DRAWN.take() else {
        return;
    };
    if tw > th {
        let (start, len) = track_span(tx, tw, th);
        let (x, w) = grown(x - start, w, len);
        thumb(start + x, y, w, h);
    } else {
        let (start, len) = track_span(ty, th, tw);
        let (y, h) = grown(y - start, h, len);
        thumb(x, start + y, w, h);
    }
}

/// Shortest thumb of a scrollbar, so that a long page leaves something to grab.
const MIN_THUMB: i32 = 44;

/// The part of a scrollbar between its arrow buttons.
fn track_span(start: i32, len: i32, across: i32) -> (i32, i32) {
    if len >= 3 * across {
        (start + across, len - 2 * across)
    } else {
        (start, len)
    }
}

/// The offset and length of a thumb in a track of `len`, made long enough. It still touches both
/// ends of the track at both ends of the page, so it only moves more slowly.
fn grown(offset: i32, size: i32, len: i32) -> (i32, i32) {
    let least = MIN_THUMB.min(len / 2);
    if size >= least || size >= len {
        return (offset, size);
    }
    let part = offset.max(0) as f64 / (len - size) as f64;
    let offset = (part * (len - least) as f64).round() as i32;
    (offset.min(len - least), least)
}

/// Passes events on to FLTK. FLTK takes the thumb of a scrollbar to be as short as the page is
/// long, so a scrollbar grabbed by its drawn thumb gets that size until it is let go.
fn dispatch(e: Event, window: WindowPtr) -> bool {
    match e {
        Event::Push => GRABBED.set(app::belowmouse::<fltk::widget::Widget>().and_then(grab)),
        Event::Drag => {
            if let Some((bar, _, drawn)) = GRABBED.get() {
                with_pushed(bar, |b| b.set_slider_size(drawn));
            }
        }
        _ => {}
    }
    // SAFETY: FLTK passes the window it is about to handle the event for.
    let used = unsafe { app::handle_raw(e, window) };
    if e == Event::Released {
        if let Some((bar, real, _)) = GRABBED.take() {
            if let Some(w) = app::belowmouse::<fltk::widget::Widget>() {
                if w.as_widget_ptr() as usize == bar {
                    as_scrollbar(&w).set_slider_size(real);
                }
            }
        }
    }
    used
}

fn as_scrollbar(w: &fltk::widget::Widget) -> Scrollbar {
    // SAFETY: only scrollbars have the frame `TRACK`, which the callers check.
    unsafe { Scrollbar::from_widget_ptr(w.as_widget_ptr() as _) }
}

fn with_pushed(bar: usize, f: impl FnOnce(&mut Scrollbar)) {
    if let Some(w) = app::pushed() {
        if w.as_widget_ptr() as usize == bar && w.frame() == TRACK {
            // SAFETY: only scrollbars have the frame `TRACK`.
            f(&mut unsafe { Scrollbar::from_widget_ptr(w.as_widget_ptr() as _) });
        }
    }
}

/// The scrollbar under the pointer, when the pointer is on a thumb drawn longer than it is.
fn grab(w: fltk::widget::Widget) -> Option<(usize, f32, f32)> {
    if w.frame() != TRACK || app::event_button() != 1 {
        return None;
    }
    let mut bar = as_scrollbar(&w);
    let (mx, my) = app::event_coords();
    let ((start, len), at, across) = if w.w() > w.h() {
        (track_span(w.x(), w.w(), w.h()), mx, w.h())
    } else {
        (track_span(w.y(), w.h(), w.w()), my, w.w())
    };
    let real = bar.slider_size();
    // The same sums as in `Fl_Slider::draw`.
    let size = ((real as f64 * len as f64 + 0.5) as i32).max(across / 2 + 1);
    let range = bar.maximum() - bar.minimum();
    let part = if range == 0. {
        0.5
    } else {
        ((bar.value() - bar.minimum()) / range).clamp(0., 1.)
    };
    let (offset, drawn) = grown((part * (len - size) as f64 + 0.5) as i32, size, len);
    if drawn == size || !(offset..offset + drawn).contains(&(at - start)) {
        return None;
    }
    let drawn = drawn as f32 / len as f32;
    bar.set_slider_size(drawn);
    Some((w.as_widget_ptr() as usize, real, drawn))
}

/// The scrollbar thumb: a slim pill centered in its track.
pub fn thumb(x: i32, y: i32, w: i32, h: i32) {
    let inset = |v: i32| if v > 8 { 2 } else { 1 };
    let (x, w) = if w <= h {
        (x + inset(w), w - 2 * inset(w))
    } else {
        (x, w)
    };
    let (y, h) = if h < w {
        (y + inset(h), h - 2 * inset(h))
    } else {
        (y, h)
    };
    let c = LOOK.get().thumb;
    surface(x, y, w, h, c, c, (w.min(h) / 2).min(4));
}

fn nothing(_: i32, _: i32, _: i32, _: i32, _: Color) {}

pub fn install(t: &Theme) {
    // SAFETY: `dispatch` hands every window on as it got it.
    unsafe { app::event_dispatch(dispatch) };
    let panel = t.color("panel");
    let mut thumb = t.color("scroll");
    if crate::theme::contrast(thumb, panel) < 1.5 {
        thumb = crate::theme::mix(thumb, t.color("text"), 0.7);
    }
    LOOK.set(Look {
        outline: t.color("outline"),
        ring: t.color("ring"),
        menu: t.color("menu"),
        thumb,
        radius: t.radius,
    });
    for frame in [
        FrameType::ThinDownBox,
        FrameType::ThinUpBox,
        FrameType::UpBox,
        FrameType::DownBox,
    ] {
        app::set_frame_type_cb(frame, field, 5, 2, 10, 4);
    }
    app::set_frame_type_cb(MINI, mini, 2, 1, 4, 2);
    app::set_frame_type_cb(FrameType::PlasticThinDownBox, mini, 2, 1, 4, 2);
    app::set_frame_type_cb(POPUP, popup_box, 1, 1, 2, 2);
    app::set_frame_type_cb(POPUP_WINDOW, popup_window, 1, 1, 2, 2);
    app::set_frame_type_cb(MARK, mark, 0, 0, 0, 0);
    app::set_frame_type_cb(TRACK, track, 0, 0, 0, 0);
    app::set_frame_type_cb(THUMB, thumb_box, 0, 0, 0, 0);
    app::set_frame_type_cb(THUMB_DOWN, thumb_box, 0, 0, 0, 0);
    // FLTK frames the focused row of a list with this; `list` marks that row itself.
    app::set_frame_type_cb(FrameType::BorderFrame, nothing, 0, 0, 0, 0);
    // Tooltips are the only thing left that draws a border box.
    app::set_frame_type_cb(FrameType::BorderBox, popup_box, 1, 1, 2, 2);
    app::set_scrollbar_size(scrollbar_size(t));
    Tooltip::set_color(t.color("menu"));
    Tooltip::set_text_color(t.color("menu_fg"));
    Tooltip::set_font(Font::Helvetica);
    Tooltip::set_font_size(control_size(t));
    Tooltip::set_margin_width(8);
    Tooltip::set_margin_height(5);
    app::set_menu_linespacing(8);
}

/// One look for every scrollbar. `back` is the color it lies on.
pub fn scrollbar(bar: &mut Scrollbar, back: Color) {
    bar.set_frame(TRACK);
    bar.set_slider_frame(THUMB);
    bar.set_color(back);
    // Hides the arrow glyphs, which FLTK draws in the label color.
    bar.set_label_color(back);
    bar.clear_visible_focus();
}

/// Styles a scrolling container. `framed` draws it as a field with an outline.
pub fn scroll(s: &mut Scroll, t: &Theme, framed: bool) {
    let back = t.color("panel");
    s.set_frame(if framed {
        FrameType::ThinDownBox
    } else {
        FrameType::FlatBox
    });
    s.set_color(back);
    s.set_scrollbar_size(scrollbar_size(t));
    scrollbar(&mut s.scrollbar(), back);
    scrollbar(&mut s.hscrollbar(), back);
}

/// FLTK puts a label right against its field. Keep a gap there.
fn label_gap<W: WidgetExt>(w: &mut W, t: &Theme) {
    let text = w.label();
    if !text.is_empty() && !text.ends_with("  ") {
        w.set_label(&format!("{}  ", text.trim_end()));
    }
    w.set_label_size(control_size(t));
    w.set_label_color(t.color("text"));
}

fn redraw_on_focus<W: WidgetBase>(w: &mut W) {
    w.handle(|w, e| {
        if matches!(e, Event::Focus | Event::Unfocus) {
            w.redraw();
        }
        false
    });
}

/// Styles a one-line or multi-line text field. A field with its own `handle` must set it after
/// this and redraw on `Focus` and `Unfocus`, or the focus ring lags.
pub fn input<W: InputExt + WidgetBase>(i: &mut W, t: &Theme) {
    restyle_input(i, t);
    redraw_on_focus(i);
}

/// [`input`] for a field that keeps its own `handle`.
pub fn restyle_input<W: InputExt>(i: &mut W, t: &Theme) {
    label_gap(i, t);
    i.set_frame(FrameType::ThinDownBox);
    i.set_color(t.color("field"));
    i.set_text_color(t.color("field_fg"));
    i.set_cursor_color(t.color("cursor"));
    i.set_selection_color(t.color("sel_bg"));
    i.set_text_size(control_size(t));
}

/// Shows `text` in the field while it is empty.
pub fn placeholder<W: InputExt + WidgetBase>(i: &mut W, t: &Theme, text: &'static str) {
    let (ink, back) = (t.color("dim"), t.color("field"));
    let ink = Color::color_average(ink, back, 0.8);
    i.draw(move |i| {
        if !i.value().is_empty() {
            return;
        }
        set_font(i.text_font(), i.text_size());
        let dx = i.frame().dx() + 5;
        let row = height() + 2;
        let (y, h) = if i.h() < 2 * row {
            (i.y(), i.h())
        } else {
            (i.y() + 1, row)
        };
        let room = i.w() - 2 * dx;
        label(
            &truncate(text, room),
            i.x() + dx,
            y,
            room,
            h,
            ink,
            Align::Left,
        );
    });
}

/// Styles a read-only or editable text view.
pub fn text_view<W: DisplayExt>(d: &mut W, t: &Theme, mono: bool) {
    d.set_frame(FrameType::ThinDownBox);
    d.set_color(t.color("field"));
    d.set_text_color(t.color("field_fg"));
    d.set_cursor_color(t.color("cursor"));
    d.set_selection_color(t.color("sel_bg"));
    d.set_text_font(if mono { Font::Courier } else { Font::Helvetica });
    d.set_text_size(if mono {
        (t.mono_size - 1).max(10)
    } else {
        control_size(t)
    });
    text_scrollbars(d, t, t.color("field"));
}

/// Styles the scrollbars of a text view that lies on `back`.
pub fn text_scrollbars<W: DisplayExt>(d: &mut W, t: &Theme, back: Color) {
    d.set_scrollbar_size(scrollbar_size(t));
    // A text display is a group whose only children are its two scrollbars.
    if let Some(group) = d.as_group() {
        for child in group.into_iter() {
            // SAFETY: both children are created as `Fl_Scrollbar` by `Fl_Text_Display`.
            let mut bar = unsafe { Scrollbar::from_widget_ptr(child.as_widget_ptr() as _) };
            scrollbar(&mut bar, back);
        }
    }
}

/// Styles a list with one selected row.
pub fn list(b: &mut HoldBrowser, t: &Theme) {
    list_or(b, t, "");
}

/// A [`list`] that shows `empty` while it has no rows.
pub fn list_or(b: &mut HoldBrowser, t: &Theme, empty: &'static str) {
    let dim = t.color("dim");
    let back = t.color("field");
    let sel = t.color("sel_bg");
    b.set_frame(FrameType::ThinDownBox);
    b.set_color(back);
    b.set_label_color(t.color("field_fg"));
    b.set_selection_color(sel);
    b.set_text_size(control_size(t));
    b.set_scrollbar_size(scrollbar_size(t));
    scrollbar(&mut b.scrollbar(), back);
    scrollbar(&mut b.hscrollbar(), back);
    let size = control_size(t);
    // FLTK fills the selected row as a plain rectangle: round it like every other selection.
    b.draw(move |b| {
        if b.size() == 0 && !empty.is_empty() {
            set_font(Font::Helvetica, size);
            let (x, y, w, h) = (b.x() + 10, b.y() + 4, b.w() - 20, b.h() - 8);
            label(empty, x, y, w, h, dim, Align::Center | Align::Wrap);
            return;
        }
        let line = b.value();
        if line < 1 {
            return;
        }
        set_font(Font::Helvetica, size);
        let row = height();
        let bar = |s: &Scrollbar, v: i32| if s.visible() { v } else { 0 };
        let (x, y) = (b.x() + 5, b.y() + 2);
        let w = b.w() - 10 - bar(&b.scrollbar(), b.scrollbar_size());
        let h = b.h() - 4 - bar(&b.hscrollbar(), b.scrollbar_size());
        let top = y + (line - 1) * row - b.position();
        if top + row <= y || top >= y + h {
            return;
        }
        push_clip(x, y, w, h);
        set_draw_color(sel);
        draw_rect(x, top, w, row);
        set_draw_color(back);
        for (dy, n) in [(0, 3), (1, 1), (2, 1)] {
            for yy in [top + dy, top + row - 1 - dy] {
                draw_line(x, yy, x + n - 1, yy);
                draw_line(x + w - n, yy, x + w - 1, yy);
            }
        }
        pop_clip();
    });
}

fn toggle_state<W: ButtonExt>(b: &W, t: &Theme) -> (Color, Color, Color) {
    let hover = b.active() && app::event_inside_widget(b);
    let (fill, line) = if b.value() {
        (t.color("accent_bg"), t.color("accent_bg"))
    } else if hover {
        (
            t.color("field"),
            Color::color_average(t.color("outline"), t.color("text"), 0.5),
        )
    } else {
        (
            t.color("field"),
            Color::color_average(t.color("outline"), t.color("text"), 0.8),
        )
    };
    let line = if b.has_focus() { t.color("ring") } else { line };
    let ink = t.color(if b.active() { "text" } else { "faint" });
    (fill, line, ink)
}

fn toggle_label<W: WidgetExt>(b: &W, side: i32, size: i32, ink: Color) {
    set_font(Font::Helvetica, size);
    set_draw_color(ink);
    draw_text2(
        &label_of(b),
        b.x() + side + 11,
        b.y(),
        b.w() - side - 11,
        b.h(),
        Align::Left | Align::Inside | Align::Wrap | Align::Clip,
    );
}

fn toggle<W: ButtonExt + WidgetBase>(b: &mut W, t: &Theme) {
    b.set_frame(FrameType::NoBox);
    b.set_label_size(control_size(t));
    b.super_draw(false);
    b.handle(|w, e| {
        if matches!(
            e,
            Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
        ) {
            // The parent repaints what lies behind the label.
            w.redraw();
        }
        false
    });
}

/// Styles a checkbox.
pub fn check(b: &mut CheckButton, t: &Theme) {
    toggle(b, t);
    let t = t.clone();
    b.draw(move |b| {
        let side = (t.size + 2).min(b.h() - 2);
        let (fill, line, ink) = toggle_state(b, &t);
        let (x, y) = (b.x() + 1, b.y() + (b.h() - side) / 2);
        surface(x, y, side, side, fill, line, 3);
        if b.value() {
            set_draw_color(t.color("accent_fg"));
            set_line_style(LineStyle::Solid, 2);
            let (cx, cy) = (x + side / 2, y + side / 2);
            draw_line(cx - 4, cy, cx - 1, cy + 3);
            draw_line(cx - 1, cy + 3, cx + 4, cy - 3);
            set_line_style(LineStyle::Solid, 0);
        }
        toggle_label(b, side, control_size(&t), ink);
    });
}

/// Styles a radio button.
pub fn radio(b: &mut RadioRoundButton, t: &Theme) {
    toggle(b, t);
    let t = t.clone();
    b.draw(move |b| {
        let side = (t.size + 2).min(b.h() - 2) | 1;
        let (fill, line, ink) = toggle_state(b, &t);
        let (x, y) = (b.x() + 1, b.y() + (b.h() - side) / 2);
        draw_circle_fill(x, y, side, line);
        draw_circle_fill(x + 1, y + 1, side - 2, fill);
        if b.value() {
            let dot = (side / 2 - 1) | 1;
            let at = (side - dot) / 2;
            draw_circle_fill(x + at, y + at, dot, t.color("accent_fg"));
        }
        toggle_label(b, side, control_size(&t), ink);
    });
}

/// Styles a number field with its two arrows.
pub fn spinner(s: &mut Spinner, t: &Theme) {
    label_gap(s, t);
    s.set_color(t.color("field"));
    s.set_text_color(t.color("field_fg"));
    s.set_text_size(control_size(t));
    if let Some(group) = s.as_group() {
        for (i, mut child) in group.into_iter().enumerate() {
            if i == 0 {
                child.set_frame(FrameType::ThinDownBox);
                child.set_color(t.color("field"));
                child.set_selection_color(t.color("sel_bg"));
            } else {
                child.set_frame(MINI);
                child.set_color(t.color("button"));
                child.set_selection_color(t.color("section"));
                child.clear_visible_focus();
            }
        }
    }
}

/// A menu that pops up at the pointer.
pub fn menu<M: MenuExt>(m: &mut M, t: &Theme) {
    m.set_menu_frame(POPUP);
    m.set_down_frame(MARK);
    m.set_color(t.color("menu"));
    m.set_text_color(t.color("menu_fg"));
    m.set_selection_color(t.color("sel_bg"));
    m.set_text_size(control_size(t));
}

/// Adds an entry to a menu that is read after it closes, with a line below it if `last` of its group. The flag has to
/// be there from the start: `set_mode` of fltk-rs 1.5 changes nothing.
pub fn menu_entry<M: MenuExt>(m: &mut M, name: &str, last: bool) {
    let flag = if last {
        MenuFlag::MenuDivider
    } else {
        MenuFlag::Normal
    };
    // As in `add_choice`, a slash in a name is no submenu.
    let name = name.replace('/', "\\/");
    m.add(&name, Shortcut::None, flag, |_| {});
}

/// The outline of a search field, with a magnifier in front of the `input` that lies in it.
pub fn search_box(f: &mut Frame, input: &fltk::input::Input, t: &Theme) {
    let (input, theme) = (input.clone(), t.clone());
    f.set_frame(FrameType::NoBox);
    f.draw(move |f| {
        let (x, y, h) = (f.x(), f.y(), f.h());
        let line = if input.has_focus() { "ring" } else { "outline" };
        let field = theme.color("field");
        surface(x, y, f.w(), h, field, theme.color(line), theme.radius);
        set_draw_color(theme.color("dim"));
        let (cx, cy) = (x + 13, y + h / 2 - 1);
        draw_circle(cx as f64, cy as f64, 4.0);
        draw_line(cx + 3, cy + 3, cx + 7, cy + 7);
    });
}

/// The outline of a field with a `button` at its left end, in front of the `input`.
pub fn button_field(f: &mut Frame, button: &Button, input: &fltk::input::Input, t: &Theme) {
    let (mut button, mut input, theme) = (button.clone(), input.clone(), t.clone());
    f.set_frame(FrameType::NoBox);
    f.draw(move |f| {
        let (x, y, h) = (f.x(), f.y(), f.h());
        let line = if input.has_focus() { "ring" } else { "outline" };
        let field = theme.color("field");
        surface(x, y, f.w(), h, field, theme.color(line), theme.radius);
        set_draw_color(theme.color("outline"));
        let edge = button.x() + button.w() + 2;
        draw_line(edge, y + 5, edge, y + h - 6);
        // They lie on the field and come later in the window, so this pass draws them again.
        button.redraw();
        input.redraw();
    });
}

/// The size of the screen, for limiting a dialog to it.
///
/// FLTK keeps the last of the modes that a Wayland desktop lists for a monitor, and COSMIC lists every one, so that a
/// large monitor may be reported as 640 x 480. A size too small for any desktop is therefore checked elsewhere.
pub fn screen_size() -> (i32, i32) {
    let (w, h) = app::screen_size();
    let owner = app::first_window().map_or((0, 0), |o| (o.w(), o.h()));
    let scale = app::first_window()
        .and_then(|o| Window::from_dyn_widget(&o))
        .map_or(1.0, |o| o.pixels_per_unit())
        .max(0.5);
    let monitor = || {
        crate::platform::smallest_monitor()
            .map(|(w, h)| ((w as f32 / scale) as i32, (h as f32 / scale) as i32))
    };
    believable_screen((w as i32, h as i32), owner, monitor)
}

fn believable_screen(
    told: (i32, i32),
    owner: (i32, i32),
    monitor: impl FnOnce() -> Option<(i32, i32)>,
) -> (i32, i32) {
    let fits = told.0 >= owner.0 && told.1 >= owner.1;
    if fits && told.0 >= 1024 && told.1 >= 600 {
        return told;
    }
    let (w, h) = monitor().unwrap_or((1280, 800));
    (w.max(owner.0).max(told.0), h.max(owner.1).max(told.1))
}

/// A modal window with the standard background, centered on the window it belongs to.
pub fn dialog(w: i32, h: i32, title: &str, t: &Theme) -> Window {
    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let owner = app::first_window().map(|o| (o.x() + o.w() / 2, o.y() + o.h() / 2));
    let mut win = Window::new(0, 0, w, h, None).center_screen();
    if let Some((cx, cy)) = owner {
        win.set_pos((cx - w / 2).max(0), (cy - h / 2).max(0));
    }
    win.set_label(title);
    win.make_modal(true);
    win.set_color(t.color("panel"));
    win
}

/// A picker window, which has no title bar on most desktops: it draws its own edge.
pub fn popup(win: &mut Window, t: &Theme) {
    win.set_frame(POPUP_WINDOW);
    win.set_color(t.color("panel"));
}

fn line(f: &mut Frame, font: Font, size: i32, color: Color) {
    f.set_label_font(font);
    f.set_label_size(size);
    f.set_label_color(color);
    f.set_align(Align::Inside | Align::Left | Align::Clip);
}

/// The bold line that names a dialog or a section.
pub fn heading(f: &mut Frame, t: &Theme) {
    line(f, Font::HelveticaBold, t.size.max(13), t.color("heading"));
}

/// Plain text next to or above a control.
pub fn caption(f: &mut Frame, t: &Theme) {
    line(f, Font::Helvetica, control_size(t), t.color("text"));
}

/// Secondary text. Wraps.
pub fn hint(f: &mut Frame, t: &Theme) {
    line(f, Font::Helvetica, hint_size(t), t.color("dim"));
    f.set_align(Align::Inside | Align::Left | Align::Wrap | Align::Clip);
}

/// One tab of the chat strip or the inspector. The caller draws the label.
pub fn tab(x: i32, y: i32, w: i32, h: i32, active: bool, hover: bool, t: &Theme) {
    let fill = t.color(match (active, hover) {
        (true, _) => "bg",
        (_, true) => "section",
        _ => "panel",
    });
    surface(x, y, w, h, fill, t.color("outline"), t.radius);
    if active {
        let inset = t.radius + 3;
        draw_rect_fill(
            x + inset,
            y + h - 3,
            (w - 2 * inset).max(1),
            2,
            t.color("accent"),
        );
    }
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
    // Unlike a widget's own label, this reads no symbols: `@` stays as it is.
    draw_text2(text, x, y, w, h, align | Align::Inside | Align::Clip);
}

/// A widget's label as the reader sees it, for widgets that draw their own.
pub fn label_of<W: WidgetExt>(w: &W) -> String {
    w.label().replace("@@", "@")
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
        match label_of(b).as_str() {
            "◧" => {
                draw_rounded_rect(cx - 8, cy - 6, 17, 13, 2);
                draw_line(cx - 3, cy - 5, cx - 3, cy + 5);
            }
            "◨" | "◨•" => {
                draw_rounded_rect(cx - 8, cy - 6, 17, 13, 2);
                draw_line(cx + 3, cy - 5, cx + 3, cy + 5);
                if b.label() == "◨•" {
                    draw_circle_fill(x + w - 8, y + 4, 5, accent);
                }
            }
            "≡" => {
                draw_line(cx - 6, cy - 4, cx + 6, cy - 4);
                draw_line(cx - 6, cy, cx + 6, cy);
                draw_line(cx - 6, cy + 4, cx + 6, cy + 4);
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

/// The look of an [`icon_button`].
#[derive(Clone, Copy, PartialEq)]
pub enum IconLook {
    /// Only the icon, until the pointer is over it.
    Plain,
    /// A plain one that is switched on.
    On,
    /// With the fill and edge of a [`button`].
    Raised,
    /// A round button.
    Round,
    /// A round button in the accent color.
    Accent,
}

/// A button that shows an icon on `back`, the color behind it.
pub fn icon_button(
    b: &mut Button,
    t: &Theme,
    back: &'static str,
    look: impl Fn() -> (&'static str, IconLook) + 'static,
) {
    use crate::theme::mix;
    let t = t.clone();
    redraw_on_hover(b);
    b.draw(move |b| {
        let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
        let hover = b.active() && app::event_inside_widget(b);
        let (icon, look) = look();
        let (back, text, accent) = (t.color(back), t.color("text"), t.color("accent"));
        let idle = t.color(if b.active() { "dim" } else { "faint" });
        draw_rect_fill(x, y, w, h, back);
        let (fill, ink) = match look {
            IconLook::Plain => (back, if hover { text } else { idle }),
            IconLook::On => (mix(accent, back, 0.18), accent),
            IconLook::Raised => (t.color("button"), t.color("button_fg")),
            IconLook::Round => (mix(text, back, 0.12), text),
            IconLook::Accent => (t.color("accent_bg"), t.color("accent_fg")),
        };
        let press = if b.value() { 0.2 } else { 0.1 };
        let fill = if hover { mix(ink, fill, press) } else { fill };
        let line = if b.has_focus() {
            t.color("ring")
        } else if look == IconLook::Raised {
            mix(ink, t.color("outline"), if hover { 0.35 } else { 0. })
        } else {
            fill
        };
        if matches!(look, IconLook::Round | IconLook::Accent) {
            set_draw_color(fill);
            draw_pie(x, y, w, h, 0., 360.);
            set_draw_color(line);
            draw_arc(x, y, w, h, 0., 360.);
        } else if fill != back || line != back {
            surface(x, y, w, h, fill, line, t.radius);
        }
        let size = (t.size + 3).min(h - 6);
        crate::icons::draw(icon, x + (w - size) / 2, y + (h - size) / 2, size, ink);
    });
}

fn redraw_on_hover<W: WidgetBase>(w: &mut W) {
    w.set_frame(FrameType::NoBox);
    w.super_draw(false);
    w.handle(|w, e| {
        if matches!(
            e,
            Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
        ) {
            w.redraw();
        }
        false
    });
}

/// Width of a control with [`flat`] around its text.
pub fn flat_width(text: &str, more: &str, t: &Theme) -> i32 {
    let gap = if more.is_empty() { 0 } else { 6 };
    set_font(Font::Helvetica, control_size(t));
    (width(text) + width(more)).ceil() as i32 + gap + 31
}

/// A dropdown without a border, for the row under the message box. `more` is dimmer.
fn flat<W: WidgetExt>(w: &W, text: &str, more: &str, t: &Theme) {
    let (x, y, bw, h) = (w.x(), w.y(), w.w(), w.h());
    let (back, ink) = (t.color("bg"), t.color("text"));
    let active = w.active();
    let hover = active && app::event_inside_widget(w);
    draw_rect_fill(x, y, bw, h, back);
    if hover || w.has_focus() {
        let fill = crate::theme::mix(ink, back, if hover { 0.1 } else { 0. });
        let line = if w.has_focus() { t.color("ring") } else { fill };
        surface(x, y, bw, h, fill, line, t.radius);
    }
    set_font(Font::Helvetica, control_size(t));
    let room = bw - 29;
    let text = truncate(text, room);
    let used = width(&text).ceil() as i32;
    let ink = t.color(if active { "text" } else { "faint" });
    label(&text, x + 8, y, room.min(used + 2), h, ink, Align::Left);
    let left = room - used - 6;
    if !more.is_empty() && left > 12 {
        let more = truncate(more, left);
        label(
            &more,
            x + 14 + used,
            y,
            left + 2,
            h,
            t.color("dim"),
            Align::Left,
        );
    }
    let (cx, cy) = (x + bw - 12, y + h / 2);
    set_draw_color(t.color(if active { "dim" } else { "faint" }));
    draw_line(cx - 3, cy - 1, cx, cy + 2);
    draw_line(cx, cy + 2, cx + 3, cy - 1);
}

/// A [`flat`] dropdown.
pub fn flat_choice(c: &mut Choice, t: &Theme) {
    redraw_on_hover(c);
    menu(c, t);
    let theme = t.clone();
    c.draw(move |w| flat(w, &w.choice().unwrap_or_default(), "", &theme));
}

/// A [`flat`] button. A tab in its label starts the dimmer part.
pub fn flat_button(b: &mut Button, t: &Theme) {
    redraw_on_hover(b);
    let theme = t.clone();
    b.draw(move |b| {
        let text = b.label();
        let (text, more) = text.split_once('\t').unwrap_or((&text, ""));
        flat(b, text, more, &theme);
    });
}

/// Covers the corners of a picture with the color behind it.
pub fn round_corners(x: i32, y: i32, w: i32, h: i32, r: i32, back: Color) {
    round_ends(x, y, w, h, r, back, (true, true));
}

/// [`round_corners`] on the left side, the right side or both.
pub fn round_ends(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: i32,
    back: Color,
    (left, right): (bool, bool),
) {
    set_draw_color(back);
    for row in 0..r {
        let up = r as f64 - row as f64 - 0.5;
        let gap = r - ((r * r) as f64 - up * up).max(0.).sqrt().round() as i32;
        if gap > 0 {
            for y in [y + row, y + h - 1 - row] {
                if left {
                    draw_rectf(x, y, gap, 1);
                }
                if right {
                    draw_rectf(x + w - gap, y, gap, 1);
                }
            }
        }
    }
}

/// Shared custom-drawn rounded dropdown surface used by `Choice` widgets across toolbars,
/// inspector cards, and modal dialogs so every dropdown looks consistent.
fn draw_choice_surface(w: &Choice, current_label: &str, t: &Theme) {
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
    choice_with(c, t, |w| w.choice().unwrap_or_default());
}

/// [`choice`] showing `text` instead of the picked menu entry.
pub fn choice_with(c: &mut Choice, t: &Theme, text: impl Fn(&Choice) -> String + 'static) {
    c.set_frame(FrameType::NoBox);
    c.super_draw(false);
    menu(c, t);
    label_gap(c, t);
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
        draw_choice_surface(w, &text(w), &theme);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_screen_size_is_not_believed() {
        let full = || Some((1920, 1080));
        assert_eq!(believable_screen((640, 480), (0, 0), full), (1920, 1080));
        assert_eq!(
            believable_screen((1280, 720), (1150, 700), full),
            (1280, 720)
        );
        // The main window is larger than the screen it is on.
        assert_eq!(
            believable_screen((1280, 720), (1900, 1000), full),
            (1920, 1080)
        );
        assert_eq!(
            believable_screen((640, 480), (900, 900), || None),
            (1280, 900)
        );
    }

    #[test]
    fn a_short_thumb_grows_and_still_reaches_both_ends() {
        assert_eq!(grown(0, 7, 500), (0, MIN_THUMB));
        assert_eq!(grown(493, 7, 500), (500 - MIN_THUMB, MIN_THUMB));
        assert_eq!(grown(100, 200, 500), (100, 200));
        // A tiny track keeps room to move in.
        assert_eq!(grown(0, 5, 40), (0, 20));
    }
}
