//! Applies the theme to every inspector widget.

use super::types::InspectorTab;
use super::widgets::{draw_choice_widget, style_browser, style_text_display};
use super::Inspector;
use crate::{paint, transcript, Theme};
use fltk::prelude::*;
use fltk::{
    app, draw,
    enums::{Align, Event, Font, FrameType},
};

impl Inspector {
    pub fn apply_theme(&mut self, t: &Theme) {
        self.state.borrow_mut().theme = Some(t.clone());

        self.root.set_frame(FrameType::FlatBox);
        self.root.set_color(t.color("panel"));

        self.status_scroll.set_frame(FrameType::NoBox);
        self.status_scroll.set_color(t.color("panel"));
        self.status_scroll
            .set_scrollbar_size((t.size - 2).clamp(9, 16));
        self.subagents_group.set_frame(FrameType::NoBox);
        self.subagents_group.set_color(t.color("panel"));
        self.changes_group.set_frame(FrameType::NoBox);
        self.changes_group.set_color(t.color("panel"));

        // Left-edge resize handle divider
        {
            let theme = t.clone();
            self.resize_handle.set_frame(FrameType::NoBox);
            self.resize_handle.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                draw::draw_rect_fill(x, y, w, h, theme.color("panel"));
                let hovered = app::event_inside_widget(f);
                draw::draw_rect_fill(
                    x,
                    y,
                    if hovered { 2 } else { 1 },
                    h,
                    theme.color(if hovered { "accent" } else { "grid" }),
                );
            });
        }

        // Top tab buttons
        for (btn, tab_kind) in [
            (&mut self.tab_status, InspectorTab::Status),
            (&mut self.tab_subagents, InspectorTab::Subagents),
            (&mut self.tab_changes, InspectorTab::Changes),
        ] {
            let st = self.state.clone();
            let theme = t.clone();
            btn.set_frame(FrameType::NoBox);
            btn.handle(|w, ev| {
                if matches!(
                    ev,
                    Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
                ) {
                    w.redraw();
                }
                false
            });
            btn.draw(move |b| {
                let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
                let active = st.borrow().active_tab == tab_kind;
                let hover = app::event_inside_widget(b);
                let bg = if active {
                    theme.color("bg")
                } else if hover {
                    theme.color("section")
                } else {
                    theme.color("panel")
                };
                paint::surface(x, y, w, h, bg, theme.color("outline"), theme.radius);
                if active {
                    draw::draw_rect_fill(
                        x + 2,
                        y + h - 2,
                        (w - 4).max(1),
                        2,
                        theme.color("accent"),
                    );
                }
                draw::set_font(
                    if active {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    (theme.size - 1).max(11),
                );
                paint::label(
                    &b.label(),
                    x + 2,
                    y,
                    w - 4,
                    h,
                    theme.color(if active { "text" } else { "dim" }),
                    Align::Center,
                );
            });
        }

        // Row labels
        for lbl in [
            &mut self.lbl_backend,
            &mut self.lbl_model,
            &mut self.lbl_effort,
            &mut self.lbl_mode,
            &mut self.lbl_agent,
            &mut self.lbl_schema,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 1).max(11));
            lbl.set_label_color(t.color("dim"));
        }

        // Keep Choice labels dynamically synced with SharedState inside draw callbacks
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_backend.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.backend_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_effort.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.effort_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_mode.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.mode_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_agent.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.agent_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_schema.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.schema_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_wt.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.wt_state.labels, &theme);
            });
        }

        // InputChoice (Model) & Inputs (Subagent message, Commit message)
        self.input_model.set_frame(FrameType::ThinDownBox);
        self.input_model.set_color(t.color("button"));
        self.input_model.input().set_color(t.color("button"));
        self.input_model
            .input()
            .set_text_color(t.color("button_fg"));
        self.input_model.input().set_text_size((t.size - 1).max(11));
        self.input_model
            .menu_button()
            .set_label_color(t.color("dim"));
        self.input_model
            .menu_button()
            .set_text_size((t.size - 1).max(11));

        for inp in [&mut self.input_sub_msg, &mut self.input_commit_msg] {
            inp.set_frame(FrameType::ThinDownBox);
            inp.set_color(t.color("field"));
            inp.set_text_color(t.color("field_fg"));
            inp.set_cursor_color(t.color("cursor"));
            inp.set_text_size((t.size - 1).max(11));
        }

        // Cards
        for card in [
            &mut self.card_session,
            &mut self.card_usage,
            &mut self.card_ext,
            &mut self.card_perms,
            &mut self.card_checkpoints,
            &mut self.card_context,
            &mut self.card_sub_usage,
        ] {
            let theme = t.clone();
            card.set_frame(FrameType::NoBox);
            card.draw(move |f| {
                paint::surface(
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    theme.color("bg"),
                    theme.color("outline"),
                    theme.radius,
                );
            });
        }

        // Card headers
        for hdr in [
            &mut self.hdr_session,
            &mut self.hdr_usage,
            &mut self.hdr_ext,
            &mut self.hdr_perms,
            &mut self.hdr_checkpoints,
            &mut self.hdr_context,
        ] {
            hdr.set_frame(FrameType::NoBox);
            hdr.set_label_font(Font::HelveticaBold);
            hdr.set_label_size((t.size - 1).max(11));
            hdr.set_label_color(t.color("heading"));
        }

        // Info lines
        for lbl in [
            &mut self.lbl_state,
            &mut self.lbl_session_id,
            &mut self.lbl_pid_mem,
            &mut self.lbl_tokens,
            &mut self.lbl_cache_tokens,
            &mut self.lbl_cost_dur,
            &mut self.lbl_context,
            &mut self.lbl_budget,
            &mut self.lbl_rate_limits,
            &mut self.lbl_plugins,
            &mut self.lbl_mcp,
            &mut self.lbl_perms_empty,
            &mut self.lbl_checkpoints_empty,
            &mut self.lbl_context_empty,
            &mut self.lbl_sub_usage,
            &mut self.lbl_sub_slots,
            &mut self.lbl_sub_meta,
            &mut self.lbl_chg_summary,
            &mut self.lbl_chg_meta,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 2).max(10));
            lbl.set_label_color(t.color("text"));
        }
        self.lbl_perms_empty.set_label_color(t.color("dim"));
        self.lbl_checkpoints_empty.set_label_color(t.color("dim"));
        self.lbl_context_empty.set_label_color(t.color("dim"));
        self.lbl_sub_meta.set_label_color(t.color("dim"));
        self.lbl_chg_meta.set_label_color(t.color("dim"));
        self.lbl_sub_usage.set_label_font(Font::HelveticaBold);
        self.lbl_chg_summary.set_label_font(Font::HelveticaBold);

        // Buttons
        paint::button(&mut self.btn_perm_allow, t, true);
        for b in [
            &mut self.btn_manage_schemas,
            &mut self.btn_budget,
            &mut self.btn_compact,
            &mut self.btn_clear_budget,
            &mut self.btn_perm_always,
            &mut self.btn_perm_deny,
            &mut self.btn_rewind_checkpoint,
            &mut self.btn_ctx_edit,
            &mut self.btn_ctx_reveal,
            &mut self.btn_sub_msg,
            &mut self.btn_sub_stop,
            &mut self.btn_sub_copy,
            &mut self.btn_sub_open,
            &mut self.btn_chg_refresh,
            &mut self.btn_wt_apply,
            &mut self.btn_wt_patch,
            &mut self.btn_wt_discard,
            &mut self.btn_chg_copy,
            &mut self.btn_chg_open,
            &mut self.btn_chg_revert,
            &mut self.btn_chg_stage,
            &mut self.btn_chg_stage_all,
            &mut self.btn_chg_unstage_all,
            &mut self.btn_chg_commits,
            &mut self.btn_chg_draft,
            &mut self.btn_chg_commit,
        ] {
            paint::button(b, t, false);
        }

        // Browsers & TextDisplays
        style_browser(&mut self.list_perms, t);
        style_browser(&mut self.list_checkpoints, t);
        style_browser(&mut self.list_context, t);
        style_browser(&mut self.list_subagents, t);
        style_browser(&mut self.list_changes, t);
        style_text_display(&mut self.perm_detail, t, true);
        style_text_display(&mut self.sub_display, t, false);
        style_text_display(&mut self.chg_display, t, true);
        self.chg_display
            .set_highlight_data_ext(self.chg_styles.clone(), transcript::style_table(t));

        self.root.redraw();
    }
}
