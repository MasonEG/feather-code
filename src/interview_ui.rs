//! Native FLTK interactive interview modal and pure unit-testable state machine.
#![allow(dead_code)]

use crate::orchestrator::{
    build_interview_summary, InterviewAnswer, InterviewOption, InterviewQuestion, InterviewRequest,
    InterviewResponse, QuestionKind, DEFAULT_INTERVIEW_TIMEOUT_MS,
};
use crate::modal::{self, EmitTo};
use crate::theme::Theme;
use fltk::{
    app,
    button::{Button, CheckButton, RadioRoundButton},
    dialog, draw,
    enums::{Align, Color, Event, Font, FrameType, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::{Input, MultilineInput},
    prelude::*,
    text::{TextBuffer, TextDisplay, WrapMode},
    window::Window,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Escape `@` characters so FLTK does not interpret them as label formatting symbols.
pub fn fltk_escape(s: &str) -> String {
    s.replace('@', "@@")
}

fn bound_label(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let count = trimmed.chars().count();
    let bounded = if count > max_chars {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    } else {
        trimmed.to_string()
    };
    fltk_escape(&bounded)
}

fn option_output_value(opt: &InterviewOption) -> String {
    opt.value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(opt.label.as_str())
        .to_string()
}

fn match_option_index(options: &[InterviewOption], needle: &str) -> Option<usize> {
    let n = needle.trim();
    if n.is_empty() {
        return None;
    }
    options
        .iter()
        .position(|o| {
            o.value
                .as_deref()
                .map(str::trim)
                .is_some_and(|v| v == n)
                || o.label.trim() == n
        })
        .or_else(|| {
            options.iter().position(|o| {
                o.value
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|v| v.eq_ignore_ascii_case(n))
                    || o.label.trim().eq_ignore_ascii_case(n)
            })
        })
}

/// Per-question mutable answer state inside [`InterviewModalState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestionAnswerState {
    pub selected_indices: Vec<usize>,
    pub other_selected: bool,
    pub other_text: String,
    pub free_text: String,
}

impl QuestionAnswerState {
    fn from_question(q: &InterviewQuestion) -> Self {
        let mut st = Self::default();
        let Some(default_val) = &q.default else {
            return st;
        };

        let items: Vec<String> = match default_val {
            Value::String(s) => vec![s.clone()],
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };

        match q.kind {
            QuestionKind::Text => {
                if let Some(s) = default_val.as_str() {
                    st.free_text = s.to_string();
                } else {
                    let joined: Vec<&str> = items
                        .iter()
                        .map(String::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    st.free_text = joined.join(", ");
                }
            }
            QuestionKind::SingleChoice => {
                if let Some(first) = items.iter().map(|s| s.trim()).find(|s| !s.is_empty()) {
                    if let Some(idx) = match_option_index(&q.options, first) {
                        st.selected_indices = vec![idx];
                    } else if q.allow_other {
                        st.other_selected = true;
                        st.other_text = first.to_string();
                    }
                }
            }
            QuestionKind::MultiChoice => {
                let mut unmatched = Vec::new();
                for item in items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    if let Some(idx) = match_option_index(&q.options, item) {
                        if !st.selected_indices.contains(&idx) {
                            st.selected_indices.push(idx);
                        }
                    } else {
                        unmatched.push(item.to_string());
                    }
                }
                if !unmatched.is_empty() && q.allow_other {
                    st.other_selected = true;
                    st.other_text = unmatched.join(", ");
                }
            }
        }
        st
    }
}

/// Pure, display-independent state machine for the multi-question interview modal.
#[derive(Clone, Debug)]
pub struct InterviewModalState {
    pub request: InterviewRequest,
    pub current: usize,
    pub answers: Vec<QuestionAnswerState>,
    /// The answers as first shown, defaults included.
    initial: Vec<QuestionAnswerState>,
}

impl InterviewModalState {
    pub fn new(request: InterviewRequest) -> Self {
        let answers: Vec<_> = request
            .questions
            .iter()
            .map(QuestionAnswerState::from_question)
            .collect();
        Self {
            request,
            current: 0,
            initial: answers.clone(),
            answers,
        }
    }

    /// True once the user has changed any answer.
    pub fn is_answered(&self) -> bool {
        self.answers != self.initial
    }

    pub fn len(&self) -> usize {
        self.request.questions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.request.questions.is_empty()
    }

    pub fn is_first(&self) -> bool {
        self.current == 0
    }

    pub fn is_last(&self) -> bool {
        self.current + 1 >= self.len()
    }

    pub fn current_question(&self) -> Option<&InterviewQuestion> {
        self.request.questions.get(self.current)
    }

    pub fn current_answer(&self) -> Option<&QuestionAnswerState> {
        self.answers.get(self.current)
    }

