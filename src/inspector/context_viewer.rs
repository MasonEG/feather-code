//! Unified Context Viewer dialog: combines Custom System Prompt editing, Active Context & Rules
//! browsing/editing, and a collapsible Full Model Payload Preview.

use super::dialogs::{edit_context_file_dialog, highlight_view, SystemPromptDialogResult};
use super::format::{esc, format_bytes, format_context_row_detailed};
use super::types::PayloadSection;
use crate::git_ops::{ContextEntry, ContextKind};
use crate::{modal, modal::EmitTo, paint, sys, util, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    draw,
    enums::{Align, CallbackTrigger, Event, Font, FrameType, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::Choice,
    text::{TextBuffer, TextDisplay, TextEditor, WrapMode},
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};

const PAD: i32 = 18;

fn fit_height(h: i32) -> i32 {
    h.min(paint::screen_size().1 - 80)
}

/// Outcome returned when the user closes [`context_viewer_dialog`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextViewerResult {
    /// Set when the user clicked Apply to save system prompt / workspace-rules settings.
    pub prompt_change: Option<SystemPromptDialogResult>,
    /// True if any context/rule file was edited and saved from the Context & Rules tab.
    pub context_edited: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ContextViewerTab {
    Prompt,
    Context,
    Preview,
}

/// Formats all payload sections into a single plain-text string for clipboard copy.
pub fn flatten_payload_sections(sections: &[PayloadSection]) -> String {
    let mut out = String::new();
    for (idx, sec) in sections.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&format!("=== {} ({}) ===\n", sec.title, sec.badge));
        out.push_str(sec.body.trim_end());
    }
    out
}

/// Draws a collapsible section header button with a vector chevron, bold title, and right-aligned badge.
fn draw_payload_header(b: &Button, collapsed: bool, badge: &str, theme: &Theme) {
    let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
    let hovered = app::event_inside_widget(b);
    let fill = if hovered {
        theme.color("section")
    } else {
        theme.color("panel")
    };
    paint::surface(x, y, w, h, fill, theme.color("outline"), theme.radius);

    let cx = x + 12;
    let cy = y + h / 2;
    draw::set_draw_color(theme.color("dim"));
    if collapsed {
        draw::draw_line(cx - 2, cy - 4, cx + 2, cy);
        draw::draw_line(cx + 2, cy, cx - 2, cy + 4);
    } else {
        draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
        draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
    }

    let title_x = x + 24;
    let title_font = (theme.size - 1).max(11);
    let badge_font = (theme.size - 3).max(9);
    let mut badge_reserved = 0;
    if !badge.is_empty() {
        draw::set_font(Font::Helvetica, badge_font);
        let (bw, _) = draw::measure(badge, false);
        let draw_bw = bw.min((w / 3).max(48));
        badge_reserved = draw_bw + 12;
        paint::label(
            &paint::truncate(badge, draw_bw),
            x + w - draw_bw - 10,
            y,
            draw_bw,
            h,
            theme.color("dim"),
            Align::Right,
        );
    }
    let title_w = (w - 30 - badge_reserved).max(40);
    draw::set_font(Font::HelveticaBold, title_font);
    paint::label(
        &paint::truncate(&paint::label_of(b), title_w),
        title_x,
        y,
        title_w,
        h,
        theme.color("heading"),
        Align::Left,
    );
}

struct PayloadRow {
    hdr: Button,
    view: TextDisplay,
    body_h: i32,
}

