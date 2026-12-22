//! Small widget constructors, styling, choice syncing and custom choice drawing.

use super::format::unique_labels;
use super::ChoiceState;
use crate::util::escape_menu_label;
use crate::{paint, Theme};
use fltk::prelude::*;
use fltk::{
    browser::HoldBrowser,
    draw,
    enums::{Align, Font, FrameType},
    frame::Frame,
    menu::Choice,
    text::TextDisplay,
};

pub(super) fn make_row_label(text: &str) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

pub(super) fn make_card() -> Frame {
    let mut f = Frame::default();
    f.set_frame(FrameType::NoBox);
    f
}

pub(super) fn make_card_header(text: &str) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

pub(super) fn make_info_line(wrap: bool) -> Frame {
    let mut f = Frame::default();
    f.set_align(if wrap {
        Align::Left | Align::Top | Align::Inside | Align::Wrap
    } else {
        Align::Left | Align::Inside | Align::Clip
    });
    f
}

pub(super) fn style_browser(b: &mut HoldBrowser, t: &Theme) {
    b.set_color(t.color("field"));
    b.set_label_color(t.color("field_fg"));
    b.set_selection_color(t.color("sel_bg"));
    b.set_text_size((t.size - 1).max(11));
    b.set_frame(FrameType::ThinDownBox);
    b.set_scrollbar_size((t.size - 2).clamp(9, 16));
}

pub(super) fn style_text_display(d: &mut TextDisplay, t: &Theme, mono: bool) {
    d.set_frame(FrameType::ThinDownBox);
    d.set_color(t.color("field"));
    d.set_text_color(t.color("field_fg"));
    d.set_selection_color(t.color("sel_bg"));
    d.set_text_font(if mono { Font::Courier } else { Font::Helvetica });
    d.set_text_size((t.size - 1).max(11));
    d.set_scrollbar_size((t.size - 2).clamp(9, 16));
}

pub(super) fn sync_choice_items(
    choice: &mut Choice,
    state: &mut ChoiceState,
    items: &[(String, String)],
    selected_value: &str,
) {
    let labels = unique_labels(items);
    let unchanged = state.labels == labels && state.values.iter().eq(items.iter().map(|i| &i.0));
    if !unchanged {
        choice.clear();
        for label in &labels {
            choice.add_choice(&escape_menu_label(label));
        }
        state.values = items.iter().map(|i| i.0.clone()).collect();
        state.labels = labels;
    }
    if !state.values.is_empty() {
        let idx = state
            .values
            .iter()
            .position(|v| v == selected_value)
            .unwrap_or(0) as i32;
        if !unchanged || choice.value() != idx {
            choice.set_value(idx);
        }
    }
}

pub(super) fn draw_choice_widget(w: &Choice, labels: &[String], theme: &Theme) {
    let (x, y, width, h) = (w.x(), w.y(), w.w(), w.h());
    paint::surface(
        x,
        y,
        width,
        h,
        theme.color("button"),
        theme.color(if w.has_focus() { "accent" } else { "outline" }),
        theme.radius,
    );
    draw::set_font(Font::Helvetica, theme.size - 1);
    let idx = w.value();
    let text = if idx >= 0 {
        labels
            .get(idx as usize)
            .cloned()
            .or_else(|| w.choice())
            .unwrap_or_default()
    } else {
        w.choice().unwrap_or_default()
    };
    paint::label(
        &paint::truncate(&text, width - 26),
        x + 8,
        y,
        width - 24,
        h,
        theme.color(if w.active() { "text" } else { "dim" }),
        Align::Left,
    );
    draw::set_draw_color(theme.color("dim"));
    let cx = x + width - 12;
    let cy = y + h / 2;
    draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
    draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
}
