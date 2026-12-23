//! Status tab: control callbacks, layout and syncing the composer dropdowns.

use super::dialogs::prompt_budget_dialog;
use super::format::permission_detail;
use super::types::{
    InspectorCommand, PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY,
};
use super::widgets::measure_wrapped_height;
use super::Inspector;
use fltk::app;
use fltk::prelude::*;

impl Inspector {
    pub(super) fn wire_status_callbacks(&mut self) {
        // Collapsible section header toggles
        for (hdr, key) in [
            (&mut self.hdr_controls, "controls"),
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage, "usage"),
            (&mut self.hdr_ext, "extensions"),
            (&mut self.hdr_checkpoints, "checkpoints"),
            (&mut self.hdr_context, "context"),
        ] {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let sec = key.to_string();
            hdr.set_callback(move |_| {
                let now_folded = {
                    let mut s = st.borrow_mut();
                    if !s.folded_sections.remove(&sec) {
                        s.folded_sections.insert(sec.clone());
                        true
                    } else {
                        false
                    }
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ToggleSectionFold(sec.clone(), now_folded));
                }
            });
        }

        // 3. Status Tab controls
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_backend.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.backend_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetBackend(val));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.input_model.set_on_change(move |val| {
                if st.borrow().updating {
                    return;
                }
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::SetModel(val));
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_effort.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.effort_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetEffort(val));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_mode.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.mode_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetMode(val));
                    }
                }
            });
        }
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

        // 4. Budget, Checkpoints, Context & Pending permissions callbacks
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
            self.list_checkpoints.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                if line > 0 {
                    if let Some(cp) = s.checkpoints.get((line - 1) as usize).cloned() {
                        s.selected_checkpoint_turn = Some(cp.turn_index);
                        btn_rewind.activate();
                        return;
                    }
                }
                s.selected_checkpoint_turn = None;
                btn_rewind.deactivate();
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_checkpoints.clone();
            self.btn_rewind_checkpoint.set_callback(move |_| {
                let line = list.value();
                let cp = {
                    let s = st.borrow();
                    if line > 0 {
                        s.checkpoints.get((line - 1) as usize).cloned()
                    } else {
                        s.checkpoints.last().cloned()
                    }
                };
                let Some(cp) = cp else {
                    return;
                };
                // The window asks first, with the list of files that change.
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::RewindCheckpoint(cp.turn_index));
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let mut btn_reveal = self.btn_ctx_reveal.clone();
            self.list_context.set_callback(move |br| {
                let line = br.value();
                let picked = {
                    let mut s = st.borrow_mut();
                    if line > 0 {
                        if let Some(entry) = s.context_entries.get((line - 1) as usize).cloned() {
                            s.selected_context_path = Some(entry.path.clone());
                            btn_reveal.activate();
                            Some(entry.path)
                        } else {
                            s.selected_context_path = None;
                            btn_reveal.deactivate();
                            None
                        }
                    } else {
                        s.selected_context_path = None;
                        btn_reveal.deactivate();
                        None
                    }
                };
                if app::event_clicks() {
                    if let Some(p) = picked {
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::EditContextFile(p));
                        }
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_ctx_manage.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenContextManager);
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_context.clone();
            self.btn_ctx_reveal.set_callback(move |_| {
                let line = list.value();
                let path = {
                    let s = st.borrow();
                    if line > 0 {
                        s.context_entries
                            .get((line - 1) as usize)
                            .map(|e| e.path.clone())
                    } else {
                        s.selected_context_path.clone()
                    }
                };
                if let Some(p) = path {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::RevealContextFile(p));
                    }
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
        self.status_scroll.resize(cx, body_y, cw, body_h);

        let sb_w = self
            .state
            .borrow()
            .theme
            .as_ref()
            .map(crate::paint::scrollbar_size)
            .unwrap_or_else(|| (t_size - 2).clamp(9, 16))
            + 2;
        let sw = (cw - sb_w).max(60);
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let info_font = (t_size - 2).max(10);
        let hdr_h = (line_h + 4).max(22);
        let card_pad = 8;
        let inner_w = (sw - card_pad * 2).max(40);
        let card_gap = 6;
        let mut sy = body_y;

        let (
            has_perms,
            has_checkpoints,
            ctx_count,
            fold_controls,
            fold_session,
            fold_usage,
            fold_ext,
            fold_checkpoints,
            fold_context,
            raw_plugins,
            raw_mcp,
            raw_budget,
            raw_rates,
            raw_ctx_summary,
        ) = {
            let s = self.state.borrow();
            (
                !s.pending_permissions.is_empty(),
                !s.checkpoints.is_empty(),
                s.context_entries.len(),
                s.folded_sections.contains("controls"),
                s.folded_sections.contains("session"),
                s.folded_sections.contains("usage"),
                s.folded_sections.contains("extensions"),
                s.folded_sections.contains("checkpoints"),
                s.folded_sections.contains("context"),
                s.raw_plugins_text.clone(),
                s.raw_mcp_text.clone(),
                s.raw_budget_text.clone(),
                s.raw_rate_limits_text.clone(),
                s.raw_context_summary_text.clone(),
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

        // 2. Session Config (collapsible card)
        if fold_controls {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_controls.resize(cx, sy, sw, h);
            self.hdr_controls
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_backend.hide();
            self.choice_backend.hide();
            self.lbl_model.hide();
            self.input_model.hide();
            self.lbl_effort.hide();
            self.choice_effort.hide();
            self.lbl_mode.hide();
            self.choice_mode.hide();
            self.lbl_agent.hide();
            self.choice_agent.hide();
            self.lbl_schema.hide();
            self.choice_schema.hide();
            self.btn_manage_schemas.hide();
            self.lbl_prompt.hide();
            self.btn_system_prompt.hide();
            sy += h + card_gap;
        } else {
            let lbl_w = (t_size * 5 + 2).min(inner_w / 3).max(48);
            let ctrl_x = cx + card_pad + lbl_w + 4;
            let ctrl_w = (inner_w - lbl_w - 4).max(54);
            let body_rows_h = row_h * 7 + 4 * 6;
            let h = card_pad * 2 + hdr_h + 4 + body_rows_h;
            self.card_controls.resize(cx, sy, sw, h);
            self.hdr_controls
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);

            let mut ry = sy + card_pad + hdr_h + 4;
            self.lbl_backend.resize(cx + card_pad, ry, lbl_w, row_h);
            self.choice_backend.resize(ctrl_x, ry, ctrl_w, row_h);
            self.lbl_backend.show();
            self.choice_backend.show();
            ry += row_h + 4;

            self.lbl_model.resize(cx + card_pad, ry, lbl_w, row_h);
            self.input_model.resize(ctrl_x, ry, ctrl_w, row_h);
            self.lbl_model.show();
            self.input_model.show();
            ry += row_h + 4;

            for (lbl, ch) in [
                (&mut self.lbl_effort, &mut self.choice_effort),
                (&mut self.lbl_mode, &mut self.choice_mode),
                (&mut self.lbl_agent, &mut self.choice_agent),
            ] {
                lbl.resize(cx + card_pad, ry, lbl_w, row_h);
                ch.resize(ctrl_x, ry, ctrl_w, row_h);
                lbl.show();
                ch.show();
                ry += row_h + 4;
            }

            let manage_w = (t_size * 5 + 8).min(ctrl_w / 2).max(58);
            self.lbl_schema.resize(cx + card_pad, ry, lbl_w, row_h);
            self.choice_schema
                .resize(ctrl_x, ry, (ctrl_w - manage_w - 4).max(40), row_h);
            self.btn_manage_schemas
                .resize(ctrl_x + ctrl_w - manage_w, ry, manage_w, row_h);
            self.lbl_schema.show();
            self.choice_schema.show();
            self.btn_manage_schemas.show();
            ry += row_h + 4;

            self.lbl_prompt.resize(cx + card_pad, ry, lbl_w, row_h);
            self.btn_system_prompt.resize(ctrl_x, ry, ctrl_w, row_h);
            self.lbl_prompt.show();
            self.btn_system_prompt.show();
            sy += h + card_gap;
        }

        // 3. Live Session (collapsible card)
        if fold_session {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_session.resize(cx, sy, sw, h);
            self.hdr_session
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_state.hide();
            self.lbl_session_id.hide();
            self.lbl_pid_mem.hide();
            sy += h + card_gap;
        } else {
            let session_h = card_pad * 2 + hdr_h + line_h * 3 + 4;
            self.card_session.resize(cx, sy, sw, session_h);
            self.hdr_session
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            let mut ry = sy + card_pad + hdr_h + 2;
            self.lbl_state.resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_state.show();
            ry += line_h;
            self.lbl_session_id
                .resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_session_id.show();
            ry += line_h;
            self.lbl_pid_mem.resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_pid_mem.show();
            sy += session_h + card_gap;
        }

        // 4. Usage & Budget (collapsible card with dynamic wrapped heights)
        if fold_usage {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_usage.resize(cx, sy, sw, h);
            self.hdr_usage
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_tokens.hide();
            self.lbl_cache_tokens.hide();
            self.lbl_cost_dur.hide();
            self.lbl_context.hide();
            self.btn_compact.hide();
            self.lbl_budget.hide();
            self.btn_budget.hide();
            self.btn_clear_budget.hide();
            self.lbl_rate_limits.hide();
            sy += h + card_gap;
        } else {
            let budget_lbl_h = measure_wrapped_height(&raw_budget, inner_w, info_font, line_h, 4);
            let has_rates = !raw_rates.trim().is_empty() && raw_rates.trim() != "Limits: —";
            let rate_h = if has_rates {
                measure_wrapped_height(&raw_rates, inner_w, info_font, line_h, 3)
            } else {
                0
            };
            let rate_extra = if has_rates { rate_h + 6 } else { 0 };
            let stack_context = inner_w < 210;
            let ctx_row_h = if stack_context { row_h * 2 + 4 } else { row_h };
            let usage_h = card_pad * 2
                + hdr_h
                + line_h * 3
                + ctx_row_h
                + row_h
                + budget_lbl_h
                + rate_extra
                + 16;
            self.card_usage.resize(cx, sy, sw, usage_h);
            self.hdr_usage
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);

            let mut ry = sy + card_pad + hdr_h + 2;
            self.lbl_tokens.resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_tokens.show();
            ry += line_h;
            self.lbl_cache_tokens
                .resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_cache_tokens.show();
            ry += line_h;
            self.lbl_cost_dur.resize(cx + card_pad, ry, inner_w, line_h);
            self.lbl_cost_dur.show();
            ry += line_h + 4;

            if stack_context {
                self.lbl_context.resize(cx + card_pad, ry, inner_w, row_h);
                self.btn_compact
                    .resize(cx + card_pad, ry + row_h + 4, inner_w, row_h);
                self.lbl_context.show();
                self.btn_compact.show();
                ry += ctx_row_h + 4;
            } else {
                let compact_w = (t_size * 6 + 10).min(inner_w / 2).max(66);
                self.lbl_context.resize(
                    cx + card_pad,
                    ry,
                    (inner_w - compact_w - 4).max(40),
                    row_h,
                );
                self.btn_compact
                    .resize(cx + card_pad + inner_w - compact_w, ry, compact_w, row_h);
                self.lbl_context.show();
                self.btn_compact.show();
                ry += row_h + 4;
            }

            self.lbl_budget
                .resize(cx + card_pad, ry, inner_w, budget_lbl_h);
            self.lbl_budget.show();
            ry += budget_lbl_h + 4;

            let bud_w = ((inner_w - 4) / 2).max(62);
            self.btn_budget.resize(cx + card_pad, ry, bud_w, row_h);
            self.btn_clear_budget.resize(
                cx + card_pad + bud_w + 4,
                ry,
                (inner_w - bud_w - 4).max(62),
                row_h,
            );
            self.btn_budget.show();
            self.btn_clear_budget.show();
            ry += row_h;

            if has_rates {
                self.lbl_rate_limits
                    .resize(cx + card_pad, ry + 6, inner_w, rate_h);
                self.lbl_rate_limits.show();
            } else {
                self.lbl_rate_limits.hide();
            }
            sy += usage_h + card_gap;
        }

        // 5. Plugins & MCP (minimizable + dynamically measured wrapped rows with gap — zero overlap!)
        if fold_ext {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_ext.resize(cx, sy, sw, h);
            self.hdr_ext
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_plugins.hide();
            self.lbl_mcp.hide();
            sy += h + card_gap;
        } else {
            let plugins_h = measure_wrapped_height(&raw_plugins, inner_w, info_font, line_h, 4);
            let mcp_h = measure_wrapped_height(&raw_mcp, inner_w, info_font, line_h, 4);
            let ext_gap = 6;
            let ext_h = card_pad * 2 + hdr_h + plugins_h + ext_gap + mcp_h + 4;
            self.card_ext.resize(cx, sy, sw, ext_h);
            self.hdr_ext
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            let py = sy + card_pad + hdr_h + 2;
            self.lbl_plugins
                .resize(cx + card_pad, py, inner_w, plugins_h);
            self.lbl_plugins.show();
            self.lbl_mcp
                .resize(cx + card_pad, py + plugins_h + ext_gap, inner_w, mcp_h);
            self.lbl_mcp.show();
            sy += ext_h + card_gap;
        }

        // 6. Turn Checkpoints (collapsible card)
        if fold_checkpoints {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_checkpoints.resize(cx, sy, sw, h);
            self.hdr_checkpoints
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_checkpoints_empty.hide();
            self.list_checkpoints.hide();
            self.btn_rewind_checkpoint.hide();
            sy += h + card_gap;
        } else if has_checkpoints {
            let list_h = (line_h * 4 + 4).clamp(64, 108);
            let cp_h = card_pad * 2 + hdr_h + list_h + row_h + 12;
            self.card_checkpoints.resize(cx, sy, sw, cp_h);
            self.hdr_checkpoints
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_checkpoints_empty.hide();
            self.list_checkpoints
                .resize(cx + card_pad, sy + card_pad + hdr_h + 4, inner_w, list_h);
            self.list_checkpoints.show();
            let btn_y = sy + card_pad + hdr_h + list_h + 8;
            self.btn_rewind_checkpoint
                .resize(cx + card_pad, btn_y, inner_w, row_h);
            self.btn_rewind_checkpoint.show();
            sy += cp_h + card_gap;
        } else {
            let cp_h = card_pad * 2 + hdr_h + line_h + 4;
            self.card_checkpoints.resize(cx, sy, sw, cp_h);
            self.hdr_checkpoints
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_checkpoints_empty.resize(
                cx + card_pad,
                sy + card_pad + hdr_h + 2,
                inner_w,
                line_h,
            );
            self.lbl_checkpoints_empty.show();
            self.list_checkpoints.hide();
            self.btn_rewind_checkpoint.hide();
            sy += cp_h + card_gap;
        }

        // 7. Active Context & Rules (simplified summary + compact list + View/Edit modal button)
        if fold_context {
            let h = card_pad * 2 + hdr_h - 4;
            self.card_context.resize(cx, sy, sw, h);
            self.hdr_context
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_context_summary.hide();
            self.list_context.hide();
            self.btn_ctx_manage.hide();
            self.btn_ctx_reveal.hide();
            sy += h + card_gap;
        } else if ctx_count > 0 {
            let sum_h = measure_wrapped_height(&raw_ctx_summary, inner_w, info_font, line_h, 3);
            let rows = (ctx_count as i32).clamp(1, 4);
            let list_h = (rows * (line_h + 1) + 6).clamp(40, 88);
            let ctx_h = card_pad * 2 + hdr_h + sum_h + list_h + row_h + 16;
            self.card_context.resize(cx, sy, sw, ctx_h);
            self.hdr_context
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            let sum_y = sy + card_pad + hdr_h + 2;
            self.lbl_context_summary
                .resize(cx + card_pad, sum_y, inner_w, sum_h);
            self.lbl_context_summary.show();
            let list_y = sum_y + sum_h + 4;
            self.list_context
                .resize(cx + card_pad, list_y, inner_w, list_h);
            self.list_context.show();
            let btn_y = list_y + list_h + 6;
            let reveal_w = (t_size * 5 + 8).min(inner_w / 2).max(58);
            self.btn_ctx_manage.resize(
                cx + card_pad,
                btn_y,
                (inner_w - reveal_w - 4).max(60),
                row_h,
            );
            self.btn_ctx_reveal
                .resize(cx + card_pad + inner_w - reveal_w, btn_y, reveal_w, row_h);
            self.btn_ctx_manage.show();
            self.btn_ctx_reveal.show();
            sy += ctx_h + card_gap;
        } else {
            let sum_h = measure_wrapped_height(&raw_ctx_summary, inner_w, info_font, line_h, 3);
            let ctx_h = card_pad * 2 + hdr_h + sum_h + 4;
            self.card_context.resize(cx, sy, sw, ctx_h);
            self.hdr_context
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.lbl_context_summary.resize(
                cx + card_pad,
                sy + card_pad + hdr_h + 2,
                inner_w,
                sum_h,
            );
            self.lbl_context_summary.show();
            self.list_context.hide();
            self.btn_ctx_manage.hide();
            self.btn_ctx_reveal.hide();
            sy += ctx_h + card_gap;
        }

        // Small bottom spacer so the last card isn't flush with the viewport edge.
        self.status_bottom_spacer.resize(cx, sy, 4, 6);
        let content_h = (sy + 6) - body_y;
        let max_scroll = (content_h - body_h).max(0);
        self.status_scroll
            .scroll_to(0, prev_scroll.clamp(0, max_scroll));
    }

    /// Synchronize only the dropdown selections and lock states (e.g. when composer options change).
    // One argument per control; they are only ever passed straight through.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_controls_only(
        &mut self,
        backend: &str,
        model: &str,
        effort: &str,
        mode: &str,
        agent: &str,
        schema_slug: &str,
        live_locked: bool,
    ) {
        self.state.borrow_mut().updating = true;

        {
            let st = self.state.borrow();
            if let Some(pos) = st.backend_state.values.iter().position(|v| v == backend) {
                if self.choice_backend.value() != pos as i32 {
                    self.choice_backend.set_value(pos as i32);
                }
            }
            if let Some(pos) = st.effort_state.values.iter().position(|v| v == effort) {
                if self.choice_effort.value() != pos as i32 {
                    self.choice_effort.set_value(pos as i32);
                }
            }
            if let Some(pos) = st.mode_state.values.iter().position(|v| v == mode) {
                if self.choice_mode.value() != pos as i32 {
                    self.choice_mode.set_value(pos as i32);
                }
            }
            if let Some(pos) = st.agent_state.values.iter().position(|v| v == agent) {
                if self.choice_agent.value() != pos as i32 {
                    self.choice_agent.set_value(pos as i32);
                }
            }
            if let Some(pos) = st.schema_state.values.iter().position(|v| v == schema_slug) {
                if self.choice_schema.value() != pos as i32 {
                    self.choice_schema.set_value(pos as i32);
                }
            }
        }

        let model_focused = self.input_model.has_focus();
        if !model_focused {
            let target_model = if model.trim().is_empty() {
                "Default"
            } else {
                model.trim()
            };
            if self.input_model.value() != target_model {
                self.input_model.set_value(target_model);
            }
        }

        if live_locked {
            self.choice_backend.deactivate();
            self.choice_agent.deactivate();
        } else {
            self.choice_backend.activate();
            self.choice_agent.activate();
        }

        self.state.borrow_mut().updating = false;
        self.status_scroll.redraw();
    }
}
