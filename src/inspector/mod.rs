//! Collapsible, drag-resizable Right Inspector Sidebar (`Status`, `Subagents`, `Changes`),
//! async/background git status + worktree diff collector, safe revert helpers, and
//! agent file attribution tracking.
//!
//! This module is intentionally decoupled from `Session` internals so it can be wired
//! cleanly via view-model structs and `InspectorCommand` callbacks.

mod attribution;
mod build;
mod changes_tab;
mod dialogs;
mod diff;
mod drafts;
mod format;
mod revert;
mod snapshot;
mod status;
mod status_data;
mod status_tab;
mod style;
mod subagents_chat;
mod subagents_feed;
mod subagents_tab;
#[cfg(test)]
mod tests_support;
mod types;
mod widgets;

pub use attribution::{extract_tool_file_paths, AgentAttribution};
pub(crate) use dialogs::highlight_view;
pub use dialogs::{
    edit_context_file_dialog, prompt_budget_dialog, show_context_manager_dialog,
    show_recent_commits_dialog, system_prompt_dialog,
};
pub(crate) use diff::show_commit_capped;
pub use revert::{is_entry_staged, revert_changed_file};
pub use snapshot::collect_changes_snapshot_with_base;
pub use types::{
    BudgetInputValues, ChangeEntry, ChangesSnapshot, CheckpointListItem, InspectorCommand,
    InspectorStatusData, InspectorTab, PendingPermissionItem, SubagentListItem, SubagentsViewData,
};

use self::drafts::{Drafts, SubagentDraftKey};
use crate::{empty_state::EmptyState, git_ops::ContextEntry, Theme};
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    enums::{Cursor, Event},
    frame::Frame,
    group::{Group, Scroll},
    input::Input,
    menu::Choice,
    text::{TextBuffer, TextDisplay},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::PathBuf,
    rc::Rc,
    time::Instant,
};

pub const MIN_INSPECTOR_WIDTH: i32 = 220;
pub const MAX_INSPECTOR_WIDTH: i32 = 560;
pub const DEFAULT_INSPECTOR_WIDTH: i32 = 320;
const RESIZE_HANDLE_W: i32 = 5;

// ---------------------------------------------------------------------------
// FLTK Right Inspector Widget
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct ChoiceState {
    values: Vec<String>,
    labels: Vec<String>,
}

struct SharedState {
    active_tab: InspectorTab,
    updating: bool,
    theme: Option<Theme>,
    last_bounds: (i32, i32, i32, i32),

    // Status tab state
    backend_state: ChoiceState,
    model_choices: Vec<String>,
    model_choices_initialized: bool,
    effort_state: ChoiceState,
    mode_state: ChoiceState,
    agent_state: ChoiceState,
    schema_state: ChoiceState,
    pending_permissions: Vec<PendingPermissionItem>,
    selected_perm: Option<PendingPermissionItem>,
    perms_emptied_at: Option<Instant>,
    budget_current: BudgetInputValues,
    budget_warned: bool,
    budget_exceeded: bool,
    checkpoints: Vec<CheckpointListItem>,
    selected_checkpoint_turn: Option<usize>,
    context_entries: Vec<ContextEntry>,
    selected_context_path: Option<PathBuf>,
    /// The cards of the Status tab that are open in this chat.
    open_sections: BTreeSet<String>,
    section_badges: std::collections::HashMap<String, String>,
    raw_plugins_text: String,
    raw_mcp_text: String,
    raw_budget_text: String,
    raw_rate_limits_text: String,
    raw_context_summary_text: String,

    // Subagents tab state
    subagents: Vec<SubagentListItem>,
    run_log: Option<PathBuf>,
    selected_subagent_key: Option<(bool, String)>,
    subagent_context: String,
    subagent_drafts: Drafts<SubagentDraftKey>,
    chat: subagents_chat::ChatPanel,