    pub fn next(&mut self) -> bool {
        if self.current + 1 < self.len() {
            self.current += 1;
            true
        } else {
            false
        }
    }

    pub fn prev(&mut self) -> bool {
        if self.current > 0 {
            self.current -= 1;
            true
        } else {
            false
        }
    }

    pub fn go_to(&mut self, idx: usize) -> bool {
        if idx < self.len() {
            self.current = idx;
            true
        } else {
            false
        }
    }

    pub fn select_single(&mut self, opt_idx: usize) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::SingleChoice || opt_idx >= q.options.len() {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.selected_indices = vec![opt_idx];
            ans.other_selected = false;
        }
    }

    pub fn select_other_single(&mut self) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::SingleChoice || !q.allow_other {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.selected_indices.clear();
            ans.other_selected = true;
        }
    }

    pub fn toggle_multi(&mut self, opt_idx: usize) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::MultiChoice || opt_idx >= q.options.len() {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            if let Some(pos) = ans.selected_indices.iter().position(|&i| i == opt_idx) {
                ans.selected_indices.remove(pos);
            } else {
                ans.selected_indices.push(opt_idx);
                ans.selected_indices.sort_unstable();
            }
        }
    }

    pub fn set_multi(&mut self, opt_idx: usize, checked: bool) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::MultiChoice || opt_idx >= q.options.len() {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            if checked {
                if !ans.selected_indices.contains(&opt_idx) {
                    ans.selected_indices.push(opt_idx);
                    ans.selected_indices.sort_unstable();
                }
            } else {
                ans.selected_indices.retain(|&i| i != opt_idx);
            }
        }
    }

    pub fn toggle_other_multi(&mut self) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::MultiChoice || !q.allow_other {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.other_selected = !ans.other_selected;
        }
    }

    pub fn set_other_multi(&mut self, checked: bool) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::MultiChoice || !q.allow_other {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.other_selected = checked;
        }
    }

    pub fn set_other_text(&mut self, text: &str) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if !q.allow_other || q.kind == QuestionKind::Text {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.other_text = text.to_string();
        }
    }

    pub fn set_free_text(&mut self, text: &str) {
        let Some(q) = self.request.questions.get(self.current) else {
            return;
        };
        if q.kind != QuestionKind::Text {
            return;
        }
        if let Some(ans) = self.answers.get_mut(self.current) {
            ans.free_text = text.to_string();
        }
    }

    pub fn validate_question(&self, idx: usize) -> Result<(), String> {
        let Some(q) = self.request.questions.get(idx) else {
            return Err("Invalid question index".to_string());
        };
        let Some(ans) = self.answers.get(idx) else {
            return Err("Missing answer state".to_string());
        };
        match q.kind {
            QuestionKind::SingleChoice => {
                if ans.other_selected {
                    if ans.other_text.trim().is_empty() {
                        return Err("Please enter a value for 'Other'.".to_string());
                    }
                    return Ok(());
                }
                if ans.selected_indices.is_empty() && q.required {
                    return Err("Please select an option before continuing.".to_string());
                }
                Ok(())
            }
            QuestionKind::MultiChoice => {
                if ans.other_selected && ans.other_text.trim().is_empty() {
                    return Err("Please enter a value for 'Other'.".to_string());
                }
                let has_any = !ans.selected_indices.is_empty()
                    || (ans.other_selected && !ans.other_text.trim().is_empty());
                if !has_any && q.required {
                    return Err("Please select at least one option.".to_string());
                }
                Ok(())
            }
            QuestionKind::Text => {
                if q.required && ans.free_text.trim().is_empty() {
                    return Err("Please enter a response before continuing.".to_string());
                }
                Ok(())
            }
        }
    }

    pub fn validate_current(&self) -> Result<(), String> {
        self.validate_question(self.current)
    }

    pub fn validate_all(&self) -> Result<(), (usize, String)> {
        for idx in 0..self.request.questions.len() {
            if let Err(msg) = self.validate_question(idx) {
                return Err((idx, msg));
            }
        }
        Ok(())
    }

    pub fn cancel(&self) -> InterviewResponse {
        InterviewResponse {
            cancelled: true,
            timed_out: false,
            answers: BTreeMap::new(),
            summary: String::new(),
        }
    }

    pub fn timeout(&self) -> InterviewResponse {
        InterviewResponse {
            cancelled: false,
            timed_out: true,
            answers: BTreeMap::new(),
            summary: String::new(),
        }
    }

    pub fn submit(&self) -> Result<InterviewResponse, (usize, String)> {
        self.validate_all()?;
        let mut answers = BTreeMap::new();
        for (idx, q) in self.request.questions.iter().enumerate() {
            let st = &self.answers[idx];
            let answer = match q.kind {
                QuestionKind::SingleChoice => {
                    if st.other_selected && !st.other_text.trim().is_empty() {
                        let txt = st.other_text.trim().to_string();
                        InterviewAnswer {
                            selected: vec![txt.clone()],
                            text: txt.clone(),
                            value: Value::String(txt),
                        }
                    } else if let Some(&opt_idx) = st.selected_indices.first() {
                        let val = q
                            .options
                            .get(opt_idx)
                            .map(option_output_value)
                            .unwrap_or_default();
                        InterviewAnswer {
                            selected: vec![val.clone()],
                            text: String::new(),
                            value: Value::String(val),
                        }
                    } else {
                        InterviewAnswer {
                            selected: Vec::new(),
                            text: String::new(),
                            value: Value::Null,
                        }
                    }
                }
                QuestionKind::MultiChoice => {
                    let mut selected = Vec::new();
                    for &opt_idx in &st.selected_indices {
                        if let Some(opt) = q.options.get(opt_idx) {
                            selected.push(option_output_value(opt));
                        }
                    }
                    let mut text = String::new();
                    if st.other_selected && !st.other_text.trim().is_empty() {
                        let other_trimmed = st.other_text.trim().to_string();
                        text = other_trimmed.clone();
                        selected.push(other_trimmed);
                    }
                    let value =
                        Value::Array(selected.iter().map(|s| Value::String(s.clone())).collect());
                    InterviewAnswer {
                        selected,
                        text,
                        value,
                    }
                }
                QuestionKind::Text => {
                    let txt = st.free_text.trim().to_string();
                    InterviewAnswer {
                        selected: Vec::new(),
                        text: txt.clone(),
                        value: Value::String(txt),
                    }
                }
            };
            answers.insert(q.id.clone(), answer);
        }
        let mut resp = InterviewResponse {
            cancelled: false,
            timed_out: false,
            answers,
            summary: String::new(),
        };
        resp.summary = build_interview_summary(&self.request, &resp);
        Ok(resp)
    }
}

