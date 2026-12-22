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
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorktreeRecord {
    pub subagent_id: String,
    pub label: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub base_oid: Option<String>,
}

/// Snapshot of a pending permission request from an orchestrated subagent.
#[allow(dead_code)]
#[derive(Clone, Debug, Serialize)]
pub struct PendingPermission {
    pub subagent_id: String,
    pub subagent_label: String,
    pub request_id: String,
    pub tool: String,
    pub reason: String,
    pub input: Value,
    pub options: Vec<String>,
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
    pub tool_count: usize,
    pub duration_ms: u64,
    pub output: String,
    pub live_lines: Vec<String>,
    pub files_touched: Vec<String>,
    pub error: Option<String>,
}

/// Per-slot active/limit usage summary.
#[allow(dead_code)]
#[derive(Clone, Debug, Serialize)]
pub struct SlotUsageSnapshot {
    pub slot_id: String,
    pub label: String,
    pub active: usize,
    pub limit: usize,
    pub concurrent_limit: Option<usize>,
    pub worktree_isolation: bool,
}
