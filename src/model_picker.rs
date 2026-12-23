//! Reusable searchable, scrollable, bounded-height model selector widget (`ModelField`)
//! used in the composer bar, Inspector Status tab, Connections Manager, and Schema Editor.

use crate::{paint, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    draw,
    enums::{Align, CallbackTrigger, Color, Event, FrameType, Key},
    frame::Frame,
    group::Group,
    input::Input,
    window::Window,
};
use std::{cell::RefCell, rc::Rc};

const MAX_POPUP_LIST_H: i32 = 280;
const MIN_POPUP_W: i32 = 360;
const MAX_POPUP_W: i32 = 540;
const TRIGGER_W: i32 = 22;

type OnSelectCb = Rc<RefCell<Option<Box<dyn FnMut(String)>>>>;

/// Case-insensitive multi-token substring match (e.g. `"deepseek r1"` matches `"deepseek/deepseek-r1"`).
pub fn matches_model_query(model: &str, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let hay = model.to_ascii_lowercase();
    q.split_whitespace()
        .all(|tok| hay.contains(&tok.to_ascii_lowercase()))
}

/// Normalizes a raw typed or picked model label into a canonical model ID (`""` for Default).
pub fn normalize_model_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn display_model_value(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        "Default"
    } else {
        trimmed
    }
}

fn esc_browser(s: &str) -> String {
    s.replace('@', "@@")
}