    // Changes tab state
    changes: ChangesSnapshot,
    changes_cover: changes_tab::Cover,
    wt_state: ChoiceState,
    selected_wt_id: Option<String>,
    selected_change_key: Option<(PathBuf, String)>,
    last_diff_text: String,
    commit_drafts: Drafts<String>,
    /// Folders where a commit is running.
    committing: std::collections::HashSet<String>,
    /// Folders where a push runs.
    pushing: std::collections::HashSet<String>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            active_tab: InspectorTab::Status,
            updating: false,
            theme: None,
            last_bounds: (0, 0, 0, 0),
            backend_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            model_choices: Vec::new(),
            model_choices_initialized: false,
            effort_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            mode_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            agent_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            schema_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            pending_permissions: Vec::new(),
            selected_perm: None,
            perms_emptied_at: None,
            budget_current: BudgetInputValues::default(),
            budget_warned: false,
            budget_exceeded: false,
            checkpoints: Vec::new(),
            selected_checkpoint_turn: None,
            context_entries: Vec::new(),
            selected_context_path: None,
            open_sections: BTreeSet::new(),
            section_badges: std::collections::HashMap::new(),
            raw_plugins_text: String::new(),
            raw_mcp_text: String::new(),
            raw_budget_text: String::new(),
            raw_rate_limits_text: String::new(),
            raw_context_summary_text: String::new(),
            subagents: Vec::new(),
            run_log: None,
            selected_subagent_key: None,
            subagent_context: String::new(),
            subagent_drafts: Drafts::new(),
            chat: Default::default(),
            changes: ChangesSnapshot::default(),
            changes_cover: Default::default(),
            wt_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            selected_wt_id: None,
            selected_change_key: None,
            last_diff_text: String::new(),
            commit_drafts: Drafts::new(),
            committing: Default::default(),
            pushing: Default::default(),
        }
    }
}

/// The callback every inspector control reports to.
type CommandSink = Rc<RefCell<Box<dyn FnMut(InspectorCommand)>>>;

pub struct Inspector {
    pub root: Group,
    pub resize_handle: Frame,

    tab_status: Button,
    tab_subagents: Button,
    tab_changes: Button,

    // Status tab widgets
    status_scroll: Scroll,
    card_controls: Frame,
    hdr_controls: Button,
    lbl_backend: Frame,
    choice_backend: Choice,
    lbl_model: Frame,
    input_model: crate::model_picker::ModelField,
    lbl_effort: Frame,
    choice_effort: Choice,
    lbl_mode: Frame,
    choice_mode: Choice,
    lbl_agent: Frame,
    choice_agent: Choice,
    lbl_schema: Frame,
    choice_schema: Choice,
    btn_manage_schemas: Button,
    lbl_prompt: Frame,
    btn_system_prompt: Button,

    card_session: Frame,
    hdr_session: Button,
    lbl_state: Frame,
    lbl_session_id: Frame,
    lbl_pid_mem: Frame,

    card_usage: Frame,
    hdr_usage: Button,
    lbl_tokens: Frame,
    lbl_cache_tokens: Frame,
    lbl_cost_dur: Frame,
    lbl_context: Frame,
    btn_compact: Button,
    lbl_budget: Frame,
    btn_budget: Button,
    btn_clear_budget: Button,
    lbl_rate_limits: Frame,

    card_ext: Frame,
    hdr_ext: Button,
    lbl_plugins: Frame,
    lbl_mcp: Frame,

    card_perms: Frame,
    hdr_perms: Frame,
    lbl_perms_empty: Frame,
    list_perms: HoldBrowser,
    perm_detail: TextDisplay,
    perm_buf: TextBuffer,
    perm_styles: TextBuffer,
    btn_perm_allow: Button,
    btn_perm_always: Button,
    btn_perm_deny: Button,

    card_checkpoints: Frame,
    hdr_checkpoints: Button,
    lbl_checkpoints_empty: Frame,
    list_checkpoints: HoldBrowser,
    btn_rewind_checkpoint: Button,

    card_context: Frame,
    hdr_context: Button,
    lbl_context_summary: Frame,
    list_context: HoldBrowser,
    btn_ctx_manage: Button,
    btn_ctx_reveal: Button,
    status_bottom_spacer: Frame,

    // Subagents tab widgets
    subagents_group: Group,
    sub_empty: EmptyState,
    card_sub_usage: Frame,
    lbl_sub_usage: Frame,
    lbl_sub_slots: Frame,
    btn_sub_run_log: Button,
    list_subagents: HoldBrowser,
    lbl_sub_meta: Frame,
    sub_feed: subagents_feed::Feed,
    input_sub_msg: Input,
    btn_sub_msg: Button,
    btn_sub_stop: Button,
    btn_sub_copy: Button,
    btn_sub_open: Button,
    btn_sub_chat: Button,
    choice_sub_chat: Choice,