#[derive(Clone, Debug)]
enum ModalMsg {
    SelectSingle(usize, usize),
    SelectOtherSingle(usize),
    ToggleMulti(usize, usize, bool),
    ToggleOtherMulti(usize, bool),
    OtherText(usize, String),
    FreeText(usize, String),
    Prev,
    Next,
    Submit,
    SubmitKey,
    Cancel,
}

/// Decides whether Ctrl+Enter may submit. The window can open while the user is typing a message, so
/// that key press, and the text before it, may have been meant for the message box.
#[derive(Default)]
struct SubmitGuard {
    /// The user picked an option or moved between questions.
    engaged: bool,
    typed: bool,
    warned: Option<Duration>,
}

impl SubmitGuard {
    /// `now` is the time since the window opened.
    fn allow(&mut self, now: Duration) -> bool {
        let typed_here = self.typed && now >= Duration::from_secs(3);
        // Key repeat must not count as a second press.
        let confirmed = self
            .warned
            .is_some_and(|at| now.saturating_sub(at) >= Duration::from_millis(600));
        if self.engaged || typed_here || confirmed {
            return true;
        }
        self.warned.get_or_insert(now);
        false
    }
}

/// Height of `text` wrapped to `width` in the given font.
fn wrapped_height(text: &str, font: Font, size: i32, width: i32) -> i32 {
    draw::set_font(font, size);
    draw::wrap_measure(text, width, false).1.max(size + 4)
}

/// Read-only wrapped text that scrolls when it is taller than its box.
fn text_view(x: i32, y: i32, w: i32, h: i32, text: &str, theme: &Theme) -> TextDisplay {
    let mut buf = TextBuffer::default();
    buf.set_text(&text.replace('\0', "?"));
    let mut view = TextDisplay::new(x, y, w, h, "");
    view.set_buffer(buf);
    view.wrap_mode(WrapMode::AtBounds, 0);
    view.set_frame(FrameType::FlatBox);
    view.set_scrollbar_size(12);
    view.set_text_size(theme.size);
    view
}

struct QuestionPage {
    group: Group,
    other_input: Option<Input>,
}

fn format_remaining(rem: Duration) -> String {
    let secs = rem.as_secs();
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

fn submit_key(ev: Event, tx: &modal::Sender<ModalMsg>) -> bool {
    let hit = matches!(ev, Event::KeyDown | Event::Shortcut)
        && matches!(app::event_key(), Key::Enter | Key::KPEnter)
        && app::is_event_ctrl();
    if hit {
        tx.send(ModalMsg::SubmitKey);
    }
    hit
}

/// Show a native FLTK modal interview window for `req`, automatically closing with
/// `timed_out: true` when `req.timeout_ms` expires or `cancelled: true` if `shutdown_flag` trips.
pub fn show(
    tab_title: &str,
    caller_label: &str,
    req: &InterviewRequest,
    theme: &Theme,
    shutdown_flag: Option<&AtomicBool>,
) -> InterviewResponse {
    let timeout_ms = req.timeout_ms.unwrap_or(DEFAULT_INTERVIEW_TIMEOUT_MS);
    let deadline = if timeout_ms == 0 {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(timeout_ms))
    };
    show_with_deadline(tab_title, caller_label, req, theme, shutdown_flag, deadline)
}