/// Opens a bounded-height, searchable, scrollable model picker modal anchored near `(ax, ay, aw, ah)`.
/// Returns `Some(model_id)` (`""` for Default) if confirmed, or `None` if cancelled.
pub fn pick_model(
    anchor: Option<(i32, i32, i32, i32)>,
    current: &str,
    models: &[String],
    theme: &Theme,
) -> Option<String> {
    let total_items = models.len() + 1; // "Default" + models
    let row_h = (theme.size + 8).max(20);
    let search_h = (theme.size + 14).max(26);
    let footer_h = (theme.size + 6).max(18);
    let list_h = ((total_items as i32) * row_h + 8).clamp(row_h * 3 + 8, MAX_POPUP_LIST_H);
    let pad = 8;
    let win_h = pad + search_h + 6 + list_h + 4 + footer_h + pad;
    let win_w = anchor
        .map(|(_, _, aw, _)| aw.clamp(MIN_POPUP_W, MAX_POPUP_W))
        .unwrap_or(420);

    Group::set_current(None::<&Group>);
    let mut win = Window::new(0, 0, win_w, win_h, "Select model");
    if let Some((ax, ay, _aw, ah)) = anchor {
        let (sx, sy, sw, sh) = app::screen_work_area(app::screen_num(ax, ay));
        let px = ax.clamp(sx + 8, (sx + sw - win_w - 8).max(sx + 8));
        // Open below anchor if room, otherwise above it.
        let below_y = ay + ah + 2;
        let py = if below_y + win_h <= sy + sh - 8 {
            below_y
        } else {
            (ay - win_h - 2).clamp(sy + 8, (sy + sh - win_h - 8).max(sy + 8))
        };
        win.set_pos(px, py);
    } else {
        win = win.center_screen();
    }
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(300, 180, 760, 620);
    win.set_color(theme.color("panel"));

    let inner_w = win_w - pad * 2;
    let count_w = 96;
    let mut search = Input::new(pad, pad, (inner_w - count_w - 6).max(120), search_h, None);
    search.set_frame(FrameType::ThinDownBox);
    search.set_color(theme.color("field"));
    search.set_text_color(theme.color("field_fg"));
    search.set_cursor_color(theme.color("cursor"));
    search.set_text_size((theme.size - 1).max(11));
    search.set_tooltip("Type to filter models (space-separated tokens), Up/Down + Enter to select");
    search.set_trigger(CallbackTrigger::Changed);

    let mut count_lbl = Frame::new(pad + inner_w - count_w, pad, count_w, search_h, None);
    count_lbl.set_align(Align::Right | Align::Inside | Align::Clip);
    count_lbl.set_label_size((theme.size - 2).max(10));
    count_lbl.set_label_color(theme.color("dim"));

    let list_y = pad + search_h + 6;
    let mut list = HoldBrowser::new(pad, list_y, inner_w, list_h, None);
    list.set_color(theme.color("field"));
    list.set_label_color(theme.color("field_fg"));
    list.set_selection_color(theme.color("sel_bg"));
    list.set_text_size((theme.size - 1).max(11));
    list.set_frame(FrameType::ThinDownBox);
    list.set_scrollbar_size(paint::scrollbar_size(theme));
    win.resizable(&list);

    let mut hint = Frame::new(
        pad,
        list_y + list_h + 4,
        inner_w,
        footer_h,
        "Type to search · ↑/↓ navigate · Enter select · Esc cancel",
    );
    hint.set_align(Align::Left | Align::Inside | Align::Clip);
    hint.set_label_size((theme.size - 3).max(9));
    hint.set_label_color(theme.color("dim"));

    win.end();

    struct PickerState {
        all: Vec<String>,
        shown: Vec<String>,
        chosen: Option<String>,
    }

    let mut all = Vec::with_capacity(models.len() + 1);
    all.push(String::new()); // "" represents Default
    for m in models {
        let t = m.trim();
        if !t.is_empty() && !all.iter().any(|x| x == t) {
            all.push(t.to_string());
        }
    }
    let current_norm = normalize_model_value(current);
    let state = Rc::new(RefCell::new(PickerState {
        all,
        shown: Vec::new(),
        chosen: None,
    }));

    let populate = |query: &str,
                    st: &Rc<RefCell<PickerState>>,
                    list: &mut HoldBrowser,
                    count_lbl: &mut Frame,
                    prefer: Option<&str>| {
        let mut s = st.borrow_mut();
        s.shown.clear();
        list.clear();
        let matches: Vec<String> = s
            .all
            .iter()
            .filter(|id| matches_model_query(display_model_value(id), query))
            .cloned()
            .collect();
        for id in matches {
            let label = display_model_value(&id);
            list.add(&esc_browser(label));
            s.shown.push(id);
        }
        let total = s.all.len().saturating_sub(1);
        let matched = s
            .shown
            .len()
            .saturating_sub(usize::from(s.shown.first().is_some_and(String::is_empty)));
        count_lbl.set_label(&if query.trim().is_empty() {
            format!("{total} models")
        } else {
            format!("{matched}/{total}")
        });
        if !s.shown.is_empty() {
            let idx = prefer
                .and_then(|p| s.shown.iter().position(|x| x == p))
                .unwrap_or(0);
            list.select((idx + 1) as i32);
            list.middle_line((idx + 1) as i32);
        }
    };

    populate(
        "",
        &state,
        &mut list,
        &mut count_lbl,
        Some(current_norm.as_str()),
    );

    // Live search filtering
    {
        let st = state.clone();
        let mut list_ref = list.clone();
        let mut count_ref = count_lbl.clone();
        search.set_callback(move |inp| {
            populate(&inp.value(), &st, &mut list_ref, &mut count_ref, None);
        });
    }

    // Keyboard navigation from the search box
    {
        let st = state.clone();
        let mut list_ref = list.clone();
        let mut win_ref = win.clone();
        search.handle(move |inp, ev| {
            if ev != Event::KeyDown {
                return false;
            }
            match app::event_key() {
                Key::Down | Key::Up | Key::PageDown | Key::PageUp => {
                    let count = list_ref.size();
                    if count > 0 {
                        let cur = list_ref.value().max(1);
                        let step = match app::event_key() {
                            Key::Down => 1,
                            Key::Up => -1,
                            Key::PageDown => 8,
                            _ => -8,
                        };
                        let next = (cur + step).clamp(1, count);
                        list_ref.select(next);
                        list_ref.make_visible(next);
                    }
                    true
                }
                Key::Enter | Key::KPEnter => {
                    let line = list_ref.value();
                    let picked = {
                        let s = st.borrow();
                        if line > 0 {
                            s.shown.get((line - 1) as usize).cloned()
                        } else {
                            None
                        }
                    };
                    let val = picked.unwrap_or_else(|| normalize_model_value(&inp.value()));
                    st.borrow_mut().chosen = Some(val);
                    win_ref.hide();
                    true
                }
                Key::Escape => {
                    win_ref.hide();
                    true
                }
                _ => false,
            }
        });
    }

    // Single click on a row confirms selection immediately; Esc/Enter also work when list has focus.
    {
        let st = state.clone();
        let mut win_ref = win.clone();
        list.set_callback(move |br| {
            let line = br.value();
            if line > 0 {
                let picked = st.borrow().shown.get((line - 1) as usize).cloned();
                if let Some(val) = picked {
                    st.borrow_mut().chosen = Some(val);
                    win_ref.hide();
                }
            }
        });
    }
    {
        let st = state.clone();
        let mut win_ref = win.clone();
        list.handle(move |br, ev| {
            if ev == Event::KeyDown {
                match app::event_key() {
                    Key::Escape => {
                        win_ref.hide();
                        return true;
                    }
                    Key::Enter | Key::KPEnter => {
                        let line = br.value();
                        if line > 0 {
                            let picked = st.borrow().shown.get((line - 1) as usize).cloned();
                            if let Some(val) = picked {
                                st.borrow_mut().chosen = Some(val);
                                win_ref.hide();
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            false
        });
    }

    win.set_callback(|w| w.hide());
    win.show();
    win.wait_for_expose();
    search.take_focus().ok();
    while win.shown() {
        app::wait();
    }
    let result = state.borrow_mut().chosen.take();
    app::delete_widget(win);
    result
}

/// Compact editable model input paired with a `▾` button that opens `pick_model`.
/// Drop-in replacement for `InputChoice` across the app.
#[derive(Clone)]
pub struct ModelField {
    group: Group,
    bg: Frame,
    input: Input,
    trigger: Button,
    models: Rc<RefCell<Vec<String>>>,
    theme: Rc<RefCell<Option<Theme>>>,
    on_change: OnSelectCb,
}

impl Default for ModelField {
    fn default() -> Self {
        Self::new(0, 0, 180, 26, None)
    }
}

impl ModelField {
    pub fn new(x: i32, y: i32, w: i32, h: i32, label: Option<&str>) -> Self {
        let mut group = Group::new(x, y, w, h, label);
        group.set_frame(FrameType::NoBox);
        group.set_align(Align::Left);
        group.begin();

        let mut bg = Frame::new(x, y, w, h, None);
        bg.set_frame(FrameType::NoBox);

        let tw = TRIGGER_W.min((w / 3).max(18));
        let iw = (w - tw - 6).max(20);
        let mut input = Input::new(x + 6, y + 2, iw, (h - 4).max(14), None);
        input.set_frame(FrameType::FlatBox);
        input.set_trigger(CallbackTrigger::Release | CallbackTrigger::EnterKey);

        let mut trigger = Button::new(x + w - tw, y + 1, (tw - 1).max(14), (h - 2).max(14), None);
        trigger.set_frame(FrameType::NoBox);
        trigger.super_draw(false);
        trigger.clear_visible_focus();

        group.end();

        let models: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let theme: Rc<RefCell<Option<Theme>>> = Rc::new(RefCell::new(None));
        let on_change: OnSelectCb = Rc::new(RefCell::new(None));

        let mut field = Self {
            group,
            bg,
            input,
            trigger,
            models,
            theme,
            on_change,
        };
        field.wire_internal();
        field
    }

    fn wire_internal(&mut self) {
        let open_popup = {
            let mut input_ref = self.input.clone();
            let mut group_ref = self.group.clone();
            let models_ref = self.models.clone();
            let theme_ref = self.theme.clone();
            let on_change_ref = self.on_change.clone();
            move || {
                let t = theme_ref
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| Theme::from_config(&serde_json::Value::Null));
                let anchor = group_ref.top_window().map(|win| {
                    (
                        win.x() + group_ref.x(),
                        win.y() + group_ref.y(),
                        group_ref.w(),
                        group_ref.h(),
                    )
                });
                let cur = input_ref.value();
                let list = models_ref.borrow().clone();
                if let Some(chosen) = pick_model(anchor, &cur, &list, &t) {
                    input_ref.set_value(display_model_value(&chosen));
                    input_ref.redraw();
                    group_ref.redraw();
                    if let Ok(mut guard) = on_change_ref.try_borrow_mut() {
                        if let Some(cb) = guard.as_mut() {
                            cb(chosen);
                        }
                    }
                }
            }
        };

        {
            let mut open = open_popup.clone();
            self.trigger.set_callback(move |_| open());
        }
        {
            let on_change_ref = self.on_change.clone();
            self.input.set_callback(move |inp| {
                let norm = normalize_model_value(&inp.value());
                if let Ok(mut guard) = on_change_ref.try_borrow_mut() {
                    if let Some(cb) = guard.as_mut() {
                        cb(norm);
                    }
                }
            });
        }
        {
            let mut open = open_popup;
            let mut group_ref = self.group.clone();
            self.input.handle(move |inp, ev| {
                match ev {
                    Event::Focus => {
                        if inp.value().eq_ignore_ascii_case("default") {
                            let len = inp.value().len() as i32;
                            let _ = inp.set_position(len);
                            let _ = inp.set_mark(0);
                        }
                        group_ref.redraw();
                    }
                    Event::Unfocus | Event::Enter | Event::Leave => {
                        group_ref.redraw();
                    }
                    Event::KeyDown if app::event_key() == Key::Down => {
                        open();
                        return true;
                    }
                    _ => {}
                }
                false
            });
        }
    }

    pub fn set_on_change<F: FnMut(String) + 'static>(&mut self, cb: F) {
        *self.on_change.borrow_mut() = Some(Box::new(cb));
    }

    pub fn set_models(&mut self, models: Vec<String>) {
        *self.models.borrow_mut() = models;
    }

    pub fn set_value(&mut self, val: &str) {
        let display = display_model_value(val);
        if self.input.value() != display {
            self.input.set_value(display);
        }
    }

    /// Raw text value inside the input (`"Default"` or custom/model ID).
    pub fn value(&self) -> String {
        self.input.value()
    }

    /// Normalized model ID (`""` when blank or `"Default"`).
    pub fn normalized_value(&self) -> String {
        normalize_model_value(&self.input.value())
    }

    pub fn set_tooltip(&mut self, tip: &str) {
        self.input.set_tooltip(tip);
        self.trigger.set_tooltip("Search and select model (↓)");
    }

    pub fn has_focus(&self) -> bool {
        self.group.has_focus() || self.input.has_focus() || self.trigger.has_focus()
    }

    pub fn resize(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let tw = TRIGGER_W.min((w / 3).max(18));
        let iw = (w - tw - 6).max(20);
        self.group.resize(x, y, w, h);
        self.bg.resize(x, y, w, h);
        self.input.resize(x + 6, y + 2, iw, (h - 4).max(14));
        self.trigger
            .resize(x + w - tw, y + 1, (tw - 1).max(14), (h - 2).max(14));
    }

    pub fn show(&mut self) {
        self.group.show();
    }

    pub fn hide(&mut self) {
        self.group.hide();
    }

    pub fn activate(&mut self) {
        self.group.activate();
        self.input.activate();
        self.trigger.activate();
    }

    pub fn deactivate(&mut self) {
        self.group.deactivate();
        self.input.deactivate();
        self.trigger.deactivate();
    }

    /// Applies unified rounded dropdown styling matching `paint::choice`:
    /// `toolbar_style = true` uses button surface (composer/inspector),
    /// `false` uses field surface (modal dialogs like Connections & Schema Manager).
    pub fn apply_theme(&mut self, t: &Theme, toolbar_style: bool) {
        *self.theme.borrow_mut() = Some(t.clone());
        let text_sz = (t.size - 1).max(11);
        self.group.set_label_size(text_sz);
        self.group.set_label_color(t.color("text"));

        let base_bg = t.color(if toolbar_style { "button" } else { "field" });
        let base_fg = t.color(if toolbar_style { "text" } else { "field_fg" });
        self.input.set_frame(FrameType::FlatBox);
        self.input.set_color(base_bg);
        self.input.set_text_color(base_fg);
        self.input.set_cursor_color(t.color("cursor"));
        self.input.set_selection_color(t.color("sel_bg"));
        self.input.set_text_size(text_sz);

        {
            let theme = t.clone();
            let inp_ref = self.input.clone();
            let trig_ref = self.trigger.clone();
            self.bg.set_frame(FrameType::NoBox);
            self.bg.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                let active = inp_ref.active();
                let focused = inp_ref.has_focus() || trig_ref.has_focus();
                let hover =
                    active && (app::event_inside_widget(f) || app::event_inside_widget(&trig_ref));
                let fill = if !active {
                    theme.color("panel")
                } else {
                    base_bg
                };
                let stroke = if focused {
                    theme.color("ring")
                } else if hover {
                    Color::color_average(theme.color("outline"), base_fg, 0.65)
                } else {
                    theme.color("outline")
                };
                paint::surface(x, y, w, h, fill, stroke, theme.radius);
            });
        }

        let theme = t.clone();
        let inp_ref = self.input.clone();
        let mut grp_ref = self.group.clone();
        self.trigger.set_frame(FrameType::NoBox);
        self.trigger.super_draw(false);
        self.trigger.handle(move |_b, ev| {
            if matches!(
                ev,
                Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
            ) {
                grp_ref.redraw();
            }
            false
        });
        self.trigger.draw(move |b| {
            let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
            let active = b.active();
            let hover = active && app::event_inside_widget(b);
            let focused = inp_ref.has_focus();
            let fill = if !active {
                theme.color("panel")
            } else if hover {
                Color::color_average(base_bg, base_fg, 0.90)
            } else {
                base_bg
            };
            draw::draw_rect_fill(x, y + 1, (w - 1).max(1), (h - 2).max(1), fill);
            if hover || focused {
                draw::set_draw_color(Color::color_average(fill, theme.color("outline"), 0.55));
                draw::draw_line(x, y + 4, x, y + h - 4);
            }
            draw::set_draw_color(theme.color(if active { "dim" } else { "faint" }));
            let cx = x + w / 2;
            let cy = y + h / 2;
            draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
            draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
        });
    }

    /// Style for modal dialogs (scales cleanly with `theme.size`).
    pub fn apply_dialog_theme(&mut self, t: &Theme) {
        self.apply_theme(t, false);
    }

    pub fn redraw(&mut self) {
        self.group.redraw();
        self.bg.redraw();
        self.input.redraw();
        self.trigger.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_token_case_insensitive_model_search() {
        assert!(matches_model_query("deepseek/deepseek-chat-v3-0324", ""));
        assert!(matches_model_query(
            "deepseek/deepseek-chat-v3-0324",
            "DEEPSEEK v3"
        ));
        assert!(matches_model_query(
            "anthropic/claude-sonnet-4",
            "sonnet anth"
        ));
        assert!(!matches_model_query("openai/gpt-4.1", "claude"));
        assert_eq!(normalize_model_value("Default"), "");
        assert_eq!(normalize_model_value("  default "), "");
        assert_eq!(normalize_model_value(" openai/gpt-4.1 "), "openai/gpt-4.1");
    }
}
