//! Status tab: control callbacks, layout and syncing the composer dropdowns.

use super::dialogs::prompt_budget_dialog;
use super::format::permission_detail;
use super::types::{
    InspectorCommand, PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY,
};
use super::widgets::measure_wrapped_height;
use super::{gauges, Inspector, CONNECTION_CLOSED};
use crate::{paint, Theme};
use fltk::prelude::*;

/// FLTK indents a label by this much. Taking it back lines captions up with the bars and tiles.
const LABEL_INSET: i32 = 3;

macro_rules! show_if {
    ($shown:expr, $($widget:expr),+) => {
        if $shown {
            $($widget.show();)+
        } else {
            $($widget.hide();)+
        }
    };
}

impl Inspector {
    pub(super) fn wire_status_callbacks(&mut self) {
        // Collapsible section header toggles
        for (hdr, key) in [
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage, "usage_details"),
            (&mut self.hdr_checkpoints, "checkpoints"),
            (&mut self.hdr_connection, CONNECTION_CLOSED),
        ] {
            let cmd_cb = self.on_cmd.clone();
            hdr.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ToggleSection(key.to_string()));
                }
            });
        }

        // Session config controls (Agent, Team, Context Viewer)
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_agent.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.agent_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetAgent(val));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_team.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.team_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SelectTeam(val));
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_manage_teams.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenTeams);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_view_context.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenSystemPrompt);
                }
            });
        }

        // Usage, Budget & Checkpoints callbacks
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.btn_budget.set_callback(move |_| {
                let (current, theme_opt) = {
                    let s = st.borrow();
                    (s.budget_current.clone(), s.theme.clone())
                };
                let Some(t) = theme_opt else {
                    return;
                };
                if let Some(vals) = prompt_budget_dialog(&current, &t) {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetBudget {
                            warn_cost_usd: vals.warn_cost_usd,
                            max_cost_usd: vals.max_cost_usd,
                            warn_tokens: vals.warn_tokens,
                            max_tokens: vals.max_tokens,
                        });
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_compact.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::Compact);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_continue.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ContinueInNewChat);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_clear_budget.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ClearBudgetCap);
                }
            });
        }
        {
            let st = self.state.clone();
            let mut btn_rewind = self.btn_rewind_checkpoint.clone();
            self.choice_checkpoints.set_callback(move |c| {
                let mut s = st.borrow_mut();
                if s.updating {
                    return;
                }
                let turn = s
                    .checkpoint_state
                    .values
                    .get(c.value() as usize)
                    .and_then(|v| v.parse::<usize>().ok());
                s.selected_checkpoint_turn = turn;
                if turn.is_some() {
                    btn_rewind.activate();
                } else {
                    btn_rewind.deactivate();
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.btn_rewind_checkpoint.set_callback(move |_| {
                let turn = {
                    let s = st.borrow();
                    s.selected_checkpoint_turn
                        .or_else(|| s.checkpoints.last().map(|cp| cp.turn_index))
                };
                let Some(turn_index) = turn else {
                    return;
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::RewindCheckpoint(turn_index));
                }
            });
        }

        // Pending permissions selection & buttons
        {
            let st = self.state.clone();
            let mut buf = self.perm_buf.clone();
            let mut b_allow = self.btn_perm_allow.clone();
            let mut b_always = self.btn_perm_always.clone();
            let mut b_deny = self.btn_perm_deny.clone();
            self.list_perms.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                let item = (line > 0)
                    .then(|| s.pending_permissions.get((line - 1) as usize).cloned())
                    .flatten();
                s.selected_perm = item.clone();
                drop(s);
                if let Some(item) = item {
                    buf.set_text(&permission_detail(&item));
                    b_allow.activate();
                    b_always.activate();
                    b_deny.activate();
                } else {
                    buf.set_text("");
                    b_allow.deactivate();
                    b_always.deactivate();
                    b_deny.deactivate();
                }
            });
        }
        for (btn, behavior) in [
            (&mut self.btn_perm_allow, PERM_BEHAVIOR_ALLOW),
            (&mut self.btn_perm_always, PERM_BEHAVIOR_ALWAYS),
            (&mut self.btn_perm_deny, PERM_BEHAVIOR_DENY),
        ] {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let beh = behavior.to_string();
            btn.set_callback(move |_| {
                // Only ever answer the request whose details are on screen.
                let item = {
                    let s = st.borrow();
                    s.selected_perm
                        .clone()
                        .filter(|p| s.pending_permissions.contains(p))
                };
                if let Some(p) = item {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::RespondPermission {
                            subagent_id: p.subagent_id,
                            request_id: p.request_id,
                            behavior: beh.clone(),
                        });
                    }
                }
            });
        }
    }

    pub(super) fn layout_status_tab(
        &mut self,
        cx: i32,
        body_y: i32,
        cw: i32,
        body_h: i32,
        t_size: i32,
    ) {
        let prev_scroll = self.status_scroll.yposition();
        self.status_scroll.scroll_to(0, 0);
        // The cards are as wide as the tab buttons above them. The scrollbar lies in the margin.
        self.status_scroll
            .resize(cx, body_y, cw + self.margin_right(), body_h);
        let sw = cw;
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let info_font = (t_size - 2).max(10);
        let hdr_h = (line_h + 4).max(22);
        let card_pad = 8;
        let inner_w = (sw - card_pad * 2).max(40);
        let card_gap = 6;
        let mut sy = body_y;

        let (theme, has_perms, session_open, usage_open, checkpoints_open, connection_open) = {
            let s = self.state.borrow();
            (
                s.theme.clone().unwrap_or_else(Theme::current),
                !s.pending_permissions.is_empty(),
                s.is_open("session"),
                s.is_open("usage_details"),
                s.is_open("checkpoints"),
                s.is_open(CONNECTION_CLOSED),
            )
        };

        // 1. Urgent Pending Permissions — surfaced at the very top when active, hidden when empty.
        if has_perms {
            let list_h = (line_h * 3 + 4).max(56);
            let detail_h = line_h * 6 + 4;
            let perms_h = card_pad * 2 + hdr_h + list_h + detail_h + row_h + 14;
            self.card_perms.resize(cx, sy, sw, perms_h);
            self.card_perms.show();
            self.hdr_perms
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.hdr_perms.show();
            self.lbl_perms_empty.hide();
            self.list_perms
                .resize(cx + card_pad, sy + card_pad + hdr_h + 2, inner_w, list_h);
            self.list_perms.show();
            let det_y = sy + card_pad + hdr_h + list_h + 6;
            self.perm_detail
                .resize(cx + card_pad, det_y, inner_w, detail_h);
            self.perm_detail.show();
            let btn_y = det_y + detail_h + 4;
            let bw = ((inner_w - 8) / 3).max(46);
            self.btn_perm_allow.resize(cx + card_pad, btn_y, bw, row_h);
            self.btn_perm_always
                .resize(cx + card_pad + bw + 4, btn_y, bw, row_h);
            self.btn_perm_deny.resize(
                cx + card_pad + (bw + 4) * 2,
                btn_y,
                (inner_w - (bw + 4) * 2).max(46),
                row_h,
            );
            self.btn_perm_allow.show();
            self.btn_perm_always.show();
            self.btn_perm_deny.show();
            sy += perms_h + card_gap;
        } else {
            self.card_perms.hide();
            self.hdr_perms.hide();
            self.lbl_perms_empty.hide();
            self.list_perms.hide();
            self.perm_detail.hide();
            self.btn_perm_allow.hide();
            self.btn_perm_always.hide();
            self.btn_perm_deny.hide();
        }

        // Both cards have the same columns: captions, then values and controls.
        let ix = cx + card_pad;
        let caption_w = ["Session ID", "Memory", "Team"]
            .into_iter()
            .map(|text| paint::label_width(text, paint::control_size(&theme)))
            .max()
            .unwrap_or(0)
            .min(inner_w / 2);
        let value_x = ix + caption_w;
        let value_w = inner_w - caption_w;
        let half_w = (inner_w - 4) / 2;
        let gap = 6;

        // 2. The Session card: the same for every agent.
        self.show_session(session_open, usage_open, checkpoints_open);
        self.hdr_session
            .resize(ix, sy + card_pad - 2, inner_w, hdr_h);
        let mut ry = sy + card_pad + hdr_h - 4;
        if session_open {
            ry += gap;
            for (caption, value) in [
                (&mut self.lbl_state, &mut self.val_state),
                (&mut self.lbl_memory, &mut self.val_memory),
            ] {
                caption.resize(ix - LABEL_INSET, ry, caption_w, line_h);
                value.resize(value_x, ry, value_w, line_h);
                ry += line_h;
            }
            ry += 4;

            self.lbl_agent
                .resize(ix - LABEL_INSET, ry, caption_w, row_h);
            self.choice_agent.resize(value_x, ry, value_w, row_h);
            ry += row_h + 4;
            let manage_w = (t_size * 7 / 2 + 8).min(value_w / 2);
            self.lbl_team.resize(ix - LABEL_INSET, ry, caption_w, row_h);
            self.choice_team
                .resize(value_x, ry, value_w - manage_w - 4, row_h);
            self.btn_manage_teams
                .resize(ix + inner_w - manage_w, ry, manage_w, row_h);
            ry += row_h + 4;
            self.btn_view_context.resize(ix, ry, inner_w, row_h);
            ry += row_h + gap;

            // Usage and Checkpoints: a heading, two tiles, and controls that fold away.
            let tiles_h = gauges::tiles_height(&theme);
            self.sep_usage.resize(ix, ry, inner_w, 1);
            ry += gap;
            self.hdr_usage.resize(ix, ry, inner_w, hdr_h);
            ry += hdr_h + 4;
            self.usage_tiles.resize(ix, ry, inner_w, tiles_h);
            ry += tiles_h + gap;
            if usage_open {
                let tokens_h = gauges::tokens_height(&theme);
                self.usage_tokens.resize(ix, ry + 2, inner_w, tokens_h);
                ry += tokens_h + 6;
                let budget = self.state.borrow().raw_budget_text.clone();
                let budget_h = measure_wrapped_height(&budget, inner_w, info_font, line_h, 4);
                self.lbl_budget
                    .resize(ix - LABEL_INSET, ry, inner_w + LABEL_INSET, budget_h);
                ry += budget_h + 4;
                self.btn_budget.resize(ix, ry, half_w, row_h);
                self.btn_clear_budget
                    .resize(ix + half_w + 4, ry, inner_w - half_w - 4, row_h);
                ry += row_h + gap;
            }

            self.sep_checkpoints.resize(ix, ry, inner_w, 1);
            ry += gap;
            self.hdr_checkpoints.resize(ix, ry, inner_w, hdr_h);
            ry += hdr_h + 4;
            self.checkpoint_tiles.resize(ix, ry, inner_w, tiles_h);
            ry += tiles_h;
            if checkpoints_open {
                ry += gap;
                let rewind_w = (t_size * 5 + 8).min(inner_w / 2);
                self.choice_checkpoints
                    .resize(ix, ry, inner_w - rewind_w - 4, row_h);
                self.btn_rewind_checkpoint
                    .resize(ix + inner_w - rewind_w, ry, rewind_w, row_h);
                ry += row_h;
            }
        }
        let card_h = ry + card_pad - sy;
        self.card_session.resize(cx, sy, sw, card_h);
        sy += card_h + card_gap;

        // 3. The connection's card: whatever depends on the agent that answers.
        self.show_connection(connection_open);
        self.hdr_connection
            .resize(ix, sy + card_pad - 2, inner_w, hdr_h);
        let mut ry = sy + card_pad + hdr_h - 4;
        if connection_open {
            ry += gap;
            for (caption, value) in [
                (&mut self.lbl_session_id, &mut self.val_session_id),
                (&mut self.lbl_process, &mut self.val_process),
                (&mut self.lbl_mcp, &mut self.val_mcp),
            ] {
                caption.resize(ix - LABEL_INSET, ry, caption_w, line_h);
                value.resize(value_x, ry, value_w, line_h);
                ry += line_h;
            }
            ry += 4;
            let count = self.state.borrow().figures.meters.len();
            let meters_h = gauges::meters_height(count.max(1), &theme);
            self.connection_meters.resize(ix, ry, inner_w, meters_h);
            ry += meters_h + 8;
            let compact_w = inner_w * 3 / 8;
            self.btn_compact.resize(ix, ry, compact_w, row_h);
            self.btn_continue
                .resize(ix + compact_w + 4, ry, inner_w - compact_w - 4, row_h);
            ry += row_h;
        }
        let card_h = ry + card_pad - sy;
        self.card_connection.resize(cx, sy, sw, card_h);
        sy += card_h + card_gap;

        // Small bottom spacer so the last card isn't flush with the viewport edge.
        self.status_bottom_spacer.resize(cx, sy, 4, 6);
        let content_h = (sy + 6) - body_y;
        let max_scroll = (content_h - body_h).max(0);
        self.status_scroll
            .scroll_to(0, prev_scroll.clamp(0, max_scroll));
    }

    fn show_session(&mut self, open: bool, usage: bool, checkpoints: bool) {
        show_if!(
            open,
            self.lbl_state,
            self.val_state,
            self.lbl_memory,
            self.val_memory,
            self.lbl_agent,
            self.choice_agent,
            self.lbl_team,
            self.choice_team,
            self.btn_manage_teams,
            self.btn_view_context,
            self.sep_usage,
            self.hdr_usage,
            self.usage_tiles,
            self.sep_checkpoints,
            self.hdr_checkpoints,
            self.checkpoint_tiles
        );
        show_if!(
            open && usage,
            self.usage_tokens,
            self.lbl_budget,
            self.btn_budget,
            self.btn_clear_budget
        );
        show_if!(
            open && checkpoints,
            self.choice_checkpoints,
            self.btn_rewind_checkpoint
        );
    }

    fn show_connection(&mut self, open: bool) {
        show_if!(
            open,
            self.lbl_session_id,
            self.val_session_id,
            self.lbl_process,
            self.lbl_mcp,
            self.val_process,
            self.val_mcp,
            self.connection_meters,
            self.btn_compact,
            self.btn_continue
        );
    }

    /// Synchronize only the dropdown selections and lock states (e.g. when composer options change).
    pub fn sync_controls_only(&mut self, agent: &str, team_slug: &str, live_locked: bool) {
        self.state.borrow_mut().updating = true;

        {
            let st = self.state.borrow();
            if let Some(i) = st.agent_state.values.iter().position(|v| v == agent) {
                self.choice_agent.set_value(i as i32);
            }
            if let Some(i) = st.team_state.values.iter().position(|v| v == team_slug) {
                self.choice_team.set_value(i as i32);
            }
        }

        if live_locked {
            self.choice_agent.deactivate();
        } else {
            self.choice_agent.activate();
        }

        self.state.borrow_mut().updating = false;
    }
}