/// Show a native FLTK modal interview window with an explicit optional `deadline`.
pub fn show_with_deadline(
    tab_title: &str,
    caller_label: &str,
    req: &InterviewRequest,
    theme: &Theme,
    shutdown_flag: Option<&AtomicBool>,
    deadline: Option<Instant>,
) -> InterviewResponse {
    let mut state = InterviewModalState::new(req.clone());
    if state.is_empty() {
        return state.cancel();
    }
    if shutdown_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
        return state.cancel();
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return state.timeout();
    }

    let win_title = if req.title.trim().is_empty() {
        "Interactive Interview".to_string()
    } else {
        req.title.trim().chars().take(80).collect()
    };

    let mut win = Window::new(0, 0, 680, 500, "").center_screen();
    win.set_label(&win_title);
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(520, 400, 980, 780);
    win.set_color(theme.color("panel"));

    let mut title_lbl = Frame::new(18, 12, 460, 26, "");
    title_lbl.set_label(&bound_label(
        if req.title.trim().is_empty() {
            "User Input Requested"
        } else {
            req.title.trim()
        },
        90,
    ));
    title_lbl.set_label_font(Font::HelveticaBold);
    title_lbl.set_label_size((theme.size + 2).min(20));
    title_lbl.set_label_color(theme.color("heading"));
    title_lbl.set_align(Align::Inside | Align::Left | Align::Clip);

    let mut progress_lbl = Frame::new(486, 12, 176, 26, "");
    progress_lbl.set_label_size((theme.size - 1).max(11));
    progress_lbl.set_label_color(theme.color("dim"));
    progress_lbl.set_align(Align::Inside | Align::Right | Align::Clip);

    let caller_text = format!(
        "Caller: {}  ·  Tab: {}",
        if caller_label.trim().is_empty() {
            "Main session"
        } else {
            caller_label.trim()
        },
        if tab_title.trim().is_empty() {
            "Session"
        } else {
            tab_title.trim()
        }
    );
    let mut caller_lbl = Frame::new(18, 38, 644, 20, "");
    caller_lbl.set_label(&bound_label(&caller_text, 120));
    caller_lbl.set_label_size((theme.size - 2).max(10));
    caller_lbl.set_label_color(theme.color("accent"));
    caller_lbl.set_align(Align::Inside | Align::Left | Align::Clip);

    let mut body_y = 64;
    if !req.description.trim().is_empty() {
        let text = req.description.trim();
        let size = (theme.size - 1).max(11);
        let h = (wrapped_height(text, Font::Helvetica, size, 616) + 8).min(84);
        let mut desc = text_view(18, 60, 644, h, text, theme);
        desc.set_color(theme.color("panel"));
        desc.set_text_size(size);
        desc.set_text_color(theme.color("dim"));
        body_y = 60 + h + 4;
    }

    let body_h = 414 - body_y;
    let body_container = Group::new(18, body_y, 644, body_h, None);
    win.resizable(&body_container);

    let (tx, rx) = modal::channel::<ModalMsg>();

    let mut pages = Vec::with_capacity(state.len());
    for (qi, q) in state.request.questions.iter().enumerate() {
        let ans = &state.answers[qi];
        let mut page = Group::new(18, body_y, 644, body_h, None);
        page.set_frame(FrameType::ThinDownBox);
        page.set_color(theme.color("bg"));

        let mut header_y = body_y + 12;
        if !q.header.trim().is_empty() {
            let mut badge = Frame::new(32, header_y, 616, 20, "");
            badge.set_label(&bound_label(&q.header, 80));
            badge.set_label_font(Font::HelveticaBold);
            badge.set_label_size((theme.size - 2).max(10));
            badge.set_label_color(theme.color("accent"));
            badge.set_align(Align::Inside | Align::Left | Align::Clip);
            header_y += 22;
        }

        let prompt_suffix = if q.required { " *" } else { " (optional)" };
        let prompt_full = format!("{}{}", q.prompt.trim(), prompt_suffix);
        let prompt_h = (wrapped_height(&prompt_full, Font::HelveticaBold, theme.size, 588) + 8)
            .min((body_y + body_h - header_y - 124).max(48));
        let mut prompt = text_view(32, header_y, 616, prompt_h, &prompt_full, theme);
        prompt.set_color(theme.color("bg"));
        prompt.set_text_font(Font::HelveticaBold);
        prompt.set_text_color(theme.color("heading"));

        let content_y = header_y + prompt_h + 6;
        let content_h = (body_y + body_h - 12 - content_y).max(100);
        let mut other_input_opt: Option<Input> = None;

        match q.kind {
            QuestionKind::Text => {
                let mut ml = MultilineInput::new(32, content_y, 616, content_h, "");
                ml.set_frame(FrameType::ThinDownBox);
                ml.set_color(theme.color("field"));
                ml.set_text_color(theme.color("field_fg"));
                ml.set_cursor_color(theme.color("cursor"));
                ml.set_text_size(theme.size);
                ml.set_value(&ans.free_text);
                ml.set_trigger(fltk::enums::CallbackTrigger::Changed);
                let t = tx.clone();
                ml.set_callback(move |w| {
                    t.send(ModalMsg::FreeText(qi, w.value()));
                });
                // A multi-line field would insert a line instead of submitting.
                let t = tx.clone();
                ml.handle(move |_, ev| submit_key(ev, &t));
            }
            QuestionKind::SingleChoice | QuestionKind::MultiChoice => {
                let mut scroll = Scroll::new(32, content_y, 616, content_h, None);
                scroll.set_type(ScrollType::Vertical);
                scroll.set_frame(FrameType::NoBox);
                scroll.set_color(theme.color("bg"));

                let mut cy = content_y + 4;
                for (oi, opt) in q.options.iter().enumerate() {
                    let row_lbl = bound_label(&opt.label, 1000);
                    let label_h =
                        (wrapped_height(&row_lbl, Font::Helvetica, theme.size, 560) + 6).max(24);
                    if q.kind == QuestionKind::SingleChoice {
                        let mut rb = RadioRoundButton::new(38, cy, 592, label_h, "");
                        rb.set_label(&row_lbl);
                        rb.set_align(Align::Inside | Align::Left | Align::Wrap);
                        rb.set_label_size(theme.size);
                        rb.set_label_color(theme.color("text"));
                        rb.set_selection_color(theme.color("accent"));
                        rb.set_value(ans.selected_indices.contains(&oi));
                        let t = tx.clone();
                        rb.set_callback(move |_| {
                            t.send(ModalMsg::SelectSingle(qi, oi));
                        });
                    } else {
                        let mut cb = CheckButton::new(38, cy, 592, label_h, "");
                        cb.set_label(&row_lbl);
                        cb.set_align(Align::Inside | Align::Left | Align::Wrap);
                        cb.set_label_size(theme.size);
                        cb.set_label_color(theme.color("text"));
                        cb.set_selection_color(theme.color("accent"));
                        cb.set_value(ans.selected_indices.contains(&oi));
                        let t = tx.clone();
                        cb.set_callback(move |w| {
                            t.send(ModalMsg::ToggleMulti(qi, oi, w.value()));
                        });
                    }
                    cy += label_h;
                    if !opt.description.trim().is_empty() {
                        let text = bound_label(&opt.description, 2000);
                        let size = (theme.size - 2).max(10);
                        let h = wrapped_height(&text, Font::Helvetica, size, 550) + 4;
                        let mut d = Frame::new(62, cy, 568, h, "");
                        d.set_label(&text);
                        d.set_label_size(size);
                        d.set_label_color(theme.color("dim"));
                        d.set_align(Align::Inside | Align::TopLeft | Align::Wrap);
                        cy += h;
                    }
                    cy += 4;
                }

                if q.allow_other {
                    if q.kind == QuestionKind::SingleChoice {
                        let mut orb = RadioRoundButton::new(38, cy, 130, 26, "Other:");
                        orb.set_label_size(theme.size);
                        orb.set_label_color(theme.color("text"));
                        orb.set_selection_color(theme.color("accent"));
                        orb.set_value(ans.other_selected);
                        let t = tx.clone();
                        orb.set_callback(move |_| {
                            t.send(ModalMsg::SelectOtherSingle(qi));
                        });
                    } else {
                        let mut ocb = CheckButton::new(38, cy, 130, 26, "Other:");
                        ocb.set_label_size(theme.size);
                        ocb.set_label_color(theme.color("text"));
                        ocb.set_selection_color(theme.color("accent"));
                        ocb.set_value(ans.other_selected);
                        let t = tx.clone();
                        ocb.set_callback(move |w| {
                            t.send(ModalMsg::ToggleOtherMulti(qi, w.value()));
                        });
                    }
                    let mut oin = Input::new(172, cy, 456, 26, "");
                    oin.set_frame(FrameType::ThinDownBox);
                    oin.set_color(theme.color("field"));
                    oin.set_text_color(theme.color("field_fg"));
                    oin.set_cursor_color(theme.color("cursor"));
                    oin.set_text_size(theme.size);
                    oin.set_value(&ans.other_text);
                    if !ans.other_selected {
                        oin.deactivate();
                    }
                    oin.set_trigger(fltk::enums::CallbackTrigger::Changed);
                    let t = tx.clone();
                    oin.set_callback(move |w| {
                        t.send(ModalMsg::OtherText(qi, w.value()));
                    });
                    other_input_opt = Some(oin);
                }

                scroll.end();
            }
        }

        page.end();
        if qi != 0 {
            page.hide();
        }
        pages.push(QuestionPage {
            group: page,
            other_input: other_input_opt,
        });
    }
    body_container.end();

    let mut err_lbl = Frame::new(18, 420, 644, 20, "");
    err_lbl.set_label_size((theme.size - 1).max(11));
    err_lbl.set_label_color(Color::from_rgb(220, 80, 80));
    err_lbl.set_align(Align::Inside | Align::Left | Align::Clip);

    let mut cancel_btn = Button::new(18, 448, 96, 32, "Cancel");
    let mut back_btn = Button::new(354, 448, 96, 32, "Back");
    let mut next_btn = Button::new(458, 448, 96, 32, "Next");
    let mut submit_btn = Button::new(562, 448, 100, 32, "Submit");
    crate::paint::button(&mut cancel_btn, theme, false);
    crate::paint::button(&mut back_btn, theme, false);
    crate::paint::button(&mut next_btn, theme, false);
    crate::paint::button(&mut submit_btn, theme, true);
    submit_btn.set_tooltip("Submit (Ctrl+Enter)");

    win.end();

    cancel_btn.emit_to(&tx, ModalMsg::Cancel);
    back_btn.emit_to(&tx, ModalMsg::Prev);
    next_btn.emit_to(&tx, ModalMsg::Next);
    submit_btn.emit_to(&tx, ModalMsg::Submit);

    // The loop below closes the window, after asking when there are answers to lose.
    win.set_callback({
        let tx = tx.clone();
        move |_| tx.send(ModalMsg::Cancel)
    });
    win.handle(move |_, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            tx.send(ModalMsg::Cancel);
            return true;
        }
        submit_key(ev, &tx)
    });

    let update_chrome = |st: &InterviewModalState,
                         pages: &mut [QuestionPage],
                         progress: &mut Frame,
                         back: &mut Button,
                         next: &mut Button,
                         submit: &mut Button| {
        for (idx, p) in pages.iter_mut().enumerate() {
            if idx == st.current {
                p.group.show();
            } else {
                p.group.hide();
            }
            if let Some(ref mut oin) = p.other_input {
                if st.answers[idx].other_selected {
                    oin.activate();
                } else {
                    oin.deactivate();
                }
            }
        }
        let rem_str = deadline
            .map(|d| format!(" · {}", format_remaining(d.saturating_duration_since(Instant::now()))))
            .unwrap_or_default();
        progress.set_label(&format!(
            "Question {} of {}{}",
            st.current + 1,
            st.len(),
            rem_str
        ));
        if st.is_first() {
            back.deactivate();
        } else {
            back.activate();
        }
        if st.is_last() {
            next.deactivate();
            submit.activate();
        } else {
            next.activate();
        }
    };

    update_chrome(
        &state,
        &mut pages,
        &mut progress_lbl,
        &mut back_btn,
        &mut next_btn,
        &mut submit_btn,
    );

    let mut result: Option<InterviewResponse> = None;
    let mut last_tick = Instant::now();
    let mut guard = SubmitGuard::default();
    let opened = Instant::now();
    win.show();

    while win.shown() {
        app::wait_for(0.05).ok();

        if shutdown_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            result = Some(state.cancel());
            win.hide();
            break;
        }

        if let Some(dl) = deadline {
            let now = Instant::now();
            if now >= dl {
                result = Some(state.timeout());
                win.hide();
                break;
            }
            if now.duration_since(last_tick) >= Duration::from_secs(1) {
                last_tick = now;
                progress_lbl.set_label(&format!(
                    "Question {} of {} · {}",
                    state.current + 1,
                    state.len(),
                    format_remaining(dl.saturating_duration_since(now))
                ));
            }
        }

        while let Some(msg) = rx.recv() {
            if result.is_some() {
                break;
            }
            match msg {
                ModalMsg::OtherText(..) | ModalMsg::FreeText(..) => guard.typed = true,
                ModalMsg::SubmitKey | ModalMsg::Submit | ModalMsg::Cancel => {}
                _ => guard.engaged = true,
            }
            let msg = match msg {
                ModalMsg::SubmitKey if guard.allow(opened.elapsed()) => ModalMsg::Submit,
                other => other,
            };
            match msg {
                ModalMsg::SelectSingle(qi, oi) => {
                    state.go_to(qi);
                    state.select_single(oi);
                    err_lbl.set_label("");
                    if let Some(ref mut oin) = pages[qi].other_input {
                        oin.deactivate();
                    }
                }
                ModalMsg::SelectOtherSingle(qi) => {
                    state.go_to(qi);
                    state.select_other_single();
                    err_lbl.set_label("");
                    if let Some(ref mut oin) = pages[qi].other_input {
                        oin.activate();
                        let _ = oin.take_focus();
                    }
                }
                ModalMsg::ToggleMulti(qi, oi, checked) => {
                    state.go_to(qi);
                    state.set_multi(oi, checked);
                    err_lbl.set_label("");
                }
                ModalMsg::ToggleOtherMulti(qi, checked) => {
                    state.go_to(qi);
                    state.set_other_multi(checked);
                    err_lbl.set_label("");
                    if let Some(ref mut oin) = pages[qi].other_input {
                        if checked {
                            oin.activate();
                            let _ = oin.take_focus();
                        } else {
                            oin.deactivate();
                        }
                    }
                }
                ModalMsg::OtherText(qi, txt) => {
                    state.go_to(qi);
                    state.set_other_text(&txt);
                    err_lbl.set_label("");
                }
                ModalMsg::FreeText(qi, txt) => {
                    state.go_to(qi);
                    state.set_free_text(&txt);
                    err_lbl.set_label("");
                }
                ModalMsg::Prev => {
                    err_lbl.set_label("");
                    state.prev();
                    update_chrome(
                        &state,
                        &mut pages,
                        &mut progress_lbl,
                        &mut back_btn,
                        &mut next_btn,
                        &mut submit_btn,
                    );
                    win.redraw();
                }
                ModalMsg::Next => {
                    if let Err(msg) = state.validate_current() {
                        err_lbl.set_label(&fltk_escape(&msg));
                    } else {
                        err_lbl.set_label("");
                        state.next();
                        update_chrome(
                            &state,
                            &mut pages,
                            &mut progress_lbl,
                            &mut back_btn,
                            &mut next_btn,
                            &mut submit_btn,
                        );
                        win.redraw();
                    }
                }
                ModalMsg::Submit => match state.submit() {
                    Ok(resp) => {
                        result = Some(resp);
                        win.hide();
                    }
                    Err((bad_idx, msg)) => {
                        state.go_to(bad_idx);
                        update_chrome(
                            &state,
                            &mut pages,
                            &mut progress_lbl,
                            &mut back_btn,
                            &mut next_btn,
                            &mut submit_btn,
                        );
                        err_lbl.set_label(&fltk_escape(&msg));
                        win.redraw();
                    }
                },
                ModalMsg::SubmitKey => {
                    err_lbl.set_label("Press Ctrl+Enter again to send these answers.");
                }
                ModalMsg::Cancel => {
                    if state.is_answered()
                        && dialog::choice2_default(
                            "Discard your answers?\nThe agent will continue without them.",
                            "Keep answering",
                            "Discard",
                            "",
                        ) != Some(1)
                    {
                        continue;
                    }
                    result = Some(state.cancel());
                    win.hide();
                }
            }
        }
    }

    let final_resp = result.unwrap_or_else(|| state.cancel());
    app::delete_widget(win);
    final_resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::parse_interview_request;
    use serde_json::json;

    fn sample_request() -> InterviewRequest {
        parse_interview_request(&json!({
            "title": "Design Decisions",
            "description": "Confirm architecture choices.",
            "questions": [
                {
                    "id": "auth",
                    "prompt": "Which auth provider?",
                    "kind": "single_choice",
                    "options": [
                        {"label": "OAuth2", "value": "oauth2", "description": "Standard tokens"},
                        {"label": "Session Cookie", "value": "cookie"}
                    ],
                    "allow_other": true,
                    "default": "oauth2"
                },
                {
                    "id": "targets",
                    "prompt": "Which targets?",
                    "kind": "multi_choice",
                    "options": ["Linux", "macOS", "Windows"],
                    "allow_other": true,
                    "default": ["Linux", "FreeBSD"]
                },
                {
                    "id": "notes",
                    "prompt": "Any extra constraints?",
                    "kind": "text",
                    "required": true
                },
                {
                    "id": "opt_note",
                    "prompt": "Optional note",
                    "kind": "text",
                    "required": false
                }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn default_prefill_navigation_and_submit_summary() {
        let mut st = InterviewModalState::new(sample_request());
        assert_eq!(st.len(), 4);
        assert!(st.is_first());
        assert!(!st.is_last());

        // Q1 pre-filled with "oauth2" (index 0)
        assert_eq!(st.current_answer().unwrap().selected_indices, vec![0]);
        assert!(!st.current_answer().unwrap().other_selected);

        // Navigate to Q2: pre-filled with Linux (0) and Other="FreeBSD"
        assert!(st.next());
        assert_eq!(st.current, 1);
        assert_eq!(st.current_answer().unwrap().selected_indices, vec![0]);
        assert!(st.current_answer().unwrap().other_selected);
        assert_eq!(st.current_answer().unwrap().other_text, "FreeBSD");

        // Toggle macOS (1) on Q2
        st.toggle_multi(1);
        assert_eq!(st.current_answer().unwrap().selected_indices, vec![0, 1]);

        // Navigate to Q3 (required text): validation fails while empty
        assert!(st.next());
        assert!(st.validate_current().is_err());
        let submit_err = st.submit().unwrap_err();
        assert_eq!(submit_err.0, 2);

        st.set_free_text("  Keep idle memory low  ");
        assert!(st.validate_current().is_ok());

        // Navigate to Q4 (optional text) and submit without typing
        assert!(st.next());
        assert!(st.is_last());
        assert!(!st.next());
        assert!(st.validate_current().is_ok());

        // Prev back to Q1 and switch to Other
        assert!(st.go_to(0));
        st.select_other_single();
        assert!(st.validate_current().is_err());
        st.set_other_text("mTLS");
        assert!(st.validate_current().is_ok());

        let resp = st.submit().expect("submit should succeed");
        assert!(!resp.cancelled);
        assert!(!resp.timed_out);
        assert_eq!(resp.answers["auth"].selected, vec!["mTLS"]);
        assert_eq!(resp.answers["auth"].text, "mTLS");
        assert_eq!(resp.answers["auth"].value, json!("mTLS"));
        assert_eq!(
            resp.answers["targets"].selected,
            vec!["Linux", "macOS", "FreeBSD"]
        );
        assert_eq!(
            resp.answers["targets"].value,
            json!(["Linux", "macOS", "FreeBSD"])
        );
        assert_eq!(resp.answers["notes"].text, "Keep idle memory low");
        assert_eq!(resp.answers["opt_note"].text, "");
        assert!(resp.summary.contains("Q: Which auth provider?\nA: mTLS"));
        assert!(resp
            .summary
            .contains("Q: Which targets?\nA: Linux, macOS, FreeBSD"));
        assert!(resp
            .summary
            .contains("Q: Any extra constraints?\nA: Keep idle memory low"));
    }

    #[test]
    fn cancel_timeout_and_required_choice_validation() {
        let req = parse_interview_request(&json!({
            "questions": [
                {
                    "id": "choice",
                    "prompt": "Pick one",
                    "kind": "single_choice",
                    "options": ["A", "B"],
                    "allow_other": false
                }
            ]
        }))
        .unwrap();

        let mut st = InterviewModalState::new(req);
        // No selection -> invalid
        assert_eq!(st.submit().unwrap_err().0, 0);

        // allow_other=false ignores select_other_single
        st.select_other_single();
        assert!(!st.current_answer().unwrap().other_selected);

        // Cancel & Timeout return empty summary
        let cancelled = st.cancel();
        assert!(cancelled.cancelled);
        assert!(!cancelled.timed_out);
        assert!(cancelled.answers.is_empty());
        assert!(cancelled.summary.is_empty());

        let timed = st.timeout();
        assert!(!timed.cancelled);
        assert!(timed.timed_out);
        assert!(timed.answers.is_empty());
        assert!(timed.summary.is_empty());
    }

    #[test]
    fn answers_are_worth_a_question_only_once_changed() {
        let mut st = InterviewModalState::new(sample_request());
        // Defaults and moving around are not answers.
        assert!(!st.is_answered());
        st.next();
        assert!(!st.is_answered());
        st.toggle_multi(1);
        assert!(st.is_answered());
        st.toggle_multi(1);
        assert!(!st.is_answered());
    }

    #[test]
    fn ctrl_enter_meant_for_the_message_box_does_not_submit() {
        let ms = Duration::from_millis;
        // Opened mid-sentence: the rest of it lands in the field, then Ctrl+Enter.
        let mut g = SubmitGuard { typed: true, ..Default::default() };
        assert!(!g.allow(ms(400)));
        assert!(!g.allow(ms(450)), "key repeat");
        assert!(g.allow(ms(1100)), "pressed again");

        assert!(!SubmitGuard::default().allow(ms(60_000)), "defaults need a second press");
        assert!(SubmitGuard { typed: true, ..Default::default() }.allow(ms(3000)));
        assert!(SubmitGuard { engaged: true, ..Default::default() }.allow(ms(100)));
    }

    #[test]
    fn fltk_escape_doubles_at_signs() {
        assert_eq!(fltk_escape("foo@bar@@baz"), "foo@@bar@@@@baz");
    }
}
