//! Status tab: control callbacks, layout and syncing the composer dropdowns.

use super::dialogs::prompt_budget_dialog;
use super::format::permission_detail;
use super::types::{
    InspectorCommand, PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY,
};
use super::widgets::measure_wrapped_height;
use super::Inspector;
use fltk::prelude::*;

impl Inspector {
    pub(super) fn wire_status_callbacks(&mut self) {
        // Collapsible section header toggles
        for (hdr, key) in [
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage_details, "usage_details"),
        ] {
            let cmd_cb = self.on_cmd.clone();
            hdr.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ToggleSection(key.to_string()));
                }
            });
        }

        // Session config controls (Agent, Schema, Context Viewer)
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
            self.choice_schema.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.schema_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SelectSchema(val));
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_manage_schemas.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenSchemas);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_system_prompt.set_callback(move |_| {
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

        let (has_perms, fold_session, fold_usage_details, raw_budget) = {
            let s = self.state.borrow();
            (
                !s.pending_permissions.is_empty(),
                !s.open_sections.contains("session"),
                !s.open_sections.contains("usage_details"),
                s.raw_budget_text.clone(),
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

        // 2. Unified "Session" card (Live Session -> Config -> Usage & Budget -> Turn Checkpoints)
        if fold_session {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_session.resize(cx, sy, sw, h);
            self.hdr_session
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_state.hide();
            self.lbl_session_id.hide();
            self.lbl_pid_mem.hide();
            self.sep_config.hide();
            self.lbl_agent.hide();
            self.choice_agent.hide();
            self.lbl_schema.hide();
            self.choice_schema.hide();
            self.btn_manage_schemas.hide();
            self.lbl_prompt.hide();
            self.btn_system_prompt.hide();
            self.sep_usage.hide();
            self.usage_visual.hide();
            self.btn_compact.hide();
            self.hdr_usage_details.hide();
            self.usage_tokens_bar.hide();
            self.lbl_tokens.hide();
            self.lbl_cache_tokens.hide();
            self.lbl_cost_dur.hide();
            self.lbl_budget.hide();
            self.btn_budget.hide();
            self.btn_clear_budget.hide();
            self.sep_checkpoints.hide();
            self.lbl_checkpoints.hide();
            self.choice_checkpoints.hide();
            self.btn_rewind_checkpoint.hide();
            sy += h + card_gap;
        } else {
            let ix = cx + card_pad;
            let sep_h = 9;
            let lbl_w = (t_size * 5 + 2).min(inner_w / 3).max(48);
            let ctrl_x = ix + lbl_w + 4;
            let ctrl_w = (inner_w - lbl_w - 4).max(54);

            self.hdr_session
                .resize(ix, sy + card_pad - 2, inner_w, hdr_h);
            let mut ry = sy + card_pad + hdr_h + 2;

            // --- Live Session fields at top ---
            self.lbl_state.resize(ix, ry, inner_w, line_h);
            self.lbl_state.show();
            ry += line_h;
            self.lbl_session_id.resize(ix, ry, inner_w, line_h);
            self.lbl_session_id.show();
            ry += line_h;
            self.lbl_pid_mem.resize(ix, ry, inner_w, line_h);
            self.lbl_pid_mem.show();
            ry += line_h + 2;

            // --- Session Config (Agent, Schema, Prompt -> Context Viewer) ---
            self.sep_config.resize(ix, ry, inner_w, sep_h);
            self.sep_config.show();
            ry += sep_h + 2;

            self.lbl_agent.resize(ix, ry, lbl_w, row_h);
            self.choice_agent.resize(ctrl_x, ry, ctrl_w, row_h);
            self.lbl_agent.show();
            self.choice_agent.show();
            ry += row_h + 4;

            let manage_w = (t_size * 5 + 8).min(ctrl_w / 2).max(58);
            self.lbl_schema.resize(ix, ry, lbl_w, row_h);
            self.choice_schema
                .resize(ctrl_x, ry, (ctrl_w - manage_w - 4).max(40), row_h);
            self.btn_manage_schemas
                .resize(ctrl_x + ctrl_w - manage_w, ry, manage_w, row_h);
            self.lbl_schema.show();
            self.choice_schema.show();
            self.btn_manage_schemas.show();
            ry += row_h + 4;

            self.lbl_prompt.resize(ix, ry, lbl_w, row_h);
            self.btn_system_prompt.resize(ctrl_x, ry, ctrl_w, row_h);
            self.lbl_prompt.show();
            self.btn_system_prompt.show();
            ry += row_h + 4;

            // --- Usage & Budget (fancy graphics + minimizable details) ---
            self.sep_usage.resize(ix, ry, inner_w, sep_h);
            self.sep_usage.show();
            ry += sep_h + 2;

            let visual_h = (line_h + 3 + 8 + 8 + 44).max(78);
            self.usage_visual.resize(ix, ry, inner_w, visual_h);
            self.usage_visual.show();
            ry += visual_h + 6;

            self.btn_compact.resize(ix, ry, inner_w, row_h);
            self.btn_compact.show();
            ry += row_h + 4;

            self.hdr_usage_details.resize(ix, ry, inner_w, hdr_h);
            self.hdr_usage_details.show();
            ry += hdr_h + 2;

            if fold_usage_details {
                self.usage_tokens_bar.hide();
                self.lbl_tokens.hide();
                self.lbl_cache_tokens.hide();
                self.lbl_cost_dur.hide();
                self.lbl_budget.hide();
                self.btn_budget.hide();
                self.btn_clear_budget.hide();
            } else {
                self.usage_tokens_bar.resize(ix, ry + 2, inner_w, 7);
                self.usage_tokens_bar.show();
                ry += 13;

                self.lbl_tokens.resize(ix, ry, inner_w, line_h);
                self.lbl_tokens.show();
                ry += line_h;
                self.lbl_cache_tokens.resize(ix, ry, inner_w, line_h);
                self.lbl_cache_tokens.show();
                ry += line_h;
                self.lbl_cost_dur.resize(ix, ry, inner_w, line_h);
                self.lbl_cost_dur.show();
                ry += line_h + 4;

                let budget_lbl_h =
                    measure_wrapped_height(&raw_budget, inner_w, info_font, line_h, 4);
                self.lbl_budget.resize(ix, ry, inner_w, budget_lbl_h);
                self.lbl_budget.show();
                ry += budget_lbl_h + 4;

                let bud_w = ((inner_w - 4) / 2).max(62);
                self.btn_budget.resize(ix, ry, bud_w, row_h);
                self.btn_clear_budget.resize(
                    ix + bud_w + 4,
                    ry,
                    (inner_w - bud_w - 4).max(62),
                    row_h,
                );
                self.btn_budget.show();
                self.btn_clear_budget.show();
                ry += row_h + 4;
            }

            // --- Turn Checkpoints dropdown at the end ---
            self.sep_checkpoints.resize(ix, ry, inner_w, sep_h);
            self.sep_checkpoints.show();
            ry += sep_h + 2;

            let rewind_w = (t_size * 5 + 8).min(inner_w / 3).max(58);
            self.lbl_checkpoints.resize(ix, ry, inner_w, line_h);
            self.lbl_checkpoints.show();
            ry += line_h + 2;
            self.choice_checkpoints
                .resize(ix, ry, (inner_w - rewind_w - 4).max(50), row_h);
            self.btn_rewind_checkpoint
                .resize(ix + inner_w - rewind_w, ry, rewind_w, row_h);
            self.choice_checkpoints.show();
            self.btn_rewind_checkpoint.show();
            ry += row_h;

            let session_h = (ry - sy) + card_pad;
            self.card_session.resize(cx, sy, sw, session_h);
            sy += session_h + card_gap;
        }

        // Small bottom spacer so the last card isn't flush with the viewport edge.
        self.status_bottom_spacer.resize(cx, sy, 4, 6);
        let content_h = (sy + 6) - body_y;
        let max_scroll = (content_h - body_h).max(0);
        self.status_scroll
            .scroll_to(0, prev_scroll.clamp(0, max_scroll));
    }

    /// Synchronize only the dropdown selections and lock states (e.g. when composer options change).
    pub fn sync_controls_only(&mut self, agent: &str, schema_slug: &str, live_locked: bool) {
        self.state.borrow_mut().updating = true;

        {
            let st = self.state.borrow();
            if let Some(i) = st.agent_state.values.iter().position(|v| v == agent) {
                self.choice_agent.set_value(i as i32);
            }
            if let Some(i) = st.schema_state.values.iter().position(|v| v == schema_slug) {
                self.choice_schema.set_value(i as i32);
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
