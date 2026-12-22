//! Modal dialogs: context file editor, recent commits viewer and budget limits.

use super::format::{compute_diff_display_buffers, esc, parse_budget_inputs};
use super::types::BudgetInputValues;
use super::widgets::{style_browser, style_text_display};
use crate::{paint, sys, theme, transcript, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    dialog,
    enums::{Align, Event, Font, FrameType, Key},
    frame::Frame,
    input::Input,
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
    editor.set_text_size((theme.size - 1).max(11));
    editor.set_scrollbar_size((theme.size - 2).clamp(10, 16));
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
