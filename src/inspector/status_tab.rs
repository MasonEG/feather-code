//! Status tab: control callbacks, layout and syncing the composer dropdowns.

use super::dialogs::prompt_budget_dialog;
use super::format::permission_detail;
use super::types::{
    InspectorCommand, PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY,
};
use super::Inspector;
use fltk::prelude::*;

impl Inspector {
    pub(super) fn wire_status_callbacks(&mut self) {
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
            self.input_model.set_callback(move |ic| {
                if st.borrow().updating {
                    return;
                }
                let raw = ic.value().unwrap_or_default();
                let trimmed = raw.trim();
                let val = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                    String::new()
                } else {
                    trimmed.to_string()
                };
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
            let mut btn_edit = self.btn_ctx_edit.clone();
            let mut btn_reveal = self.btn_ctx_reveal.clone();
            self.list_context.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                if line > 0 {
                    if let Some(entry) = s.context_entries.get((line - 1) as usize).cloned() {
                        s.selected_context_path = Some(entry.path);
                        btn_edit.activate();
                        btn_reveal.activate();
                        return;
                    }
                }
                s.selected_context_path = None;
                btn_edit.deactivate();
                btn_reveal.deactivate();
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_context.clone();
            self.btn_ctx_edit.set_callback(move |_| {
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
                        (cb)(InspectorCommand::EditContextFile(p));
                    }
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

        let sw = (cw - 14).max(60);
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let lbl_w = (t_size * 5 + 4).min(sw / 3).max(52);
        let ctrl_x = cx + lbl_w + 4;
        let ctrl_w = (sw - lbl_w - 4).max(54);
        let mut sy = body_y;

        {
            let (lbl, ch) = (&mut self.lbl_backend, &mut self.choice_backend);
            lbl.resize(cx, sy, lbl_w, row_h);
            ch.resize(ctrl_x, sy, ctrl_w, row_h);
            sy += row_h + 4;
        }
        self.lbl_model.resize(cx, sy, lbl_w, row_h);
        self.input_model.resize(ctrl_x, sy, ctrl_w, row_h);
        sy += row_h + 4;

        for (lbl, ch) in [
            (&mut self.lbl_effort, &mut self.choice_effort),
            (&mut self.lbl_mode, &mut self.choice_mode),
            (&mut self.lbl_agent, &mut self.choice_agent),
        ] {
            lbl.resize(cx, sy, lbl_w, row_h);
            ch.resize(ctrl_x, sy, ctrl_w, row_h);
            sy += row_h + 4;
        }

        let manage_w = (t_size * 5 + 10).min(ctrl_w / 2).max(60);
        self.lbl_schema.resize(cx, sy, lbl_w, row_h);
        self.choice_schema
            .resize(ctrl_x, sy, (ctrl_w - manage_w - 4).max(40), row_h);
        self.btn_manage_schemas
            .resize(ctrl_x + ctrl_w - manage_w, sy, manage_w, row_h);
        sy += row_h + 8;

        // Card 1: Session
        let card_pad = 8;
        let inner_w = (sw - card_pad * 2).max(40);
        let session_h = card_pad * 2 + line_h * 4 + 4;
        self.card_session.resize(cx, sy, sw, session_h);
        self.hdr_session
            .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
        self.lbl_state
            .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
        self.lbl_session_id
            .resize(cx + card_pad, sy + card_pad + line_h * 2, inner_w, line_h);
        self.lbl_pid_mem
            .resize(cx + card_pad, sy + card_pad + line_h * 3, inner_w, line_h);
        sy += session_h + 6;

        // Card 2: Usage, Budget & Rate Limits
        let budget_lbl_h = line_h * 2;
        let rate_h = line_h * 2;
        let usage_h = card_pad * 2 + line_h * 4 + budget_lbl_h + row_h * 2 + rate_h + 16;
        self.card_usage.resize(cx, sy, sw, usage_h);
        self.hdr_usage
            .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
        self.lbl_tokens
            .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
        self.lbl_cache_tokens
            .resize(cx + card_pad, sy + card_pad + line_h * 2, inner_w, line_h);
        self.lbl_cost_dur
            .resize(cx + card_pad, sy + card_pad + line_h * 3, inner_w, line_h);
        let context_y = sy + card_pad + line_h * 4 + 2;
        let compact_w = (t_size * 6 + 10).min(inner_w / 2).max(66);
        self.lbl_context.resize(
            cx + card_pad,
            context_y,
            (inner_w - compact_w - 4).max(40),
            row_h,
        );
        self.btn_compact.resize(
            cx + card_pad + inner_w - compact_w,
            context_y,
            compact_w,
            row_h,
        );
        let budget_y = context_y + row_h + 4;
        self.lbl_budget
            .resize(cx + card_pad, budget_y, inner_w, budget_lbl_h);
        let bbtn_y = budget_y + budget_lbl_h + 2;
        let bud_w = (t_size * 6 + 10).min((inner_w - 4) / 2).max(66);
        self.btn_budget.resize(cx + card_pad, bbtn_y, bud_w, row_h);
        self.btn_clear_budget.resize(
            cx + card_pad + bud_w + 4,
            bbtn_y,
            (inner_w - bud_w - 4).max(76),
            row_h,
        );
        self.lbl_rate_limits
            .resize(cx + card_pad, bbtn_y + row_h + 4, inner_w, rate_h);
        sy += usage_h + 6;

        // Card 3: Plugins & MCP
        let ext_line_h = line_h * 2;
        let ext_h = card_pad * 2 + line_h + ext_line_h * 2 + 4;
        self.card_ext.resize(cx, sy, sw, ext_h);
        self.hdr_ext
            .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
        self.lbl_plugins
            .resize(cx + card_pad, sy + card_pad + line_h, inner_w, ext_line_h);
        self.lbl_mcp.resize(
            cx + card_pad,
            sy + card_pad + line_h + ext_line_h,
            inner_w,
            ext_line_h,
        );
        sy += ext_h + 6;

        // Card 4: Pending Permissions
        let has_perms = !self.state.borrow().pending_permissions.is_empty();
        if has_perms {
            let list_h = (line_h * 3 + 4).max(56);
            let detail_h = line_h * 6 + 4;
            let perms_h = card_pad * 2 + line_h + list_h + detail_h + row_h + 12;
            self.card_perms.resize(cx, sy, sw, perms_h);
            self.hdr_perms
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_perms_empty.hide();
            self.list_perms
                .resize(cx + card_pad, sy + card_pad + line_h + 2, inner_w, list_h);
            self.list_perms.show();
            let det_y = sy + card_pad + line_h + list_h + 6;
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
            sy += perms_h + 6;
        } else {
            let perms_h = card_pad * 2 + line_h * 2 + 4;
            self.card_perms.resize(cx, sy, sw, perms_h);
            self.hdr_perms
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_perms_empty
                .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
            self.lbl_perms_empty.show();
            self.list_perms.hide();
            self.perm_detail.hide();
            self.btn_perm_allow.hide();
            self.btn_perm_always.hide();
            self.btn_perm_deny.hide();
            sy += perms_h + 6;
        }

        // Card 5: Turn Checkpoints
        let has_checkpoints = !self.state.borrow().checkpoints.is_empty();
        if has_checkpoints {
            let list_h = (line_h * 4 + 4).clamp(64, 110);
            let cp_h = card_pad * 2 + line_h + list_h + row_h + 10;
            self.card_checkpoints.resize(cx, sy, sw, cp_h);
            self.hdr_checkpoints
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_checkpoints_empty.hide();
            self.list_checkpoints.resize(
                cx + card_pad,
                sy + card_pad + line_h + 2,
                inner_w,
                list_h,
            );
            self.list_checkpoints.show();
            let btn_y = sy + card_pad + line_h + list_h + 6;
            self.btn_rewind_checkpoint
                .resize(cx + card_pad, btn_y, inner_w, row_h);
            self.btn_rewind_checkpoint.show();
            sy += cp_h + 6;
        } else {
            let cp_h = card_pad * 2 + line_h * 2 + 4;
            self.card_checkpoints.resize(cx, sy, sw, cp_h);
            self.hdr_checkpoints
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_checkpoints_empty.resize(
                cx + card_pad,
                sy + card_pad + line_h,
                inner_w,
                line_h,
            );
            self.lbl_checkpoints_empty.show();
            self.list_checkpoints.hide();
            self.btn_rewind_checkpoint.hide();
            sy += cp_h + 6;
        }

        // Card 6: Active Context & Rules
        let has_context = !self.state.borrow().context_entries.is_empty();
        if has_context {
            let list_h = (line_h * 4 + 4).clamp(64, 120);
            let ctx_h = card_pad * 2 + line_h + list_h + row_h + 10;
            self.card_context.resize(cx, sy, sw, ctx_h);
            self.hdr_context
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_context_empty.hide();
            self.list_context
                .resize(cx + card_pad, sy + card_pad + line_h + 2, inner_w, list_h);
            self.list_context.show();
            let btn_y = sy + card_pad + line_h + list_h + 6;
            let bw = ((inner_w - 4) / 2).max(50);
            self.btn_ctx_edit.resize(cx + card_pad, btn_y, bw, row_h);
            self.btn_ctx_reveal.resize(
                cx + card_pad + bw + 4,
                btn_y,
                (inner_w - bw - 4).max(50),
                row_h,
            );
            self.btn_ctx_edit.show();
            self.btn_ctx_reveal.show();
        } else {
            let ctx_h = card_pad * 2 + line_h * 2 + 4;
            self.card_context.resize(cx, sy, sw, ctx_h);
            self.hdr_context
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_context_empty
                .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
            self.lbl_context_empty.show();
            self.list_context.hide();
            self.btn_ctx_edit.hide();
            self.btn_ctx_reveal.hide();
        }

        self.status_scroll.scroll_to(0, prev_scroll.max(0));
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

        let model_focused = self.input_model.has_focus()
            || self.input_model.input().has_focus()
            || self.input_model.menu_button().has_focus();
        if !model_focused {
            let target_model = if model.trim().is_empty() {
                "Default"
            } else {
                model.trim()
            };
            if self.input_model.value().as_deref() != Some(target_model) {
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
