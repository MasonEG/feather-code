//! Changes tab: callbacks, layout, file list and the selected file's diff.

use super::diff::entry_diff_text;
use super::drafts::apply_input_draft;
use super::format::{compute_diff_display_buffers, esc};
use super::revert::{
    conflict_message, is_unmerged, revert_allowed, revert_prompt, stage_action,
    validate_path_inside_root, StageAction,
};
use super::types::{Blocked, ChangeEntry, ChangesSnapshot, InspectorCommand};
use super::widgets::{refill, sync_choice_items};
use super::Inspector;
use crate::empty_state::Content;
use crate::git_push::PushState;
use crate::icons;
use fltk::prelude::*;
use fltk::{
    app,
    button::Button,
    enums::{Event, Key},
    frame::Frame,
    text::{TextBuffer, TextDisplay},
};

const GAP: i32 = 4;

/// Puts `buttons` side by side over the whole width, each as wide as its label needs in proportion.
fn lay_row(buttons: &mut [&mut Button], (x, y, w, h): (i32, i32, i32, i32), t_size: i32) {
    let font = (t_size - 1).max(11);
    let needs: Vec<i32> = buttons
        .iter()
        .map(|b| crate::paint::measure_text(&b.label(), fltk::enums::Font::Helvetica, font) + 12)
        .collect();
    let free = w - GAP * (buttons.len() as i32 - 1);
    let total = needs.iter().sum::<i32>().max(1);
    let (mut at, mut used) = (x, 0);
    for (i, b) in buttons.iter_mut().enumerate() {
        let bw = if i + 1 == needs.len() {
            free - used
        } else {
            free * needs[i] / total
        };
        b.resize(at, y, bw.max(1), h);
        at += bw + GAP;
        used += bw;
    }
}

/// How much of the tab gives way to a message that there is nothing to show.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Cover {
    #[default]
    Nothing,
    /// The list and the diff. What is for the whole repository stays.
    Files,
    All,
}

