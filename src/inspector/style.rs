//! Applies the theme to every inspector widget.

use super::types::InspectorTab;
use super::widgets::{choice_text, draw_section_header};
use super::{gauges, Inspector, PermissionReview, CONNECTION_CLOSED};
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

        paint::scroll(&mut self.status_scroll, t, false);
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
            btn.super_draw(false);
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
                paint::tab(x, y, w, h, active, hover, &theme);
                draw::set_font(
                    if active {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    (theme.size - 1).max(11),
                );
                paint::label(
                    &paint::label_of(b),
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
            &mut self.lbl_state,
            &mut self.lbl_memory,
            &mut self.lbl_agent,
            &mut self.lbl_team,
            &mut self.lbl_session_id,
            &mut self.lbl_process,
            &mut self.lbl_mcp,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 1).max(11));
            lbl.set_label_color(t.color("dim"));
        }

        // The menu holds escaped labels; show the originals.
        macro_rules! synced_choice {
            ($widget:ident, $($field:ident).+) => {{
                let state = self.state.clone();
                paint::choice_with(&mut self.$widget, t, move |w| {
                    choice_text(w, &state.borrow().$($field).+.labels)
                });
            }};
        }
        synced_choice!(choice_agent, agent_state);
        synced_choice!(choice_team, team_state);
        synced_choice!(choice_checkpoints, checkpoint_state);
        synced_choice!(choice_wt, wt_state);
        synced_choice!(choice_sub_chat, chat.choice);

        // Inputs (Subagent message, Commit message)
        for inp in [&mut self.input_sub_msg, &mut self.input_commit_msg] {
            paint::restyle_input(inp, t);
        }
        paint::placeholder(&mut self.input_sub_msg, t, "Message");
        paint::placeholder(&mut self.input_commit_msg, t, "Commit message");

        // Cards
        for card in [
            &mut self.card_session,
            &mut self.card_connection,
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
        // Subtle horizontal dividers inside the unified Session card
        for sep in [&mut self.sep_usage, &mut self.sep_checkpoints] {
            let theme = t.clone();
            sep.set_frame(FrameType::NoBox);
            sep.draw(move |f| {
                let y = f.y() + f.h() / 2;
                draw::set_draw_color(theme.color("grid"));
                draw::draw_line(f.x(), y, f.x() + f.w() - 1, y);
            });
        }

        // Figures
        macro_rules! figure {
            ($widget:ident, $figures:ident, $frame:ident, $theme:ident => $draw:expr) => {{
                let (state, $theme) = (self.state.clone(), t.clone());
                self.$widget.set_frame(FrameType::NoBox);
                self.$widget.draw(move |f| {
                    let $figures = &state.borrow().figures;
                    let $frame = (f.x(), f.y(), f.w(), f.h());
                    $draw
                });
            }};
        }
        figure!(usage_tiles, v, at, theme => gauges::draw_tiles(at, &v.usage, &theme));
        figure!(usage_tokens, v, at, theme =>
            gauges::draw_tokens(at, v.tokens, &v.last_turn, &theme));
        figure!(checkpoint_tiles, v, at, theme => gauges::draw_tiles(at, &v.checkpoints, &theme));
        figure!(connection_meters, v, at, theme => gauges::draw_meters(at, &v.meters, &theme));

        // Highlight pending permissions card with an accent border so blocking approvals stand out.
        {
            let theme = t.clone();
            self.card_perms.set_frame(FrameType::NoBox);
            self.card_perms.draw(move |f| {
                paint::surface(
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    theme.color("bg"),
                    theme.color("accent"),
                    theme.radius,
                );
            });
        }

        // Collapsible card & sub-section headers
        for (hdr, key) in [
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage, "usage_details"),
            (&mut self.hdr_checkpoints, "checkpoints"),
            (&mut self.hdr_connection, CONNECTION_CLOSED),
        ] {
            let st = self.state.clone();
            let theme = t.clone();
            let sec = key.to_string();
            hdr.set_frame(FrameType::NoBox);
            hdr.handle(|w, ev| {
                if matches!(ev, Event::Enter | Event::Leave) {
                    w.redraw();
                }
                false
            });
            hdr.draw(move |b| {
                let s = st.borrow();
                let folded = !s.is_open(&sec);
                let badge = s.section_badges.get(&sec).map(String::as_str).unwrap_or("");
                draw_section_header(b, folded, badge, &theme);
            });
        }

        // Urgent non-collapsible header for Pending Permissions
        self.hdr_perms.set_frame(FrameType::NoBox);
        self.hdr_perms.set_label_font(Font::HelveticaBold);
        self.hdr_perms.set_label_size((t.size - 1).max(11));
        self.hdr_perms.set_label_color(t.color("accent"));

        // Info lines
        for lbl in [
            &mut self.lbl_budget,
            &mut self.lbl_sub_usage,
            &mut self.lbl_sub_slots,
            &mut self.lbl_sub_meta,
            &mut self.lbl_chg_summary,
            &mut self.lbl_chg_meta,
            &mut self.lbl_chg_branch,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 2).max(10));
            lbl.set_label_color(t.color("text"));
        }
        for value in [
            &mut self.val_state,
            &mut self.val_memory,
            &mut self.val_session_id,
            &mut self.val_process,
            &mut self.val_mcp,
        ] {
            value.set_frame(FrameType::NoBox);
            value.set_label_size(paint::control_size(t));
            value.set_label_color(t.color("text"));
            // Unlike a widget's own label, this ends in "…" when it does not fit.
            value.super_draw(false);
            let theme = t.clone();
            value.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                draw::draw_rect_fill(x, y, w, h, theme.color("bg"));
                draw::set_font(Font::Helvetica, f.label_size());
                let text = paint::truncate(&paint::label_of(f), w);
                paint::label(&text, x, y, w, h, f.label_color(), Align::Left);
            });
        }
        self.lbl_sub_meta.set_label_color(t.color("dim"));
        self.lbl_chg_meta.set_label_color(t.color("dim"));
        self.lbl_chg_branch.set_label_color(t.color("dim"));
        self.lbl_sub_usage.set_label_font(Font::HelveticaBold);
        self.lbl_chg_summary.set_label_font(Font::HelveticaBold);

        // Buttons
        self.review.apply_theme(t);
        paint::button(&mut self.btn_chg_commit, t, true);
        for b in [
            &mut self.btn_manage_teams,
            &mut self.btn_view_context,
            &mut self.btn_budget,
            &mut self.btn_compact,
            &mut self.btn_continue,
            &mut self.btn_clear_budget,
            &mut self.btn_rewind_checkpoint,
            &mut self.btn_sub_msg,
            &mut self.btn_sub_stop,
            &mut self.btn_sub_copy,
            &mut self.btn_sub_open,
            &mut self.btn_sub_run_log,
            &mut self.btn_sub_chat,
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
            &mut self.btn_chg_push,
        ] {
            paint::button(b, t, false);
        }

        self.sub_empty.apply_theme(t, "panel");
        self.chg_empty.apply_theme(t, "panel");

        // Browsers & TextDisplays
        paint::list(&mut self.list_perms, t);
        paint::list(&mut self.list_subagents, t);
        paint::list(&mut self.list_changes, t);
        paint::text_view(&mut self.sub_feed.display, t, false);
        paint::text_view(&mut self.chg_display, t, true);
        self.chg_display.set_highlight_data_ext(
            self.chg_styles.clone(),
            transcript::style_table_on(t, "field"),
        );
        self.sub_feed.display.set_highlight_data_ext(
            self.sub_feed.styles.clone(),
            transcript::panel_style_table(t),
        );
        self.root.redraw();
    }
}

impl PermissionReview {
    pub(crate) fn apply_theme(&mut self, t: &Theme) {
        paint::text_view(&mut self.detail, t, true);
        self.detail
            .set_highlight_data_ext(self.styles.clone(), transcript::style_table_on(t, "field"));
        paint::text_view(&mut self.scope, t, false);
        for (button, _) in self.buttons() {
            paint::button(button, t, false);
        }
    }
}
