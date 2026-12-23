//! Modal dialogs: context file editor, recent commits viewer and budget limits.

use super::format::{
    compute_diff_display_buffers, esc, format_bytes, format_context_row_detailed,
    parse_budget_inputs,
};
use super::types::BudgetInputValues;
use super::widgets::{style_browser, style_text_display};
use crate::git_ops::{ContextEntry, ContextKind};
use crate::{modal, modal::EmitTo, paint, sys, theme, transcript, util, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    dialog,
    enums::{Align, CallbackTrigger, Event, Font, FrameType, Key},
    frame::Frame,
    input::Input,
    menu::Choice,
    text::{TextBuffer, TextDisplay, TextEditor, WrapMode},
    window::Window,
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};

/// Built-in FLTK `TextEditor` modal for editing a context/rule file and saving atomically.
/// Returns `Ok(true)` if saved, `Ok(false)` if cancelled.
pub fn edit_context_file_dialog(path: &Path, theme: &Theme) -> Result<bool, String> {
    let initial = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Context file");
    let title = format!("Edit {fname}");

    let mut win = Window::new(0, 0, 740, 540, "").center_screen();
    win.set_label(&title);
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(460, 320, 1400, 1000);
    win.set_color(theme.color("panel"));

    let mut path_lbl = Frame::new(14, 10, 712, 22, "");
    path_lbl.set_label(&esc(&path.display().to_string()));
    path_lbl.set_align(Align::Left | Align::Inside | Align::Clip);
    path_lbl.set_label_size((theme.size - 2).max(11));
    path_lbl.set_label_color(theme.color("dim"));

    let mut buf = TextBuffer::default();
    buf.can_undo(true);
    buf.set_text(&initial);

    let mut editor = TextEditor::new(14, 36, 712, 446, None);
    editor.set_buffer(buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    editor.set_frame(FrameType::ThinDownBox);
    editor.set_color(theme.color("field"));
    editor.set_text_color(theme.color("field_fg"));
    editor.set_cursor_color(theme.color("cursor"));
    editor.set_selection_color(theme.color("sel_bg"));
    editor.set_text_font(Font::Courier);
    editor.set_text_size((theme.mono_size - 1).max(10));
    editor.set_scrollbar_size(paint::scrollbar_size(theme));
    win.resizable(&editor);

    let mut btn_cancel = Button::new(518, 494, 98, 32, "Cancel");
    let mut btn_save = Button::new(626, 494, 100, 32, "Save");
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_save, theme, true);
    win.end();

    let saved = Rc::new(Cell::new(false));
    let target_path = path.to_path_buf();
    let mut do_save = {
        let saved = saved.clone();
        let buf = buf.clone();
        let mut win_ref = win.clone();
        move || match sys::write_atomic(&target_path, buf.text().as_bytes()) {
            Ok(()) => {
                saved.set(true);
                win_ref.hide();
            }
            Err(e) => {
                dialog::alert_default(&theme::safe_dialog_text(&format!("Failed to save: {e}")));
            }
        }
    };

    {
        let mut do_save_btn = do_save.clone();
        btn_save.set_callback(move |_| do_save_btn());
    }
    // Cancel, Escape and the close button all ask before dropping edits.
    let may_close = {
        let buf = buf.clone();
        let fname = fname.to_string();
        move || {
            if buf.text() == initial {
                return true;
            }
            let prompt = format!("Discard your changes to {fname}?");
            dialog::choice2_default(
                &theme::safe_dialog_text(&prompt),
                "Keep editing",
                "Discard",
                "",
            ) == Some(1)
        }
    };
    {
        let may_close = may_close.clone();
        btn_cancel.set_callback(move |b| {
            if let Some(mut w) = b.window() {
                if may_close() {
                    w.hide();
                }
            }
        });
    }
    {
        let may_close = may_close.clone();
        win.set_callback(move |w| {
            if may_close() {
                w.hide();
            }
        });
    }
    win.handle(move |w, ev| {
        if ev == Event::KeyDown {
            let key = app::event_key();
            if key == Key::Escape {
                if may_close() {
                    w.hide();
                }
                return true;
            }
            if app::is_event_ctrl() && (key == Key::from_char('s') || key == Key::from_char('S')) {
                do_save();
                return true;
            }
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    editor.set_buffer(None);
    app::delete_widget(win);
    Ok(saved.get())
}

/// Interactive view for browsing, filtering, previewing, revealing, and editing Active Context & Rules entries.
/// Returns `true` if any file was saved so the caller can refresh its context scan.
pub fn show_context_manager_dialog(entries: &[ContextEntry], theme: &Theme) -> bool {
    let mut items: Vec<ContextEntry> = entries.to_vec();
    items.sort_by(|a, b| {
        b.active_for_backend
            .cmp(&a.active_for_backend)
            .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });

    let mut win = Window::new(0, 0, 780, 540, "Active Context & Rules").center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(520, 380, 1400, 1000);
    win.set_color(theme.color("panel"));

    #[derive(Clone)]
    enum CtxMsg {
        FilterChanged,
        Select,
        Edit,
        Reveal,
        CopyPath,
        Close,
    }
    let (tx, rx) = modal::channel::<CtxMsg>();

    let mut search = Input::new(14, 12, 370, 26, None);
    search.set_frame(FrameType::ThinDownBox);
    search.set_color(theme.color("field"));
    search.set_text_color(theme.color("field_fg"));
    search.set_cursor_color(theme.color("cursor"));
    search.set_text_size((theme.size - 1).max(11));
    search.set_tooltip("Filter by filename, path, or scope");
    search.set_trigger(CallbackTrigger::Changed);
    search.emit_to(&tx, CtxMsg::FilterChanged);

    let mut kind_choice = Choice::new(394, 12, 134, 26, None);
    for opt in ["All kinds", "Rules", "Skills", "Commands", "Agents"] {
        kind_choice.add_choice(opt);
    }
    kind_choice.set_value(0);
    paint::choice(&mut kind_choice, theme);
    kind_choice.emit_to(&tx, CtxMsg::FilterChanged);

    let mut active_only = CheckButton::new(538, 12, 118, 26, "Active only");
    active_only.set_label_size((theme.size - 1).max(11));
    active_only.set_label_color(theme.color("text"));
    active_only.set_color(theme.color("panel"));
    active_only.emit_to(&tx, CtxMsg::FilterChanged);

    let mut count_lbl = Frame::new(660, 12, 106, 26, None);
    count_lbl.set_align(Align::Right | Align::Inside | Align::Clip);
    count_lbl.set_label_size((theme.size - 2).max(10));
    count_lbl.set_label_color(theme.color("dim"));

    let mut list = HoldBrowser::new(14, 46, 752, 200, None);
    style_browser(&mut list, theme);
    {
        let tx = tx.clone();
        list.set_callback(move |_| {
            if app::event_clicks() {
                tx.send(CtxMsg::Edit);
            } else {
                tx.send(CtxMsg::Select);
            }
        });
    }

    let mut meta_lbl = Frame::new(14, 252, 752, 22, None);
    meta_lbl.set_align(Align::Left | Align::Inside | Align::Clip);
    meta_lbl.set_label_size((theme.size - 2).max(10));
    meta_lbl.set_label_color(theme.color("dim"));

    let mut preview_buf = TextBuffer::default();
    preview_buf.can_undo(false);
    let mut preview = TextDisplay::new(14, 278, 752, 206, None);
    preview.set_buffer(preview_buf.clone());
    preview.wrap_mode(WrapMode::AtBounds, 0);
    preview.show_cursor(false);
    style_text_display(&mut preview, theme, true);
    win.resizable(&preview);

    let edit_w = paint::button_width("Edit…", theme, true, 96);
    let rev_w = paint::button_width("Reveal in Files", theme, false, 120);
    let copy_w = paint::button_width("Copy Path", theme, false, 96);
    let close_w = paint::button_width("Close", theme, false, 90);
    let mut btn_edit = Button::new(14, 496, edit_w, 30, "Edit…");
    let mut btn_reveal = Button::new(14 + edit_w + 8, 496, rev_w, 30, "Reveal in Files");
    let mut btn_copy = Button::new(14 + edit_w + rev_w + 16, 496, copy_w, 30, "Copy Path");
    let mut btn_close = Button::new(766 - close_w, 496, close_w, 30, "Close");
    paint::button(&mut btn_edit, theme, true);
    paint::button(&mut btn_reveal, theme, false);
    paint::button(&mut btn_copy, theme, false);
    paint::button(&mut btn_close, theme, false);
    btn_edit.emit_to(&tx, CtxMsg::Edit);
    btn_reveal.emit_to(&tx, CtxMsg::Reveal);
    btn_copy.emit_to(&tx, CtxMsg::CopyPath);
    btn_close.emit_to(&tx, CtxMsg::Close);

    win.end();
    win.set_callback(|w| w.hide());
    {
        let tx = tx.clone();
        let search_ref = search.clone();
        win.handle(move |w, ev| {
            if ev == Event::KeyDown {
                let key = app::event_key();
                if key == Key::Escape {
                    w.hide();
                    return true;
                }
                if key == Key::Enter && !search_ref.has_focus() {
                    tx.send(CtxMsg::Edit);
                    return true;
                }
            }
            false
        });
    }

    let mut filtered_indices: Vec<usize> = Vec::new();
    let mut any_edited = false;

    let load_preview = |entry: Option<&ContextEntry>,
                        meta_lbl: &mut Frame,
                        preview_buf: &mut TextBuffer,
                        btn_edit: &mut Button,
                        btn_reveal: &mut Button,
                        btn_copy: &mut Button| {
        if let Some(e) = entry {
            let short = util::shorten_home(&e.path);
            let status = if e.active_for_backend {
                "Active"
            } else {
                "Inactive for current backend"
            };
            meta_lbl.set_label(&esc(&format!(
                "{short}  ·  {}  ·  {}",
                status,
                format_bytes(e.size_bytes)
            )));
            match std::fs::read(&e.path) {
                Ok(bytes) => {
                    const MAX_PREVIEW: usize = 64 * 1024;
                    let text = if bytes.len() > MAX_PREVIEW {
                        format!(
                            "{}\n\n… [preview truncated at 64 KiB — click Edit… for full file]",
                            String::from_utf8_lossy(&bytes[..MAX_PREVIEW])
                        )
                    } else {
                        String::from_utf8_lossy(&bytes).into_owned()
                    };
                    preview_buf.set_text(&text);
                }
                Err(err) => preview_buf.set_text(&format!("Cannot read file: {err}")),
            }
            btn_edit.activate();
            btn_reveal.activate();
            btn_copy.activate();
        } else {
            meta_lbl.set_label("No matching context or rule files.");
            preview_buf.set_text("");
            btn_edit.deactivate();
            btn_reveal.deactivate();
            btn_copy.deactivate();
        }
    };

    let rebuild_list = |items: &[ContextEntry],
                        filtered: &mut Vec<usize>,
                        query: &str,
                        kind_idx: i32,
                        only_active: bool,
                        list: &mut HoldBrowser,
                        count_lbl: &mut Frame,
                        prev_path: Option<&Path>| {
        let q = query.trim().to_lowercase();
        let wanted_kind = match kind_idx {
            1 => Some(ContextKind::Rules),
            2 => Some(ContextKind::Skill),
            3 => Some(ContextKind::Command),
            4 => Some(ContextKind::Agent),
            _ => None,
        };
        filtered.clear();
        list.clear();
        for (i, e) in items.iter().enumerate() {
            if only_active && !e.active_for_backend {
                continue;
            }
            if let Some(k) = wanted_kind {
                if e.kind != k {
                    continue;
                }
            }
            if !q.is_empty() {
                let hay = format!("{} {} {}", e.label, e.scope, e.path.display()).to_lowercase();
                if !hay.contains(&q) {
                    continue;
                }
            }
            filtered.push(i);
            list.add(&esc(&format_context_row_detailed(e)));
        }
        count_lbl.set_label(&format!("{}/{} shown", filtered.len(), items.len()));
        if !filtered.is_empty() {
            let sel = prev_path
                .and_then(|p| filtered.iter().position(|&idx| items[idx].path == p))
                .unwrap_or(0);
            list.select((sel + 1) as i32);
        }
    };

    rebuild_list(
        &items,
        &mut filtered_indices,
        "",
        0,
        false,
        &mut list,
        &mut count_lbl,
        None,
    );
    let initial = filtered_indices.first().and_then(|&i| items.get(i));
    load_preview(
        initial,
        &mut meta_lbl,
        &mut preview_buf,
        &mut btn_edit,
        &mut btn_reveal,
        &mut btn_copy,
    );

    let selected_idx = |list: &HoldBrowser, filtered: &[usize]| -> Option<usize> {
        let line = list.value();
        if line > 0 {
            filtered.get((line - 1) as usize).copied()
        } else {
            None
        }
    };

    win.show();
    while win.shown() {
        app::wait_for(0.05).ok();
        while let Some(msg) = rx.recv() {
            match msg {
                CtxMsg::FilterChanged => {
                    let prev_path =
                        selected_idx(&list, &filtered_indices).map(|i| items[i].path.clone());
                    rebuild_list(
                        &items,
                        &mut filtered_indices,
                        &search.value(),
                        kind_choice.value(),
                        active_only.is_checked(),
                        &mut list,
                        &mut count_lbl,
                        prev_path.as_deref(),
                    );
                    let cur = selected_idx(&list, &filtered_indices).and_then(|i| items.get(i));
                    load_preview(
                        cur,
                        &mut meta_lbl,
                        &mut preview_buf,
                        &mut btn_edit,
                        &mut btn_reveal,
                        &mut btn_copy,
                    );
                    win.redraw();
                }
                CtxMsg::Select => {
                    let cur = selected_idx(&list, &filtered_indices).and_then(|i| items.get(i));
                    load_preview(
                        cur,
                        &mut meta_lbl,
                        &mut preview_buf,
                        &mut btn_edit,
                        &mut btn_reveal,
                        &mut btn_copy,
                    );
                    win.redraw();
                }
                CtxMsg::Edit => {
                    if let Some(idx) = selected_idx(&list, &filtered_indices) {
                        let path = items[idx].path.clone();
                        match edit_context_file_dialog(&path, theme) {
                            Ok(true) => {
                                any_edited = true;
                                if let Ok(md) = std::fs::metadata(&path) {
                                    items[idx].size_bytes = md.len();
                                }
                                rebuild_list(
                                    &items,
                                    &mut filtered_indices,
                                    &search.value(),
                                    kind_choice.value(),
                                    active_only.is_checked(),
                                    &mut list,
                                    &mut count_lbl,
                                    Some(&path),
                                );
                                load_preview(
                                    items.get(idx),
                                    &mut meta_lbl,
                                    &mut preview_buf,
                                    &mut btn_edit,
                                    &mut btn_reveal,
                                    &mut btn_copy,
                                );
                                win.redraw();
                            }
                            Ok(false) => {}
                            Err(e) => {
                                dialog::alert_default(&theme::safe_dialog_text(&e));
                            }
                        }
                    }
                }
                CtxMsg::Reveal => {
                    if let Some(idx) = selected_idx(&list, &filtered_indices) {
                        if let Err(e) = sys::reveal(&items[idx].path) {
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                CtxMsg::CopyPath => {
                    if let Some(idx) = selected_idx(&list, &filtered_indices) {
                        app::copy(&items[idx].path.to_string_lossy());
                    }
                }
                CtxMsg::Close => win.hide(),
            }
        }
    }

    preview.set_buffer(None);
    app::delete_widget(win);
    any_edited
}

/// Modal browser for recent git commits with syntax-highlighted `git show --stat --patch` diff preview.
pub fn show_recent_commits_dialog(root: &Path, theme: &Theme) {
    let commits = match crate::git_ops::recent_commits(root, 30) {
        Ok(list) => list,
        Err(e) => {
            dialog::alert_default(&theme::safe_dialog_text(&e));
            return;
        }
    };
    if commits.is_empty() {
        dialog::message_default("No commits found in this repository.");
        return;
    }

    let mut win = Window::new(0, 0, 840, 580, "Recent Commits").center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(540, 380, 1400, 1000);
    win.set_color(theme.color("panel"));

    let mut list = HoldBrowser::new(14, 14, 812, 168, None);
    style_browser(&mut list, theme);
    for c in &commits {
        list.add(&esc(&format!(
            "{} · {} · {} ({})",
            c.short_hash, c.subject, c.author, c.relative_time
        )));
    }

    let mut diff_buf = TextBuffer::default();
    diff_buf.can_undo(false);
    let mut style_buf = TextBuffer::default();
    style_buf.can_undo(false);

    let mut disp = TextDisplay::new(14, 190, 812, 332, None);
    disp.set_buffer(diff_buf.clone());
    disp.wrap_mode(WrapMode::AtBounds, 0);
    disp.show_cursor(false);
    style_text_display(&mut disp, theme, true);
    disp.set_highlight_data_ext(style_buf.clone(), transcript::style_table(theme));
    win.resizable(&disp);

    let mut btn_copy = Button::new(606, 534, 106, 32, "Copy diff");
    let mut btn_close = Button::new(722, 534, 104, 32, "Close");
    paint::button(&mut btn_copy, theme, false);
    paint::button(&mut btn_close, theme, true);
    win.end();

    let mut load_commit = {
        let root_pb = root.to_path_buf();
        let commits = commits.clone();
        let mut diff_buf = diff_buf.clone();
        let mut style_buf = style_buf.clone();
        let mut disp = disp.clone();
        move |idx: usize| {
            if let Some(c) = commits.get(idx) {
                let (text, styles) = match crate::git_ops::commit_diff(&root_pb, &c.hash) {
                    Ok(raw) => compute_diff_display_buffers(&raw, true, false),
                    Err(e) => compute_diff_display_buffers(&e, false, true),
                };
                debug_assert_eq!(text.len(), styles.len());
                diff_buf.set_text("");
                style_buf.set_text(&styles);
                diff_buf.set_text(&text);
                disp.set_insert_position(0);
                disp.show_insert_position();
                disp.redraw();
            }
        }
    };

    list.select(1);
    load_commit(0);

    {
        let mut load_cb = load_commit.clone();
        list.set_callback(move |br| {
            let line = br.value();
            if line > 0 {
                load_cb((line - 1) as usize);
            }
        });
    }
    {
        let diff_buf = diff_buf.clone();
        btn_copy.set_callback(move |_| {
            app::copy(&diff_buf.text());
        });
    }
    btn_close.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    disp.set_buffer(None);
    app::delete_widget(win);
}

/// Modal prompt for configuring session cost and token guardrails.
pub fn prompt_budget_dialog(
    current: &BudgetInputValues,
    theme: &Theme,
) -> Option<BudgetInputValues> {
    let mut win = Window::new(0, 0, 440, 260, "Session Budget & Guardrails").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    let mut hdr = Frame::new(
        16,
        12,
        408,
        22,
        "Configure optional cost & billed-token limits",
    );
    hdr.set_align(Align::Left | Align::Inside);
    hdr.set_label_font(Font::HelveticaBold);
    hdr.set_label_size(theme.size);
    hdr.set_label_color(theme.color("heading"));

    let mut hint = Frame::new(
        16,
        34,
        408,
        18,
        "Billed tokens = input + output. Leave blank to disable.",
    );
    hint.set_align(Align::Left | Align::Inside);
    hint.set_label_size((theme.size - 2).max(10));
    hint.set_label_color(theme.color("dim"));

    let make_field = |y: i32, label: &str, val: String| -> Input {
        let mut lbl = Frame::new(16, y, 176, 28, "");
        lbl.set_label(label);
        lbl.set_align(Align::Left | Align::Inside);
        lbl.set_label_size((theme.size - 1).max(11));
        lbl.set_label_color(theme.color("text"));

        let mut inp = Input::new(196, y, 228, 28, None);
        inp.set_frame(FrameType::ThinDownBox);
        inp.set_color(theme.color("field"));
        inp.set_text_color(theme.color("field_fg"));
        inp.set_cursor_color(theme.color("cursor"));
        inp.set_text_size((theme.size - 1).max(11));
        inp.set_value(&val);
        inp
    };

    let inp_warn_cost = make_field(
        62,
        "Warn cost (USD $)",
        current
            .warn_cost_usd
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default(),
    );
    let inp_max_cost = make_field(
        96,
        "Max cost cap (USD $)",
        current
            .max_cost_usd
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default(),
    );
    let inp_warn_tok = make_field(
        130,
        "Warn tokens",
        current
            .warn_tokens
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    let inp_max_tok = make_field(
        164,
        "Max tokens cap",
        current
            .max_tokens
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );

    let mut btn_clear = Button::new(16, 212, 108, 32, "Clear All");
    let mut btn_cancel = Button::new(220, 212, 96, 32, "Cancel");
    let mut btn_apply = Button::new(324, 212, 100, 32, "Apply");
    paint::button(&mut btn_clear, theme, false);
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_apply, theme, true);
    win.end();

    let result: Rc<RefCell<Option<BudgetInputValues>>> = Rc::new(RefCell::new(None));
    {
        let res = result.clone();
        btn_clear.set_callback(move |b| {
            *res.borrow_mut() = Some(BudgetInputValues::default());
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
    }
    btn_cancel.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    {
        let res = result.clone();
        let wc = inp_warn_cost.clone();
        let mc = inp_max_cost.clone();
        let wt = inp_warn_tok.clone();
        let mt = inp_max_tok.clone();
        btn_apply.set_callback(move |b| {
            match parse_budget_inputs(&wc.value(), &mc.value(), &wt.value(), &mt.value()) {
                Ok(parsed) => {
                    *res.borrow_mut() = Some(parsed);
                    if let Some(mut w) = b.window() {
                        w.hide();
                    }
                }
                Err(msg) => {
                    dialog::alert_default(&theme::safe_dialog_text(&msg));
                }
            }
        });
    }
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    let out = result.borrow_mut().take();
    app::delete_widget(win);
    out
}

/// Result returned when the user applies changes in [`system_prompt_dialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemPromptDialogResult {
    pub prompt: String,
    pub include_workspace_rules: bool,
    pub save_as_endpoint_default: bool,
}

/// Resizable modal dialog for viewing the effective system prompt and editing custom
/// session/endpoint system instructions.
#[allow(clippy::too_many_arguments)]
pub fn system_prompt_dialog(
    title: &str,
    backend_note: &str,
    initial_prompt: &str,
    is_api: bool,
    initial_include_rules: bool,
    endpoint_default_label: Option<&str>,
    build_preview: impl Fn(&str, bool) -> String + 'static,
    theme: &Theme,
) -> Option<SystemPromptDialogResult> {
    let mut win = Window::new(0, 0, 780, 620, title).center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(560, 460, 1400, 1000);
    win.set_color(theme.color("panel"));

    #[derive(Clone)]
    enum SpMsg {
        RefreshPreview,
        Clear,
        CopyPreview,
        Apply,
        Cancel,
    }
    let (tx, rx) = modal::channel::<SpMsg>();

    let mut hdr = Frame::new(14, 10, 752, 22, "Custom System Prompt");
    hdr.set_align(Align::Left | Align::Inside);
    hdr.set_label_font(Font::HelveticaBold);
    hdr.set_label_size(theme.size);
    hdr.set_label_color(theme.color("heading"));

    let mut note = Frame::new(14, 32, 752, 22, "");
    note.set_label(&esc(backend_note));
    note.set_align(Align::Left | Align::Inside | Align::Clip);
    note.set_label_size((theme.size - 2).max(10));
    note.set_label_color(theme.color("dim"));

    let mut edit_buf = TextBuffer::default();
    edit_buf.set_text(initial_prompt);
    {
        let tx_mod = tx.clone();
        edit_buf.add_modify_callback(move |_, _, _, _, _| {
            tx_mod.send(SpMsg::RefreshPreview);
        });
    }

    let mut editor = TextEditor::new(14, 58, 752, 194, None);
    editor.set_buffer(edit_buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    editor.set_frame(FrameType::ThinDownBox);
    editor.set_color(theme.color("field"));
    editor.set_text_color(theme.color("field_fg"));
    editor.set_cursor_color(theme.color("cursor"));
    editor.set_selection_color(theme.color("sel_bg"));
    editor.set_text_font(Font::Helvetica);
    editor.set_text_size((theme.size - 1).max(11));

    let mut cur_y = 260;
    let chk_rules = if is_api {
        let mut cb = CheckButton::new(
            14,
            cur_y,
            752,
            24,
            "Include active workspace rules (AGENTS.md, CLAUDE.md, trusted .feather-code/rules)",
        );
        cb.set_label_size((theme.size - 1).max(11));
        cb.set_label_color(theme.color("text"));
        cb.set_checked(initial_include_rules);
        cb.emit_to(&tx, SpMsg::RefreshPreview);
        cur_y += 26;
        Some(cb)
    } else {
        None
    };

    let chk_save_default = if let Some(lbl) = endpoint_default_label {
        let mut cb = CheckButton::new(14, cur_y, 752, 24, "");
        cb.set_label(&esc(lbl));
        cb.set_label_size((theme.size - 1).max(11));
        cb.set_label_color(theme.color("text"));
        cb.set_checked(false);
        cur_y += 26;
        Some(cb)
    } else {
        None
    };

    cur_y += 4;
    let mut prev_hdr = Frame::new(
        14,
        cur_y,
        620,
        24,
        "Effective System Prompt Preview (read-only)",
    );
    prev_hdr.set_align(Align::Left | Align::Inside);
    prev_hdr.set_label_font(Font::HelveticaBold);
    prev_hdr.set_label_size((theme.size - 1).max(11));
    prev_hdr.set_label_color(theme.color("heading"));

    let copy_w = paint::button_width("Copy preview", theme, false, 106);
    let mut btn_copy = Button::new(766 - copy_w, cur_y, copy_w, 24, "Copy preview");
    paint::button(&mut btn_copy, theme, false);
    btn_copy.emit_to(&tx, SpMsg::CopyPreview);
    cur_y += 28;

    let preview_h = (566 - cur_y).max(140);
    let mut prev_buf = TextBuffer::default();
    prev_buf.can_undo(false);
    let mut preview = TextDisplay::new(14, cur_y, 752, preview_h, None);
    preview.set_buffer(prev_buf.clone());
    preview.wrap_mode(WrapMode::AtBounds, 0);
    preview.show_cursor(false);
    style_text_display(&mut preview, theme, true);
    win.resizable(&preview);

    let clear_w = paint::button_width("Clear", theme, false, 90);
    let apply_w = paint::button_width("Apply", theme, true, 96);
    let cancel_w = paint::button_width("Cancel", theme, false, 90);
    let mut btn_clear = Button::new(14, 576, clear_w, 32, "Clear");
    let mut btn_cancel = Button::new(766 - apply_w - 8 - cancel_w, 576, cancel_w, 32, "Cancel");
    let mut btn_apply = Button::new(766 - apply_w, 576, apply_w, 32, "Apply");
    paint::button(&mut btn_clear, theme, false);
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_apply, theme, true);
    btn_clear.emit_to(&tx, SpMsg::Clear);
    btn_cancel.emit_to(&tx, SpMsg::Cancel);
    btn_apply.emit_to(&tx, SpMsg::Apply);

    win.end();
    win.set_callback(|w| w.hide());
    {
        let tx_key = tx.clone();
        win.handle(move |_w, ev| {
            if ev == Event::KeyDown {
                let k = app::event_key();
                if k == Key::Escape {
                    tx_key.send(SpMsg::Cancel);
                    return true;
                }
                if app::is_event_ctrl() && k == Key::from_char('s') {
                    tx_key.send(SpMsg::Apply);
                    return true;
                }
            }
            false
        });
    }

    let refresh_preview =
        |edit_buf: &TextBuffer, chk_rules: &Option<CheckButton>, prev_buf: &mut TextBuffer| {
            let prompt = edit_buf.text();
            let inc = chk_rules
                .as_ref()
                .map(CheckButton::is_checked)
                .unwrap_or(initial_include_rules);
            let rendered = build_preview(&prompt, inc);
            prev_buf.set_text(&rendered);
        };
    refresh_preview(&edit_buf, &chk_rules, &mut prev_buf);

    let mut outcome: Option<SystemPromptDialogResult> = None;
    win.show();
    editor.take_focus().ok();
    while win.shown() {
        app::wait_for(0.05).ok();
        let mut need_refresh = false;
        while let Some(msg) = rx.recv() {
            match msg {
                SpMsg::RefreshPreview => need_refresh = true,
                SpMsg::Clear => {
                    edit_buf.set_text("");
                    need_refresh = true;
                }
                SpMsg::CopyPreview => {
                    app::copy(&prev_buf.text());
                }
                SpMsg::Apply => {
                    outcome = Some(SystemPromptDialogResult {
                        prompt: edit_buf.text().trim().to_string(),
                        include_workspace_rules: chk_rules
                            .as_ref()
                            .map(CheckButton::is_checked)
                            .unwrap_or(initial_include_rules),
                        save_as_endpoint_default: chk_save_default
                            .as_ref()
                            .is_some_and(CheckButton::is_checked),
                    });
                    win.hide();
                }
                SpMsg::Cancel => win.hide(),
            }
        }
        if need_refresh && win.shown() {
            refresh_preview(&edit_buf, &chk_rules, &mut prev_buf);
            preview.redraw();
        }
    }

    editor.set_buffer(None);
    preview.set_buffer(None);
    app::delete_widget(win);
    outcome
}
