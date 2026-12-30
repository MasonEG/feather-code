//! View-model structs, `InspectorCommand` callbacks and permission behaviour values.

use crate::git_ops::ContextEntry;
use crate::orchestrator::{ChatView, CheckResult};
use std::path::PathBuf;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Status,
    Subagents,
    Changes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InspectorCommand {
    SetAgent(String),
    SelectTeam(String),
    OpenTeams,
    OpenSystemPrompt,
    RespondPermission {
        tab_id: usize,
        subagent_id: Option<String>,
        request_id: String,
        behavior: String,
    },
    StopSubagent {
        id: String,
        is_native: bool,
    },
    MessageSubagent {
        id: String,
        is_native: bool,
        text: String,
    },
    OpenSubagentTab {
        id: String,
        is_native: bool,
    },
    RefreshChanges,
    OpenChangedFile {
        abs_path: PathBuf,
    },
    RevertChangedFile {
        root: PathBuf,
        rel_path: String,
        status_code: String,
        is_untracked: bool,
    },
    ApplyWorktree(String),
    CreateWorktreePatch(String),
    DiscardWorktree(String),
    StageFile(String),
    UnstageFile(String),
    StageAll,
    UnstageAll,
    OpenCommits,
    DraftCommitMessage,
    CommitChanges(String),
    Push,
    RewindCheckpoint(usize),
    SetBudget {
        warn_cost_usd: Option<f64>,
        max_cost_usd: Option<f64>,
        warn_tokens: Option<u64>,
        max_tokens: Option<u64>,
    },
    ClearBudgetCap,
    Compact,
    ContinueInNewChat,
    /// Opens or closes a card of the Status tab.
    ToggleSection(String),
    /// Makes this folder a git repository.
    InitRepository(PathBuf),
    ChooseFolder,
    WidthPreview(i32),
    WidthCommitted(i32),
    TabChanged(InspectorTab),
    /// The Subagents tab switched between worker output and group chat, or between chats.
    RefreshSubagents,
    PostToChat {
        channel: String,
        group: String,
        text: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingPermissionItem {
    /// Request IDs can be reused by a different tab or worker.
    pub tab_id: usize,
    pub request_id: String,
    pub subagent_id: Option<String>,
    pub source_label: String,
    pub summary: String,
    pub details: String,
    pub styles: String,
    pub options: Vec<String>,
    pub grant_scope: String,
}

impl PendingPermissionItem {
    /// Reject is always safe. Never infer a grant from the presence of other choices.
    pub(crate) fn offers(&self, behavior: &str) -> bool {
        match behavior {
            PERM_BEHAVIOR_DENY => true,
            PERM_BEHAVIOR_ALLOW => self.options.iter().any(|s| s == behavior),
            PERM_BEHAVIOR_ALWAYS => {
                !self.grant_scope.trim().is_empty() && self.options.iter().any(|s| s == behavior)
            }
            _ => false,
        }
    }

    pub(crate) fn scope_note(&self) -> String {
        let scope = self.grant_scope.trim().replace('\0', "�");
        if self.offers(PERM_BEHAVIOR_ALWAYS) {
            format!("Always — {scope}")
        } else if !scope.is_empty() {
            scope
        } else if self.offers(PERM_BEHAVIOR_ALLOW) {
            "Approval applies only to this request.".into()
        } else {
            "This request can only be denied.".into()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointListItem {
    pub turn_index: usize,
    pub label: String,
    pub timestamp_label: String,
    pub has_storage: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BudgetInputValues {
    pub warn_cost_usd: Option<f64>,
    pub max_cost_usd: Option<f64>,
    pub warn_tokens: Option<u64>,
    pub max_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PayloadSection {
    pub title: String,
    pub badge: String,
    pub body: String,
    pub default_collapsed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InspectorStatusData {
    pub backend: String,
    /// The connection's name, as the menu below the message box has it.
    pub connection_label: String,
    pub model: String,
    pub effort: String,
    pub mode: String,
    pub plugin_agent: String,
    pub team_slug: String,
    pub has_custom_system_prompt: bool,
    pub live_locked: bool,
    pub backend_choices: Vec<(String, String)>,
    pub model_choices: Vec<String>,
    pub effort_choices: Vec<(String, String)>,
    pub mode_choices: Vec<(String, String)>,
    pub agent_choices: Vec<String>,
    pub team_choices: Vec<(String, String)>,
    pub state_label: String,
    pub native_session_id: String,
    pub pid: Option<u32>,
    pub rss_kb: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub billed_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_cost_usd: f64,
    pub last_duration_ms: u64,
    pub rate_limits_summary: String,
    /// Empty when the agent does not say how full its context is.
    pub context_label: String,
    pub context_tooltip: String,
    pub context_used: u64,
    pub context_window: u64,
    pub context_compact_at: u64,
    pub can_compact: bool,
    /// Compacting or continuing makes sense now.
    pub can_shorten: bool,
    pub budget_warn_cost: Option<f64>,
    pub budget_max_cost: Option<f64>,
    pub budget_warn_tokens: Option<u64>,
    pub budget_max_tokens: Option<u64>,
    pub budget_warned: bool,
    pub budget_exceeded: bool,
    pub budget_unpriced: Vec<String>,
    pub mcp_status: crate::mcp_client::Status,
    pub pending_permissions: Vec<PendingPermissionItem>,
    pub checkpoints: Vec<CheckpointListItem>,
    pub context_entries: Vec<ContextEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentListItem {
    pub id: String,
    pub slot_id: String,
    pub label: String,
    pub status: String,
    pub backend: String,
    pub model: String,
    pub tool_count: usize,
    pub is_native: bool,
    pub cwd: String,
    pub worktree_path: Option<String>,
    pub transcript: String,
    pub output: String,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub files_touched: Vec<String>,
    /// Preformatted, since costs are floats and this type is `Eq`.
    pub cost: Option<String>,
    pub check: Option<CheckResult>,
    pub unread: usize,
    /// It can do nothing until the user answers a permission request.
    pub needs_approval: bool,
    /// Whether a message can continue it once it is not running.
    pub resumable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentsViewData {
    /// Identifies the tab, so drafts typed for one tab's subagent stay with it.
    pub context: String,
    pub usage_summary: String,
    pub slot_usage: Vec<(String, usize, usize)>,
    pub items: Vec<SubagentListItem>,
    /// The orchestrator's run record, when it writes one.
    pub run_log: Option<PathBuf>,
    /// The group chats that are on.
    pub chats: Vec<ChatView>,
    /// Local time minus UTC, for the times of chat posts. `None` shows them in UTC.
    pub utc_offset_min: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeEntry {
    pub status_code: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub root: PathBuf,
    pub worktree_label: Option<String>,
    pub attribution: String,
    pub diff_text: String,
    pub is_untracked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub id: String,
    pub label: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub base_oid: Option<String>,
    pub changed_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangesSnapshot {
    pub cwd: String,
    pub entries: Vec<ChangeEntry>,
    pub full_diff: String,
    pub error: Option<String>,
    pub refreshed_label: String,
    pub worktrees: Vec<WorktreeInfo>,
    /// None where there is no branch to push.
    pub push: Option<crate::git_push::PushState>,
    /// Why there is nothing that git could show.
    pub blocked: Option<Blocked>,
    /// Git has not answered yet.
    pub loading: bool,
}

/// What keeps the Changes tab from showing a repository.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The working folder is not set or does not exist.
    NoFolder,
    /// There is no git program.
    NoGit,
    /// The folder is in no repository.
    NoRepository,
    /// Git refuses, for the reason in the snapshot's `error`.
    Refused,
}

pub const PERM_BEHAVIOR_ALLOW: &str = "allow";
pub const PERM_BEHAVIOR_ALWAYS: &str = "always";
pub const PERM_BEHAVIOR_DENY: &str = "deny";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_button_behaviors_match_backend_decisions() {
        assert_eq!(PERM_BEHAVIOR_ALLOW, "allow");
        assert_eq!(PERM_BEHAVIOR_ALWAYS, "always");
        assert_eq!(PERM_BEHAVIOR_DENY, "deny");
    }

    #[test]
    fn permission_choices_require_explicit_support_and_known_scope() {
        let mut p = PendingPermissionItem::default();
        for options in [vec![], vec!["other".into()], vec!["deny".into()]] {
            p.options = options;
            assert!(p.offers("deny"));
            assert!(!p.offers("allow") && !p.offers("always") && !p.offers("other"));
            assert!(p.scope_note().contains("denied"));
        }
        p.options = vec!["allow".into(), "always".into()];
        p.grant_scope = "  ".into();
        assert!(!p.offers("always"));
        assert!(p.offers("allow") && p.offers("deny"));
        assert!(p.scope_note().contains("only to this request"));
        p.options = vec!["always".into()];
        p.grant_scope = "All reads in this chat".into();
        assert!(!p.offers("allow"));
        assert!(p.offers("always") && p.offers("deny"));
        assert!(p.scope_note().contains("All reads in this chat"));
        p.options = vec!["deny".into(), "allow".into()];
        p.grant_scope = "The agent cannot remember this approval.".into();
        assert!(!p.offers("always"));
        assert_eq!(p.scope_note(), p.grant_scope);
    }
}