/// Resizable modal dialog combining System Prompt editing, Active Context & Rules browsing,
/// and a collapsible Full Model Payload Preview.
#[allow(clippy::too_many_arguments)]
pub fn context_viewer_dialog(
    title: &str,
    backend_note: &str,
    initial_prompt: &str,
    is_api: bool,
    initial_include_rules: bool,
    endpoint_default_label: Option<&str>,
    context_entries: &[ContextEntry],
    initial_tab: ContextViewerTab,
    build_payload: impl Fn(&str, bool) -> Vec<PayloadSection> + 'static,
    theme: &Theme,
) -> ContextViewerResult {
    let row = paint::row_height(theme);
    let line_h = theme.size + 8;
    let size = paint::control_size(theme);
    let (w, h) = ((theme.size * 50).max(820), fit_height(700));
    let inner = w - 2 * PAD;

    let mut win = paint::dialog(w, h, title, theme);
    win.make_resizable(true);
    win.size_range(580, 460, 1440, 1040);

    #[derive(Clone)]
    enum Msg {
        SwitchTab(ContextViewerTab),
        // Prompt tab
        PromptDirty,
        ClearPrompt,
        // Context tab
        FilterChanged,
        SelectCtx,
        EditCtx,
        RevealCtx,
        CopyCtxPath,
        // Preview tab
        TogglePayload(usize),
        ExpandAllPayload,
        CollapseAllPayload,
        CopyPayload,
        // Footer
        Apply,
        Close,
    }
    let (tx, rx) = modal::channel::<Msg>();

    // --- Top tab bar ---
    let active_tab = Rc::new(Cell::new(initial_tab));
    let tab_bar_y = PAD;
    let tab_h = row;
    let tab_specs = [
        (ContextViewerTab::Prompt, "System Prompt"),
        (ContextViewerTab::Context, "Context & Rules"),
        (ContextViewerTab::Preview, "Model Preview"),
    ];
    let mut tab_x = PAD;
    let mut tab_btns: Vec<Button> = Vec::with_capacity(3);
    for (kind, label) in tab_specs {
        let tw = (paint::label_width(label, size) + 28).max(116);
        let mut b = Button::new(tab_x, tab_bar_y, tw, tab_h, None);
        b.set_label(label);
        b.set_frame(FrameType::NoBox);
        b.super_draw(false);
        b.clear_visible_focus();
        b.handle(|w, ev| {
            if matches!(
                ev,
                Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
            ) {
                w.redraw();
            }
            false
        });
        let cur = active_tab.clone();
        let th = theme.clone();
        b.draw(move |btn| {
            let (bx, by, bw, bh) = (btn.x(), btn.y(), btn.w(), btn.h());
            let active = cur.get() == kind;
            let hover = app::event_inside_widget(btn);
            paint::tab(bx, by, bw, bh, active, hover, &th);
            draw::set_font(
                if active {
                    Font::HelveticaBold
                } else {
                    Font::Helvetica
                },
                size,
            );
            paint::label(
                &paint::label_of(btn),
                bx + 4,
                by,
                bw - 8,
                bh,
                th.color(if active { "text" } else { "dim" }),
                Align::Center,
            );
        });
        b.emit_to(&tx, Msg::SwitchTab(kind));
        tab_btns.push(b);
        tab_x += tw + 6;
    }

    let body_y = tab_bar_y + tab_h + 12;
    let btn_y = h - PAD - row;
    let body_h = (btn_y - 14 - body_y).max(120);

    // Host group for the 3 switchable panes
    let mut host = Group::new(PAD, body_y, inner, body_h, None);
    host.set_frame(FrameType::NoBox);
    host.begin();

    // =========================================================================
    // TAB 1: System Prompt
    // =========================================================================
    let mut grp_prompt = Group::new(PAD, body_y, inner, body_h, None);
    grp_prompt.set_frame(FrameType::NoBox);
    grp_prompt.begin();

    let mut lbl_prompt_hdr = Frame::new(PAD, body_y, inner, line_h, None);
    lbl_prompt_hdr.set_label("Custom System Prompt");
    paint::heading(&mut lbl_prompt_hdr, theme);

    let mut lbl_note = Frame::new(PAD, body_y + line_h, inner, line_h, None);
    lbl_note.set_label(&esc(backend_note));
    paint::hint(&mut lbl_note, theme);
    lbl_note.set_align(Align::Left | Align::Inside | Align::Clip);

    let mut chk_count = 0i32;
    if is_api {
        chk_count += 1;
    }
    if endpoint_default_label.is_some() {
        chk_count += 1;
    }
    let checks_h = if chk_count > 0 {
        chk_count * (row + 2) + 8
    } else {
        0
    };

    let edit_y = body_y + 2 * line_h + 8;
    let edit_h = (body_y + body_h - checks_h - edit_y).max(row * 3);
    let mut edit_buf = TextBuffer::default();
    edit_buf.set_text(initial_prompt);
    {
        let tx_mod = tx.clone();
        edit_buf.add_modify_callback(move |_, _, _, _, _| {
            tx_mod.send(Msg::PromptDirty);
        });
    }
    let mut editor = TextEditor::new(PAD, edit_y, inner, edit_h, None);
    editor.set_buffer(edit_buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, theme, false);

    let mut chk_y = edit_y + edit_h + 8;
    let mut make_check = |label: &str| {
        let mut cb = CheckButton::new(PAD, chk_y, inner, row, None);
        cb.set_label(&esc(label));
        paint::check(&mut cb, theme);
        chk_y += row + 2;
        cb
    };
    let chk_rules = is_api.then(|| {
        let mut cb = make_check(
            "Include active workspace rules (AGENTS.md, CLAUDE.md, trusted .feather-code/rules)",
        );
        cb.set_checked(initial_include_rules);
        cb.emit_to(&tx, Msg::PromptDirty);
        cb
    });
    let chk_save_default = endpoint_default_label.map(&mut make_check);

    grp_prompt.resizable(&editor);
    grp_prompt.end();

    // =========================================================================
    // TAB 2: Context & Rules
    // =========================================================================
    let mut items: Vec<ContextEntry> = context_entries.to_vec();
    items.sort_by(|a, b| {
        b.active_for_backend
            .cmp(&a.active_for_backend)
            .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });

    let mut grp_ctx = Group::new(PAD, body_y, inner, body_h, None);
    grp_ctx.set_frame(FrameType::NoBox);
    grp_ctx.begin();

    const KINDS: [&str; 5] = ["All kinds", "Rules", "Skills", "Commands", "Agents"];
    let count_w = paint::label_width("999/999 shown", paint::hint_size(theme));
    let only_w = paint::check_width("Active only", size);
    let kind_w = paint::label_width("All kinds", size) + 40;
    let search_w = (inner - count_w - only_w - kind_w - 24).max(120);

    let mut search = Input::new(PAD, body_y, search_w, row, None);
    paint::input(&mut search, theme);
    search.set_tooltip("Filter by filename, path, or scope");
    search.set_trigger(CallbackTrigger::Changed);
    search.emit_to(&tx, Msg::FilterChanged);

    let mut fx = PAD + search_w + 8;
    let mut kind_choice = Choice::new(fx, body_y, kind_w, row, None);
    for opt in KINDS {
        kind_choice.add_choice(opt);
    }
    kind_choice.set_value(0);
    paint::choice(&mut kind_choice, theme);
    kind_choice.emit_to(&tx, Msg::FilterChanged);

    fx += kind_w + 8;
    let mut active_only = CheckButton::new(fx, body_y, only_w, row, "Active only");
    paint::check(&mut active_only, theme);
    active_only.emit_to(&tx, Msg::FilterChanged);

    let mut count_lbl = Frame::new(PAD + inner - count_w, body_y, count_w, row, None);
    paint::hint(&mut count_lbl, theme);
    count_lbl.set_align(Align::Right | Align::Inside | Align::Clip);

    let list_y = body_y + row + 8;
    let list_h = ((body_h - row - 8) * 2 / 5).max(row * 2);
    let mut ctx_list = HoldBrowser::new(PAD, list_y, inner, list_h, None);
    paint::list_or(&mut ctx_list, theme, "No matching context or rule files");
    {
        let tx = tx.clone();
        ctx_list.set_callback(move |_| {
            if app::event_clicks() {
                tx.send(Msg::EditCtx);
            } else {
                tx.send(Msg::SelectCtx);
            }
        });
    }

    let meta_y = list_y + list_h + 8;
    let mut meta_lbl = Frame::new(PAD, meta_y, inner, line_h, None);
    paint::hint(&mut meta_lbl, theme);
    meta_lbl.set_align(Align::Left | Align::Inside | Align::Clip);

    let mut ctx_preview_buf = TextBuffer::default();
    ctx_preview_buf.can_undo(false);
    let preview_y = meta_y + line_h + 6;
    let preview_h = (body_y + body_h - preview_y).max(row * 2);
    let mut ctx_preview = TextDisplay::new(PAD, preview_y, inner, preview_h, None);
    ctx_preview.set_buffer(ctx_preview_buf.clone());
    ctx_preview.wrap_mode(WrapMode::AtBounds, 0);
    ctx_preview.show_cursor(false);
    paint::text_view(&mut ctx_preview, theme, true);
    let preview_path = Rc::new(RefCell::new(String::new()));
    highlight_view(&mut ctx_preview, preview_path.clone(), theme);

    grp_ctx.resizable(&ctx_preview);
    grp_ctx.end();

    // =========================================================================
    // TAB 3: Model Preview (collapsible sections)
    // =========================================================================
    let mut grp_preview = Group::new(PAD, body_y, inner, body_h, None);
    grp_preview.set_frame(FrameType::NoBox);
    grp_preview.begin();

    let mut lbl_payload_summary = Frame::new(PAD, body_y, inner, line_h, None);
    paint::hint(&mut lbl_payload_summary, theme);
    lbl_payload_summary.set_align(Align::Left | Align::Inside | Align::Clip);

    let scroll_y = body_y + line_h + 6;
    let scroll_h = (body_y + body_h - scroll_y).max(row * 3);
    let mut payload_scroll = Scroll::new(PAD, scroll_y, inner, scroll_h, None);
    payload_scroll.set_type(ScrollType::Vertical);
    paint::scroll(&mut payload_scroll, theme, true);
    payload_scroll.end();

    grp_preview.resizable(&payload_scroll);
    grp_preview.end();

    host.resizable(&grp_prompt);
    host.end();
    win.resizable(&host);

    // =========================================================================
    // Footer buttons (contextual left side + Apply / Close on right)
    // =========================================================================
    let clear_w = paint::button_width("Clear", theme, false, 84);
    let mut btn_clear = Button::new(PAD, btn_y, clear_w, row, "Clear");
    paint::button(&mut btn_clear, theme, false);
    btn_clear.emit_to(&tx, Msg::ClearPrompt);

    let edit_w = paint::button_width("Edit…", theme, false, 84);
    let rev_w = paint::button_width("Reveal in Files", theme, false, 96);
    let copy_p_w = paint::button_width("Copy Path", theme, false, 88);
    let mut btn_ctx_edit = Button::new(PAD, btn_y, edit_w, row, "Edit…");
    let mut btn_ctx_reveal = Button::new(PAD + edit_w + 8, btn_y, rev_w, row, "Reveal in Files");
    let mut btn_ctx_copy = Button::new(
        PAD + edit_w + 8 + rev_w + 8,
        btn_y,
        copy_p_w,
        row,
        "Copy Path",
    );
    paint::button(&mut btn_ctx_edit, theme, false);
    paint::button(&mut btn_ctx_reveal, theme, false);
    paint::button(&mut btn_ctx_copy, theme, false);
    btn_ctx_edit.emit_to(&tx, Msg::EditCtx);
    btn_ctx_reveal.emit_to(&tx, Msg::RevealCtx);
    btn_ctx_copy.emit_to(&tx, Msg::CopyCtxPath);

    let exp_w = paint::button_width("Expand all", theme, false, 88);
    let col_w = paint::button_width("Collapse all", theme, false, 92);
    let copy_all_w = paint::button_width("Copy full text", theme, false, 102);
    let mut btn_expand_all = Button::new(PAD, btn_y, exp_w, row, "Expand all");
    let mut btn_collapse_all = Button::new(PAD + exp_w + 8, btn_y, col_w, row, "Collapse all");
    let mut btn_copy_payload = Button::new(
        PAD + exp_w + 8 + col_w + 8,
        btn_y,
        copy_all_w,
        row,
        "Copy full text",
    );
    paint::button(&mut btn_expand_all, theme, false);
    paint::button(&mut btn_collapse_all, theme, false);
    paint::button(&mut btn_copy_payload, theme, false);
    btn_expand_all.emit_to(&tx, Msg::ExpandAllPayload);
    btn_collapse_all.emit_to(&tx, Msg::CollapseAllPayload);
    btn_copy_payload.emit_to(&tx, Msg::CopyPayload);

    let close_w = paint::button_width("Close", theme, false, 84);
    let apply_w = paint::button_width("Apply", theme, true, 88);
    let mut btn_close = Button::new(
        w - PAD - apply_w - 8 - close_w,
        btn_y,
        close_w,
        row,
        "Close",
    );
    let mut btn_apply = Button::new(w - PAD - apply_w, btn_y, apply_w, row, "Apply");
    paint::button(&mut btn_close, theme, false);
    paint::button(&mut btn_apply, theme, true);
    btn_close.emit_to(&tx, Msg::Close);
    btn_apply.emit_to(&tx, Msg::Apply);

    win.end();
    win.set_callback(|w| w.hide());
    {
        let tx_key = tx.clone();
        win.handle(move |_w, ev| {
            if ev == Event::KeyDown {
                let k = app::event_key();
                if k == Key::Escape {
                    tx_key.send(Msg::Close);
                    return true;
                }
                if app::is_event_ctrl() && k == Key::from_char('s') {
                    tx_key.send(Msg::Apply);
                    return true;
                }
            }
            false
        });
    }

    // =========================================================================
    // State & helpers for Context tab
    // =========================================================================
    let mut filtered_indices: Vec<usize> = Vec::new();
    let mut any_ctx_edited = false;

    let load_ctx_preview = |entry: Option<&ContextEntry>,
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

    let rebuild_ctx_list = |items: &[ContextEntry],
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

    rebuild_ctx_list(
        &items,
        &mut filtered_indices,
        "",
        0,
        false,
        &mut ctx_list,
        &mut count_lbl,
        None,
    );
    let initial_ctx = filtered_indices.first().and_then(|&i| items.get(i));
    load_ctx_preview(
        initial_ctx,
        &mut meta_lbl,
        &mut ctx_preview_buf,
        &mut btn_ctx_edit,
        &mut btn_ctx_reveal,
        &mut btn_ctx_copy,
    );

    // =========================================================================
    // State & helpers for Model Preview tab
    // =========================================================================
    let collapsed_flags: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let mut payload_sections: Vec<PayloadSection> = Vec::new();
    let mut payload_rows: Vec<PayloadRow> = Vec::new();
    let mut payload_dirty = true;

    let layout_payload = |scroll: &mut Scroll,
                          rows: &mut [PayloadRow],
                          flags: &[bool],
                          row_h: i32,
                          theme: &Theme| {
        let prev_y = scroll.yposition();
        scroll.scroll_to(0, 0);
        let pad = 8;
        let sb_w = paint::scrollbar_size(theme);
        let cw = (scroll.w() - pad * 2 - sb_w - 4).max(120);
        let sx = scroll.x() + pad;
        let mut sy = scroll.y() + pad;
        let hdr_h = (row_h + 2).max(26);
        for (i, pr) in rows.iter_mut().enumerate() {
            let collapsed = flags.get(i).copied().unwrap_or(true);
            pr.hdr.resize(sx, sy, cw, hdr_h);
            pr.hdr.show();
            sy += hdr_h + 4;
            if collapsed {
                pr.view.hide();
            } else {
                pr.view.resize(sx, sy, cw, pr.body_h);
                pr.view.show();
                sy += pr.body_h + 8;
            }
        }
        let total_h = sy - scroll.y() + pad;
        let max_scroll = (total_h - scroll.h()).max(0);
        scroll.scroll_to(0, prev_y.clamp(0, max_scroll));
        scroll.redraw();
    };

    let rebuild_payload = |scroll: &mut Scroll,
                           lbl_summary: &mut Frame,
                           sections: &mut Vec<PayloadSection>,
                           rows: &mut Vec<PayloadRow>,
                           flags_rc: &Rc<RefCell<Vec<bool>>>,
                           edit_buf: &TextBuffer,
                           chk_rules: &Option<CheckButton>,
                           tx: &modal::Sender<Msg>| {
        let prompt = edit_buf.text();
        let inc = chk_rules
            .as_ref()
            .map(CheckButton::is_checked)
            .unwrap_or(initial_include_rules);
        let new_sections = build_payload(&prompt, inc);
        let total_bytes: usize = new_sections.iter().map(|s| s.body.len()).sum();
        let approx_tokens = total_bytes / 4;
        lbl_summary.set_label(&esc(&format!(
            "{} sections  ·  {}  (~{} tokens)  —  click any section header to expand or collapse",
            new_sections.len(),
            format_bytes(total_bytes as u64),
            approx_tokens
        )));

        // Preserve collapse state by section title if already opened/closed.
        let prev_states: std::collections::HashMap<String, bool> = sections
            .iter()
            .zip(flags_rc.borrow().iter().copied())
            .map(|(s, f)| (s.title.clone(), f))
            .collect();
        let new_flags: Vec<bool> = new_sections
            .iter()
            .map(|s| {
                prev_states
                    .get(&s.title)
                    .copied()
                    .unwrap_or(s.default_collapsed)
            })
            .collect();
        *flags_rc.borrow_mut() = new_flags;

        scroll.clear();
        rows.clear();
        scroll.begin();
        let mono_line = (theme.mono_size - 1).max(10) + 5;
        for (idx, sec) in new_sections.iter().enumerate() {
            let mut hdr = Button::default();
            hdr.set_label(&sec.title);
            hdr.set_frame(FrameType::NoBox);
            hdr.super_draw(false);
            hdr.clear_visible_focus();
            hdr.handle(|w, ev| {
                if matches!(ev, Event::Enter | Event::Leave) {
                    w.redraw();
                }
                false
            });
            let flags_draw = flags_rc.clone();
            let badge = sec.badge.clone();
            let th = theme.clone();
            hdr.draw(move |b| {
                let collapsed = flags_draw.borrow().get(idx).copied().unwrap_or(true);
                draw_payload_header(b, collapsed, &badge, &th);
            });
            hdr.emit_to(tx, Msg::TogglePayload(idx));

            let mut buf = TextBuffer::default();
            buf.can_undo(false);
            buf.set_text(&sec.body);
            let mut view = TextDisplay::default();
            view.set_buffer(buf);
            view.wrap_mode(WrapMode::AtBounds, 0);
            view.show_cursor(false);
            paint::text_view(&mut view, theme, true);

            let est_lines = sec.body.lines().count().clamp(2, 16) as i32;
            let body_h = (est_lines * mono_line + 14).clamp(64, 280);
            rows.push(PayloadRow { hdr, view, body_h });
        }
        scroll.end();
        *sections = new_sections;
        let flags = flags_rc.borrow().clone();
        layout_payload(scroll, rows, &flags, row, theme);
    };

    // =========================================================================
    // Tab switching
    // =========================================================================
    let show_tab = |tab: ContextViewerTab,
                    grp_prompt: &mut Group,
                    grp_ctx: &mut Group,
                    grp_preview: &mut Group,
                    btn_clear: &mut Button,
                    btn_ctx_edit: &mut Button,
                    btn_ctx_reveal: &mut Button,
                    btn_ctx_copy: &mut Button,
                    btn_expand_all: &mut Button,
                    btn_collapse_all: &mut Button,
                    btn_copy_payload: &mut Button,
                    tab_btns: &mut [Button]| {
        active_tab.set(tab);
        match tab {
            ContextViewerTab::Prompt => {
                grp_prompt.show();
                grp_ctx.hide();
                grp_preview.hide();
                btn_clear.show();
                btn_ctx_edit.hide();
                btn_ctx_reveal.hide();
                btn_ctx_copy.hide();
                btn_expand_all.hide();
                btn_collapse_all.hide();
                btn_copy_payload.hide();
            }
            ContextViewerTab::Context => {
                grp_prompt.hide();
                grp_ctx.show();
                grp_preview.hide();
                btn_clear.hide();
                btn_ctx_edit.show();
                btn_ctx_reveal.show();
                btn_ctx_copy.show();
                btn_expand_all.hide();
                btn_collapse_all.hide();
                btn_copy_payload.hide();
            }
            ContextViewerTab::Preview => {
                grp_prompt.hide();
                grp_ctx.hide();
                grp_preview.show();
                btn_clear.hide();
                btn_ctx_edit.hide();
                btn_ctx_reveal.hide();
                btn_ctx_copy.hide();
                btn_expand_all.show();
                btn_collapse_all.show();
                btn_copy_payload.show();
            }
        }
        for b in tab_btns {
            b.redraw();
        }
    };

    show_tab(
        initial_tab,
        &mut grp_prompt,
        &mut grp_ctx,
        &mut grp_preview,
        &mut btn_clear,
        &mut btn_ctx_edit,
        &mut btn_ctx_reveal,
        &mut btn_ctx_copy,
        &mut btn_expand_all,
        &mut btn_collapse_all,
        &mut btn_copy_payload,
        &mut tab_btns,
    );
    if initial_tab == ContextViewerTab::Preview {
        rebuild_payload(
            &mut payload_scroll,
            &mut lbl_payload_summary,
            &mut payload_sections,
            &mut payload_rows,
            &collapsed_flags,
            &edit_buf,
            &chk_rules,
            &tx,
        );
        payload_dirty = false;
    }

    let mut prompt_outcome: Option<SystemPromptDialogResult> = None;
    let mut last_scroll_w = payload_scroll.w();
    win.show();
    if initial_tab == ContextViewerTab::Prompt {
        editor.take_focus().ok();
    }

    while win.shown() {
        app::wait_for(0.05).ok();
        if active_tab.get() == ContextViewerTab::Preview && payload_scroll.w() != last_scroll_w {
            last_scroll_w = payload_scroll.w();
            let flags = collapsed_flags.borrow().clone();
            layout_payload(&mut payload_scroll, &mut payload_rows, &flags, row, theme);
        }
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::SwitchTab(tab) => {
                    show_tab(
                        tab,
                        &mut grp_prompt,
                        &mut grp_ctx,
                        &mut grp_preview,
                        &mut btn_clear,
                        &mut btn_ctx_edit,
                        &mut btn_ctx_reveal,
                        &mut btn_ctx_copy,
                        &mut btn_expand_all,
                        &mut btn_collapse_all,
                        &mut btn_copy_payload,
                        &mut tab_btns,
                    );
                    if tab == ContextViewerTab::Preview && payload_dirty {
                        rebuild_payload(
                            &mut payload_scroll,
                            &mut lbl_payload_summary,
                            &mut payload_sections,
                            &mut payload_rows,
                            &collapsed_flags,
                            &edit_buf,
                            &chk_rules,
                            &tx,
                        );
                        payload_dirty = false;
                        last_scroll_w = payload_scroll.w();
                    }
                    win.redraw();
                }
                Msg::PromptDirty => {
                    payload_dirty = true;
                }
                Msg::ClearPrompt => {
                    edit_buf.set_text("");
                    payload_dirty = true;
                }
                Msg::FilterChanged => {
                    let prev_sel = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .and_then(|&i| items.get(i))
                        .map(|e| e.path.clone());
                    rebuild_ctx_list(
                        &items,
                        &mut filtered_indices,
                        &search.value(),
                        kind_choice.value(),
                        active_only.is_checked(),
                        &mut ctx_list,
                        &mut count_lbl,
                        prev_sel.as_deref(),
                    );
                    let entry = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .and_then(|&i| items.get(i));
                    load_ctx_preview(
                        entry,
                        &mut meta_lbl,
                        &mut ctx_preview_buf,
                        &mut btn_ctx_edit,
                        &mut btn_ctx_reveal,
                        &mut btn_ctx_copy,
                    );
                }
                Msg::SelectCtx => {
                    let entry = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .and_then(|&i| items.get(i));
                    load_ctx_preview(
                        entry,
                        &mut meta_lbl,
                        &mut ctx_preview_buf,
                        &mut btn_ctx_edit,
                        &mut btn_ctx_reveal,
                        &mut btn_ctx_copy,
                    );
                }
                Msg::EditCtx => {
                    let idx_opt = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .copied();
                    if let Some(item_idx) = idx_opt {
                        let path = items[item_idx].path.clone();
                        match edit_context_file_dialog(&path, theme) {
                            Ok(true) => {
                                any_ctx_edited = true;
                                payload_dirty = true;
                                if let Ok(md) = std::fs::metadata(&path) {
                                    items[item_idx].size_bytes = md.len();
                                }
                                load_ctx_preview(
                                    items.get(item_idx),
                                    &mut meta_lbl,
                                    &mut ctx_preview_buf,
                                    &mut btn_ctx_edit,
                                    &mut btn_ctx_reveal,
                                    &mut btn_ctx_copy,
                                );
                            }
                            Ok(false) => {}
                            Err(err) => crate::prompt::alert(&err),
                        }
                    }
                }
                Msg::RevealCtx => {
                    if let Some(entry) = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .and_then(|&i| items.get(i))
                    {
                        if let Err(err) = sys::reveal(&entry.path) {
                            crate::prompt::alert(&err);
                        }
                    }
                }
                Msg::CopyCtxPath => {
                    if let Some(entry) = ctx_list
                        .value()
                        .checked_sub(1)
                        .and_then(|l| filtered_indices.get(l as usize))
                        .and_then(|&i| items.get(i))
                    {
                        app::copy(&entry.path.display().to_string());
                    }
                }
                Msg::TogglePayload(idx) => {
                    if let Some(flag) = collapsed_flags.borrow_mut().get_mut(idx) {
                        *flag = !*flag;
                    }
                    let flags = collapsed_flags.borrow().clone();
                    layout_payload(&mut payload_scroll, &mut payload_rows, &flags, row, theme);
                }
                Msg::ExpandAllPayload => {
                    for f in collapsed_flags.borrow_mut().iter_mut() {
                        *f = false;
                    }
                    let flags = collapsed_flags.borrow().clone();
                    layout_payload(&mut payload_scroll, &mut payload_rows, &flags, row, theme);
                }
                Msg::CollapseAllPayload => {
                    for f in collapsed_flags.borrow_mut().iter_mut() {
                        *f = true;
                    }
                    let flags = collapsed_flags.borrow().clone();
                    layout_payload(&mut payload_scroll, &mut payload_rows, &flags, row, theme);
                }
                Msg::CopyPayload => {
                    if payload_dirty {
                        rebuild_payload(
                            &mut payload_scroll,
                            &mut lbl_payload_summary,
                            &mut payload_sections,
                            &mut payload_rows,
                            &collapsed_flags,
                            &edit_buf,
                            &chk_rules,
                            &tx,
                        );
                        payload_dirty = false;
                    }
                    app::copy(&flatten_payload_sections(&payload_sections));
                }
                Msg::Apply => {
                    prompt_outcome = Some(SystemPromptDialogResult {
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
                Msg::Close => {
                    win.hide();
                }
            }
        }
    }

    editor.set_buffer(None);
    ctx_preview.set_buffer(None);
    app::delete_widget(win);
    ContextViewerResult {
        prompt_change: prompt_outcome,
        context_edited: any_ctx_edited,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_payload_sections_formats_headers_and_bodies() {
        let sections = vec![
            PayloadSection {
                title: "Base System Instructions".into(),
                badge: "1 line · 20 B".into(),
                body: "You are a helpful AI.".into(),
                default_collapsed: false,
            },
            PayloadSection {
                title: "Chat History".into(),
                badge: "2 lines · 24 B".into(),
                body: "User: hi\nAssistant: hey\n".into(),
                default_collapsed: true,
            },
        ];
        let text = flatten_payload_sections(&sections);
        assert!(text.contains("=== Base System Instructions (1 line · 20 B) ==="));
        assert!(text.contains("You are a helpful AI."));
        assert!(text.contains("=== Chat History (2 lines · 24 B) ==="));
        assert!(text.contains("User: hi\nAssistant: hey"));
    }
}
