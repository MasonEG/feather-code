//! Small widget constructors, styling, choice syncing and custom choice drawing.

use super::format::unique_labels;
use super::{ChoiceState, SharedState};
use crate::util::escape_menu_label;
use crate::{paint, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    draw,
    enums::{Align, Font, FrameType},
    frame::Frame,
    menu::Choice,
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

pub(super) fn make_section_header(text: &str) -> Button {
    let mut b = Button::default().with_label(text);
    b.set_frame(FrameType::NoBox);
    b.super_draw(false);
    b.clear_visible_focus();
    b
}

pub(super) fn make_info_line(wrap: bool) -> Frame {
    let mut f = Frame::default();
    f.set_align(if wrap {
        Align::Left | Align::Top | Align::Inside | Align::Wrap | Align::Clip
    } else {
        Align::Left | Align::Inside | Align::Clip
    });
    f
}

/// Measures the wrapped height of `text` inside `max_w` using FLTK's active font metrics,
/// bounded between 1 and `max_lines` so wrapped cards never clip or collide.
pub(super) fn measure_wrapped_height(
    text: &str,
    max_w: i32,
    font_size: i32,
    line_h: i32,
    max_lines: i32,
) -> i32 {
    if text.trim().is_empty() {
        return line_h;
    }
    draw::set_font(Font::Helvetica, font_size);
    let measured_h = draw::wrap_measure(text, (max_w - 6).max(24), false).1;
    let max_h = max_lines * line_h + 4;
    let min_h = line_h + 2;
    (measured_h + 4).clamp(min_h, max_h)
}

/// Custom-drawn collapsible card header with a vector chevron (`>` / `v`), bold title,
/// hover tint, and an optional dim right-aligned summary badge.
pub(super) fn draw_section_header(b: &Button, folded: bool, badge: &str, theme: &Theme) {
    let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
    let hovered = app::event_inside_widget(b);
    if hovered {
        paint::surface(
            x,
            y,
            w,
            h,
            theme.color("section"),
            theme.color("section"),
            theme.radius,
        );
    } else {
        draw::draw_rect_fill(x, y, w, h, theme.color("bg"));
    }
    // Crisp vector chevron matching the left sidebar's fold indicators.
    let cx = x + 6;
    let cy = y + h / 2;
    draw::set_draw_color(theme.color("dim"));
    if folded {
        draw::draw_line(cx - 2, cy - 4, cx + 2, cy);
        draw::draw_line(cx + 2, cy, cx - 2, cy + 4);
    } else {
        draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
        draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
    }

    // Only draw summary badge when collapsed so expanded headers never clip or clutter.
    let title_x = x + 16;
    let title_font = (theme.size - 1).max(11);
    let badge_font = (theme.size - 3).max(9);
    let mut badge_reserved = 0;
    let title_text = paint::label_of(b);
    draw::set_font(Font::HelveticaBold, title_font);
    let title_full_w = draw::measure(&title_text, false).0;
    let max_inner_w = (w - 18).max(24);
    if folded && !badge.is_empty() {
        draw::set_font(Font::Helvetica, badge_font);
        let (bw, _) = draw::measure(badge, false);
        let rem_w = max_inner_w - title_full_w - 8;
        if rem_w >= 24 {
            let draw_bw = bw.min(rem_w);
            badge_reserved = draw_bw + 8;
            paint::label(
                &paint::truncate(badge, draw_bw),
                x + w - draw_bw - 2,
                y,
                draw_bw,
                h,
                theme.color("dim"),
                Align::Right,
            );
        }
    }

    let title_w = (max_inner_w - badge_reserved).max(24);
    draw::set_font(Font::HelveticaBold, title_font);
    paint::label(
        &paint::truncate(&title_text, title_w),
        title_x,
        y,
        title_w,
        h,
        theme.color("heading"),
        Align::Left,
    );
}

/// Publish labels and return an owned menu only when FLTK needs a rebuild.
fn prepare_choice_items(
    state: &mut ChoiceState,
    items: &[(String, String)],
) -> Option<Vec<String>> {
    let labels = unique_labels(items);
    if state.labels == labels && state.values.iter().eq(items.iter().map(|i| &i.0)) {
        return None;
    }
    state.values = items.iter().map(|i| i.0.clone()).collect();
    state.labels = labels;
    Some(
        state
            .labels
            .iter()
            .map(|label| escape_menu_label(label))
            .collect(),
    )
}

pub(super) fn sync_choice_items(
    choice: &mut Choice,
    shared: &std::cell::RefCell<SharedState>,
    field: impl FnOnce(&mut SharedState) -> &mut ChoiceState,
    items: &[(String, String)],
    selected_value: &str,
) {
    // FLTK may draw synchronously during a menu change. Release the borrow
    // before clearing the menu, adding items or adjusting the selection.
    let menu = prepare_choice_items(field(&mut shared.borrow_mut()), items);
    let rebuild = menu.is_some();
    if let Some(labels) = menu {
        choice.clear();
        for label in labels {
            choice.add_choice(&label);
        }
    }
    if !items.is_empty() {
        let idx = items
            .iter()
            .position(|(v, _)| v == selected_value)
            .unwrap_or(0) as i32;
        if rebuild || choice.value() != idx {
            choice.set_value(idx);
        }
    }
}

/// Brings a list up to date without scrolling it, however often that is. `selected` counts from 0. The list goes to
/// that row only when it is `another` entry than before.
pub(super) fn refill(
    list: &mut HoldBrowser,
    rows: &[String],
    selected: Option<usize>,
    another: bool,
) {
    let line = selected.map_or(0, |i| i as i32 + 1);
    if list.size() as usize == rows.len() && (line > 0 || list.value() == 0) {
        for (i, row) in (1..).zip(rows) {
            if list.text(i).as_ref() != Some(row) {
                list.set_text(i, row);
            }
        }
        if list.value() != line {
            list.select(line);
        }
        return;
    }
    let place = list.position();
    // This, and selecting, scrolls.
    list.clear();
    for row in rows {
        list.add(row);
    }
    if line > 0 {
        list.select(line);
    }
    if !another {
        list.set_position(place);
    }
}

/// The unescaped label of the picked entry.
pub(super) fn choice_text(w: &Choice, labels: &[String]) -> String {
    let idx = w.value();
    if idx >= 0 {
        labels
            .get(idx as usize)
            .cloned()
            .or_else(|| w.choice())
            .unwrap_or_default()
    } else {
        w.choice().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn menu_rebuild_leaves_choice_labels_available_for_draw() {
        let shared = RefCell::new(SharedState::default());
        let items = [("a".into(), "A/B".into()), ("b".into(), "A/B".into())];
        let menu = prepare_choice_items(&mut shared.borrow_mut().backend_state, &items).unwrap();
        for (index, label) in menu.iter().enumerate() {
            let state = shared.borrow();
            assert_eq!(
                *label,
                escape_menu_label(&state.backend_state.labels[index])
            );
            assert_eq!(state.backend_state.values[index], items[index].0);
        }
        assert_ne!(menu[0], menu[1]);
        assert!(prepare_choice_items(&mut shared.borrow_mut().backend_state, &items).is_none());
        assert_eq!(
            prepare_choice_items(&mut shared.borrow_mut().backend_state, &[]),
            Some(vec![])
        );
    }
}
