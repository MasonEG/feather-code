//! Modal dialogs: context file editor, recent commits viewer and budget limits.

use super::format::{
    compute_diff_display_buffers, esc, format_bytes, format_context_row_detailed,
    parse_budget_inputs,
};
use super::types::BudgetInputValues;
use crate::git_ops::{ContextEntry, ContextKind};
use crate::{highlight, modal, modal::EmitTo, paint, sys, transcript, util, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    enums::{Align, CallbackTrigger, Event, Font, Key},
    frame::Frame,
    input::Input,
    menu::Choice,
    text::{StyleTableEntryExt, TextBuffer, TextDisplay, TextEditor, WrapMode},
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};

const PAD: i32 = 18;

/// `h`, limited to what the screen can show.
fn fit_height(h: i32) -> i32 {
    h.min(paint::screen_size().1 - 80)
}

/// One line of dialog text in the look of `style`.
fn text_line(
    (x, y, w, h): (i32, i32, i32, i32),
    text: &str,
    theme: &Theme,
    style: fn(&mut Frame, &Theme),
) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(&esc(text));
    style(&mut f, theme);
    f
}

/// Buttons in reading order that end at `right`. The last one is the primary.
fn button_row<const N: usize>(right: i32, y: i32, labels: [&str; N], theme: &Theme) -> [Button; N] {
    let widths = labels.map(|l| paint::button_width(l, theme, l == labels[N - 1], 88));
    let mut x = right - widths.iter().sum::<i32>() - 8 * (N as i32 - 1);
    std::array::from_fn(|i| {
        let mut b = Button::new(x, y, widths[i], paint::row_height(theme), None);
        b.set_label(labels[i]);
        paint::button(&mut b, theme, i + 1 == N);
        x += widths[i] + 8;
        b
    })
}

/// The transcript's style table, moved onto the background of a field.
fn field_styles(theme: &Theme) -> Vec<StyleTableEntryExt> {
    let (from, to) = (theme.color("row_alt"), theme.color("field"));
    let mut table = transcript::style_table(theme);
    for (i, entry) in table.iter_mut().enumerate() {
        if entry.bgcolor == from {
            entry.bgcolor = to;
        }
        entry.size = (theme.mono_size - 1).max(10);
        // Text of no known language reads like any other field.
        if i == usize::from(crate::markdown::CODE as u8 - b'A') {
            entry.color = theme.color("field_fg");
        }
    }
    table
}