    // Changes tab widgets
    changes_group: Group,
    chg_empty: EmptyState,
    lbl_chg_summary: Frame,
    btn_chg_refresh: Button,
    choice_wt: Choice,
    btn_wt_apply: Button,
    btn_wt_patch: Button,
    btn_wt_discard: Button,
    list_changes: HoldBrowser,
    lbl_chg_meta: Frame,
    chg_display: TextDisplay,
    chg_buf: TextBuffer,
    chg_styles: TextBuffer,
    btn_chg_copy: Button,
    btn_chg_open: Button,
    btn_chg_revert: Button,
    btn_chg_stage: Button,
    btn_chg_stage_all: Button,
    btn_chg_unstage_all: Button,
    btn_chg_commits: Button,
    input_commit_msg: Input,
    btn_chg_draft: Button,
    btn_chg_commit: Button,
    btn_chg_push: Button,
    lbl_chg_branch: Frame,

    state: Rc<RefCell<SharedState>>,
    on_cmd: CommandSink,
}

impl Inspector {
    fn wire_callbacks(&mut self) {
        // 1. Resize handle drag
        {
            let drag_state = Rc::new(Cell::new((false, false, 0i32, 0i32)));
            let cmd_cb = self.on_cmd.clone();
            let root_ref = self.root.clone();
            let drag_ev = drag_state.clone();
            self.resize_handle.handle(move |f, ev| {
                let (mut hovered, mut dragging, mut start_mx, mut start_w) = drag_ev.get();
                let handled = match ev {
                    Event::Enter | Event::Move => {
                        hovered = true;
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::WE);
                        }
                        true
                    }
                    Event::Leave => {
                        hovered = false;
                        if !dragging {
                            if let Some(mut w) = f.window() {
                                w.set_cursor(Cursor::Default);
                            }
                        }
                        true
                    }
                    Event::Push if app::event_button() == 1 => {
                        dragging = true;
                        start_mx = app::event_coords().0;
                        start_w = root_ref.w();
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::WE);
                        }
                        true
                    }
                    Event::Drag if dragging => {
                        let mx = app::event_coords().0;
                        let new_w = (start_w + (start_mx - mx))
                            .clamp(MIN_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH);
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::WidthPreview(new_w));
                        }
                        true
                    }
                    Event::Released if dragging => {
                        dragging = false;
                        if !hovered {
                            if let Some(mut w) = f.window() {
                                w.set_cursor(Cursor::Default);
                            }
                        }
                        let mx = app::event_coords().0;
                        let new_w = (start_w + (start_mx - mx))
                            .clamp(MIN_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH);
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::WidthCommitted(new_w));
                        }
                        true
                    }
                    _ => false,
                };
                if handled {
                    drag_ev.set((hovered, dragging, start_mx, start_w));
                    f.redraw();
                }
                handled
            });
        }

        // 2. Top tab buttons
        let tab_status_c = self.tab_status.clone();
        let tab_subagents_c = self.tab_subagents.clone();
        let tab_changes_c = self.tab_changes.clone();
        for (btn, tab) in [
            (&mut self.tab_status, InspectorTab::Status),
            (&mut self.tab_subagents, InspectorTab::Subagents),
            (&mut self.tab_changes, InspectorTab::Changes),
        ] {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let mut s_scroll = self.status_scroll.clone();
            let mut sub_grp = self.subagents_group.clone();
            let mut chg_grp = self.changes_group.clone();
            let mut b0 = tab_status_c.clone();
            let mut b1 = tab_subagents_c.clone();
            let mut b2 = tab_changes_c.clone();
            btn.set_callback(move |_| {
                st.borrow_mut().active_tab = tab;
                match tab {
                    InspectorTab::Status => {
                        s_scroll.show();
                        sub_grp.hide();
                        chg_grp.hide();
                    }
                    InspectorTab::Subagents => {
                        s_scroll.hide();
                        sub_grp.show();
                        chg_grp.hide();
                    }
                    InspectorTab::Changes => {
                        s_scroll.hide();
                        sub_grp.hide();
                        chg_grp.show();
                    }
                }
                b0.redraw();
                b1.redraw();
                b2.redraw();
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::TabChanged(tab));
                }
            });
        }
        self.wire_status_callbacks();
        self.wire_subagent_callbacks();
        self.wire_changes_callbacks();
    }

    pub fn active_tab(&self) -> InspectorTab {
        self.state.borrow().active_tab
    }

    pub fn set_active_tab(&mut self, tab: InspectorTab) {
        self.state.borrow_mut().active_tab = tab;
        match tab {
            InspectorTab::Status => {
                self.status_scroll.show();
                self.subagents_group.hide();
                self.changes_group.hide();
            }
            InspectorTab::Subagents => {
                self.status_scroll.hide();
                self.subagents_group.show();
                self.changes_group.hide();
            }
            InspectorTab::Changes => {
                self.status_scroll.hide();
                self.subagents_group.hide();
                self.changes_group.show();
            }
        }
        self.tab_status.redraw();
        self.tab_subagents.redraw();
        self.tab_changes.redraw();
    }

    /// Opens these cards of the Status tab and closes the others.
    pub fn set_open_sections(&mut self, open: &BTreeSet<String>) {
        if self.state.borrow().open_sections != *open {
            self.state.borrow_mut().open_sections = open.clone();
            self.relayout();
        }
    }

    pub fn relayout(&mut self) {
        let (x, y, w, h) = self.state.borrow().last_bounds;
        if w > 0 && h > 0 {
            self.layout(x, y, w, h);
        }
    }

    /// The free space right of every tab's content, wide enough for the Status tab's scrollbar.
    fn margin_right(&self) -> i32 {
        let state = self.state.borrow();
        state
            .theme
            .as_ref()
            .map_or(11, crate::paint::scrollbar_size)
            + 3
    }

    pub fn layout(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.state.borrow_mut().last_bounds = (x, y, w, h);
        if w <= 0 || h <= 0 {
            self.root.hide();
            return;
        }
        self.root.resize(x, y, w, h);
        self.root.show();
        self.resize_handle.resize(x, y, RESIZE_HANDLE_W, h);

        let t_size = self
            .state
            .borrow()
            .theme
            .as_ref()
            .map(|t| t.size)
            .unwrap_or(13);

        let cx = x + RESIZE_HANDLE_W + 6;
        let cw = (w - RESIZE_HANDLE_W - 6 - self.margin_right()).max(60);
        // In line with the filter field and the chat tabs.
        let cy = y + 2;
        let tab_h = t_size + 11;
        let gap = 4;
        let tab_font = (t_size - 1).max(11);
        let wt0 = crate::paint::measure_text(
            &self.tab_status.label(),
            fltk::enums::Font::HelveticaBold,
            tab_font,
        ) + 16;
        let wt1 = crate::paint::measure_text(
            &self.tab_subagents.label(),
            fltk::enums::Font::HelveticaBold,
            tab_font,
        ) + 16;
        let wt2 = crate::paint::measure_text(
            &self.tab_changes.label(),
            fltk::enums::Font::HelveticaBold,
            tab_font,
        ) + 16;
        let wtotal = (wt0 + wt1 + wt2).max(1);
        let tavail = (cw - gap * 2).max(120);
        let tw0 = (tavail * wt0 / wtotal).max(40);
        let tw1 = (tavail * wt1 / wtotal).max(40);
        let tw2 = (tavail - tw0 - tw1).max(40);

        self.tab_status.resize(cx, cy, tw0, tab_h);
        self.tab_subagents.resize(cx + tw0 + gap, cy, tw1, tab_h);
        self.tab_changes
            .resize(cx + tw0 + tw1 + gap * 2, cy, tw2, tab_h);

        let body_y = cy + tab_h + 6;
        let body_h = (y + h - body_y - 4).max(80);

        self.layout_status_tab(cx, body_y, cw, body_h, t_size);
        self.layout_subagents_tab(cx, body_y, cw, body_h, t_size);
        self.layout_changes_tab(cx, body_y, cw, body_h, t_size);

        let active = self.state.borrow().active_tab;
        self.set_active_tab(active);
        self.root.redraw();
    }
}
