//! Changes tab: callbacks, layout, file list and the selected file's diff.

use super::diff::entry_diff_text;
use super::drafts::apply_input_draft;
use super::format::{compute_diff_display_buffers, esc};
use super::revert::{
    conflict_message, is_unmerged, revert_allowed, revert_prompt, stage_action,
    validate_path_inside_root, StageAction,
};
use super::types::{ChangeEntry, ChangesSnapshot, InspectorCommand};
use super::widgets::sync_choice_items;
use super::Inspector;
use crate::theme;
use fltk::prelude::*;
use fltk::{
    app,
    button::Button,
    dialog,
    enums::{Event, Key},
    frame::Frame,
    text::{TextBuffer, TextDisplay},
};

impl Inspector {
    pub(super) fn wire_changes_callbacks(&mut self) {
        // 6. Changes Tab callbacks
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_chg_refresh.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::RefreshChanges);
                }
            });
        }
        {
            let st = self.state.clone();
            self.choice_wt.set_callback(move |c| {
                let mut s = st.borrow_mut();
                if s.updating {
                    return;
                }
                if let Some(id) = s.wt_state.values.get(c.value() as usize).cloned() {
                    s.selected_wt_id = Some(id);
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let ch = self.choice_wt.clone();
            self.btn_wt_apply.set_callback(move |_| {
                let wt_id = {
                    let s = st.borrow();
                    s.wt_state
                        .values
                        .get(ch.value() as usize)
                        .cloned()
                        .or_else(|| s.selected_wt_id.clone())
                };
                if let Some(id) = wt_id {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::ApplyWorktree(id));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let ch = self.choice_wt.clone();
            self.btn_wt_patch.set_callback(move |_| {
                let wt_id = {
                    let s = st.borrow();
                    s.wt_state
                        .values
                        .get(ch.value() as usize)
                        .cloned()
                        .or_else(|| s.selected_wt_id.clone())
                };
                if let Some(id) = wt_id {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::CreateWorktreePatch(id));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let ch = self.choice_wt.clone();
            self.btn_wt_discard.set_callback(move |_| {
                let wt = {
                    let s = st.borrow();
                    let id = s
                        .wt_state
                        .values
                        .get(ch.value() as usize)
                        .cloned()
                        .or_else(|| s.selected_wt_id.clone());
                    id.and_then(|id| s.changes.worktrees.iter().find(|w| w.id == id).cloned())
                };
                let Some(wt) = wt else {
                    return;
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::DiscardWorktree(wt.id));
                }
            });
        }
        {
            let st = self.state.clone();
            let mut lbl_meta = self.lbl_chg_meta.clone();
            let mut buf = self.chg_buf.clone();
            let mut style_buf = self.chg_styles.clone();
            let mut disp = self.chg_display.clone();
            let mut b_copy = self.btn_chg_copy.clone();
            let mut b_open = self.btn_chg_open.clone();
            let mut b_revert = self.btn_chg_revert.clone();
            let mut b_stage = self.btn_chg_stage.clone();
            self.list_changes.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                let entry_idx = change_index_for_row(&s.changes.entries, line);
                if let Some(idx) = entry_idx {
                    let entry = s.changes.entries[idx].clone();
                    s.selected_change_key = Some((entry.root.clone(), entry.rel_path.clone()));
                    let diff = entry_diff_text(&s.changes, &entry);
                    let can_revert = revert_allowed(&s.changes.worktrees, &entry);
                    s.last_diff_text = diff.clone();
                    drop(s);
                    update_changes_widgets(
                        Some(&entry),
                        &diff,
                        true,
                        false,
                        can_revert,
                        &mut lbl_meta,
                        &mut buf,
                        &mut style_buf,
                        &mut disp,
                        &mut b_copy,
                        &mut b_open,
                        &mut b_revert,
                        &mut b_stage,
                    );
                } else {
                    s.selected_change_key = None;
                    let (diff, is_diff, is_error) = if !s.changes.full_diff.is_empty() {
                        (s.changes.full_diff.clone(), true, false)
                    } else if let Some(err) = &s.changes.error {
                        (err.clone(), false, true)
                    } else {
                        ("Working tree is clean.".to_string(), false, false)
                    };
                    s.last_diff_text = diff.clone();
                    drop(s);
                    update_changes_widgets(
                        None,
                        &diff,
                        is_diff,
                        is_error,
                        false,
                        &mut lbl_meta,
                        &mut buf,
                        &mut style_buf,
                        &mut disp,
                        &mut b_copy,
                        &mut b_open,
                        &mut b_revert,
                        &mut b_stage,
                    );
                }
            });
        }
        {
            let buf = self.chg_buf.clone();
            self.btn_chg_copy.set_callback(move |_| {
                app::copy(&buf.text());
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_changes.clone();
            self.btn_chg_open.set_callback(move |_| {
                let line = list.value();
                let s = st.borrow();
                if let Some(idx) = change_index_for_row(&s.changes.entries, line) {
                    let abs_path = s.changes.entries[idx].abs_path.clone();
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::OpenChangedFile { abs_path });
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_changes.clone();
            self.btn_chg_revert.set_callback(move |_| {
                let line = list.value();
                let entry = {
                    let s = st.borrow();
                    change_index_for_row(&s.changes.entries, line)
                        .map(|idx| s.changes.entries[idx].clone())
                        .filter(|e| revert_allowed(&s.changes.worktrees, e))
                };
                let Some(entry) = entry else {
                    return;
                };
                if is_unmerged(&entry.status_code) {
                    dialog::alert_default(&theme::safe_dialog_text(&conflict_message(
                        &entry.rel_path,
                    )));
                    return;
                }
                if let Err(err) = validate_path_inside_root(&entry.root, &entry.rel_path) {
                    dialog::alert_default(&theme::safe_dialog_text(&err));
                    return;
                }
                let prompt = revert_prompt(&entry);
                if dialog::choice2_default(
                    &theme::safe_dialog_text(&prompt),
                    "Cancel",
                    "Revert",
                    "",
                ) == Some(1)
                {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::RevertChangedFile {
                            root: entry.root,
                            rel_path: entry.rel_path,
                            status_code: entry.status_code,
                            is_untracked: entry.is_untracked,
                        });
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_changes.clone();
            self.btn_chg_stage.set_callback(move |_| {
                let line = list.value();
                let entry = {
                    let s = st.borrow();
                    change_index_for_row(&s.changes.entries, line)
                        .map(|idx| s.changes.entries[idx].clone())
                };
                let Some(entry) = entry.filter(|e| e.worktree_label.is_none()) else {
                    return;
                };
                let cmd = match stage_action(&entry.status_code) {
                    StageAction::Stage | StageAction::StageRest => {
                        InspectorCommand::StageFile(entry.rel_path)
                    }
                    StageAction::Unstage => InspectorCommand::UnstageFile(entry.rel_path),
                    StageAction::Conflicted => return,
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(cmd);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_chg_stage_all.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::StageAll);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_chg_unstage_all.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::UnstageAll);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_chg_commits.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenCommits);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_chg_draft.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::DraftCommitMessage);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            let inp = self.input_commit_msg.clone();
            self.btn_chg_commit.set_callback(move |_| {
                let msg = inp.value().trim().to_string();
                if msg.is_empty() {
                    dialog::alert_default("Enter or draft a commit message first.");
                    return;
                }
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::CommitChanges(msg));
                }
            });
            let cmd_cb2 = self.on_cmd.clone();
            self.input_commit_msg.handle(move |w, ev| {
                if ev == Event::KeyDown && matches!(app::event_key(), Key::Enter | Key::KPEnter) {
                    let msg = w.value().trim().to_string();
                    if !msg.is_empty() {
                        if let Ok(mut cb) = cmd_cb2.try_borrow_mut() {
                            (cb)(InspectorCommand::CommitChanges(msg));
                        }
                    }
                    return true;
                }
                false
            });
        }
    }

    pub(super) fn layout_changes_tab(
        &mut self,
        cx: i32,
        body_y: i32,
        cw: i32,
        body_h: i32,
        t_size: i32,
    ) {
        self.changes_group.resize(cx, body_y, cw, body_h);
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let mut sy = body_y;

        let ref_w = (t_size * 5 + 10).min(cw / 3).max(64);
        self.lbl_chg_summary
            .resize(cx, sy, (cw - ref_w - 4).max(40), row_h);
        self.btn_chg_refresh
            .resize(cx + cw - ref_w, sy, ref_w, row_h);
        sy += row_h + 4;

        let has_wt = !self.state.borrow().changes.worktrees.is_empty();
        let btn_font = (t_size - 1).max(11);
        if has_wt {
            let btn_apply_w = (crate::paint::measure_text(
                &self.btn_wt_apply.label(),
                fltk::enums::Font::Helvetica,
                btn_font,
            ) + 12)
                .min(cw / 5)
                .max(44);
            let btn_patch_w = (crate::paint::measure_text(
                &self.btn_wt_patch.label(),
                fltk::enums::Font::Helvetica,
                btn_font,
            ) + 12)
                .min(cw / 3)
                .max(64);
            let btn_disc_w = (crate::paint::measure_text(
                &self.btn_wt_discard.label(),
                fltk::enums::Font::Helvetica,
                btn_font,
            ) + 12)
                .min(cw / 5)
                .max(52);
            let btns_w = btn_apply_w + btn_patch_w + btn_disc_w + 12;
            let ch_w = (cw - btns_w).max(52);
            self.choice_wt.resize(cx, sy, ch_w, row_h);
            self.btn_wt_apply
                .resize(cx + ch_w + 4, sy, btn_apply_w, row_h);
            self.btn_wt_patch
                .resize(cx + ch_w + 4 + btn_apply_w + 4, sy, btn_patch_w, row_h);
            self.btn_wt_discard.resize(
                cx + ch_w + 4 + btn_apply_w + 4 + btn_patch_w + 4,
                sy,
                (cw - ch_w - btn_apply_w - btn_patch_w - 12).max(44),
                row_h,
            );
            self.choice_wt.show();
            self.btn_wt_apply.show();
            self.btn_wt_patch.show();
            self.btn_wt_discard.show();
            sy += row_h + 4;
        } else {
            self.choice_wt.hide();
            self.btn_wt_apply.hide();
            self.btn_wt_patch.hide();
            self.btn_wt_discard.hide();
        }

        let fixed_bottom = line_h + 4 + (row_h + 4) * 3 + 4;
        let used_top = sy - body_y;
        let list_h = ((body_h - used_top - fixed_bottom - 54) * 35 / 100).clamp(54, 150);
        self.list_changes.resize(cx, sy, cw, list_h);
        sy += list_h + 4;

        self.lbl_chg_meta.resize(cx, sy, cw, line_h);
        sy += line_h + 4;

        let disp_h = (body_y + body_h - sy - (row_h + 4) * 3).max(50);
        self.chg_display.resize(cx, sy, cw, disp_h);
        sy += disp_h + 4;

        // Row A: File actions
        let bw = ((cw - 8) / 3).max(48);
        self.btn_chg_copy.resize(cx, sy, bw, row_h);
        self.btn_chg_open.resize(cx + bw + 4, sy, bw, row_h);
        self.btn_chg_revert
            .resize(cx + (bw + 4) * 2, sy, (cw - (bw + 4) * 2).max(48), row_h);
        sy += row_h + 4;

        // Row B: Git actions (proportional to measured button labels)
        let wg0 = crate::paint::measure_text(
            &self.btn_chg_stage.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 12;
        let wg1 = crate::paint::measure_text(
            &self.btn_chg_stage_all.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 12;
        let wg2 = crate::paint::measure_text(
            &self.btn_chg_unstage_all.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 12;
        let wg3 = crate::paint::measure_text(
            &self.btn_chg_commits.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 12;
        let gtotal = (wg0 + wg1 + wg2 + wg3).max(1);
        let gavail = (cw - 12).max(120);
        let g0 = (gavail * wg0 / gtotal).max(36);
        let g1 = (gavail * wg1 / gtotal).max(36);
        let g2 = (gavail * wg2 / gtotal).max(36);
        let g3 = (gavail - g0 - g1 - g2).max(36);
        self.btn_chg_stage.resize(cx, sy, g0, row_h);
        self.btn_chg_stage_all.resize(cx + g0 + 4, sy, g1, row_h);
        self.btn_chg_unstage_all
            .resize(cx + g0 + g1 + 8, sy, g2, row_h);
        self.btn_chg_commits
            .resize(cx + g0 + g1 + g2 + 12, sy, g3, row_h);
        sy += row_h + 4;

        // Row C: Commit message + Draft + Commit
        let draft_w = (t_size * 4 + 10).min(cw / 5).max(46);
        let commit_w = (t_size * 5 + 8).min(cw / 4).max(54);
        let inp_w = (cw - draft_w - commit_w - 8).max(48);
        self.input_commit_msg.resize(cx, sy, inp_w, row_h);
        self.btn_chg_draft
            .resize(cx + inp_w + 4, sy, draft_w, row_h);
        self.btn_chg_commit.resize(
            cx + inp_w + 4 + draft_w + 4,
            sy,
            (cw - inp_w - draft_w - 8).max(48),
            row_h,
        );
    }

    pub fn set_commit_message(&mut self, msg: &str) {
        self.input_commit_msg.set_value(msg);
        self.input_commit_msg.redraw();
    }

    /// Notes that a commit starts in `cwd`; false when one is already running there.
    pub fn begin_commit(&mut self, cwd: &str) -> bool {
        let started = self
            .state
            .borrow_mut()
            .committing
            .insert(cwd.trim().to_string());
        self.sync_commit_button();
        started
    }

    /// The commit of `message` in `cwd` ended. The message stays after a failure.
    pub fn end_commit(&mut self, cwd: &str, message: &str, ok: bool) {
        let key = cwd.trim().to_string();
        let current = self.input_commit_msg.value();
        let clear = {
            let mut st = self.state.borrow_mut();
            st.committing.remove(&key);
            ok && st.commit_drafts.used(&key, message, &current)
        };
        if clear {
            self.set_commit_message("");
        }
        self.sync_commit_button();
    }

    fn sync_commit_button(&mut self) {
        let busy = {
            let st = self.state.borrow();
            st.commit_drafts
                .key()
                .is_some_and(|k| st.committing.contains(k))
        };
        if busy {
            self.btn_chg_commit.deactivate();
            self.btn_chg_commit.set_tooltip("A commit is running");
        } else {
            self.btn_chg_commit.activate();
            self.btn_chg_commit.set_tooltip("Commit staged changes");
        }
    }

    pub fn set_changes(&mut self, snap: &ChangesSnapshot) {
        let current = self.input_commit_msg.value();
        let draft = self
            .state
            .borrow_mut()
            .commit_drafts
            .switch(Some(snap.cwd.trim().to_string()), &current);
        apply_input_draft(&mut self.input_commit_msg, draft);
        self.sync_commit_button();
        let had_wt = !self.state.borrow().changes.worktrees.is_empty();
        let has_wt = !snap.worktrees.is_empty();

        let count = snap.entries.len();
        self.tab_changes.set_label(&if count == 0 {
            "Changes".to_string()
        } else {
            format!("Changes ({count})")
        });

        let summary = if let Some(err) = &snap.error {
            if count == 0 {
                err.clone()
            } else {
                format!("{count} changed · {}", snap.refreshed_label)
            }
        } else if count == 0 {
            "Clean working tree".to_string()
        } else {
            snap.refreshed_label.clone()
        };
        self.lbl_chg_summary.set_label(&esc(&summary));

        // Worktrees selector
        {
            self.state.borrow_mut().updating = true;
            let wt_items: Vec<(String, String)> = snap
                .worktrees
                .iter()
                .map(|w| (w.id.clone(), format!("{} ({})", w.label, w.changed_count)))
                .collect();
            let prev_wt = self
                .state
                .borrow()
                .selected_wt_id
                .clone()
                .unwrap_or_default();
            sync_choice_items(
                &mut self.choice_wt,
                &self.state,
                |st| &mut st.wt_state,
                &wt_items,
                &prev_wt,
            );
            let idx = self.choice_wt.value() as usize;
            let mut st = self.state.borrow_mut();
            st.selected_wt_id = st.wt_state.values.get(idx).cloned();
            st.updating = false;
        }
        if has_wt {
            self.choice_wt.activate();
            self.btn_wt_apply.activate();
            self.btn_wt_patch.activate();
            self.btn_wt_discard.activate();
        } else {
            self.choice_wt.deactivate();
            self.btn_wt_apply.deactivate();
            self.btn_wt_patch.deactivate();
            self.btn_wt_discard.deactivate();
        }

        let prev_key = self.state.borrow().selected_change_key.clone();
        self.list_changes.clear();
        if count > 1 {
            self.list_changes
                .add(&esc(&format!("All changes ({count})")));
        }
        for entry in &snap.entries {
            let wt = entry
                .worktree_label
                .as_deref()
                .map(|w| format!(" · ({w})"))
                .unwrap_or_default();
            let attr = if entry.attribution.is_empty() {
                String::new()
            } else {
                format!(" · [{}]", entry.attribution)
            };
            self.list_changes.add(&esc(&format!(
                "[{}] {}{}{}",
                entry.status_code.trim(),
                entry.rel_path,
                attr,
                wt
            )));
        }

        let selected_entry_idx = if count == 0 {
            None
        } else if let Some((ref old_root, ref old_rel)) = prev_key {
            snap.entries
                .iter()
                .position(|e| &e.root == old_root && &e.rel_path == old_rel)
        } else if count == 1 {
            Some(0)
        } else {
            None
        };

        {
            let mut st = self.state.borrow_mut();
            st.changes = snap.clone();
            st.selected_change_key = selected_entry_idx.map(|idx| {
                (
                    snap.entries[idx].root.clone(),
                    snap.entries[idx].rel_path.clone(),
                )
            });
        }

        if let Some(idx) = selected_entry_idx {
            let row = if count > 1 { idx + 2 } else { idx + 1 };
            self.list_changes.select(row as i32);
            let entry = &snap.entries[idx];
            let diff = entry_diff_text(snap, entry);
            if self.state.borrow().last_diff_text != diff {
                self.state.borrow_mut().last_diff_text = diff.clone();
            }
            update_changes_widgets(
                Some(entry),
                &diff,
                true,
                false,
                revert_allowed(&snap.worktrees, entry),
                &mut self.lbl_chg_meta,
                &mut self.chg_buf,
                &mut self.chg_styles,
                &mut self.chg_display,
                &mut self.btn_chg_copy,
                &mut self.btn_chg_open,
                &mut self.btn_chg_revert,
                &mut self.btn_chg_stage,
            );
        } else {
            if count > 1 {
                self.list_changes.select(1);
            }
            let (diff, is_diff, is_error) = if !snap.full_diff.is_empty() {
                (snap.full_diff.clone(), true, false)
            } else if let Some(err) = &snap.error {
                (err.clone(), false, true)
            } else {
                ("Working tree is clean.".to_string(), false, false)
            };
            self.state.borrow_mut().last_diff_text = diff.clone();
            update_changes_widgets(
                None,
                &diff,
                is_diff,
                is_error,
                false,
                &mut self.lbl_chg_meta,
                &mut self.chg_buf,
                &mut self.chg_styles,
                &mut self.chg_display,
                &mut self.btn_chg_copy,
                &mut self.btn_chg_open,
                &mut self.btn_chg_revert,
                &mut self.btn_chg_stage,
            );
        }

        if had_wt != has_wt {
            let (bx, by, bw, bh) = self.state.borrow().last_bounds;
            if bw > 0 && bh > 0 {
                self.layout(bx, by, bw, bh);
            }
        }
        self.tab_changes.redraw();
        self.changes_group.redraw();
    }
}

fn change_index_for_row(entries: &[ChangeEntry], row_1_based: i32) -> Option<usize> {
    if entries.is_empty() || row_1_based <= 0 {
        return None;
    }
    if entries.len() > 1 {
        if row_1_based == 1 {
            None // "All changes" row
        } else {
            let idx = (row_1_based - 2) as usize;
            (idx < entries.len()).then_some(idx)
        }
    } else {
        let idx = (row_1_based - 1) as usize;
        (idx < entries.len()).then_some(idx)
    }
}

#[allow(clippy::too_many_arguments)]
fn update_changes_widgets(
    entry: Option<&ChangeEntry>,
    diff_text: &str,
    is_diff: bool,
    is_error: bool,
    can_revert: bool,
    lbl_meta: &mut Frame,
    buf: &mut TextBuffer,
    style_buf: &mut TextBuffer,
    disp: &mut TextDisplay,
    btn_copy: &mut Button,
    btn_open: &mut Button,
    btn_revert: &mut Button,
    btn_stage: &mut Button,
) {
    if let Some(e) = entry {
        let attr = if e.attribution.is_empty() {
            "unattributed"
        } else {
            e.attribution.as_str()
        };
        let meta = match &e.worktree_label {
            Some(wt) => format!("{} · by {attr} · worktree: {wt}", e.rel_path),
            None => format!("{} · by {attr}", e.rel_path),
        };
        lbl_meta.set_label(&esc(&meta));
        lbl_meta.set_tooltip(&e.abs_path.display().to_string());
        btn_open.activate();
        if can_revert {
            btn_revert.activate();
            btn_revert.set_tooltip("Discard changes to selected file");
        } else {
            btn_revert.deactivate();
            btn_revert.set_tooltip("Not for worktree files: use Discard for the whole worktree");
        }
        if e.worktree_label.is_none() {
            btn_stage.activate();
            match stage_action(&e.status_code) {
                StageAction::Unstage => {
                    btn_stage.set_label("Unstage");
                    btn_stage.set_tooltip("Unstage selected file");
                }
                StageAction::Stage => {
                    btn_stage.set_label("Stage");
                    btn_stage.set_tooltip("Stage selected file");
                }
                StageAction::StageRest => {
                    btn_stage.set_label("Stage rest");
                    btn_stage.set_tooltip("Stage the remaining changes to this file");
                }
                StageAction::Conflicted => {
                    btn_stage.set_label("Stage");
                    btn_stage.set_tooltip("Merge conflict: resolve it first");
                    btn_stage.deactivate();
                }
            }
        } else {
            btn_stage.set_label("Stage");
            btn_stage.deactivate();
        }
    } else {
        lbl_meta.set_label("Showing combined diff");
        lbl_meta.set_tooltip("");
        btn_open.deactivate();
        btn_revert.deactivate();
        btn_stage.set_label("Stage");
        btn_stage.deactivate();
    }
    let (styled_text, styles) = compute_diff_display_buffers(diff_text, is_diff, is_error);
    debug_assert_eq!(styled_text.len(), styles.len());
    if buf.text() != styled_text || style_buf.text() != styles {
        buf.set_text("");
        style_buf.set_text(&styles);
        buf.set_text(&styled_text);
        disp.set_insert_position(0);
        disp.show_insert_position();
    }
    if styled_text.trim().is_empty() {
        btn_copy.deactivate();
    } else {
        btn_copy.activate();
    }
    lbl_meta.redraw();
    btn_stage.redraw();
    disp.redraw();
}