/// Colours the text of `view` by the language of the file at `path`, through later changes too.
/// Call it after `set_buffer` and before the text goes in.
pub(crate) fn highlight_view<D: DisplayExt + Clone + 'static>(
    view: &mut D,
    path: Rc<RefCell<String>>,
    theme: &Theme,
) {
    let Some(mut buf) = view.buffer() else {
        return;
    };
    let mut styles = TextBuffer::default();
    styles.can_undo(false);
    view.set_highlight_data_ext(styles.clone(), field_styles(theme));
    let mut view = view.clone();
    buf.add_modify_callback2(move |buf, _, inserted, deleted, _, _| {
        if inserted > 0 || deleted > 0 {
            styles.set_text(&highlight::auto(&buf.text(), Some(&path.borrow())));
            view.redraw();
        }
    });
}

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

    let row = paint::row_height(theme);
    let (w, h) = ((theme.size * 42).max(740), fit_height(560));
    let mut win = paint::dialog(w, h, &title, theme);
    win.make_resizable(true);
    win.size_range(460, 320, 1400, 1000);

    let top = theme.size + 8;
    let shown_path = path.display().to_string();
    let rect = (PAD, 12, w - 2 * PAD, top);
    let mut path_lbl = text_line(rect, &shown_path, theme, paint::hint);
    path_lbl.set_align(Align::Left | Align::Inside | Align::Clip);

    let mut buf = TextBuffer::default();
    buf.can_undo(true);

    let btn_y = h - PAD - row;
    let edit_y = 12 + top + 8;
    let mut editor = TextEditor::new(PAD, edit_y, w - 2 * PAD, btn_y - 14 - edit_y, None);
    editor.set_buffer(buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, theme, true);
    highlight_view(&mut editor, Rc::new(RefCell::new(shown_path)), theme);
    buf.set_text(&initial);
    win.resizable(&editor);

    let [mut btn_cancel, mut btn_save] = button_row(w - PAD, btn_y, ["Cancel", "Save"], theme);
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
                crate::prompt::alert(&format!("Failed to save: {e}"));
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
            crate::prompt::confirm(&prompt, "Keep editing", "Discard")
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

    let row = paint::row_height(theme);
    let size = paint::control_size(theme);
    let (w, h) = ((theme.size * 46).max(780), fit_height(620));
    let mut win = paint::dialog(w, h, "Active Context & Rules", theme);
    win.make_resizable(true);
    win.size_range(520, 380, 1400, 1000);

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

    const KINDS: [&str; 5] = ["All kinds", "Rules", "Skills", "Commands", "Agents"];
    let inner = w - 2 * PAD;
    let count_w = paint::label_width("999/999 shown", paint::hint_size(theme));
    let only_w = paint::check_width("Active only", size);
    let kind_w = paint::label_width("All kinds", size) + 40;
    let search_w = inner - count_w - only_w - kind_w - 24;

    let mut search = Input::new(PAD, PAD, search_w, row, None);
    paint::input(&mut search, theme);
    search.set_tooltip("Filter by filename, path, or scope");
    search.set_trigger(CallbackTrigger::Changed);
    search.emit_to(&tx, CtxMsg::FilterChanged);

    let mut x = PAD + search_w + 8;
    let mut kind_choice = Choice::new(x, PAD, kind_w, row, None);
    for opt in KINDS {
        kind_choice.add_choice(opt);
    }
    kind_choice.set_value(0);
    paint::choice(&mut kind_choice, theme);
    kind_choice.emit_to(&tx, CtxMsg::FilterChanged);

    x += kind_w + 8;
    let mut active_only = CheckButton::new(x, PAD, only_w, row, "Active only");
    paint::check(&mut active_only, theme);
    active_only.emit_to(&tx, CtxMsg::FilterChanged);

    let rect = (w - PAD - count_w, PAD, count_w, row);
    let mut count_lbl = text_line(rect, "", theme, paint::hint);
    count_lbl.set_align(Align::Right | Align::Inside | Align::Clip);

    let btn_y = h - PAD - row;
    let line_h = theme.size + 8;
    let list_y = PAD + row + 8;
    let list_h = ((h - list_y) * 2 / 5).max(row * 2);
    let mut list = HoldBrowser::new(PAD, list_y, inner, list_h, None);
    paint::list_or(&mut list, theme, "No matching files");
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

    let meta_y = list_y + list_h + 8;
    let mut meta_lbl = text_line((PAD, meta_y, inner, line_h), "", theme, paint::hint);
    meta_lbl.set_align(Align::Left | Align::Inside | Align::Clip);

    let mut preview_buf = TextBuffer::default();
    preview_buf.can_undo(false);
    let preview_y = meta_y + line_h + 8;
    let mut preview = TextDisplay::new(PAD, preview_y, inner, btn_y - 14 - preview_y, None);
    preview.set_buffer(preview_buf.clone());
    preview.wrap_mode(WrapMode::AtBounds, 0);
    preview.show_cursor(false);
    paint::text_view(&mut preview, theme, true);
    let preview_path = Rc::new(RefCell::new(String::new()));
    highlight_view(&mut preview, preview_path.clone(), theme);
    win.resizable(&preview);

    let rev_w = paint::button_width("Reveal in Files", theme, false, 88);
    let copy_w = paint::button_width("Copy Path", theme, false, 88);
    let mut btn_reveal = Button::new(PAD, btn_y, rev_w, row, "Reveal in Files");
    let mut btn_copy = Button::new(PAD + rev_w + 8, btn_y, copy_w, row, "Copy Path");
    paint::button(&mut btn_reveal, theme, false);
    paint::button(&mut btn_copy, theme, false);
    let [mut btn_close, mut btn_edit] = button_row(w - PAD, btn_y, ["Close", "Edit…"], theme);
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
            *preview_path.borrow_mut() = e.path.display().to_string();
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
            preview_path.borrow_mut().clear();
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
                                crate::prompt::alert(&e);
                            }
                        }
                    }
                }
                CtxMsg::Reveal => {
                    if let Some(idx) = selected_idx(&list, &filtered_indices) {
                        if let Err(e) = sys::reveal(&items[idx].path) {
                            crate::prompt::alert(&e);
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
            crate::prompt::alert(&e);
            return;
        }
    };
    if commits.is_empty() {
        crate::prompt::message("No commits found in this repository.");
        return;
    }

    let row = paint::row_height(theme);
    let (w, h) = ((theme.size * 48).max(840), fit_height(640));
    let mut win = paint::dialog(w, h, "Recent Commits", theme);
    win.make_resizable(true);
    win.size_range(540, 380, 1400, 1000);

    let list_h = (h * 3 / 10).max(row * 3);
    let mut list = HoldBrowser::new(PAD, PAD, w - 2 * PAD, list_h, None);
    paint::list(&mut list, theme);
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

    let btn_y = h - PAD - row;
    let disp_y = PAD + list_h + 8;
    let mut disp = TextDisplay::new(PAD, disp_y, w - 2 * PAD, btn_y - 14 - disp_y, None);
    disp.set_buffer(diff_buf.clone());
    disp.wrap_mode(WrapMode::AtBounds, 0);
    disp.show_cursor(false);
    paint::text_view(&mut disp, theme, true);
    disp.set_highlight_data_ext(style_buf.clone(), field_styles(theme));
    win.resizable(&disp);

    let [mut btn_copy, mut btn_close] = button_row(w - PAD, btn_y, ["Copy diff", "Close"], theme);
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
    const HEADING: &str = "Configure optional cost & billed-token limits";
    const HINT: &str = "Billed tokens = input + output. Leave blank to disable.";
    const LABELS: [&str; 4] = [
        "Warn cost (USD $)",
        "Max cost cap (USD $)",
        "Warn tokens",
        "Max tokens cap",
    ];
    let row = paint::row_height(theme);
    let line_h = theme.size + 8;
    let size = paint::control_size(theme);
    let col_w = LABELS
        .map(|l| paint::label_width(l, size))
        .into_iter()
        .max();
    let col_w = col_w.unwrap_or(0) + 10;
    let heading_w = paint::measure_text(HEADING, Font::HelveticaBold, theme.size.max(13)) + 8;
    let inner = (col_w + (theme.size * 13).max(228)).max(heading_w);
    let fields_y = PAD + 2 * line_h + 14;
    let btn_y = fields_y + 4 * (row + 8) + 6;
    let w = inner + 2 * PAD;
    let title = "Session Budget & Guardrails";
    let mut win = paint::dialog(w, btn_y + row + PAD, title, theme);

    text_line((PAD, PAD, inner, line_h), HEADING, theme, paint::heading);
    let rect = (PAD, PAD + line_h, inner, line_h);
    text_line(rect, HINT, theme, paint::hint);

    let make_field = |i: usize, val: Option<String>| -> Input {
        let y = fields_y + i as i32 * (row + 8);
        text_line((PAD, y, col_w, row), LABELS[i], theme, paint::caption);
        let mut inp = Input::new(PAD + col_w, y, inner - col_w, row, None);
        paint::input(&mut inp, theme);
        inp.set_value(&val.unwrap_or_default());
        inp
    };

    let inp_warn_cost = make_field(0, current.warn_cost_usd.map(|v| format!("{v:.2}")));
    let inp_max_cost = make_field(1, current.max_cost_usd.map(|v| format!("{v:.2}")));
    let inp_warn_tok = make_field(2, current.warn_tokens.map(|v| v.to_string()));
    let inp_max_tok = make_field(3, current.max_tokens.map(|v| v.to_string()));

    let clear_w = paint::button_width("Clear All", theme, false, 88);
    let mut btn_clear = Button::new(PAD, btn_y, clear_w, row, "Clear All");
    paint::button(&mut btn_clear, theme, false);
    let [mut btn_cancel, mut btn_apply] = button_row(w - PAD, btn_y, ["Cancel", "Apply"], theme);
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
                    crate::prompt::alert(&msg);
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
    let row = paint::row_height(theme);
    let line_h = theme.size + 8;
    let size = paint::control_size(theme);
    let (w, h) = ((theme.size * 48).max(780), fit_height(680));
    let inner = w - 2 * PAD;
    let mut win = paint::dialog(w, h, title, theme);
    win.make_resizable(true);
    win.size_range(560, 460, 1400, 1000);

    #[derive(Clone)]
    enum SpMsg {
        RefreshPreview,
        Clear,
        CopyPreview,
        Apply,
        Cancel,
    }
    let (tx, rx) = modal::channel::<SpMsg>();

    let rect = (PAD, PAD, inner, line_h);
    text_line(rect, "Custom System Prompt", theme, paint::heading);
    let rect = (PAD, PAD + line_h, inner, line_h);
    let mut note = text_line(rect, backend_note, theme, paint::hint);
    note.set_align(Align::Left | Align::Inside | Align::Clip);

    let mut edit_buf = TextBuffer::default();
    edit_buf.set_text(initial_prompt);
    {
        let tx_mod = tx.clone();
        edit_buf.add_modify_callback(move |_, _, _, _, _| {
            tx_mod.send(SpMsg::RefreshPreview);
        });
    }

    let edit_y = PAD + 2 * line_h + 8;
    let edit_h = (h * 3 / 10).max(row * 3);
    let mut editor = TextEditor::new(PAD, edit_y, inner, edit_h, None);
    editor.set_buffer(edit_buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, theme, false);

    let mut cur_y = edit_y + edit_h + 8;
    // A label too long for one line wraps.
    let mut make_check = |label: &str| {
        let lines = if paint::check_width(label, size) > inner {
            2
        } else {
            1
        };
        let height = row.max(lines * line_h);
        let mut cb = CheckButton::new(PAD, cur_y, inner, height, None);
        cb.set_label(&esc(label));
        paint::check(&mut cb, theme);
        cur_y += height;
        cb
    };
    let chk_rules = is_api.then(|| {
        let mut cb = make_check(
            "Include active workspace rules (AGENTS.md, CLAUDE.md, trusted .feather-code/rules)",
        );
        cb.set_checked(initial_include_rules);
        cb.emit_to(&tx, SpMsg::RefreshPreview);
        cb
    });
    let chk_save_default = endpoint_default_label.map(&mut make_check);

    cur_y += 10;
    let copy_w = paint::button_width("Copy preview", theme, false, 88);
    let rect = (PAD, cur_y, inner - copy_w - 8, row);
    let heading = "Effective System Prompt Preview (read-only)";
    text_line(rect, heading, theme, paint::heading);
    let mut btn_copy = Button::new(w - PAD - copy_w, cur_y, copy_w, row, "Copy preview");
    paint::button(&mut btn_copy, theme, false);
    btn_copy.emit_to(&tx, SpMsg::CopyPreview);
    cur_y += row + 8;

    let btn_y = h - PAD - row;
    let preview_h = (btn_y - 14 - cur_y).max(row);
    let mut prev_buf = TextBuffer::default();
    prev_buf.can_undo(false);
    let mut preview = TextDisplay::new(PAD, cur_y, inner, preview_h, None);
    preview.set_buffer(prev_buf.clone());
    preview.wrap_mode(WrapMode::AtBounds, 0);
    preview.show_cursor(false);
    paint::text_view(&mut preview, theme, true);
    win.resizable(&preview);

    let clear_w = paint::button_width("Clear", theme, false, 88);
    let mut btn_clear = Button::new(PAD, btn_y, clear_w, row, "Clear");
    paint::button(&mut btn_clear, theme, false);
    let [mut btn_cancel, mut btn_apply] = button_row(w - PAD, btn_y, ["Cancel", "Apply"], theme);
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