/// What the tab says when it has no files to show.
fn empty_view(snap: &ChangesSnapshot) -> (Cover, Content) {
    let said = |icon, title, body: &str| Content {
        icon,
        title,
        body: body.to_string(),
        ..Default::default()
    };
    if !snap.entries.is_empty() {
        return Default::default();
    }
    if snap.loading {
        let view = said(icons::BRANCH, "Looking for changes…", "");
        return (Cover::All, view);
    }
    let error = snap.error.as_deref().unwrap_or_default();
    if let (Some(why), true) = (snap.blocked, snap.worktrees.is_empty()) {
        let folder = std::path::Path::new(snap.cwd.trim());
        let name = folder.file_name().map_or_else(
            || folder.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let view = match why {
            Blocked::NoRepository => Content {
                primary: "Initialize Git",
                secondary: "Refresh",
                ..said(
                    icons::BRANCH,
                    "No Git repository",
                    &format!("“{name}” is not tracked by Git yet. Initialize it to review, commit and undo changes here. Your files stay as they are."),
                )
            },
            Blocked::NoFolder => Content {
                primary: "Choose folder…",
                secondary: "Refresh",
                ..said(
                    icons::FOLDER,
                    "No working folder",
                    if snap.cwd.is_empty() {
                        "Choose the folder that the agent works in."
                    } else {
                        error
                    },
                )
            },
            Blocked::NoGit => Content {
                primary: "Try again",
                ..said(
                    icons::BRANCH,
                    "Git is not installed",
                    "Install Git to review and commit changes here. Chats work without it.",
                )
            },
            Blocked::Refused => Content {
                primary: "Try again",
                ..said(icons::BRANCH, "Git cannot read this folder", error)
            },
        };
        return (Cover::All, view);
    }
    let view = if error.is_empty() {
        said(
            icons::CHECK,
            "No changes",
            "Files that you or the agent change appear here.",
        )
    } else {
        said(icons::BRANCH, "Git reported a problem", error)
    };
    (Cover::Files, view)
}

fn can_push(p: &PushState) -> bool {
    !p.remote.is_empty() && (p.is_new || p.ahead > 0)
}

/// The branch line and the Push button's tooltip.
fn describe_push(push: Option<&PushState>) -> (String, String) {
    let Some(p) = push else {
        return (String::new(), "There is no branch to push".into());
    };
    if p.remote.is_empty() {
        let line = format!("{} · no remote", p.branch);
        return (line, "This repository has no remote to push to".into());
    }
    let there = format!("{}/{}", p.remote, p.branch);
    if p.is_new {
        return (
            format!("{} · not on {} yet", p.branch, p.remote),
            format!("Create {there} and push to it"),
        );
    }
    let mut line = format!("{} → {there}", p.branch);
    if p.ahead > 0 {
        line.push_str(&format!(" · {} to push", p.ahead));
    }
    if p.behind > 0 {
        line.push_str(&format!(" · {} to pull", p.behind));
    }
    let tip = match (p.ahead, p.behind) {
        (0, _) => "Nothing to push".to_string(),
        (_, 0) => format!("Push commits to {there}"),
        _ => format!("{there} has commits that you do not have yet: pull them first"),
    };
    (line, tip)
}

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
            let cmd_cb = self.on_cmd.clone();
            self.chg_empty.primary.set_callback(move |_| {
                let cmd = {
                    let s = st.borrow();
                    match s.changes.blocked {
                        Some(Blocked::NoRepository) => {
                            InspectorCommand::InitRepository(s.changes.cwd.trim().into())
                        }
                        Some(Blocked::NoFolder) => InspectorCommand::ChooseFolder,
                        _ => InspectorCommand::RefreshChanges,
                    }
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(cmd);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.chg_empty.secondary.set_callback(move |_| {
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
                    crate::prompt::alert(&conflict_message(&entry.rel_path));
                    return;
                }
                if let Err(err) = validate_path_inside_root(&entry.root, &entry.rel_path) {
                    crate::prompt::alert(&err);
                    return;
                }
                let prompt = revert_prompt(&entry);
                if crate::prompt::confirm(&prompt, "Cancel", "Revert") {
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
            self.btn_chg_push.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::Push);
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
                    crate::prompt::alert("Enter or draft a commit message first.");
                    return;
                }
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::CommitChanges(msg));
                }
            });
            let cmd_cb2 = self.on_cmd.clone();
            self.input_commit_msg.handle(move |w, ev| {
                if matches!(ev, Event::Focus | Event::Unfocus) {
                    w.redraw();
                }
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

        // Whole repository: look.
        let font = (t_size - 1).max(11);
        let natural = |b: &Button| {
            crate::paint::measure_text(&b.label(), fltk::enums::Font::Helvetica, font) + 18
        };
        let look_w = natural(&self.btn_chg_commits) + natural(&self.btn_chg_refresh) + GAP;
        let look_w = look_w.min(cw * 2 / 3);
        self.lbl_chg_summary
            .resize(cx, sy, (cw - look_w - GAP).max(40), row_h);
        lay_row(
            &mut [&mut self.btn_chg_commits, &mut self.btn_chg_refresh],
            (cx + cw - look_w, sy, look_w, row_h),
            t_size,
        );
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

        // Below the diff: stage, message, commit and push, branch.
        let bottom = (row_h + GAP) * 3 + line_h;
        let used_top = sy - body_y;
        let above_diff = line_h + GAP + row_h + GAP;
        let list_h = ((body_h - used_top - above_diff - bottom - 54) * 35 / 100).clamp(54, 150);
        let files_y = sy;
        self.list_changes.resize(cx, sy, cw, list_h);
        sy += list_h + GAP;

        // The selected file.
        self.lbl_chg_meta.resize(cx, sy, cw, line_h);
        sy += line_h + GAP;
        lay_row(
            &mut [
                &mut self.btn_chg_stage,
                &mut self.btn_chg_open,
                &mut self.btn_chg_copy,
                &mut self.btn_chg_revert,
            ],
            (cx, sy, cw, row_h),
            t_size,
        );
        sy += row_h + GAP;

        let disp_h = (body_y + body_h - sy - bottom - GAP).max(50);
        self.chg_display.resize(cx, sy, cw, disp_h);
        sy += disp_h + GAP;
        let files_h = sy - GAP - files_y;

        // Whole repository, in the order of the work.
        lay_row(
            &mut [&mut self.btn_chg_stage_all, &mut self.btn_chg_unstage_all],
            (cx, sy, cw, row_h),
            t_size,
        );
        sy += row_h + GAP;
        let draft_w = natural(&self.btn_chg_draft).min(cw / 3);
        self.input_commit_msg
            .resize(cx, sy, cw - draft_w - GAP, row_h);
        self.btn_chg_draft
            .resize(cx + cw - draft_w, sy, draft_w, row_h);
        sy += row_h + GAP;
        let half = (cw - GAP) / 2;
        self.btn_chg_commit.resize(cx, sy, half, row_h);
        self.btn_chg_push
            .resize(cx + half + GAP, sy, cw - half - GAP, row_h);
        sy += row_h + GAP;
        self.lbl_chg_branch.resize(cx, sy, cw, line_h);

        let cover = self.state.borrow().changes_cover;
        self.show_changes_controls(cover);
        match cover {
            Cover::Nothing => self.chg_empty.hide(),
            Cover::Files => self.chg_empty.place(cx, files_y, cw, files_h),
            Cover::All => self.chg_empty.place(cx, body_y, cw, body_h),
        }
    }

    /// Hides what `cover` lies on and shows the rest. The row for worktrees shows itself.
    fn show_changes_controls(&mut self, cover: Cover) {
        for (mut w, shown) in [
            (self.list_changes.as_base_widget(), cover == Cover::Nothing),
            (self.lbl_chg_meta.as_base_widget(), cover == Cover::Nothing),
            (self.btn_chg_stage.as_base_widget(), cover == Cover::Nothing),
            (self.btn_chg_open.as_base_widget(), cover == Cover::Nothing),
            (self.btn_chg_copy.as_base_widget(), cover == Cover::Nothing),
            (
                self.btn_chg_revert.as_base_widget(),
                cover == Cover::Nothing,
            ),
            (self.chg_display.as_base_widget(), cover == Cover::Nothing),
            (self.lbl_chg_summary.as_base_widget(), cover != Cover::All),
            (self.btn_chg_commits.as_base_widget(), cover != Cover::All),
            (self.btn_chg_refresh.as_base_widget(), cover != Cover::All),
            (self.btn_chg_stage_all.as_base_widget(), cover != Cover::All),
            (
                self.btn_chg_unstage_all.as_base_widget(),
                cover != Cover::All,
            ),
            (self.input_commit_msg.as_base_widget(), cover != Cover::All),
            (self.btn_chg_draft.as_base_widget(), cover != Cover::All),
            (self.btn_chg_commit.as_base_widget(), cover != Cover::All),
            (self.btn_chg_push.as_base_widget(), cover != Cover::All),
            (self.lbl_chg_branch.as_base_widget(), cover != Cover::All),
        ] {
            if shown {
                w.show();
            } else {
                w.hide();
            }
        }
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

    /// The push of the repository in `cwd` starts: what to push, or None if one runs there or there is nothing to push.
    pub fn begin_push(&mut self, cwd: &str) -> Option<PushState> {
        let key = cwd.trim();
        let to = {
            let mut st = self.state.borrow_mut();
            if st.changes.cwd.trim() != key {
                return None;
            }
            let to = st.changes.push.clone().filter(can_push)?;
            st.pushing.insert(key.to_string()).then_some(to)
        };
        self.sync_push_button();
        to
    }

    pub fn end_push(&mut self, cwd: &str) {
        self.state.borrow_mut().pushing.remove(cwd.trim());
        self.sync_push_button();
    }

    fn sync_push_button(&mut self) {
        let (push, busy) = {
            let st = self.state.borrow();
            let busy = st.pushing.contains(st.changes.cwd.trim());
            (st.changes.push.clone(), busy)
        };
        let ahead = push.as_ref().map_or(0, |p| p.ahead);
        self.btn_chg_push.set_label(&match ahead {
            _ if busy => "Pushing…".to_string(),
            0 => "Push".to_string(),
            n => format!("Push ({n})"),
        });
        let (line, tip) = describe_push(push.as_ref());
        self.lbl_chg_branch.set_label(&esc(&line));
        self.lbl_chg_branch.set_tooltip(&line);
        self.btn_chg_push
            .set_tooltip(if busy { "A push is running" } else { &tip });
        if !busy && push.as_ref().is_some_and(can_push) {
            self.btn_chg_push.activate();
        } else {
            self.btn_chg_push.deactivate();
        }
        self.btn_chg_push.redraw();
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
        let mut rows = Vec::with_capacity(count + 1);
        if count > 1 {
            rows.push(esc(&format!("All changes ({count})")));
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
            rows.push(esc(&format!(
                "[{}] {}{}{}",
                entry.status_code.trim(),
                entry.rel_path,
                attr,
                wt
            )));
        }

        let had_selection = prev_key.is_some();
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
        self.sync_push_button();

        let row = match selected_entry_idx {
            Some(idx) if count > 1 => Some(idx + 1),
            None if count > 1 => Some(0),
            row => row,
        };
        let lost = had_selection && selected_entry_idx.is_none();
        refill(&mut self.list_changes, &rows, row, lost);
        if let Some(idx) = selected_entry_idx {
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

        let (cover, content) = empty_view(snap);
        let old_cover = std::mem::replace(&mut self.state.borrow_mut().changes_cover, cover);
        if self.chg_empty.set(content) || cover != old_cover || had_wt != has_wt {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_tab_says_why_and_offers_the_way_out() {
        let mut snap = ChangesSnapshot {
            cwd: "/work/gallery".into(),
            ..Default::default()
        };
        assert_eq!(empty_view(&snap).0, Cover::Files);
        assert_eq!(empty_view(&snap).1.title, "No changes");

        snap.blocked = Some(Blocked::NoRepository);
        let (cover, view) = empty_view(&snap);
        assert_eq!((cover, view.primary), (Cover::All, "Initialize Git"));
        assert!(view.body.contains("“gallery”"));

        snap.blocked = Some(Blocked::Refused);
        snap.error = Some("dubious ownership".into());
        assert!(empty_view(&snap).1.body.contains("dubious ownership"));

        // The worktrees of subagents can still be applied or discarded.
        snap.worktrees = vec![Default::default()];
        assert_eq!(empty_view(&snap).0, Cover::Files);
        snap.entries = vec![Default::default()];
        assert_eq!(empty_view(&snap).0, Cover::Nothing);
    }

    #[test]
    fn the_push_line_says_where_and_how_much() {
        let mut p = PushState {
            branch: "topic".into(),
            ..Default::default()
        };
        assert!(!can_push(&p));
        assert_eq!(describe_push(Some(&p)).0, "topic · no remote");
        p.remote = "origin".into();
        p.is_new = true;
        assert!(can_push(&p));
        assert_eq!(describe_push(Some(&p)).0, "topic · not on origin yet");
        p.is_new = false;
        assert!(!can_push(&p));
        (p.ahead, p.behind) = (2, 1);
        assert!(can_push(&p));
        let (line, tip) = describe_push(Some(&p));
        assert_eq!(line, "topic → origin/topic · 2 to push · 1 to pull");
        assert!(tip.contains("pull them first"));
        assert!(!describe_push(None).1.is_empty());
    }
}
