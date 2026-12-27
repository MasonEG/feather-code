//! Public types: spawner, parent context, start options and UI snapshots.

use super::*;

/// Factory callback for creating a child `Backend` instance from `StartOpts` and `Emit`.
pub type BackendSpawner =
    Arc<dyn Fn(&StartOpts, Emit) -> Result<Arc<dyn Backend>, String> + Send + Sync>;

/// Parent session context inherited by worker slots and used for plugin/hook discovery.
#[derive(Clone, Debug, Default)]
pub struct ParentContext {
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub mode: String,
    pub cwd: String,
    pub system_prompt: String,
    pub trusted_project: bool,
    pub cfg: Value,
    pub config_dir: PathBuf,
}

/// Configuration options for starting a per-session [`Orchestrator`].
pub struct OrchestratorOptions {
    pub tab_id: usize,
    pub schema_slug: String,
    pub schema: MultiAgentSchema,
    pub parent_ctx: ParentContext,
    pub parent_emit: Emit,
    pub global_active: Option<Arc<AtomicUsize>>,
    pub spawner: Option<BackendSpawner>,
    pub sock_path_override: Option<PathBuf>,
    pub worktree_base_override: Option<PathBuf>,
    pub interview_handler: Option<InterviewHandler>,
}

impl Default for OrchestratorOptions {
    fn default() -> Self {
        Self {
            tab_id: 0,
            schema_slug: String::new(),
            schema: MultiAgentSchema::default(),
            parent_ctx: ParentContext::default(),
            parent_emit: Arc::new(|_| {}),
            global_active: None,
            spawner: None,
            sock_path_override: None,
            worktree_base_override: None,
            interview_handler: None,
        }
    }
}

/// Snapshot of a tracked git worktree associated with a subagent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorktreeRecord {
    pub subagent_id: String,
    pub label: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub base_oid: Option<String>,
}

/// Snapshot of a pending permission request from an orchestrated subagent.
#[derive(Clone, Debug, Serialize)]
pub struct PendingPermission {
    pub subagent_id: String,
    pub subagent_label: String,
    pub request_id: String,
    pub tool: String,
    pub reason: String,
    pub input: Value,
    pub options: Vec<String>,
    /// Unix time in milliseconds.
    pub since_ms: u64,
    /// Callers whose wait has already reported it.
    #[serde(skip)]
    pub told: HashSet<String>,
}

/// Read-only snapshot of a subagent for UI / inspector consumption.
#[derive(Clone, Debug, Serialize)]
pub struct SubagentSnapshot {
    pub id: String,
    pub slot_id: String,
    pub label: String,
    pub parent_id: Option<String>,
    pub depth: usize,
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub permission_mode: String,
    pub cwd: String,
    pub worktree_path: Option<String>,
    pub repo_root: Option<String>,
    pub base_oid: Option<String>,
    pub status: String,
    /// What it is doing, see `OrchState::activity`.
    pub activity: String,
    /// Whether a message can continue it, also after it was stopped.
    pub resumable: bool,
    pub tool_count: usize,
    pub duration_ms: u64,
    pub output: String,
    pub live_lines: Vec<String>,
    pub files_touched: Vec<String>,
    pub error: Option<String>,
    /// What this subagent has cost so far, for backends that report it.
    pub cost_usd: Option<f64>,
    /// The latest run of the slot's check command.
    pub check: Option<CheckResult>,
    /// Messages from other agents that it has not read yet.
    pub unread: usize,
}

/// Outcome of a slot's check command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    pub passed: bool,
    pub attempts: usize,
    /// None if it could not start, was killed or timed out.
    pub exit_code: Option<i32>,
    /// The end of what it printed.
    pub output: String,
}

/// A message between agents of one session. `from` and `to` are subagent ids, or "main".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    pub from: String,
    pub from_label: String,
    /// What the sender is to the receiver: "parent", "ancestor", "child", "sibling", "contact" or "user".
    pub relation: String,
    pub text: String,
    /// The chat it was said in, if it is a mention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// The names agents use for the group chats, as `to` of `send_message`.
pub const SIBLINGS_CHAT: &str = "#siblings";
pub const GLOBAL_CHAT: &str = "#global";

/// A post in a group chat. Posts start no turns; a mention (`@sub-3`, `@main`) also goes to that agent's inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPost {
    /// Position in the session's log of all chats, from 1.
    pub seq: u64,
    /// `SIBLINGS_CHAT` or `GLOBAL_CHAT`.
    pub channel: String,
    /// Whose workers a siblings chat belongs to: a subagent id or "main". Empty for the global chat.
    pub group: String,
    /// A subagent id, "main", or "user" for the person at the keyboard.
    pub from: String,
    pub from_label: String,
    pub text: String,
    /// Ids of the members it mentions, without those that could not receive it.
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Unix time in milliseconds.
    pub ms: u64,
}

/// One group chat, for the Inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatView {
    pub channel: String,
    pub group: String,
    /// "Everyone", or "Workers of <label>".
    pub title: String,
    pub posts: Vec<ChatPost>,
}

/// Per-slot active/limit usage summary.
#[derive(Clone, Debug, Serialize)]
pub struct SlotUsageSnapshot {
    pub slot_id: String,
    pub label: String,
    pub active: usize,
    pub limit: usize,
    pub concurrent_limit: Option<usize>,
    pub worktree_isolation: bool,
}
