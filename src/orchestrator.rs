//! Per-session multi-agent orchestration runtime: private `0600` Unix domain socket
//! server, NDJSON RPC handler for the 6 bridge methods, atomic concurrent/session/slot
//! limit & depth enforcement, `Backend` spawning, `SubagentStart`/`SubagentStop` hook
//! dispatch, `AgentDef` attachment, and `git worktree` isolation.

use crate::agents::{to_claude_agents_json, AgentDef};
use crate::backends::acp::Acp;
use crate::backends::claude::Claude;
use crate::backends::codex::Codex;
use crate::backends::gemini::Gemini;
use crate::backends::{home, Backend, Emit, StartOpts};
use crate::hooks;
use crate::mcp;
use crate::orchestrator_schema::{MultiAgentSchema, WorkerSlot};
use crate::plugin_bridge::{
    inject_orchestrator_opts, prepend_agent_instructions, prepend_orchestrator_instructions,
    OrchestratorContext,
};
use crate::plugins::PluginRegistry;
use crate::worktrees;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_LIVE_LINES: usize = 500;
/// Finished children whose process stays loaded for a follow-up message. Each one also holds its MCP servers.
const MAX_IDLE_LIVE: usize = 3;
/// How long closing a tab waits for stopped agents to exit before their worktrees are judged.
const EXIT_WAIT: Duration = Duration::from_secs(2);
const UNLOADED: &str = "was unloaded to free memory and cannot be resumed. Spawn a new subagent and include the context it needs";
const SHUTTING_DOWN: &str = "Orchestrator session is shutting down";
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_INTERVIEW_TIMEOUT_MS: u64 = 600_000;
const MAX_INTERVIEW_QUESTIONS: usize = 16;

fn default_true() -> bool {
    true
}

/// Kind of question rendered by the native interactive interview modal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    SingleChoice,
    MultiChoice,
    Text,
}

/// A selectable option for a single-choice or multi-choice interview question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// Single normalized question in an interactive user interview request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewQuestion {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub header: String,
    pub kind: QuestionKind,
    #[serde(default)]
    pub options: Vec<InterviewOption>,
    #[serde(default)]
    pub allow_other: bool,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub default: Option<Value>,
}

/// Normalized interactive interview request accepted by `ask_user_interview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewRequest {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub questions: Vec<InterviewQuestion>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Structured answer for one interview question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InterviewAnswer {
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub value: Value,
}

/// Structured response returned from `ask_user_interview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InterviewResponse {
    pub cancelled: bool,
    pub timed_out: bool,
    pub answers: BTreeMap<String, InterviewAnswer>,
    #[serde(default)]
    pub summary: String,
}

/// Callback invoked when `ask_user_interview` needs interactive UI collection.
/// Arguments: `(caller_label, request)`.
pub type InterviewHandler =
    Arc<dyn Fn(&str, &InterviewRequest) -> Result<InterviewResponse, String> + Send + Sync>;

/// Validate and normalize an incoming `ask_user_interview` JSON payload.
pub fn parse_interview_request(params: &Value) -> Result<InterviewRequest, String> {
    let obj = params
        .as_object()
        .ok_or_else(|| "Interview request must be a JSON object".to_string())?;

    let title = match obj.get("title") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| "Interview 'title' must be a string".to_string())?
            .trim()
            .to_string(),
    };
    let description = match obj.get("description") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| "Interview 'description' must be a string".to_string())?
            .trim()
            .to_string(),
    };
    let timeout_ms = match obj.get("timeout_ms") {
        None | Some(Value::Null) => Some(DEFAULT_INTERVIEW_TIMEOUT_MS),
        Some(v) => {
            let raw = v
                .as_u64()
                .ok_or_else(|| "Interview 'timeout_ms' must be a non-negative integer".to_string())?;
            if raw == 0 {
                Some(0)
            } else {
                Some(raw.max(1000))
            }
        }
    };

    let raw_questions = obj
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| "Interview requires a non-empty 'questions' array".to_string())?;
    if raw_questions.is_empty() {
        return Err("Interview 'questions' cannot be empty".to_string());
    }
    if raw_questions.len() > MAX_INTERVIEW_QUESTIONS {
        return Err(format!(
            "Interview accepts at most {MAX_INTERVIEW_QUESTIONS} questions (got {})",
            raw_questions.len()
        ));
    }

    let mut seen_ids = HashSet::new();
    let mut questions = Vec::with_capacity(raw_questions.len());
    for (idx, q_val) in raw_questions.iter().enumerate() {
        let q_obj = q_val
            .as_object()
            .ok_or_else(|| format!("Question {} must be a JSON object", idx + 1))?;

        let prompt = q_obj
            .get("prompt")
            .or_else(|| q_obj.get("question"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Question {} requires a non-empty 'prompt'", idx + 1))?
            .to_string();

        let header = match q_obj.get("header") {
            None | Some(Value::Null) => String::new(),
            Some(v) => v
                .as_str()
                .ok_or_else(|| format!("Question {} 'header' must be a string", idx + 1))?
                .trim()
                .to_string(),
        };

        let id = match q_obj.get("id") {
            None | Some(Value::Null) => format!("q{}", idx + 1),
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("Question {} 'id' must be a string", idx + 1))?
                    .trim();
                if s.is_empty() {
                    format!("q{}", idx + 1)
                } else {
                    s.to_string()
                }
            }
        };
        if !seen_ids.insert(id.clone()) {
            return Err(format!("Duplicate interview question id '{id}'"));
        }

        let mut options = Vec::new();
        if let Some(opts_val) = q_obj.get("options") {
            if !opts_val.is_null() {
                let arr = opts_val
                    .as_array()
                    .ok_or_else(|| format!("Question '{id}' 'options' must be an array"))?;
                for (oi, item) in arr.iter().enumerate() {
                    if let Some(s) = item.as_str() {
                        let lbl = s.trim();
                        if lbl.is_empty() {
                            return Err(format!(
                                "Question '{id}' option {} label cannot be empty",
                                oi + 1
                            ));
                        }
                        options.push(InterviewOption {
                            label: lbl.to_string(),
                            description: String::new(),
                            value: None,
                        });
                    } else if let Some(o) = item.as_object() {
                        let lbl = o
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                format!(
                                    "Question '{id}' option {} requires a non-empty 'label'",
                                    oi + 1
                                )
                            })?;
                        let desc = match o.get("description") {
                            None | Some(Value::Null) => String::new(),
                            Some(v) => v
                                .as_str()
                                .ok_or_else(|| {
                                    format!(
                                        "Question '{id}' option {} 'description' must be a string",
                                        oi + 1
                                    )
                                })?
                                .trim()
                                .to_string(),
                        };
                        let val = match o.get("value") {
                            None | Some(Value::Null) => None,
                            Some(v) => {
                                let s = v
                                    .as_str()
                                    .ok_or_else(|| {
                                        format!(
                                            "Question '{id}' option {} 'value' must be a string",
                                            oi + 1
                                        )
                                    })?
                                    .trim();
                                if s.is_empty() {
                                    None
                                } else {
                                    Some(s.to_string())
                                }
                            }
                        };
                        options.push(InterviewOption {
                            label: lbl.to_string(),
                            description: desc,
                            value: val,
                        });
                    } else {
                        return Err(format!(
                            "Question '{id}' option {} must be a string or object",
                            oi + 1
                        ));
                    }
                }
            }
        }

        let multi_select = q_obj
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let kind = match q_obj.get("kind") {
            None | Some(Value::Null) => {
                if multi_select {
                    QuestionKind::MultiChoice
                } else if !options.is_empty() {
                    QuestionKind::SingleChoice
                } else {
                    QuestionKind::Text
                }
            }
            Some(v) => {
                let raw_kind = v
                    .as_str()
                    .ok_or_else(|| format!("Question '{id}' 'kind' must be a string"))?
                    .trim()
                    .to_ascii_lowercase();
                match raw_kind.as_str() {
                    "single_choice" | "single" => QuestionKind::SingleChoice,
                    "multi_choice" | "multi" => QuestionKind::MultiChoice,
                    "text" | "free_text" => QuestionKind::Text,
                    other => {
                        return Err(format!(
                            "Question '{id}' has unknown kind '{other}' (expected single_choice, multi_choice, or text)"
                        ));
                    }
                }
            }
        };

        if matches!(kind, QuestionKind::SingleChoice | QuestionKind::MultiChoice)
            && options.is_empty()
        {
            return Err(format!(
                "Question '{id}' of kind {:?} requires at least one option",
                kind
            ));
        }

        let allow_other = match q_obj.get("allow_other") {
            None | Some(Value::Null) => {
                !matches!(kind, QuestionKind::Text)
            }
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("Question '{id}' 'allow_other' must be a boolean"))?,
        };

        let required = match q_obj.get("required") {
            None | Some(Value::Null) => true,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("Question '{id}' 'required' must be a boolean"))?,
        };

        let default = match q_obj.get("default") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(Value::String(s.clone())),
            Some(Value::Array(arr)) => {
                for item in arr {
                    if !item.is_string() {
                        return Err(format!(
                            "Question '{id}' array 'default' entries must be strings"
                        ));
                    }
                }
                Some(Value::Array(arr.clone()))
            }
            Some(_) => {
                return Err(format!(
                    "Question '{id}' 'default' must be a string or array of strings"
                ));
            }
        };

        questions.push(InterviewQuestion {
            id,
            prompt,
            header,
            kind,
            options,
            allow_other,
            required,
            default,
        });
    }

    Ok(InterviewRequest {
        title,
        description,
        questions,
        timeout_ms,
    })
}

/// Format a deterministic human-readable `Q: ...\nA: ...` summary for `resp`.
/// Returns an empty string if `resp.cancelled` or `resp.timed_out`.
pub fn build_interview_summary(req: &InterviewRequest, resp: &InterviewResponse) -> String {
    if resp.cancelled || resp.timed_out {
        return String::new();
    }
    let mut blocks = Vec::new();
    for q in &req.questions {
        let ans_display = match resp.answers.get(&q.id) {
            Some(ans) => {
                if !ans.selected.is_empty() {
                    if !ans.text.trim().is_empty()
                        && !ans.selected.iter().any(|s| s == ans.text.trim())
                    {
                        format!("{} ({})", ans.selected.join(", "), ans.text.trim())
                    } else {
                        ans.selected.join(", ")
                    }
                } else if !ans.text.trim().is_empty() {
                    ans.text.trim().to_string()
                } else if let Some(s) = ans.value.as_str().filter(|s| !s.trim().is_empty()) {
                    s.trim().to_string()
                } else if let Some(arr) = ans.value.as_array() {
                    let parts: Vec<&str> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if parts.is_empty() {
                        "(skipped)".to_string()
                    } else {
                        parts.join(", ")
                    }
                } else {
                    "(skipped)".to_string()
                }
            }
            None => "(skipped)".to_string(),
        };
        blocks.push(format!("Q: {}\nA: {ans_display}", q.prompt));
    }
    blocks.join("\n\n")
}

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

struct SubagentRecord {
    id: String,
    slot_id: String,
    hook_target: String,
    label: String,
    parent_id: Option<String>,
    depth: usize,
    backend: String,
    model: String,
    effort: String,
    permission_mode: String,
    cwd: String,
    worktree_path: Option<String>,
    repo_root: Option<String>,
    base_oid: Option<String>,
    status: String,
    active_counted: bool,
    stop_hook_fired: bool,
    turns_sent: u64,
    started_at: Instant,
    finished_at: Option<Instant>,
    duration_ms: u64,
    output: String,
    streaming_delta: bool,
    error: Option<String>,
    tool_count: usize,
    live_lines: Vec<String>,
    files_touched: Vec<String>,
    parent_cwd: String,
    trusted_project: bool,
    cfg: Value,
    live: Option<Arc<dyn Backend>>,
    /// Secret that identifies this child on the socket. Never log it or put it in a snapshot.
    token: String,
    /// Counts the processes this child has had; events from an earlier one are stale.
    gen: u64,
    /// The backend's own session id, for resuming after the process was unloaded.
    native_id: String,
    start_opts: StartOpts,
    /// Processes of the last stopped backend, which may still be exiting.
    last_pids: Vec<u32>,
    bg_tasks: usize,
    /// Cost of earlier processes: a resumed one counts from zero again.
    cost_base: f64,
    cost_seen: f64,
    /// Callers ("" is the main session) that already received this turn's result.
    delivered_to: HashSet<String>,
    worktree: Option<worktrees::Record>,
}

/// The part of a record a follow-up message resets, kept to restore if the message cannot be sent.
struct PrevTurn {
    status: String,
    turns_sent: u64,
    stop_hook_fired: bool,
    started_at: Instant,
    finished_at: Option<Instant>,
    duration_ms: u64,
    output: String,
    delivered_to: HashSet<String>,
}

impl SubagentRecord {
    fn stop_hook_payload(&self) -> StopHookPayload {
        StopHookPayload {
            subagent_id: self.id.clone(),
            slot_id: self.slot_id.clone(),
            hook_target: self.hook_target.clone(),
            label: self.label.clone(),
            backend: self.backend.clone(),
            model: self.model.clone(),
            cwd: self.cwd.clone(),
            parent_cwd: self.parent_cwd.clone(),
            trusted_project: self.trusted_project,
            cfg: self.cfg.clone(),
            status: self.status.clone(),
            duration_ms: self.effective_duration_ms(),
        }
    }

    fn snapshot(&self) -> SubagentSnapshot {
        SubagentSnapshot {
            id: self.id.clone(),
            slot_id: self.slot_id.clone(),
            label: self.label.clone(),
            parent_id: self.parent_id.clone(),
            depth: self.depth,
            backend: self.backend.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission_mode: self.permission_mode.clone(),
            cwd: self.cwd.clone(),
            worktree_path: self.worktree_path.clone(),
            repo_root: self.repo_root.clone(),
            base_oid: self.base_oid.clone(),
            status: self.status.clone(),
            tool_count: self.tool_count,
            duration_ms: self.effective_duration_ms(),
            output: self.output.clone(),
            live_lines: self.live_lines.clone(),
            files_touched: self.files_touched.clone(),
            error: self.error.clone(),
        }
    }

    fn effective_duration_ms(&self) -> u64 {
        if self.duration_ms > 0 {
            self.duration_ms
        } else if let Some(fin) = self.finished_at {
            fin.saturating_duration_since(self.started_at).as_millis() as u64
        } else {
            self.started_at.elapsed().as_millis() as u64
        }
    }

    fn push_live_line(&mut self, line: String) {
        if line.is_empty() {
            return;
        }
        if self.live_lines.len() >= MAX_LIVE_LINES {
            self.live_lines.remove(0);
        }
        self.live_lines.push(line);
    }

    fn add_touched_file(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.files_touched.iter().any(|p| p == trimmed) {
            self.files_touched.push(trimmed.to_string());
        }
    }

    fn summary_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "slot_id": self.slot_id,
            "label": self.label,
            "parent_id": self.parent_id,
            "depth": self.depth,
            "backend": self.backend,
            "model": self.model,
            "effort": self.effort,
            "permission_mode": self.permission_mode,
            "cwd": self.cwd,
            "status": self.status,
            "tool_count": self.tool_count,
            "duration_ms": self.effective_duration_ms(),
            "files_touched": self.files_touched,
            "error": self.error,
        });
        if let Some(wt) = &self.worktree_path {
            obj["worktree_path"] = json!(wt);
        }
        obj
    }

    fn wait_result_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "slot_id": self.slot_id,
            "label": self.label,
            "status": self.status,
            "output": self.output,
            "error": self.error,
            "duration_ms": self.effective_duration_ms(),
            "files_touched": self.files_touched,
        });
        if let Some(wt) = &self.worktree_path {
            obj["worktree_path"] = json!(wt);
        }
        obj
    }
}

struct OrchState {
    schema_slug: String,
    schema: MultiAgentSchema,
    parent_ctx: ParentContext,
    next_seq: usize,
    pending_spawns: HashMap<usize, String>,
    subagents: Vec<SubagentRecord>,
    pending_permissions: Vec<PendingPermission>,
    /// Bumped whenever everything is stopped, so spawns still in flight at that moment are undone.
    stop_epoch: u64,
}

/// Who is calling, as proven by the token. `id` is None for the main session.
#[derive(Clone, Debug, Default)]
struct Caller {
    id: Option<String>,
    depth: usize,
}

impl Caller {
    fn key(&self) -> &str {
        self.id.as_deref().unwrap_or("")
    }
}

/// `id` and everything spawned below it, parents before children.
fn subtree(subagents: &[SubagentRecord], id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    // A parent is always recorded before its children, so one pass finds every level.
    for r in subagents {
        if r.parent_id.as_ref().is_some_and(|p| out.contains(p)) {
            out.push(r.id.clone());
        }
    }
    out
}

impl OrchState {
    /// Subagents the caller may see and control: all of them for the main session, else its own descendants.
    fn permitted(&self, caller: &Caller) -> Vec<String> {
        match &caller.id {
            None => self.subagents.iter().map(|r| r.id.clone()).collect(),
            Some(id) => subtree(&self.subagents, id).split_off(1),
        }
    }

    /// Position of a subagent the caller may control. Others look the same as unknown ones.
    fn target(&self, caller: &Caller, id: &str) -> Result<usize, String> {
        self.subagents
            .iter()
            .position(|r| r.id == id)
            .filter(|_| caller.id.is_none() || self.permitted(caller).iter().any(|p| p == id))
            .ok_or_else(|| format!("Unknown subagent id: {id}"))
    }
}

fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| format!("Cannot create an orchestrator token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compares without stopping at the first difference, so timing does not reveal a token.
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

/// RAII guard rolling back a reserved `global_active` slot on any pre-commit failure.
struct ActiveSlotGuard {
    counter: Arc<AtomicUsize>,
    armed: bool,
}

impl ActiveSlotGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        Self {
            counter,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        if self.armed {
            self.counter.fetch_sub(1, Ordering::AcqRel);
            self.armed = false;
        }
    }
}

/// RAII guard removing a reserved `pending_spawns` slot on any pre-commit failure.
struct PendingSpawnGuard {
    state: Arc<(Mutex<OrchState>, Condvar)>,
    seq: usize,
    armed: bool,
}

impl PendingSpawnGuard {
    fn new(state: Arc<(Mutex<OrchState>, Condvar)>, seq: usize) -> Self {
        Self {
            state,
            seq,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingSpawnGuard {
    fn drop(&mut self) {
        if self.armed {
            let (lock, cvar) = &*self.state;
            if let Ok(mut st) = lock.lock() {
                st.pending_spawns.remove(&self.seq);
            }
            cvar.notify_all();
            self.armed = false;
        }
    }
}

/// RAII guard cleaning up a newly created `git worktree` if spawn fails before commit.
struct WorktreeGuard {
    base: PathBuf,
    record: Option<worktrees::Record>,
}

impl WorktreeGuard {
    fn disarm(&mut self) {
        self.record = None;
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if let Some(kept) = self
            .record
            .take()
            .and_then(|rec| worktrees::release(&self.base, rec, false))
        {
            eprintln!("warning: kept worktree {}: {}", kept.path, kept.reason);
        }
    }
}

struct StopHookPayload {
    subagent_id: String,
    slot_id: String,
    hook_target: String,
    label: String,
    backend: String,
    model: String,
    cwd: String,
    parent_cwd: String,
    trusted_project: bool,
    cfg: Value,
    status: String,
    duration_ms: u64,
}

/// Per-session orchestrator runtime managing the Unix socket bridge and child backends.
pub struct Orchestrator {
    inner: Arc<OrchestratorInner>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

struct OrchestratorInner {
    tab_id: usize,
    sock_path: PathBuf,
    worktree_base: PathBuf,
    global_active: Arc<AtomicUsize>,
    parent_emit: Emit,
    spawner: BackendSpawner,
    interview_handler: Option<InterviewHandler>,
    state: Arc<(Mutex<OrchState>, Condvar)>,
    /// The main session's own token.
    token: String,
    budget_exceeded: AtomicBool,
    shutdown: Arc<AtomicBool>,
    shutdown_signal: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(unix)]
extern "C" {
    fn geteuid() -> u32;
}

fn effective_uid() -> u32 {
    #[cfg(unix)]
    unsafe {
        geteuid()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn socket_path_with_runtime_dir(tab_id: usize, runtime_dir: Option<&std::ffi::OsStr>) -> PathBuf {
    let pid = std::process::id();
    let dir = match runtime_dir {
        Some(v) if !v.is_empty() => PathBuf::from(v).join("feather-code"),
        _ => std::env::temp_dir().join(format!("feather-code-{}", effective_uid())),
    };
    dir.join(format!("orch-{pid}-{tab_id}.sock"))
}

/// Resolve the private Unix domain socket path for `tab_id`:
/// `$XDG_RUNTIME_DIR/feather-code/orch-<pid>-<tab_id>.sock` when set and non-empty,
/// otherwise `<temp_dir>/feather-code-<uid>/orch-<pid>-<tab_id>.sock`.
pub fn socket_path(tab_id: usize) -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    socket_path_with_runtime_dir(tab_id, runtime.as_deref())
}

fn expand_tilde(path: &str) -> String {
    if path == "~" {
        home().to_string_lossy().into_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest).to_string_lossy().into_owned()
    } else {
        path.to_string()
    }
}

/// Default production backend spawner calling `Claude::start`, `Codex::start`, `Gemini::start`, or `Acp::start`.
pub fn spawn_real_backend(opts: &StartOpts, emit: Emit) -> Result<Arc<dyn Backend>, String> {
    match opts.backend.as_str() {
        "claude" => Ok(Arc::new(Claude::start(opts, emit)?)),
        "codex" => Ok(Arc::new(Codex::start(opts, emit)?)),
        "gemini" => Ok(Arc::new(Gemini::start(opts, emit)?)),
        "acp" | "antigravity" => Ok(Arc::new(Acp::start(opts, emit)?)),
        other => Err(format!("Unknown backend: {other}")),
    }
}

/// Normalize a permission/approval/sandbox mode string for `target_backend`.
///
/// If `raw_mode` is already valid for `target_backend`, it is returned verbatim.
/// Otherwise equivalent semantics are mapped across `claude`, `codex`, `gemini`, and `acp`/`antigravity`.
pub fn normalize_permission_mode(target_backend: &str, raw_mode: &str) -> String {
    let raw = raw_mode.trim();
    let backend = target_backend.trim().to_ascii_lowercase();

    let backend_default = || -> String {
        match backend.as_str() {
            "codex" => "workspace-write".to_string(),
            "gemini" => "auto_edit".to_string(),
            _ => "default".to_string(),
        }
    };

    if raw.is_empty() || raw.eq_ignore_ascii_case("inherit") {
        return backend_default();
    }

    let already_valid = match backend.as_str() {
        "claude" => matches!(
            raw,
            "default" | "acceptEdits" | "auto" | "plan" | "bypassPermissions" | "dontAsk"
        ),
        "codex" => matches!(raw, "read-only" | "workspace-write" | "danger-full-access"),
        "gemini" => matches!(raw, "default" | "auto_edit" | "yolo" | "plan"),
        "acp" | "antigravity" => matches!(raw, "default" | "accept-edits" | "auto" | "plan"),
        _ => false,
    };
    if already_valid {
        return raw.to_string();
    }

    match raw.to_ascii_lowercase().as_str() {
        "plan" | "read-only" | "readonly" => match backend.as_str() {
            "codex" => "read-only".to_string(),
            _ => "plan".to_string(),
        },
        "acceptedits" | "accept-edits" | "accept_edits" | "auto_edit" | "autoedit"
        | "workspace-write" | "auto" => match backend.as_str() {
            "codex" => "workspace-write".to_string(),
            "claude" => "acceptEdits".to_string(),
            "gemini" => "auto_edit".to_string(),
            "acp" | "antigravity" => "accept-edits".to_string(),
            _ => "acceptEdits".to_string(),
        },
        "bypasspermissions" | "bypass" | "yolo" | "danger-full-access" | "full-access" => {
            match backend.as_str() {
                "codex" => "danger-full-access".to_string(),
                "claude" => "bypassPermissions".to_string(),
                "gemini" => "yolo".to_string(),
                "acp" | "antigravity" => "auto".to_string(),
                _ => "bypassPermissions".to_string(),
            }
        }
        "default" | "ask" | "dontask" | "dont_ask" => match backend.as_str() {
            "codex" => "workspace-write".to_string(),
            "gemini" => "default".to_string(),
            _ => "default".to_string(),
        },
        _ => backend_default(),
    }
}

/// How much a mode lets an agent do without asking, comparable across backends.
fn permission_rank(backend: &str, mode: &str) -> Option<u8> {
    Some(match mode {
        "plan" | "read-only" => 0,
        "dontAsk" => 1,
        "default" => 2,
        "acceptEdits" | "accept-edits" | "auto_edit" | "workspace-write" => 3,
        "auto" if backend == "claude" => 4,
        "auto" | "bypassPermissions" | "yolo" | "danger-full-access" => 5,
        _ => return None,
    })
}

/// `mode` for `backend`, lowered to the broadest one that is no broader than what the calling subagent has.
fn cap_permission_mode(backend: &str, mode: String, caller_backend: &str, caller_mode: &str) -> String {
    let limit = permission_rank(caller_backend, caller_mode).unwrap_or(0);
    if permission_rank(backend, &mode).is_some_and(|r| r <= limit) {
        return mode;
    }
    let broadest_first: &[&str] = match backend {
        "codex" => &["danger-full-access", "workspace-write", "read-only"],
        "gemini" => &["yolo", "auto_edit", "default", "plan"],
        "claude" => &["bypassPermissions", "auto", "acceptEdits", "default", "dontAsk", "plan"],
        _ => &["auto", "accept-edits", "default", "plan"],
    };
    broadest_first
        .iter()
        .find(|m| permission_rank(backend, m).is_some_and(|r| r <= limit))
        .unwrap_or(&"plan")
        .to_string()
}

/// Whether a backend reports what a turn cost in USD. For the others a USD budget cap cannot be enforced.
pub fn reports_cost(backend: &str) -> bool {
    backend == "claude"
}

/// Removes MCP config files, which hold tokens, left in `dir` by app processes that no longer run.
fn sweep_mcp_configs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let pid = name
            .strip_prefix("mcp.generated.p")
            .and_then(|r| r.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<u32>().ok());
        if pid.is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn format_slot_summary(schema: &MultiAgentSchema) -> String {
    schema
        .workers
        .iter()
        .map(|w| {
            let role = if w.label.is_empty() {
                w.id.as_str()
            } else {
                w.label.as_str()
            };
            let backend = if w.inherit_parent || w.backend.trim().is_empty() {
                "inherit"
            } else {
                w.backend.trim()
            };
            format!(
                "- {} ({}, backend={}, limit={}): {}",
                w.id,
                role,
                backend,
                w.effective_session_limit(schema.session_limit.max(1)),
                w.purpose
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn resolve_slot<'a>(schema: &'a MultiAgentSchema, slot_id: &str) -> Result<&'a WorkerSlot, String> {
    let requested = slot_id.trim();
    if !requested.is_empty() {
        return schema
            .workers
            .iter()
            .find(|w| w.id == requested)
            .ok_or_else(|| format!("Unknown worker slot '{requested}'"));
    }
    if schema.workers.is_empty() {
        return Err("Active schema has no worker slots".to_string());
    }
    if schema.workers.len() == 1 {
        return Ok(&schema.workers[0]);
    }
    if let Some(w) = schema.workers.iter().find(|w| w.id == "worker") {
        return Ok(w);
    }
    Err("Multiple worker slots configured; specify slot_id".to_string())
}

fn reserve_global_slot(
    counter: &Arc<AtomicUsize>,
    cap_enabled: bool,
    cap: usize,
) -> Result<ActiveSlotGuard, String> {
    if cap_enabled {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= cap {
                return Err(format!("Concurrent max cap reached ({cur}/{cap})"));
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    } else {
        counter.fetch_add(1, Ordering::AcqRel);
    }
    Ok(ActiveSlotGuard::new(Arc::clone(counter)))
}

fn run_stop_hook(p: StopHookPayload) {
    let registry = PluginRegistry::discover(&p.parent_cwd, &p.cfg);
    let entries = registry.hooks_for("SubagentStop");
    if entries.is_empty() {
        return;
    }
    let payload = json!({
        "event": "SubagentStop",
        "subagent_id": p.subagent_id,
        "slot_id": p.slot_id,
        "label": p.label,
        "backend": p.backend,
        "model": p.model,
        "cwd": p.cwd,
        "status": p.status,
        "duration_ms": p.duration_ms,
    });
    let _ = hooks::run_hooks_sync(
        &entries,
        "SubagentStop",
        &p.hook_target,
        &payload,
        &p.parent_cwd,
        p.trusted_project,
    );
}

fn create_git_worktree(
    parent_cwd: &str,
    worktree_base: &Path,
    tab_id: usize,
    subagent_id: &str,
) -> Result<(String, String, Option<String>), String> {
    let top_out = Command::new("git")
        .args(["-C", parent_cwd, "rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("Failed to run git rev-parse: {e}"))?;
    if !top_out.status.success() {
        let stderr = String::from_utf8_lossy(&top_out.stderr).trim().to_string();
        return Err(format!(
            "Worktree isolation requires a git repository ({}): {}",
            parent_cwd,
            if stderr.is_empty() {
                "not a git repository".to_string()
            } else {
                stderr
            }
        ));
    }
    let repo_root = String::from_utf8_lossy(&top_out.stdout).trim().to_string();
    if repo_root.is_empty() {
        return Err(format!("Could not determine git repository root for {parent_cwd}"));
    }

    let base_oid = Command::new("git")
        .args(["-C", &repo_root, "rev-parse", "--verify", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let wt_dir = worktrees::claim_dir(
        worktree_base,
        &format!("t{tab_id}-p{}-{subagent_id}", std::process::id()),
    )?;

    let add_out = Command::new("git")
        .args(["-C", &repo_root, "worktree", "add", "--detach"])
        .arg(&wt_dir)
        .arg("HEAD")
        .output()
        .map_err(|e| format!("Failed to run git worktree add: {e}"))?;
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr).trim().to_string();
        let _ = std::fs::remove_dir(&wt_dir);
        return Err(format!("git worktree add failed: {stderr}"));
    }

    let wt_str = wt_dir
        .canonicalize()
        .unwrap_or(wt_dir)
        .to_string_lossy()
        .into_owned();
    Ok((repo_root, wt_str, base_oid))
}

fn extract_modified_files(tool_name: &str, input: &Value) -> Vec<String> {
    let lower = tool_name.to_ascii_lowercase();
    let is_modifying = matches!(
        lower.as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "apply_patch"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    );
    if !is_modifying {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for key in ["file_path", "path", "notebook_path", "target_file", "TargetFile"] {
        if let Some(s) = input.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            paths.push(s.trim().to_string());
        }
    }
    if let Some(changes) = input.get("changes").and_then(Value::as_array) {
        for c in changes {
            if let Some(s) = c.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                paths.push(s.trim().to_string());
            }
        }
    }
    paths
}

#[allow(dead_code)]
impl Orchestrator {
    /// Start a new per-session orchestrator with the default production `BackendSpawner`.
    pub fn start(
        tab_id: usize,
        schema_slug: String,
        schema: MultiAgentSchema,
        parent_ctx: ParentContext,
        parent_emit: Emit,
        global_active: Arc<AtomicUsize>,
    ) -> Result<Self, String> {
        Self::start_with_options(OrchestratorOptions {
            tab_id,
            schema_slug,
            schema,
            parent_ctx,
            parent_emit,
            global_active: Some(global_active),
            spawner: None,
            sock_path_override: None,
            worktree_base_override: None,
            interview_handler: None,
        })
    }

    /// Start a new per-session orchestrator with custom spawner / path overrides (for testing).
    pub fn start_with_options(opts: OrchestratorOptions) -> Result<Self, String> {
        let sock_path = opts
            .sock_path_override
            .unwrap_or_else(|| socket_path(opts.tab_id));
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create socket dir {}: {e}", parent.display()))?;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("Failed to chmod 0700 {}: {e}", parent.display()))?;
        }
        if std::fs::symlink_metadata(&sock_path).is_ok() {
            let _ = std::fs::remove_file(&sock_path);
        }

        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("Failed to bind orchestrator socket {}: {e}", sock_path.display()))?;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed to chmod 0600 {}: {e}", sock_path.display()))?;

        let worktree_base = opts
            .worktree_base_override
            .unwrap_or_else(worktrees::default_base);
        let global_active = opts
            .global_active
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        let spawner = opts
            .spawner
            .unwrap_or_else(|| Arc::new(spawn_real_backend));

        if !opts.parent_ctx.config_dir.as_os_str().is_empty() {
            sweep_mcp_configs(&opts.parent_ctx.config_dir);
        }

        let inner = Arc::new(OrchestratorInner {
            token: new_token()?,
            tab_id: opts.tab_id,
            sock_path,
            worktree_base,
            global_active,
            parent_emit: opts.parent_emit,
            spawner,
            interview_handler: opts.interview_handler,
            state: Arc::new((
                Mutex::new(OrchState {
                    schema_slug: opts.schema_slug,
                    schema: opts.schema,
                    parent_ctx: opts.parent_ctx,
                    next_seq: 0,
                    pending_spawns: HashMap::new(),
                    subagents: Vec::new(),
                    pending_permissions: Vec::new(),
                    stop_epoch: 0,
                }),
                Condvar::new(),
            )),
            budget_exceeded: AtomicBool::new(false),
            shutdown: Arc::new(AtomicBool::new(false)),
            shutdown_signal: Arc::new((Mutex::new(false), Condvar::new())),
        });

        let accept_inner = Arc::clone(&inner);
        let accept_thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if accept_inner.shutdown.load(Ordering::Acquire) {
                    break;
                }
                match stream {
                    Ok(s) => {
                        let conn_inner = Arc::clone(&accept_inner);
                        std::thread::spawn(move || handle_connection(conn_inner, s));
                    }
                    Err(_) => {
                        if accept_inner.shutdown.load(Ordering::Acquire) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            inner,
            accept_thread: Mutex::new(Some(accept_thread)),
        })
    }

    pub fn tab_id(&self) -> usize {
        self.inner.tab_id
    }

    pub fn sock_path(&self) -> &Path {
        &self.inner.sock_path
    }

    pub fn socket_path_str(&self) -> String {
        self.inner.sock_path.to_string_lossy().into_owned()
    }

    /// Returns a shared flag that flips to `true` when `Orchestrator::shutdown()` is called.
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.shutdown)
    }

    /// Returns a shared `(Mutex<bool>, Condvar)` notified immediately when `Orchestrator::shutdown()` is called.
    pub fn shutdown_signal(&self) -> Arc<(Mutex<bool>, Condvar)> {
        Arc::clone(&self.inner.shutdown_signal)
    }

    /// Set or clear the session cost/token budget cap flag.
    /// When `true`, `spawn_subagent` and `message_subagent` are rejected; crossing the cap also stops
    /// the subagents that are running.
    pub fn set_budget_exceeded(&self, exceeded: bool) {
        let was = self.inner.budget_exceeded.swap(exceeded, Ordering::AcqRel);
        if exceeded && !was {
            self.stop_running("Stopped: the session budget cap was reached");
        }
    }

    /// Stops every running subagent, and undoes spawns that are still starting.
    pub fn stop_running(&self, reason: &str) {
        let ids: Vec<String> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.stop_epoch += 1;
            st.subagents
                .iter()
                .filter(|r| r.status == "running")
                .map(|r| r.id.clone())
                .collect()
        };
        self.inner.stop_ids(&ids, ids.len(), Some(reason));
    }

    /// Key for the main session's MCP config file. The pid keeps two app instances apart.
    pub fn main_config_key(&self) -> String {
        format!("p{}-tab-{}", std::process::id(), self.inner.tab_id)
    }

    /// Returns whether the session cost/token budget cap is currently exceeded.
    pub fn is_budget_exceeded(&self) -> bool {
        self.inner.budget_exceeded.load(Ordering::Acquire)
    }

    pub fn global_active_count(&self) -> usize {
        self.inner.global_active.load(Ordering::Acquire)
    }

    pub fn session_active_count(&self) -> usize {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running")
            .count()
    }

    pub fn schema_snapshot(&self) -> (String, MultiAgentSchema) {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        (st.schema_slug.clone(), st.schema.clone())
    }

    pub fn update_schema(&self, slug: String, schema: MultiAgentSchema) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        st.schema_slug = slug;
        st.schema = schema;
    }

    pub fn update_parent_context(&self, ctx: ParentContext) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        st.parent_ctx = ctx;
    }

    pub fn orchestrator_context(&self) -> OrchestratorContext {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        OrchestratorContext {
            sock_path: self.socket_path_str(),
            token: self.inner.token.clone(),
            depth: 0,
            max_depth: st.schema.max_depth.max(1),
            parent_id: None,
            instructions: st.schema.orchestrator_instructions.clone(),
            slot_summary: format_slot_summary(&st.schema),
        }
    }

    pub fn subagent_snapshots(&self) -> Vec<SubagentSnapshot> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents.iter().map(SubagentRecord::snapshot).collect()
    }

    pub fn active_slot_counts(&self) -> Vec<SlotUsageSnapshot> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        let session_limit = st.schema.session_limit.max(1);
        st.schema
            .workers
            .iter()
            .map(|w| {
                let active = st
                    .subagents
                    .iter()
                    .filter(|r| r.active_counted && r.status == "running" && r.slot_id == w.id)
                    .count();
                SlotUsageSnapshot {
                    slot_id: w.id.clone(),
                    label: if w.label.is_empty() {
                        w.id.clone()
                    } else {
                        w.label.clone()
                    },
                    active,
                    limit: w.effective_session_limit(session_limit),
                    concurrent_limit: w.concurrent_limit,
                    worktree_isolation: w.worktree_isolation,
                }
            })
            .collect()
    }

    pub fn pending_permissions(&self) -> Vec<PendingPermission> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.pending_permissions.clone()
    }

    pub fn respond_permission(
        &self,
        subagent_id: &str,
        request_id: &str,
        decision: &str,
    ) -> Result<(), String> {
        let live = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            let rec = st
                .subagents
                .iter()
                .find(|r| r.id == subagent_id)
                .ok_or_else(|| format!("Unknown subagent id: {subagent_id}"))?;
            let live = rec
                .live
                .clone()
                .ok_or_else(|| format!("Subagent '{subagent_id}' is not running"))?;
            st.pending_permissions
                .retain(|p| !(p.subagent_id == subagent_id && p.request_id == request_id));
            live
        };
        let res = live.respond(request_id, decision);
        (self.inner.parent_emit)(json!({
            "kind": "orch_permission_resolved",
            "subagent_id": subagent_id,
            "request_id": request_id,
            "decision": decision,
        }));
        res
    }

    pub fn message_subagent(&self, id: &str, message: &str) -> Result<Value, String> {
        self.inner
            .message_subagent(&Caller::default(), &json!({"id": id, "message": message}))
    }

    pub fn stop_subagent(&self, id: &str) -> Result<Value, String> {
        self.inner.stop_subagent(&Caller::default(), &json!({"id": id}))
    }

    /// Processes of the subagents that are up.
    pub fn live_pids(&self) -> Vec<u32> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents.iter().filter_map(|r| r.live.as_ref()).flat_map(|b| b.pids()).collect()
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.stop_epoch += 1;
            st.subagents
                .iter()
                .filter(|r| r.status == "running" || r.live.is_some())
                .map(|r| r.id.clone())
                .collect()
        };
        self.inner.stop_ids(&ids, ids.len(), None);
    }

    /// Returns `(subagent_id, repo_root, worktree_path)` for all active/retained worktrees.
    pub fn worktree_paths(&self) -> Vec<(String, String, String)> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter_map(|r| {
                Some((
                    r.id.clone(),
                    r.repo_root.clone()?,
                    r.worktree_path.clone()?,
                ))
            })
            .collect()
    }

    /// Returns detailed [`WorktreeRecord`] entries for all active/retained worktrees.
    pub fn worktree_records(&self) -> Vec<WorktreeRecord> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter_map(|r| {
                Some(WorktreeRecord {
                    subagent_id: r.id.clone(),
                    label: r.label.clone(),
                    repo_root: r.repo_root.clone()?,
                    worktree_path: r.worktree_path.clone()?,
                    base_oid: r.base_oid.clone(),
                })
            })
            .collect()
    }

    /// Stop the subagent (if running), remove its git worktree checkout, clear worktree
    /// metadata on its record, and emit an updated `orch_subagent` snapshot.
    pub fn discard_worktree(&self, subagent_id: &str) -> Result<(), String> {
        let (should_stop, record) = {
            let (lock, _) = &*self.inner.state;
            let st = lock.lock().unwrap();
            let rec = st
                .subagents
                .iter()
                .find(|r| r.id == subagent_id)
                .ok_or_else(|| format!("Unknown subagent id: {subagent_id}"))?;
            let record = rec
                .worktree
                .clone()
                .ok_or_else(|| format!("Subagent '{subagent_id}' has no worktree"))?;
            (rec.status == "running" || rec.live.is_some(), record)
        };

        if should_stop {
            let _ = self.stop_subagent(subagent_id);
        }
        // An agent that is still exiting could write the folder back.
        worktrees::wait_for_exit(&self.inner.exiting_pids(subagent_id), Instant::now() + EXIT_WAIT);
        worktrees::discard(&self.inner.worktree_base, &record)?;

        let snap = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            let rec = st
                .subagents
                .iter_mut()
                .find(|r| r.id == subagent_id)
                .ok_or_else(|| format!("Unknown subagent id: {subagent_id}"))?;
            rec.repo_root = None;
            rec.worktree_path = None;
            rec.base_oid = None;
            rec.worktree = None;
            rec.snapshot()
        };

        (self.inner.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": snap,
        }));
        Ok(())
    }

    /// Removes the worktrees that are provably clean. The others stay on disk, are recorded so they can be found
    /// later, and are returned.
    pub fn cleanup_worktrees(&self) -> Vec<worktrees::Record> {
        let items: Vec<(worktrees::Record, Vec<u32>, bool)> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.subagents
                .iter_mut()
                .filter_map(|r| {
                    r.repo_root = None;
                    r.worktree_path = None;
                    r.base_oid = None;
                    Some((r.worktree.take()?, r.last_pids.clone(), r.live.is_some()))
                })
                .collect()
        };
        let deadline = Instant::now() + EXIT_WAIT;
        let mut kept: Vec<worktrees::Record> = items
            .into_iter()
            .rev() // nested worktrees before the ones they were made from
            .filter_map(|(rec, pids, live)| {
                let busy = live || !worktrees::wait_for_exit(&pids, deadline);
                worktrees::release(&self.inner.worktree_base, rec, busy)
            })
            .collect();
        kept.reverse();
        kept
    }

    /// Dispatch one RPC method as the main session.
    pub fn dispatch_rpc(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.inner.dispatch_rpc(&Caller::default(), method, params)
    }

    /// Cleanly stop all running subagents, stop the accept loop, and remove the socket file.
    pub fn shutdown(&self) {
        let already = self.inner.shutdown.swap(true, Ordering::AcqRel);
        {
            let (sig_lock, sig_cvar) = &*self.inner.shutdown_signal;
            if let Ok(mut stopped) = sig_lock.lock() {
                *stopped = true;
            }
            sig_cvar.notify_all();
        }
        if !already {
            // Wake blocking accept() on the UnixListener.
            let _ = UnixStream::connect(&self.inner.sock_path);
        }
        if let Some(handle) = self.accept_thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        self.stop_all();
        let (lock, cvar) = &*self.inner.state;
        cvar.notify_all();
        // Spawns in flight undo themselves; give them a moment so none outlives the app.
        let st = lock.lock().unwrap();
        let (st, _) = cvar
            .wait_timeout_while(st, EXIT_WAIT, |st| !st.pending_spawns.is_empty())
            .unwrap();
        for r in &st.subagents {
            if !r.start_opts.mcp_config.is_empty() {
                let _ = std::fs::remove_file(&r.start_opts.mcp_config);
            }
        }
        let main_config = format!("mcp.generated.{}.json", self.main_config_key());
        let _ = std::fs::remove_file(st.parent_ctx.config_dir.join(main_config));
        drop(st);
        if std::fs::symlink_metadata(&self.inner.sock_path).is_ok() {
            let _ = std::fs::remove_file(&self.inner.sock_path);
        }
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.shutdown();
        for kept in self.cleanup_worktrees() {
            eprintln!("kept worktree {}: {}", kept.path, kept.reason);
        }
    }
}

fn handle_connection(inner: Arc<OrchestratorInner>, stream: UnixStream) {
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut writer = writer_stream;
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut waited: Option<(Caller, Value)> = None;
                let resp = match serde_json::from_str::<Value>(trimmed) {
                    Ok(req) => {
                        let id = req.get("id").cloned().unwrap_or(Value::Null);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        let token = req.get("token").and_then(Value::as_str).unwrap_or("");
                        let result = inner.authenticate(token).and_then(|caller| {
                            let result = inner.dispatch_rpc(&caller, method, &params)?;
                            if method == "wait_subagents" {
                                waited = Some((caller, result.clone()));
                            }
                            Ok(result)
                        });
                        match result {
                            Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                            Err(err) => json!({ "id": id, "ok": false, "error": err }),
                        }
                    }
                    Err(e) => json!({
                        "id": Value::Null,
                        "ok": false,
                        "error": format!("Invalid JSON request: {e}"),
                    }),
                };
                let Ok(mut encoded) = serde_json::to_string(&resp) else {
                    break;
                };
                encoded.push('\n');
                if writer.write_all(encoded.as_bytes()).is_err() || writer.flush().is_err() {
                    if let Some((caller, result)) = waited {
                        inner.undeliver(&caller, &result);
                    }
                    break;
                }
            }
        }
    }
}

impl OrchestratorInner {
    fn dispatch_rpc(
        self: &Arc<Self>,
        caller: &Caller,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(SHUTTING_DOWN.to_string());
        }
        match method {
            "list_subagent_profiles" => self.list_subagent_profiles(),
            "spawn_subagent" => self.spawn_subagent(caller, params),
            "wait_subagents" => self.wait_subagents(caller, params),
            "message_subagent" => self.message_subagent(caller, params),
            "list_subagents" => self.list_subagents(caller, params),
            "stop_subagent" => self.stop_subagent(caller, params),
            "ask_user_interview" => self.ask_user_interview(caller, params),
            other => Err(format!("Unknown orchestrator method: {other}")),
        }
    }

    /// Finds the caller by its token. A subagent's token works only while its process is loaded.
    fn authenticate(&self, token: &str) -> Result<Caller, String> {
        let mut found = token_eq(token, &self.token).then(Caller::default);
        let (lock, _) = &*self.state;
        for r in &lock.lock().unwrap().subagents {
            if token_eq(token, &r.token) && r.live.is_some() {
                found = Some(Caller {
                    id: Some(r.id.clone()),
                    depth: r.depth,
                });
            }
        }
        found.ok_or_else(|| {
            "Orchestrator token is missing or no longer valid; restart the agent session".to_string()
        })
    }

    /// Takes back results that a disconnected or cancelled caller never received.
    fn undeliver(&self, caller: &Caller, result: &Value) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        for done in result["completed"].as_array().into_iter().flatten() {
            if let Some(r) = st.subagents.iter_mut().find(|r| done["id"] == r.id.as_str()) {
                r.delivered_to.remove(caller.key());
            }
        }
        cvar.notify_all();
    }

    fn exiting_pids(&self, id: &str) -> Vec<u32> {
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.last_pids.clone())
            .unwrap_or_default()
    }

    /// Stops backends taken out of their records. Never called with the state locked: a backend may hold its
    /// own lock while it emits an event.
    fn stop_backends(&self, lives: Vec<(String, Arc<dyn Backend>)>) {
        for (id, live) in lives {
            let pids = live.pids();
            live.stop();
            let (lock, _) = &*self.state;
            if let Some(r) = lock.lock().unwrap().subagents.iter_mut().find(|r| r.id == id) {
                r.last_pids = pids;
            }
        }
    }

    /// Unloads the longest-idle finished children beyond [`MAX_IDLE_LIVE`].
    fn unload_idle(&self) {
        let is_idle = |st: &OrchState, r: &SubagentRecord| {
            r.status != "running"
                && r.bg_tasks == 0
                && !st.pending_permissions.iter().any(|p| p.subagent_id == r.id)
        };
        let (lock, _) = &*self.state;
        let mut idle: Vec<(Instant, String, u64, Arc<dyn Backend>)> = {
            let st = lock.lock().unwrap();
            st.subagents
                .iter()
                .filter(|r| is_idle(&st, r))
                .filter_map(|r| {
                    let since = r.finished_at.unwrap_or(r.started_at);
                    Some((since, r.id.clone(), r.gen, r.live.clone()?))
                })
                .collect()
        };
        // Backends that run one process per turn hold nothing while idle.
        idle.retain(|(_, _, _, live)| !live.pids().is_empty());
        if idle.len() <= MAX_IDLE_LIVE {
            return;
        }
        idle.sort_by_key(|(since, ..)| *since);
        idle.truncate(idle.len() - MAX_IDLE_LIVE);
        let mut lives = Vec::new();
        {
            let mut st = lock.lock().unwrap();
            for (_, id, gen, _) in idle {
                let Some(i) = st.subagents.iter().position(|r| r.id == id && r.gen == gen) else {
                    continue;
                };
                if is_idle(&st, &st.subagents[i]) {
                    let r = &mut st.subagents[i];
                    r.gen += 1;
                    lives.extend(r.live.take().map(|l| (id, l)));
                }
            }
        }
        self.stop_backends(lives);
    }

    fn ask_user_interview(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let req = parse_interview_request(params)?;
        let caller_label = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            caller
                .id
                .as_ref()
                .and_then(|cid| st.subagents.iter().find(|r| r.id == *cid))
                .map(|r| {
                    let lbl = r.label.trim();
                    if lbl.is_empty() {
                        r.id.clone()
                    } else {
                        lbl.to_string()
                    }
                })
                .unwrap_or_else(|| "Main session".to_string())
        };
        let handler = self.interview_handler.as_ref().ok_or_else(|| {
            "Interactive interview UI is not available in this session".to_string()
        })?;
        // Never hold `self.state` mutex while awaiting interactive UI input.
        let mut resp = handler(&caller_label, &req)?;
        if resp.cancelled || resp.timed_out {
            resp.summary.clear();
        } else if resp.summary.trim().is_empty() {
            resp.summary = build_interview_summary(&req, &resp);
        }
        serde_json::to_value(&resp)
            .map_err(|e| format!("Failed to serialize interview response: {e}"))
    }

    fn list_subagent_profiles(&self) -> Result<Value, String> {
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let active_count = st
            .subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running")
            .count();
        let session_limit = st.schema.session_limit.max(1);
        let max_depth = st.schema.max_depth.max(1);
        let profiles: Vec<Value> = st
            .schema
            .workers
            .iter()
            .map(|w| {
                let slot_active = st
                    .subagents
                    .iter()
                    .filter(|r| r.active_counted && r.status == "running" && r.slot_id == w.id)
                    .count();
                let eff_backend = if w.inherit_parent || w.backend.trim().is_empty() {
                    st.parent_ctx.backend.clone()
                } else {
                    w.backend.trim().to_string()
                };
                let eff_perm = w
                    .permission_mode
                    .as_opt_str()
                    .or_else(|| st.schema.permission_mode.as_opt_str())
                    .unwrap_or("inherit");
                json!({
                    "id": w.id,
                    "label": w.label,
                    "inherit_parent": w.inherit_parent,
                    "backend": eff_backend,
                    "model": if w.inherit_parent { st.parent_ctx.model.as_str() } else { w.model.as_str() },
                    "effort": if w.inherit_parent { st.parent_ctx.effort.as_str() } else { w.effort.as_str() },
                    "purpose": w.purpose,
                    "session_limit": w.effective_session_limit(session_limit),
                    "concurrent_limit": w.concurrent_limit,
                    "active_count": slot_active,
                    "permission_mode": eff_perm,
                    "worktree_isolation": w.worktree_isolation,
                    "agent_def": w.agent_def,
                    "usd_cap_enforced": reports_cost(&eff_backend),
                })
            })
            .collect();

        Ok(json!({
            "schema_slug": st.schema_slug,
            "schema_name": st.schema.name,
            "max_depth": max_depth,
            "concurrent_cap_enabled": st.schema.concurrent_cap_enabled,
            "concurrent_cap": st.schema.concurrent_cap,
            "global_active": self.global_active.load(Ordering::Acquire),
            "session_limit": session_limit,
            "active_count": active_count,
            "profiles": profiles,
        }))
    }

    fn spawn_subagent(self: &Arc<Self>, caller: &Caller, params: &Value) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let prompt_raw = params
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required 'prompt' parameter".to_string())?;
        if prompt_raw.trim().is_empty() {
            return Err("Subagent 'prompt' cannot be empty".to_string());
        }

        let requested_slot = params
            .get("slot_id")
            .or_else(|| params.get("profile_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let child_depth = caller.depth.saturating_add(1);
        let parent_id = caller.id.clone();
        let worktree_override = params.get("worktree").and_then(Value::as_bool);
        let label_override = params
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let (
            subagent_id,
            slot,
            schema_snapshot,
            session_ctx,
            parent_ctx,
            stop_epoch,
            mut pending_guard,
            mut slot_guard,
            pending_seq,
        ) = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();

            // 1. Resolve worker slot
            let slot = resolve_slot(&st.schema, requested_slot)?.clone();

            // 2. Depth check (saturating to prevent overflow/wraparound bypass)
            let max_depth = st.schema.max_depth.max(1);
            if child_depth > max_depth {
                return Err(format!("Max orchestration depth ({max_depth}) exceeded"));
            }

            // What the child inherits comes from whoever calls: a helper of an isolated subagent works in that
            // subagent's worktree, never in the user's checkout.
            let session_ctx = st.parent_ctx.clone();
            let mut parent_ctx = session_ctx.clone();
            if let Some(id) = &parent_id {
                let rec = st
                    .subagents
                    .iter()
                    .find(|r| &r.id == id)
                    .ok_or_else(|| format!("Unknown subagent id: {id}"))?;
                parent_ctx.backend = rec.backend.clone();
                parent_ctx.model = rec.model.clone();
                parent_ctx.effort = rec.effort.clone();
                parent_ctx.mode = rec.permission_mode.clone();
                parent_ctx.cwd = rec.cwd.clone();
            }

            // 3. Fast concurrent cap check (matches §4.3 order without transient global_active spikes)
            if st.schema.concurrent_cap_enabled {
                let cur = self.global_active.load(Ordering::Acquire);
                if cur >= st.schema.concurrent_cap {
                    return Err(format!(
                        "Concurrent max cap reached ({cur}/{})",
                        st.schema.concurrent_cap
                    ));
                }
            }

            // 4. Per-session limit check (including in-flight pending spawns)
            let effective_session_limit = st.schema.session_limit.max(1);
            let session_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running")
                .count()
                + st.pending_spawns.len();
            if session_active >= effective_session_limit {
                return Err(format!(
                    "Per-session subagent limit reached ({session_active}/{effective_session_limit})"
                ));
            }

            // 5. Per-slot limit check (including in-flight pending spawns for this slot)
            let slot_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running" && r.slot_id == slot.id)
                .count()
                + st
                    .pending_spawns
                    .values()
                    .filter(|sid| *sid == &slot.id)
                    .count();
            let effective_slot_limit = slot.effective_session_limit(effective_session_limit);
            if slot_active >= effective_slot_limit {
                return Err(format!(
                    "Slot '{}' session limit reached ({slot_active}/{effective_slot_limit})",
                    slot.id
                ));
            }
            if let Some(slot_cap) = slot.concurrent_limit {
                if slot_active >= slot_cap {
                    return Err(format!(
                        "Slot '{}' concurrent limit reached ({slot_active}/{slot_cap})",
                        slot.id
                    ));
                }
            }

            // 6. Atomic Concurrent Max Cap CAS reservation (with RAII rollback)
            let guard = reserve_global_slot(
                &self.global_active,
                st.schema.concurrent_cap_enabled,
                st.schema.concurrent_cap,
            )?;

            st.next_seq += 1;
            let seq = st.next_seq;
            let id = format!("sub-{seq}");
            st.pending_spawns.insert(seq, slot.id.clone());
            let p_guard = PendingSpawnGuard::new(Arc::clone(&self.state), seq);
            (
                id,
                slot,
                st.schema.clone(),
                session_ctx,
                parent_ctx,
                st.stop_epoch,
                p_guard,
                guard,
                seq,
            )
        };

        let max_depth = schema_snapshot.max_depth.max(1);
        let label = label_override.unwrap_or_else(|| {
            if slot.label.trim().is_empty() {
                format!("{} ({})", slot.id, subagent_id)
            } else {
                format!("{} ({})", slot.label.trim(), subagent_id)
            }
        });

        // Discover plugins & resolve AgentDef (fail loudly if configured AgentDef is missing)
        // (from the session's folder: a subagent can write to its own, and hooks run outside its sandbox).
        let registry = PluginRegistry::discover(&session_ctx.cwd, &session_ctx.cfg);
        let agent_def: Option<AgentDef> = if let Some(agent_name) = slot
            .agent_def
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let def = registry
                .find_agent(&session_ctx.cwd, agent_name)
                .ok_or_else(|| format!("Configured agent definition '{agent_name}' not found"))?;
            Some(def)
        } else {
            None
        };

        // Resolve backend, model, effort, permission_mode
        let backend = if slot.inherit_parent || slot.backend.trim().is_empty() {
            if parent_ctx.backend.trim().is_empty() {
                "claude".to_string()
            } else {
                parent_ctx.backend.trim().to_string()
            }
        } else {
            slot.backend.trim().to_string()
        };

        let model = if !slot.inherit_parent && !slot.model.trim().is_empty() {
            slot.model.trim().to_string()
        } else if let Some(m) = agent_def
            .as_ref()
            .map(|a| a.model.trim())
            .filter(|s| !s.is_empty())
        {
            m.to_string()
        } else if slot.inherit_parent
            || slot.backend.trim().is_empty()
            || backend == parent_ctx.backend
        {
            parent_ctx.model.clone()
        } else {
            String::new()
        };

        let effort = if !slot.inherit_parent && !slot.effort.trim().is_empty() {
            slot.effort.trim().to_string()
        } else if let Some(e) = agent_def
            .as_ref()
            .map(|a| a.effort.trim())
            .filter(|s| !s.is_empty())
        {
            e.to_string()
        } else {
            parent_ctx.effort.clone()
        };

        let raw_mode = slot
            .permission_mode
            .as_opt_str()
            .or_else(|| schema_snapshot.permission_mode.as_opt_str())
            .or_else(|| {
                agent_def
                    .as_ref()
                    .map(|a| a.permission_mode.trim())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(parent_ctx.mode.as_str());
        let permission_mode = normalize_permission_mode(&backend, raw_mode);
        let permission_mode = if parent_id.is_some() {
            cap_permission_mode(&backend, permission_mode, &parent_ctx.backend, &parent_ctx.mode)
        } else {
            permission_mode
        };

        // Run SubagentStart hooks BEFORE creating worktree or spawning backend
        let hook_target = agent_def
            .as_ref()
            .map(|a| {
                if a.qualified_name.is_empty() {
                    a.name.clone()
                } else {
                    a.qualified_name.clone()
                }
            })
            .unwrap_or_else(|| slot.id.clone());
        let start_entries = registry.hooks_for("SubagentStart");
        let start_payload = json!({
            "event": "SubagentStart",
            "subagent_id": subagent_id,
            "slot_id": slot.id,
            "label": label,
            "backend": backend,
            "model": model,
            "cwd": parent_ctx.cwd,
            "agent_name": agent_def.as_ref().map(|a| a.qualified_name.as_str()).unwrap_or(""),
            "depth": child_depth,
        });
        let hook_outcome = hooks::run_hooks_sync(
            &start_entries,
            "SubagentStart",
            &hook_target,
            &start_payload,
            &session_ctx.cwd,
            parent_ctx.trusted_project,
        );
        if hook_outcome.blocked {
            return Err(hook_outcome
                .reason
                .unwrap_or_else(|| "SubagentStart blocked by plugin hook".to_string()));
        }

        // Worktree isolation (if enabled by slot, override, or AgentDef)
        let use_worktree = worktree_override.unwrap_or(slot.worktree_isolation)
            || agent_def
                .as_ref()
                .is_some_and(|a| a.isolation.eq_ignore_ascii_case("worktree"));
        let mut wt_guard = WorktreeGuard {
            base: self.worktree_base.clone(),
            record: None,
        };
        let (effective_cwd, repo_root, worktree_path, base_oid) = if use_worktree {
            let (repo, wt, oid) = create_git_worktree(
                &parent_ctx.cwd,
                &self.worktree_base,
                self.tab_id,
                &subagent_id,
            )?;
            let record = worktrees::register(&self.worktree_base, &wt, oid.clone(), &label).map_err(|e| {
                let unused = worktrees::Record { path: wt.clone(), ..Default::default() };
                let _ = worktrees::discard(&self.worktree_base, &unused);
                format!("Failed to record worktree {wt}: {e}")
            })?;
            wt_guard.record = Some(record);
            (wt.clone(), Some(repo), Some(wt), oid)
        } else {
            (parent_ctx.cwd.clone(), None, None, None)
        };

        // Construct StartOpts
        let path_key = match backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "antigravity" => "agy_path",
            "gemini" => "gemini_path",
            "acp" => "acp_command",
            _ => "claude_path",
        };
        let extra_args_str = parent_ctx.cfg[format!("{backend}_args")]
            .as_str()
            .unwrap_or_default();
        let extra_args = shell_words::split(extra_args_str).unwrap_or_default();

        let mut start_opts = StartOpts {
            backend: backend.clone(),
            cwd: effective_cwd.clone(),
            model: model.clone(),
            effort: effort.clone(),
            program: expand_tilde(parent_ctx.cfg[path_key].as_str().unwrap_or_default()),
            extra_args,
            ..Default::default()
        };
        if backend == "codex" {
            start_opts.sandbox = permission_mode.clone();
        } else {
            start_opts.permission_mode = permission_mode.clone();
        }
        if backend == "claude" && parent_ctx.cfg["mcp_enabled"].as_bool() == Some(true) {
            start_opts.strict_mcp = parent_ctx.cfg["mcp_strict"] != false;
        }

        // Attach AgentDef + all discovered agents for Claude, or prompt instructions for non-Claude
        if backend == "claude" {
            let all_agents = registry.all_agents(&session_ctx.cwd);
            if let Some(json_str) = to_claude_agents_json(&all_agents) {
                start_opts.agents_json = json_str;
            }
            if let Some(def) = &agent_def {
                let qname = if def.qualified_name.is_empty() {
                    def.name.clone()
                } else {
                    def.qualified_name.clone()
                };
                start_opts.agent = qname;
                if start_opts.agent.is_empty() && !def.system_prompt.trim().is_empty() {
                    start_opts.system_prompt = def.system_prompt.clone();
                }
            }
        }

        // Inject orchestrator MCP + env vars (+ Claude orchestrator instructions if depth < max_depth)
        let token = new_token()?;
        let orch_ctx = OrchestratorContext {
            token: token.clone(),
            sock_path: self.sock_path.to_string_lossy().into_owned(),
            depth: child_depth,
            max_depth,
            parent_id: Some(subagent_id.clone()),
            instructions: schema_snapshot.orchestrator_instructions.clone(),
            slot_summary: format_slot_summary(&schema_snapshot),
        };
        let extra_servers = mcp::merged_servers_for_session(&registry, &parent_ctx.cfg);
        let mcp_dir = if parent_ctx.config_dir.as_os_str().is_empty() {
            std::env::temp_dir().join(format!("feather-code-orch-{}", std::process::id()))
        } else {
            parent_ctx.config_dir.clone()
        };
        let tab_key = format!("p{}-t{}-{}", std::process::id(), self.tab_id, subagent_id);
        inject_orchestrator_opts(
            &backend,
            &mut start_opts,
            &orch_ctx,
            &tab_key,
            &extra_servers,
            &mcp_dir,
        )?;

        // Prepare turn-1 prompt (additionalContext -> agent instructions -> orchestrator instructions)
        let mut initial_prompt = prompt_raw.to_string();
        let extra_ctx: Vec<String> = hook_outcome
            .additional_context
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !extra_ctx.is_empty() {
            initial_prompt = format!("{}\n\n{}", extra_ctx.join("\n\n"), initial_prompt);
        }
        initial_prompt = prepend_agent_instructions(&backend, &initial_prompt, true, agent_def.as_ref());
        initial_prompt = prepend_orchestrator_instructions(&backend, &initial_prompt, true, &orch_ctx);

        let backend_handle = (self.spawner)(&start_opts, self.child_emit(&subagent_id, 0))?;

        // Commit record to state BEFORE calling send() so synchronous mocks work cleanly
        let record_snapshot = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            // Everything may have been stopped while this child was starting; then it must not be left behind.
            let refused = if self.shutdown.load(Ordering::Acquire) {
                Some(SHUTTING_DOWN)
            } else if self.budget_exceeded.load(Ordering::Acquire) {
                Some("Session cost/token budget cap exceeded")
            } else if st.stop_epoch != stop_epoch
                || parent_id.as_ref().is_some_and(|id| {
                    !st.subagents.iter().any(|r| &r.id == id && r.live.is_some())
                })
            {
                Some("Stopped while the subagent was starting")
            } else {
                None
            };
            if let Some(reason) = refused {
                drop(st);
                let pids = backend_handle.pids();
                backend_handle.stop();
                worktrees::wait_for_exit(&pids, Instant::now() + EXIT_WAIT);
                return Err(reason.to_string());
            }
            let rec = SubagentRecord {
                id: subagent_id.clone(),
                slot_id: slot.id.clone(),
                hook_target,
                label: label.clone(),
                parent_id,
                depth: child_depth,
                backend: backend.clone(),
                model: model.clone(),
                effort: effort.clone(),
                permission_mode: permission_mode.clone(),
                cwd: effective_cwd.clone(),
                worktree_path: worktree_path.clone(),
                repo_root,
                base_oid,
                status: "running".to_string(),
                active_counted: true,
                stop_hook_fired: false,
                turns_sent: 1,
                started_at: Instant::now(),
                finished_at: None,
                duration_ms: 0,
                output: String::new(),
                streaming_delta: false,
                error: None,
                tool_count: 0,
                live_lines: Vec::new(),
                files_touched: Vec::new(),
                parent_cwd: session_ctx.cwd.clone(),
                trusted_project: parent_ctx.trusted_project,
                cfg: parent_ctx.cfg.clone(),
                live: Some(Arc::clone(&backend_handle)),
                token,
                gen: 0,
                native_id: String::new(),
                start_opts,
                last_pids: Vec::new(),
                bg_tasks: 0,
                cost_base: 0.0,
                cost_seen: 0.0,
                delivered_to: HashSet::new(),
                worktree: wt_guard.record.clone(),
            };
            let snap = rec.snapshot();
            st.pending_spawns.remove(&pending_seq);
            pending_guard.disarm();
            st.subagents.push(rec);
            slot_guard.disarm();
            wt_guard.disarm();
            snap
        };

        (self.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": record_snapshot,
        }));

        if let Err(err) = backend_handle.send(&initial_prompt, &[]) {
            let pids = backend_handle.pids();
            backend_handle.stop();
            let mut removed_wt: Option<worktrees::Record> = None;
            {
                let (lock, cvar) = &*self.state;
                let mut st = lock.lock().unwrap();
                if let Some(idx) = st.subagents.iter().position(|r| r.id == subagent_id) {
                    let mut rec = st.subagents.remove(idx);
                    if rec.active_counted {
                        rec.active_counted = false;
                        self.global_active.fetch_sub(1, Ordering::AcqRel);
                    }
                    removed_wt = rec.worktree.take();
                }
                cvar.notify_all();
            }
            if let Some(rec) = removed_wt {
                let busy = !worktrees::wait_for_exit(&pids, Instant::now() + EXIT_WAIT);
                worktrees::release(&self.worktree_base, rec, busy);
            }
            return Err(err);
        }
        self.stop_if_stopped(&subagent_id, &backend_handle)?;

        let mut res = json!({
            "id": subagent_id,
            "slot_id": slot.id,
            "label": label,
            "backend": backend,
            "model": model,
            "effort": effort,
            "permission_mode": permission_mode,
            "cwd": effective_cwd,
            "status": "running",
            "depth": child_depth,
        });
        if let Some(wt) = worktree_path {
            res["worktree_path"] = json!(wt);
        }
        Ok(res)
    }

    fn child_emit(self: &Arc<Self>, id: &str, gen: u64) -> Emit {
        let inner = Arc::clone(self);
        let id = id.to_string();
        Arc::new(move |ev| inner.on_child_event(&id, gen, ev))
    }

    /// A stop that lands between recording a child and sending its prompt finds no process to end when the
    /// backend starts one per turn. End it here instead.
    fn stop_if_stopped(&self, id: &str, live: &Arc<dyn Backend>) -> Result<(), String> {
        let stopped = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.subagents.iter().any(|r| r.id == id && r.status == "stopped")
        };
        if stopped {
            self.stop_backends(vec![(id.to_string(), Arc::clone(live))]);
            return Err("Stopped while the subagent was starting".to_string());
        }
        Ok(())
    }

    fn on_child_event(&self, subagent_id: &str, gen: u64, ev: Value) {
        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
        let mut stop_hook_payload: Option<StopHookPayload> = None;
        let mut sub_snapshot: Option<SubagentSnapshot> = None;
        let mut perm_event: Option<Value> = None;
        let mut cancelled_perm: Option<String> = None;
        let mut should_notify = false;
        let mut total_cost = None;
        let mut stale = false;

        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            let Some(idx) = st.subagents.iter().position(|r| r.id == subagent_id) else {
                return;
            };

            let mut perm_to_push: Option<PendingPermission> = None;
            let mut became_inactive = false;

            if kind == "result" {
                let rec = &mut st.subagents[idx];
                let cost = ["cost", "total_cost_usd", "cost_usd"]
                    .iter()
                    .find_map(|k| ev.get(*k).and_then(Value::as_f64));
                if let Some(cost) = cost {
                    rec.cost_seen = rec.cost_seen.max(rec.cost_base + cost);
                    total_cost = Some(rec.cost_seen);
                }
            }
            // The process was stopped or unloaded: it no longer speaks for this child, but what it spent counts.
            if st.subagents[idx].gen != gen {
                if kind != "result" {
                    return;
                }
                stale = true;
            }

            if !stale {
                let rec = &mut st.subagents[idx];
                match kind {
                    "init" => {
                        if let Some(id) = ev.get("native_id").and_then(Value::as_str) {
                            rec.native_id = id.to_string();
                        }
                    }
                    "tasks" => {
                        rec.bg_tasks = ev.get("tasks").and_then(Value::as_array).map_or(0, Vec::len);
                    }
                    "delta" => {
                        let block = ev.get("block").and_then(Value::as_str).unwrap_or("text");
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let is_root = ev.get("parent").is_none_or(Value::is_null);
                        if block == "text" && is_root && !text.is_empty() {
                            rec.output.push_str(text);
                            if rec.streaming_delta {
                                if let Some(last) = rec.live_lines.last_mut() {
                                    last.push_str(text);
                                } else {
                                    rec.push_live_line(text.to_string());
                                }
                            } else {
                                rec.streaming_delta = true;
                                rec.push_live_line(text.to_string());
                            }
                        }
                    }
                    "block" => {
                        rec.streaming_delta = false;
                        let block = ev.get("block").and_then(Value::as_str).unwrap_or("text");
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let is_root = ev.get("parent").is_none_or(Value::is_null);
                        if block == "text" && is_root && !text.is_empty() {
                            if !rec.output.is_empty() && !rec.output.ends_with('\n') {
                                rec.output.push('\n');
                            }
                            rec.output.push_str(text);
                            rec.push_live_line(text.to_string());
                        }
                    }
                    "tool" => {
                        rec.streaming_delta = false;
                        rec.tool_count += 1;
                        let name = ev.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = ev.get("input").unwrap_or(&Value::Null);
                        for p in extract_modified_files(name, input) {
                            rec.add_touched_file(&p);
                        }
                        rec.push_live_line(format!("[tool] {name}"));
                    }
                    "tool_result" => {
                        let is_err = ev.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let content = ev.get("content").and_then(Value::as_str).unwrap_or("");
                        let snippet: String = content.lines().next().unwrap_or("").chars().take(120).collect();
                        let prefix = if is_err { "[tool error]" } else { "[tool ok]" };
                        rec.push_live_line(if snippet.is_empty() {
                            prefix.to_string()
                        } else {
                            format!("{prefix} {snippet}")
                        });
                    }
                    "error" => {
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("error");
                        if !text.is_empty() {
                            rec.error = Some(text.to_string());
                            rec.push_live_line(format!("[error] {text}"));
                        }
                    }
                    "permission" => {
                        let request_id = ev
                            .get("request_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let tool = ev
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let reason = ev
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let input = ev.get("input").cloned().unwrap_or(Value::Null);
                        let options: Vec<String> = ev
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect()
                            })
                            .filter(|v: &Vec<String>| !v.is_empty())
                            .unwrap_or_else(|| {
                                vec!["allow".into(), "always".into(), "deny".into()]
                            });
                        let perm = PendingPermission {
                            subagent_id: rec.id.clone(),
                            subagent_label: rec.label.clone(),
                            request_id,
                            tool,
                            reason,
                            input,
                            options,
                        };
                        perm_event = Some(json!({
                            "kind": "orch_permission",
                            "subagent_id": rec.id,
                            "permission": perm,
                        }));
                        perm_to_push = Some(perm);
                    }
                    "permission_cancelled" => {
                        cancelled_perm = ev.get("request_id").and_then(Value::as_str).map(String::from);
                    }
                    "result" => {
                        rec.streaming_delta = false;
                        let is_err = ev.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        if let Some(ms) = ev.get("duration_ms").and_then(Value::as_u64) {
                            rec.duration_ms = ms;
                        }
                        if is_err {
                            let err_text = ev
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                                .map(String::from)
                                .or_else(|| rec.error.clone())
                                .unwrap_or_else(|| "Subagent turn failed".to_string());
                            rec.error = Some(err_text);
                            rec.status = "failed".to_string();
                        } else {
                            if rec.output.is_empty() {
                                if let Some(t) = ev
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    rec.output = t.to_string();
                                }
                            }
                            rec.status = "completed".to_string();
                        }
                        became_inactive = true;
                    }
                    "state" => {
                        let state_str = ev.get("state").and_then(Value::as_str).unwrap_or("");
                        match state_str {
                            "idle" => {
                                // Ignore initial startup `state: idle` emitted before turn 1.
                                if rec.turns_sent >= 1
                                    && rec.status == "running"
                                    && ev.get("program").is_none()
                                {
                                    let failed = ev
                                        .get("failed")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    if failed {
                                        if rec.error.is_none() {
                                            rec.error = Some("Subagent turn failed".to_string());
                                        }
                                        rec.status = "failed".to_string();
                                    } else {
                                        rec.status = "completed".to_string();
                                    }
                                    became_inactive = true;
                                }
                            }
                            "exited" => {
                                rec.live = None;
                                rec.bg_tasks = 0;
                                let code = ev.get("code").and_then(Value::as_i64);
                                let nonzero = code.is_some_and(|c| c != 0);
                                if rec.status != "stopped" && (rec.status == "running" || nonzero) {
                                    // No code means a signal ended it, here before it gave a result.
                                    if code != Some(0) || rec.error.is_some() {
                                        if rec.error.is_none() {
                                            rec.error = Some(match code {
                                                Some(c) => format!("Subagent process exited with code {c}"),
                                                None => "Subagent process was killed before it finished".to_string(),
                                            });
                                        }
                                        rec.status = "failed".to_string();
                                    } else {
                                        rec.status = "exited".to_string();
                                    }
                                }
                                became_inactive = true;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }

                if became_inactive {
                    if rec.active_counted {
                        rec.active_counted = false;
                        self.global_active.fetch_sub(1, Ordering::AcqRel);
                    }
                    if rec.finished_at.is_none() {
                        rec.finished_at = Some(Instant::now());
                    }
                    if rec.duration_ms == 0 {
                        rec.duration_ms = rec.started_at.elapsed().as_millis() as u64;
                    }
                    should_notify = true;
                    if !rec.stop_hook_fired {
                        rec.stop_hook_fired = true;
                        stop_hook_payload = Some(rec.stop_hook_payload());
                    }
                }
            }

            if let Some(perm) = perm_to_push {
                st.pending_permissions.push(perm);
            }
            if let Some(req) = &cancelled_perm {
                let before = st.pending_permissions.len();
                st.pending_permissions
                    .retain(|p| p.subagent_id != subagent_id || p.request_id != *req);
                if st.pending_permissions.len() < before {
                    perm_event = Some(json!({
                        "kind": "orch_permission_resolved",
                        "subagent_id": subagent_id,
                        "request_id": req,
                        "decision": "cancelled",
                    }));
                }
            }
            if kind == "state" && ev.get("state").and_then(Value::as_str) == Some("exited") {
                st.pending_permissions.retain(|p| p.subagent_id != subagent_id);
            }
            if !stale && (became_inactive || matches!(kind, "tool" | "tool_result" | "error" | "state" | "result")) {
                sub_snapshot = Some(st.subagents[idx].snapshot());
            }
        }

        if let Some(payload) = stop_hook_payload {
            run_stop_hook(payload);
        }
        if should_notify {
            let (_, cvar) = &*self.state;
            cvar.notify_all();
            self.unload_idle();
        }
        if let Some(pev) = perm_event {
            (self.parent_emit)(pev);
        }
        if let Some(snap) = sub_snapshot {
            (self.parent_emit)(json!({
                "kind": "orch_subagent",
                "subagent": snap,
            }));
        }
        let is_result = kind == "result";
        let mut forwarded_ev = ev;
        let mut orch_ev = json!({
            "kind": "orch_event",
            "subagent_id": subagent_id,
        });
        if is_result {
            if let Some(cost) = total_cost {
                forwarded_ev["cost"] = json!(cost);
                orch_ev["cost"] = json!(cost);
            }
            if let Some(usage) = forwarded_ev.get("usage").filter(|u| !u.is_null()) {
                orch_ev["usage"] = usage.clone();
            }
        }
        orch_ev["event"] = forwarded_ev;
        (self.parent_emit)(orch_ev);
    }

    fn wait_subagents(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let explicit_ids: Option<Vec<String>> = params
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let wait_all = params
            .get("wait_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS);

        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();

        // Without ids, "any" means any result this caller has not seen yet; otherwise every later wait would
        // return the first finished subagent again at once.
        let only_new = explicit_ids.is_none() && !wait_all;
        let target_ids: Vec<String> = match explicit_ids {
            Some(ids) => {
                for id in &ids {
                    st.target(caller, id)?;
                }
                ids
            }
            None => st.permitted(caller),
        };
        let running = |st: &OrchState| -> Vec<String> {
            st.subagents
                .iter()
                .filter(|r| r.status == "running" && target_ids.contains(&r.id))
                .map(|r| r.id.clone())
                .collect()
        };
        let is_ready = |r: &SubagentRecord| {
            r.status != "running"
                && target_ids.contains(&r.id)
                && !(only_new && r.delivered_to.contains(caller.key()))
        };

        // A day at most: a larger number of milliseconds could overflow the clock.
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(86_400_000));
        let timed_out = loop {
            if running(&st).is_empty() || (!wait_all && st.subagents.iter().any(&is_ready)) {
                break false;
            }
            let now = Instant::now();
            if now >= deadline || self.shutdown.load(Ordering::Acquire) {
                break true;
            }
            st = cvar.wait_timeout(st, deadline - now).unwrap().0;
        };

        let still_running = running(&st);
        let mut completed = Vec::new();
        for id in &target_ids {
            if let Some(rec) = st.subagents.iter_mut().find(|r| &r.id == id) {
                if is_ready(rec) {
                    completed.push(rec.wait_result_json());
                    rec.delivered_to.insert(caller.key().to_string());
                }
            }
        }

        Ok(json!({
            "timed_out": timed_out,
            "completed": completed,
            "still_running": still_running,
        }))
    }

    fn message_subagent(self: &Arc<Self>, caller: &Caller, params: &Value) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'id' parameter".to_string())?
            .to_string();
        let message = params
            .get("message")
            .or_else(|| params.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required 'message' parameter".to_string())?
            .to_string();
        if message.trim().is_empty() {
            return Err("Subagent 'message' cannot be empty".to_string());
        }

        let (loaded, resume_opts, gen, prev, snap) = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            let idx = st.target(caller, &id)?;

            if st.subagents[idx].status == "running" {
                return Err("Subagent is already running".to_string());
            }
            if matches!(st.subagents[idx].status.as_str(), "stopped" | "exited") {
                return Err(format!(
                    "Subagent '{id}' cannot receive messages (status: {})",
                    st.subagents[idx].status
                ));
            }
            if st.subagents[idx].live.is_none()
                && (st.subagents[idx].backend != "claude" || st.subagents[idx].native_id.is_empty())
            {
                return Err(format!("Subagent '{id}' {UNLOADED}"));
            }

            let slot_id = st.subagents[idx].slot_id.clone();
            let slot_opt = st.schema.workers.iter().find(|w| w.id == slot_id).cloned();

            if st.schema.concurrent_cap_enabled {
                let cur = self.global_active.load(Ordering::Acquire);
                if cur >= st.schema.concurrent_cap {
                    return Err(format!(
                        "Concurrent max cap reached ({cur}/{})",
                        st.schema.concurrent_cap
                    ));
                }
            }

            let effective_session_limit = st.schema.session_limit.max(1);
            let session_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running")
                .count()
                + st.pending_spawns.len();
            if session_active >= effective_session_limit {
                return Err(format!(
                    "Per-session subagent limit reached ({session_active}/{effective_session_limit})"
                ));
            }

            let slot_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running" && r.slot_id == slot_id)
                .count()
                + st
                    .pending_spawns
                    .values()
                    .filter(|sid| *sid == &slot_id)
                    .count();
            if let Some(slot) = slot_opt {
                let effective_slot_limit = slot.effective_session_limit(effective_session_limit);
                if slot_active >= effective_slot_limit {
                    return Err(format!(
                        "Slot '{slot_id}' session limit reached ({slot_active}/{effective_slot_limit})"
                    ));
                }
                if let Some(slot_cap) = slot.concurrent_limit {
                    if slot_active >= slot_cap {
                        return Err(format!(
                            "Slot '{slot_id}' concurrent limit reached ({slot_active}/{slot_cap})"
                        ));
                    }
                }
            }

            let mut guard = reserve_global_slot(
                &self.global_active,
                st.schema.concurrent_cap_enabled,
                st.schema.concurrent_cap,
            )?;

            let rec = &mut st.subagents[idx];
            let prev = PrevTurn {
                status: rec.status.clone(),
                turns_sent: rec.turns_sent,
                stop_hook_fired: rec.stop_hook_fired,
                started_at: rec.started_at,
                finished_at: rec.finished_at,
                duration_ms: rec.duration_ms,
                output: std::mem::take(&mut rec.output),
                delivered_to: std::mem::take(&mut rec.delivered_to),
            };
            let loaded = rec.live.clone();
            let resume_opts = if loaded.is_none() {
                rec.gen += 1;
                rec.cost_base = rec.cost_seen;
                let mut opts = rec.start_opts.clone();
                opts.resume = rec.native_id.clone();
                Some(opts)
            } else {
                None
            };

            guard.disarm();
            rec.active_counted = true;
            rec.stop_hook_fired = false;
            rec.status = "running".to_string();
            rec.turns_sent += 1;
            rec.started_at = Instant::now();
            rec.finished_at = None;
            rec.duration_ms = 0;
            rec.streaming_delta = false;
            rec.error = None;
            let snap = rec.snapshot();
            (loaded, resume_opts, rec.gen, prev, snap)
        };

        (self.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": snap,
        }));

        let sent = match (loaded, resume_opts) {
            (Some(live), _) => Ok(live),
            (None, opts) => self.resume_child(&id, gen, &opts.unwrap_or_default()),
        }
        .and_then(|live| live.send(&message, &[]).map(|()| live));
        let err = match sent {
            Ok(live) => {
                self.stop_if_stopped(&id, &live)?;
                return Ok(json!({
                    "id": id,
                    "status": "running",
                }));
            }
            Err(err) => err,
        };
        {
            let mut rolled_snap: Option<SubagentSnapshot> = None;
            {
                let (lock, cvar) = &*self.state;
                let mut st = lock.lock().unwrap();
                // Stopped meanwhile: that is final, so there is nothing to roll back.
                if let Some(rec) = st.subagents.iter_mut().find(|r| r.id == id && r.status != "stopped") {
                    if rec.active_counted {
                        rec.active_counted = false;
                        self.global_active.fetch_sub(1, Ordering::AcqRel);
                    }
                    rec.status = prev.status;
                    rec.turns_sent = prev.turns_sent;
                    rec.stop_hook_fired = prev.stop_hook_fired;
                    rec.started_at = prev.started_at;
                    rec.finished_at = prev.finished_at;
                    rec.duration_ms = prev.duration_ms;
                    rec.output = prev.output;
                    rec.delivered_to = prev.delivered_to;
                    rec.error = Some(err.clone());
                    rolled_snap = Some(rec.snapshot());
                }
                cvar.notify_all();
            }
            if let Some(s) = rolled_snap {
                (self.parent_emit)(json!({
                    "kind": "orch_subagent",
                    "subagent": s,
                }));
            }
        }
        Err(err)
    }

    /// Starts a new process that continues an unloaded child's session.
    fn resume_child(
        self: &Arc<Self>,
        id: &str,
        gen: u64,
        opts: &StartOpts,
    ) -> Result<Arc<dyn Backend>, String> {
        // Two processes must not write one session at once.
        worktrees::wait_for_exit(&self.exiting_pids(id), Instant::now() + EXIT_WAIT);
        let live = (self.spawner)(opts, self.child_emit(id, gen))?;
        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            if !self.shutdown.load(Ordering::Acquire) {
                if let Some(r) = st.subagents.iter_mut().find(|r| r.id == id && r.gen == gen) {
                    r.live = Some(Arc::clone(&live));
                    return Ok(live);
                }
            }
        }
        self.stop_backends(vec![(id.to_string(), live)]);
        Err("Stopped while the subagent was starting".to_string())
    }

    fn list_subagents(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let include_completed = params
            .get("include_completed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let permitted = st.permitted(caller);
        let active_count = st
            .subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running" && permitted.contains(&r.id))
            .count();
        let subagents: Vec<Value> = st
            .subagents
            .iter()
            .filter(|r| permitted.contains(&r.id))
            .filter(|r| include_completed || r.status == "running")
            .map(SubagentRecord::summary_json)
            .collect();
        Ok(json!({
            "active_count": active_count,
            "global_active": self.global_active.load(Ordering::Acquire),
            "session_count": permitted.len(),
            "concurrent_cap_enabled": st.schema.concurrent_cap_enabled,
            "concurrent_cap": st.schema.concurrent_cap,
            "session_limit": st.schema.session_limit.max(1),
            "subagents": subagents,
        }))
    }

    fn stop_subagent(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required 'id' parameter".to_string())?
            .to_string();
        let ids = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.target(caller, &id)?;
            subtree(&st.subagents, &id)
        };
        self.stop_ids(&ids, 1, None);
        Ok(json!({
            "id": id,
            "status": "stopped",
            "also_stopped": ids[1..],
        }))
    }

    /// Stops `ids`. The first `named` become "stopped" whatever they were doing; the rest, stopped along with
    /// a parent, keep their result if they had finished.
    fn stop_ids(&self, ids: &[String], named: usize, reason: Option<&str>) {
        let mut lives = Vec::new();
        let mut hook_payloads = Vec::new();
        let mut snaps = Vec::new();
        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            for (n, id) in ids.iter().enumerate() {
                let Some(rec) = st.subagents.iter_mut().find(|r| &r.id == id) else {
                    continue;
                };
                rec.gen += 1;
                rec.bg_tasks = 0;
                lives.extend(rec.live.take().map(|l| (id.clone(), l)));
                if rec.active_counted {
                    rec.active_counted = false;
                    self.global_active.fetch_sub(1, Ordering::AcqRel);
                }
                if rec.status == "running" {
                    if let Some(reason) = reason {
                        rec.error = Some(reason.to_string());
                    }
                }
                if n < named || rec.status == "running" {
                    rec.status = "stopped".to_string();
                }
                if rec.finished_at.is_none() {
                    rec.finished_at = Some(Instant::now());
                }
                if rec.duration_ms == 0 {
                    rec.duration_ms = rec.started_at.elapsed().as_millis() as u64;
                }
                if !rec.stop_hook_fired {
                    rec.stop_hook_fired = true;
                    hook_payloads.push(rec.stop_hook_payload());
                }
                snaps.push(rec.snapshot());
            }
            st.pending_permissions.retain(|p| !ids.contains(&p.subagent_id));
        }

        self.stop_backends(lives);
        for payload in hook_payloads {
            run_stop_hook(payload);
        }
        let (_, cvar) = &*self.state;
        cvar.notify_all();
        for snap in snaps {
            (self.parent_emit)(json!({
                "kind": "orch_subagent",
                "subagent": snap,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::Attachment;
    use crate::orchestrator_schema::{default_same_model, PermissionModePolicy};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(prefix: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-orch-test-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[derive(Clone, Copy)]
    enum MockBehavior {
        /// Emits startup idle, stays running on send until stopped or manually completed.
        HoldRunning,
        /// Completes immediately on send() with a delta/block + result event.
        ImmediateResult { is_error: bool },
        /// Simulates Codex/Gemini turn completion via `state: idle` with `failed`.
        StateIdle { failed: bool },
        /// Simulates startup crash via `state: exited` with non-zero exit code.
        ExitedCrash { code: i32 },
        /// Fails on `send()`.
        SendError,
    }

    struct MockBackend {
        opts: StartOpts,
        emit: Emit,
        behavior: MockBehavior,
        sent_prompts: Arc<Mutex<Vec<String>>>,
        permission_responses: Arc<Mutex<Vec<(String, String)>>>,
        stopped: Arc<AtomicBool>,
        recorded_starts: Arc<Mutex<Vec<StartOpts>>>,
    }

    impl Backend for MockBackend {
        fn send(&self, text: &str, _atts: &[Attachment]) -> Result<(), String> {
            self.sent_prompts.lock().unwrap().push(text.to_string());
            match self.behavior {
                MockBehavior::HoldRunning => {
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    Ok(())
                }
                MockBehavior::ImmediateResult { is_error } => {
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    (self.emit)(json!({
                        "kind": "tool",
                        "id": "t1",
                        "name": "Edit",
                        "input": {"file_path": "src/lib.rs"}
                    }));
                    (self.emit)(json!({
                        "kind": "tool_result",
                        "id": "t1",
                        "content": "updated",
                        "is_error": false
                    }));
                    (self.emit)(json!({
                        "kind": "delta",
                        "key": "m1:0",
                        "block": "text",
                        "text": format!("reply to: {text}")
                    }));
                    (self.emit)(json!({
                        "kind": "result",
                        "is_error": is_error,
                        "duration_ms": 42,
                        "text": if is_error { json!("boom") } else { Value::Null }
                    }));
                    Ok(())
                }
                MockBehavior::StateIdle { failed } => {
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    if !failed {
                        (self.emit)(json!({
                            "kind": "block",
                            "key": "1:0",
                            "block": "text",
                            "text": "codex ok"
                        }));
                    }
                    (self.emit)(json!({
                        "kind": "state",
                        "state": "idle",
                        "failed": failed
                    }));
                    Ok(())
                }
                MockBehavior::ExitedCrash { code } => {
                    (self.emit)(json!({"kind": "state", "state": "exited", "code": code}));
                    Ok(())
                }
                MockBehavior::SendError => Err("mock send failure".to_string()),
            }
        }

        fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
            self.permission_responses
                .lock()
                .unwrap()
                .push((request_id.to_string(), decision.to_string()));
            Ok(())
        }

        fn interrupt(&self) -> Result<(), String> {
            Ok(())
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
            let _ = &self.opts;
            let _ = &self.recorded_starts;
        }

        fn pids(&self) -> Vec<u32> {
            vec![99999]
        }
    }

    fn make_mock_spawner(
        behavior: MockBehavior,
    ) -> (
        BackendSpawner,
        Arc<Mutex<Vec<StartOpts>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let starts = Arc::new(Mutex::new(Vec::new()));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&starts);
        let p2 = Arc::clone(&prompts);
        let spawner: BackendSpawner = Arc::new(move |opts, emit| {
            s2.lock().unwrap().push(opts.clone());
            // Mirror Codex::start / Gemini::start / Claude::start initial idle announcement
            emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
            Ok(Arc::new(MockBackend {
                opts: opts.clone(),
                emit,
                behavior,
                sent_prompts: Arc::clone(&p2),
                permission_responses: Arc::new(Mutex::new(Vec::new())),
                stopped: Arc::new(AtomicBool::new(false)),
                recorded_starts: Arc::clone(&s2),
            }))
        });
        (spawner, starts, prompts)
    }

    fn noop_emit() -> (Emit, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e2 = Arc::clone(&events);
        let emit: Emit = Arc::new(move |v| e2.lock().unwrap().push(v));
        (emit, events)
    }

    fn rpc_call(sock: &Path, token: &str, id: u64, method: &str, params: Value) -> Value {
        let mut stream = UnixStream::connect(sock).unwrap();
        let req = json!({"id": id, "token": token, "method": method, "params": params});
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        stream.write_all(line.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line).unwrap();
        serde_json::from_str(&resp_line).unwrap()
    }

    fn start_test_orch(
        dir: &Path,
        schema: MultiAgentSchema,
        parent_ctx: ParentContext,
        global_active: Option<Arc<AtomicUsize>>,
        spawner: BackendSpawner,
    ) -> (Orchestrator, Arc<Mutex<Vec<Value>>>) {
        let (emit, events) = noop_emit();
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock = dir.join(format!("orch-{n}.sock"));
        let wt_base = dir.join("worktrees");
        let orch = Orchestrator::start_with_options(OrchestratorOptions {
            tab_id: n as usize,
            schema_slug: "test-schema".to_string(),
            schema,
            parent_ctx,
            parent_emit: emit,
            global_active,
            spawner: Some(spawner),
            sock_path_override: Some(sock),
            worktree_base_override: Some(wt_base),
            interview_handler: None,
        })
        .unwrap();
        (orch, events)
    }

    fn child_token(starts: &Mutex<Vec<StartOpts>>, n: usize) -> String {
        let starts = starts.lock().unwrap();
        let (_, token) = starts[n].env.iter().find(|(k, _)| k == "FEATHER_ORCH_CALLER").unwrap();
        token.clone()
    }

    /// Calls over the socket as the `n`th started child.
    fn as_child(
        orch: &Orchestrator,
        starts: &Mutex<Vec<StartOpts>>,
        n: usize,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let resp = rpc_call(orch.sock_path(), &child_token(starts, n), 1, method, params);
        if resp["ok"] == true {
            Ok(resp["result"].clone())
        } else {
            Err(resp["error"].as_str().unwrap().to_string())
        }
    }

    fn init_repo(repo: &Path) {
        std::fs::create_dir_all(repo).unwrap();
        for args in [
            &["init"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "Test User"],
            &["commit", "--allow-empty", "-m", "init"],
        ] {
            let out = Command::new("git").args(args).current_dir(repo).output().unwrap();
            assert!(out.status.success(), "git {args:?}");
        }
    }

    fn test_ctx(dir: &Path, cwd: &Path) -> ParentContext {
        ParentContext {
            backend: "claude".into(),
            model: "main-model".into(),
            mode: "bypassPermissions".into(),
            cwd: cwd.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        }
    }

    fn spawn(orch: &Orchestrator, prompt: &str) -> String {
        let r = orch.dispatch_rpc("spawn_subagent", &json!({"prompt": prompt})).unwrap();
        r["id"].as_str().unwrap().to_string()
    }

    fn status_of(orch: &Orchestrator, id: &str) -> String {
        orch.subagent_snapshots().into_iter().find(|s| s.id == id).unwrap().status
    }

    type Emits = Arc<Mutex<Vec<Emit>>>;

    /// A spawner whose children run until the test emits events for them.
    fn manual_spawner() -> (BackendSpawner, Arc<Mutex<Vec<StartOpts>>>, Emits) {
        let (inner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let emits: Emits = Arc::default();
        let e2 = Arc::clone(&emits);
        let spawner: BackendSpawner = Arc::new(move |opts, emit| {
            e2.lock().unwrap().push(emit.clone());
            inner(opts, emit)
        });
        (spawner, starts, emits)
    }

    fn finish(emits: &Emits, n: usize, text: &str) {
        let emit = emits.lock().unwrap()[n].clone();
        emit(json!({"kind": "init", "native_id": format!("native-{n}")}));
        emit(json!({"kind": "block", "block": "text", "text": text}));
        emit(json!({"kind": "result", "is_error": false, "cost": 1.0, "duration_ms": 7}));
    }

    #[test]
    fn callers_are_identified_by_token_and_reach_only_their_own_descendants() {
        let dir = temp_dir("tokens");
        let mut schema = default_same_model();
        schema.max_depth = 3;
        let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, events) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
        let a = spawn(&orch, "a");
        let b = spawn(&orch, "b");

        for bad in ["", "wrong", &"0".repeat(64)] {
            let r = rpc_call(orch.sock_path(), bad, 1, "list_subagents", json!({}));
            assert_eq!(r["ok"], false);
            assert!(r["error"].as_str().unwrap().contains("token is missing"));
        }

        // The child claims to be the main session; the server knows better.
        let forged = json!({"prompt": "c", "depth": 0, "parent_id": b});
        let c = as_child(&orch, &starts, 0, "spawn_subagent", forged).unwrap();
        assert_eq!(c["depth"], 2);
        let c = c["id"].as_str().unwrap().to_string();
        let snap = orch.subagent_snapshots().into_iter().find(|s| s.id == c).unwrap();
        assert_eq!(snap.parent_id.as_deref(), Some(a.as_str()));

        // Siblings, its own parent and itself are out of reach, and look like unknown ids.
        for target in [&b, &a] {
            for (method, params) in [
                ("stop_subagent", json!({"id": target})),
                ("message_subagent", json!({"id": target, "message": "hi"})),
                ("wait_subagents", json!({"ids": [target], "timeout_ms": 0})),
            ] {
                let err = as_child(&orch, &starts, 0, method, params).unwrap_err();
                assert!(err.contains("Unknown subagent id"), "{method}: {err}");
            }
        }
        let seen = as_child(&orch, &starts, 0, "list_subagents", json!({})).unwrap();
        assert_eq!(seen["session_count"], 1);
        assert_eq!(seen["subagents"][0]["id"], c.as_str());

        // Stopping the parent takes the grandchild along, and a stopped child's token is dead.
        orch.stop_subagent(&a).unwrap();
        assert_eq!(status_of(&orch, &c), "stopped");
        assert_eq!(status_of(&orch, &b), "running");
        assert!(as_child(&orch, &starts, 0, "list_subagents", json!({})).is_err());

        let token = child_token(&starts, 1);
        let dump = format!("{:?}{:?}", events.lock().unwrap(), seen);
        assert!(!dump.contains(&token) && !dump.contains(&orch.orchestrator_context().token));
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grandchildren_inherit_worktree_model_and_mode_from_their_caller() {
        let dir = temp_dir("inherit");
        let repo = dir.join("repo");
        init_repo(&repo);
        let mut schema = default_same_model();
        schema.max_depth = 3;
        schema.workers = vec![
            WorkerSlot {
                id: "impl".into(),
                backend: "claude".into(),
                model: "impl-model".into(),
                permission_mode: PermissionModePolicy::Override("acceptEdits".into()),
                worktree_isolation: true,
                ..Default::default()
            },
            WorkerSlot { id: "helper".into(), inherit_parent: true, ..Default::default() },
            WorkerSlot {
                id: "wild".into(),
                backend: "codex".into(),
                permission_mode: PermissionModePolicy::Override("danger-full-access".into()),
                worktree_isolation: true,
                ..Default::default()
            },
        ];
        let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &repo), None, spawner);
        let a = orch.dispatch_rpc("spawn_subagent", &json!({"slot_id": "impl", "prompt": "a"})).unwrap();
        let wt = a["worktree_path"].as_str().unwrap();
        std::fs::write(Path::new(wt).join("new.txt"), "x").unwrap();
        for args in [&["add", "."][..], &["commit", "-m", "child work"]] {
            assert!(Command::new("git").args(args).current_dir(wt).output().unwrap().status.success());
        }

        let h = json!({"slot_id": "helper", "prompt": "h"});
        let h = as_child(&orch, &starts, 0, "spawn_subagent", h).unwrap();
        assert_eq!(h["cwd"], wt);
        assert_eq!(h["model"], "impl-model");
        assert_eq!(h["permission_mode"], "acceptEdits");

        // Its own worktree starts from the caller's commit, and its mode is capped at the caller's.
        let w = json!({"slot_id": "wild", "prompt": "w"});
        let w = as_child(&orch, &starts, 0, "spawn_subagent", w).unwrap();
        assert!(Path::new(w["worktree_path"].as_str().unwrap()).join("new.txt").is_file());
        assert_eq!(w["permission_mode"], "workspace-write");

        // The nested, unchanged worktree goes; the one with a commit stays.
        orch.shutdown();
        let kept = orch.cleanup_worktrees();
        assert_eq!(kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(), [wt]);
        assert!(!Path::new(w["worktree_path"].as_str().unwrap()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permission_modes_are_capped_across_backends() {
        let cap = |b: &str, m: &str, cb: &str, cm: &str| cap_permission_mode(b, m.into(), cb, cm);
        assert_eq!(cap("claude", "bypassPermissions", "claude", "plan"), "plan");
        assert_eq!(cap("claude", "plan", "claude", "bypassPermissions"), "plan");
        assert_eq!(cap("codex", "workspace-write", "claude", "default"), "read-only");
        assert_eq!(cap("gemini", "yolo", "codex", "workspace-write"), "auto_edit");
        assert_eq!(cap("acp", "auto", "claude", "auto"), "accept-edits");
        assert_eq!(cap("claude", "bypassPermissions", "acp", "auto"), "bypassPermissions");
        assert_eq!(cap("claude", "default", "acp", "made-up"), "plan");
    }

    #[test]
    fn wait_without_ids_returns_each_result_once_per_caller() {
        let dir = temp_dir("wait-once");
        let (spawner, _, emits) = manual_spawner();
        let (orch, _) = start_test_orch(&dir, default_same_model(), test_ctx(&dir, &dir), None, spawner);
        let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
        let wait = || orch.dispatch_rpc("wait_subagents", &json!({"timeout_ms": 30})).unwrap();

        finish(&emits, 0, "first");
        assert_eq!(wait()["completed"][0]["id"], a.as_str());
        let again = wait();
        assert_eq!(again["timed_out"], true, "the old result must not end the next wait");
        assert_eq!(again["completed"], json!([]));
        assert_eq!(again["still_running"], json!([b]));
        // Asking by id still returns it, and nothing left to wait for returns at once.
        let by_id = orch.dispatch_rpc("wait_subagents", &json!({"ids": [a]})).unwrap();
        assert_eq!(by_id["completed"][0]["output"], "first");
        finish(&emits, 1, "second");
        let result = wait();
        assert_eq!(result["completed"][0]["id"], b.as_str());
        assert_eq!(wait()["timed_out"], false);

        // A result the caller never received is handed out again.
        orch.inner.undeliver(&Caller::default(), &result);
        assert_eq!(wait()["completed"][0]["id"], b.as_str());

        // A new turn starts clean and counts as new.
        orch.message_subagent(&a, "more").unwrap();
        let snap = orch.subagent_snapshots().remove(0);
        assert_eq!(snap.output, "");
        assert_ne!(snap.duration_ms, 7);
        finish(&emits, 0, "third");
        assert_eq!(wait()["completed"][0]["output"], "third");
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_children_are_unloaded_and_resumed_only_when_possible() {
        let dir = temp_dir("idle");
        let mut schema = default_same_model();
        schema.workers.push(WorkerSlot {
            id: "other".into(),
            backend: "acp".into(),
            ..Default::default()
        });
        let (spawner, starts, emits) = manual_spawner();
        let (orch, events) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
        let loaded = |orch: &Orchestrator| {
            let st = orch.inner.state.0.lock().unwrap();
            st.subagents.iter().filter(|r| r.live.is_some()).map(|r| r.id.clone()).collect::<Vec<_>>()
        };

        let acp = json!({"slot_id": "other", "prompt": "p"});
        let acp = orch.dispatch_rpc("spawn_subagent", &acp).unwrap()["id"].as_str().unwrap().to_string();
        finish(&emits, 0, "acp");
        let mut ids = Vec::new();
        for n in 1..=MAX_IDLE_LIVE + 1 {
            ids.push(orch.dispatch_rpc("spawn_subagent", &json!({"slot_id": "worker", "prompt": "p"}))
                .unwrap()["id"].as_str().unwrap().to_string());
            finish(&emits, n, "done");
        }
        assert_eq!(loaded(&orch), ids[1..]);

        // The exit of an unloaded process is expected and does not turn its result into a failure.
        emits.lock().unwrap()[1].clone()(json!({"kind": "state", "state": "exited", "code": 143}));
        assert_eq!(status_of(&orch, &ids[0]), "completed");

        assert!(orch.message_subagent(&acp, "hi").unwrap_err().contains("cannot be resumed"));
        orch.message_subagent(&ids[0], "hi").unwrap();
        assert_eq!(starts.lock().unwrap().last().unwrap().resume, "native-1");
        assert!(loaded(&orch).contains(&ids[0]));
        // The new process counts its cost from zero; the total must not drop.
        finish(&emits, MAX_IDLE_LIVE + 2, "again");
        let last_cost = events.lock().unwrap().iter().rev().find_map(|e| e["cost"].as_f64());
        assert_eq!(last_cost, Some(2.0));
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_results_and_killed_children_get_the_right_status() {
        let dir = temp_dir("late");
        let (spawner, _, emits) = manual_spawner();
        let (orch, events) = start_test_orch(&dir, default_same_model(), test_ctx(&dir, &dir), None, spawner);
        let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
        orch.stop_subagent(&a).unwrap();
        finish(&emits, 0, "too late");
        assert_eq!(status_of(&orch, &a), "stopped");
        // What it spent still reaches the session's total.
        assert!(events.lock().unwrap().iter().any(|e| e["kind"] == "orch_event" && e["cost"] == 1.0));

        emits.lock().unwrap()[1].clone()(json!({"kind": "state", "state": "exited", "code": null}));
        assert_eq!(status_of(&orch, &b), "failed");
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_permission_request_is_dropped_and_reported() {
        let dir = temp_dir("perm-cancel");
        let (spawner, _, emits) = manual_spawner();
        let (orch, events) = start_test_orch(&dir, default_same_model(), test_ctx(&dir, &dir), None, spawner);
        spawn(&orch, "a");
        let emit = emits.lock().unwrap()[0].clone();
        for id in ["r1", "r2"] {
            emit(json!({"kind": "permission", "request_id": id, "tool": "Bash"}));
        }
        emit(json!({"kind": "permission_cancelled", "request_id": "r1"}));
        emit(json!({"kind": "permission_cancelled", "request_id": "unknown"}));
        let left: Vec<String> = orch.pending_permissions().into_iter().map(|p| p.request_id).collect();
        assert_eq!(left, ["r2"]);
        let events = events.lock().unwrap();
        let resolved: Vec<_> = events.iter().filter(|e| e["kind"] == "orch_permission_resolved").collect();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["request_id"], "r1");
        drop(events);
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn budget_cap_stops_running_children() {
        let dir = temp_dir("budget-stop");
        let (spawner, _, emits) = manual_spawner();
        let (orch, _) = start_test_orch(&dir, default_same_model(), test_ctx(&dir, &dir), None, spawner);
        let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
        finish(&emits, 0, "done");
        orch.set_budget_exceeded(true);
        assert_eq!(status_of(&orch, &a), "completed");
        assert_eq!(status_of(&orch, &b), "stopped");
        assert_eq!(orch.global_active_count(), 0);
        assert!(orch.subagent_snapshots()[1].error.as_ref().unwrap().contains("budget cap"));
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_spawn_in_flight_is_undone_by_shutdown_and_by_stop() {
        for shut_down in [true, false] {
            let dir = temp_dir("race");
            let repo = dir.join("repo");
            init_repo(&repo);
            let mut schema = default_same_model();
            schema.workers[0].worktree_isolation = true;
            let stopped = Arc::new(AtomicBool::new(false));
            let stopped2 = Arc::clone(&stopped);
            let (inner, starts, prompts) = make_mock_spawner(MockBehavior::HoldRunning);
            let gate = Arc::new(std::sync::Barrier::new(2));
            let gate2 = Arc::clone(&gate);
            struct Tracked(Arc<dyn Backend>, Arc<AtomicBool>);
            impl Backend for Tracked {
                fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
                    self.0.send(text, atts)
                }
                fn respond(&self, id: &str, decision: &str) -> Result<(), String> {
                    self.0.respond(id, decision)
                }
                fn interrupt(&self) -> Result<(), String> {
                    Ok(())
                }
                fn stop(&self) {
                    self.1.store(true, Ordering::Release);
                }
                fn pids(&self) -> Vec<u32> {
                    Vec::new()
                }
            }
            let spawner: BackendSpawner = Arc::new(move |opts, emit| {
                gate2.wait(); // the backend is starting
                gate2.wait(); // the test has begun the stop
                Ok(Arc::new(Tracked(inner(opts, emit)?, Arc::clone(&stopped2))))
            });
            let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &repo), None, spawner);

            // An already open connection.
            let stream = UnixStream::connect(orch.sock_path()).unwrap();
            let token = orch.orchestrator_context().token;
            let request = |mut s: &UnixStream| {
                let req = json!({"id": 1, "token": token, "method": "spawn_subagent", "params": {"prompt": "p"}});
                writeln!(s, "{req}").unwrap();
            };
            let reply = |s: &UnixStream| {
                let mut line = String::new();
                BufReader::new(s).read_line(&mut line).unwrap();
                serde_json::from_str::<Value>(&line).unwrap()
            };
            request(&stream);
            gate.wait();
            std::thread::scope(|s| {
                if shut_down {
                    s.spawn(|| orch.shutdown());
                    while !orch.shutdown_flag().load(Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                } else {
                    orch.stop_running("Stopped by you");
                }
                gate.wait();
                assert_eq!(reply(&stream)["ok"], false);
            });
            assert!(stopped.load(Ordering::Acquire));
            assert!(prompts.lock().unwrap().is_empty());
            assert!(orch.subagent_snapshots().is_empty());
            assert_eq!(orch.global_active_count(), 0);
            assert_eq!(std::fs::read_dir(dir.join("worktrees")).unwrap().count(), 0);

            if shut_down {
                request(&stream);
                assert!(reply(&stream)["error"].as_str().unwrap().contains("shutting down"));
                assert_eq!(starts.lock().unwrap().len(), 1);
            }
            orch.shutdown();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn config_files_are_per_process_and_removed() {
        let dir = temp_dir("cfg-files");
        let cfg = dir.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        // Pids are far below this on Linux.
        std::fs::write(cfg.join("mcp.generated.p999999999-t1-sub-1.json"), "{}").unwrap();
        std::fs::write(cfg.join("mcp.generated.json"), "{}").unwrap();
        let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, default_same_model(), test_ctx(&dir, &dir), None, spawner);
        assert!(!cfg.join("mcp.generated.p999999999-t1-sub-1.json").exists());
        spawn(&orch, "a");
        let path = starts.lock().unwrap()[0].mcp_config.clone();
        assert!(path.contains(&format!("mcp.generated.p{}-t", std::process::id())));
        orch.shutdown();
        assert!(!Path::new(&path).exists());
        assert!(cfg.join("mcp.generated.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_path_permissions_and_clean_shutdown() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = temp_dir("sock-perm");
        let orig_xdg = std::env::var_os("XDG_RUNTIME_DIR");

        // 1. With XDG_RUNTIME_DIR set
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let p_xdg = socket_path(7);
        assert_eq!(
            p_xdg,
            dir.join("feather-code")
                .join(format!("orch-{}-7.sock", std::process::id()))
        );

        // 2. With XDG_RUNTIME_DIR unset (fallback)
        std::env::remove_var("XDG_RUNTIME_DIR");
        let p_fb = socket_path(7);
        assert_eq!(
            p_fb,
            std::env::temp_dir()
                .join(format!("feather-code-{}", effective_uid()))
                .join(format!("orch-{}-7.sock", std::process::id()))
        );

        // Restore env
        match orig_xdg {
            Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }

        // Start real socket server at custom path in temp dir
        let sock = dir.join("sub").join("orch-perm.sock");
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (emit, _) = noop_emit();
        let orch = Orchestrator::start_with_options(OrchestratorOptions {
            tab_id: 1,
            schema_slug: "default-same-model".into(),
            schema: default_same_model(),
            parent_ctx: ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            parent_emit: emit,
            global_active: None,
            spawner: Some(spawner),
            sock_path_override: Some(sock.clone()),
            worktree_base_override: Some(dir.join("wt")),
            interview_handler: None,
        })
        .unwrap();

        let dir_mode = std::fs::metadata(sock.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600);

        orch.shutdown();
        assert!(!sock.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_six_rpc_commands_over_unix_socket() {
        let dir = temp_dir("rpc-6");
        let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _events) = start_test_orch(
            &dir,
            default_same_model(),
            ParentContext {
                backend: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                mode: "default".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );
        let sock = orch.sock_path().to_path_buf();
        let token = orch.orchestrator_context().token;
        let rpc_call =
            |sock: &Path, id, method: &str, params| rpc_call(sock, &token, id, method, params);

        // 0-subagent wait_subagents fast return
        let empty_wait = rpc_call(&sock, 1, "wait_subagents", json!({}));
        assert_eq!(empty_wait["ok"], true);
        assert_eq!(empty_wait["result"]["timed_out"], false);
        assert_eq!(empty_wait["result"]["completed"], json!([]));
        assert_eq!(empty_wait["result"]["still_running"], json!([]));

        // Unknown ID error in wait_subagents
        let unknown_wait = rpc_call(&sock, 2, "wait_subagents", json!({"ids": ["sub-999"]}));
        assert_eq!(unknown_wait["ok"], false);
        assert!(unknown_wait["error"]
            .as_str()
            .unwrap()
            .contains("Unknown subagent id"));

        // 1. list_subagent_profiles
        let profs = rpc_call(&sock, 3, "list_subagent_profiles", json!({}));
        assert_eq!(profs["ok"], true);
        assert_eq!(profs["result"]["profiles"][0]["id"], "worker");
        assert_eq!(profs["result"]["concurrent_cap"], 10);
        assert_eq!(profs["result"]["session_limit"], 10);

        // 2. spawn_subagent
        let spawned = rpc_call(
            &sock,
            4,
            "spawn_subagent",
            json!({"slot_id": "worker", "prompt": "Check foo"}),
        );
        assert_eq!(spawned["ok"], true);
        let sub_id = spawned["result"]["id"].as_str().unwrap().to_string();
        assert_eq!(spawned["result"]["backend"], "claude");

        // 3. wait_subagents
        let waited = rpc_call(
            &sock,
            5,
            "wait_subagents",
            json!({"ids": [sub_id], "wait_all": true, "timeout_ms": 5000}),
        );
        assert_eq!(waited["ok"], true);
        assert_eq!(waited["result"]["timed_out"], false);
        assert_eq!(waited["result"]["completed"][0]["status"], "completed");
        assert_eq!(
            waited["result"]["completed"][0]["output"],
            "reply to: Check foo"
        );
        assert_eq!(
            waited["result"]["completed"][0]["files_touched"],
            json!(["src/lib.rs"])
        );

        // 4. message_subagent (re-activates completed subagent)
        let msg = rpc_call(
            &sock,
            6,
            "message_subagent",
            json!({"id": sub_id, "message": "Follow up"}),
        );
        assert_eq!(msg["ok"], true);
        assert_eq!(msg["result"]["status"], "running");

        let waited2 = rpc_call(
            &sock,
            7,
            "wait_subagents",
            json!({"ids": [sub_id], "wait_all": true, "timeout_ms": 5000}),
        );
        assert_eq!(waited2["ok"], true);
        assert!(waited2["result"]["completed"][0]["output"]
            .as_str()
            .unwrap()
            .contains("reply to: Follow up"));

        // 5. list_subagents
        let listed = rpc_call(&sock, 8, "list_subagents", json!({"include_completed": true}));
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["result"]["session_count"], 1);
        assert_eq!(listed["result"]["active_count"], 0);

        // 6. stop_subagent
        let stopped = rpc_call(&sock, 9, "stop_subagent", json!({"id": sub_id}));
        assert_eq!(stopped["ok"], true);
        assert_eq!(stopped["result"]["status"], "stopped");

        // message_subagent rejected after stop_subagent
        let msg_stopped = rpc_call(
            &sock,
            10,
            "message_subagent",
            json!({"id": sub_id, "message": "nope"}),
        );
        assert_eq!(msg_stopped["ok"], false);

        // Multiple requests on a single persistent connection
        {
            let stream = UnixStream::connect(&sock).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            for (req_id, meth) in [(11, "list_subagent_profiles"), (12, "list_subagents")] {
                let req = json!({"id": req_id, "token": token, "method": meth, "params": {}});
                writeln!(writer, "{}", req).unwrap();
                writer.flush().unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let v: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(v["id"], req_id);
                assert_eq!(v["ok"], true);
            }
        }

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn limit_and_depth_enforcement_matrix() {
        let dir = temp_dir("limits");
        let pctx = ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        };

        // Case A: Default schema (concurrent_cap=10, session_limit=10) -> 10 succeed, 11th blocked
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
            for i in 0..10 {
                let r = orch
                    .dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                    .unwrap();
                assert_eq!(r["status"], "running");
            }
            assert_eq!(orch.global_active_count(), 10);
            let err = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 10"}))
                .unwrap_err();
            assert!(err.contains("Concurrent max cap reached"));
            assert_eq!(orch.global_active_count(), 10);
            orch.shutdown();
            assert_eq!(orch.global_active_count(), 0);
        }

        // Case B: Disabled concurrent cap with session_limit=14 -> 14 succeed, 15th blocked
        {
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = false;
            schema.concurrent_cap = 10;
            schema.session_limit = 14;
            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
            for i in 0..14 {
                orch.dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                    .unwrap();
            }
            assert_eq!(orch.global_active_count(), 14);
            let err = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 14"}))
                .unwrap_err();
            assert!(err.contains("Per-session subagent limit reached"));
            assert_eq!(orch.global_active_count(), 14);
            orch.shutdown();
        }

        // Case C: Enabled concurrent_cap=10 with session_limit=15 -> 10 succeed, 11th blocked, after stop 11th succeeds
        {
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = true;
            schema.concurrent_cap = 10;
            schema.session_limit = 15;
            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
            let mut ids = Vec::new();
            for i in 0..10 {
                let r = orch
                    .dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                    .unwrap();
                ids.push(r["id"].as_str().unwrap().to_string());
            }
            let err = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 10"}))
                .unwrap_err();
            assert!(err.contains("Concurrent max cap reached"));
            orch.stop_subagent(&ids[0]).unwrap();
            assert_eq!(orch.global_active_count(), 9);
            orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "task 11"}))
                .unwrap();
            assert_eq!(orch.global_active_count(), 10);
            orch.shutdown();
        }

        // Case D: session_limit=3 < concurrent_cap=10 -> 3 succeed, 4th blocked; per-slot limit enforced
        {
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = true;
            schema.concurrent_cap = 10;
            schema.session_limit = 3;
            schema.workers[0].session_limit = Some(2);
            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
            orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "a"}))
                .unwrap();
            orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "b"}))
                .unwrap();
            let err = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "c"}))
                .unwrap_err();
            assert!(err.contains("Slot 'worker' session limit reached"));
            assert_eq!(orch.global_active_count(), 2);
            orch.shutdown();
        }

        // Case E: max_depth enforcement
        {
            let mut schema = default_same_model();
            schema.max_depth = 2;
            let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
            orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "d1"}))
                .unwrap();
            let d2 = as_child(&orch, &starts, 0, "spawn_subagent", json!({"prompt": "d2"})).unwrap();
            assert_eq!(d2["depth"], 2);
            // A caller-supplied depth or parent is ignored: this caller is at depth 2.
            let forged = json!({"prompt": "d3", "depth": 0, "parent_id": null});
            let err = as_child(&orch, &starts, 1, "spawn_subagent", forged).unwrap_err();
            assert!(err.contains("Max orchestration depth"));
            orch.shutdown();
        }

        // Case F: message_subagent limit re-check
        {
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = true;
            schema.concurrent_cap = 1;
            schema.session_limit = 5;
            let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
            let shared_global = Arc::new(AtomicUsize::new(0));
            let (orch, _) = start_test_orch(
                &dir,
                schema,
                pctx.clone(),
                Some(Arc::clone(&shared_global)),
                spawner,
            );
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "done fast"}))
                .unwrap();
            let sub_id = r["id"].as_str().unwrap().to_string();
            assert_eq!(shared_global.load(Ordering::Acquire), 0);
            // Simulate another tab holding the global slot
            shared_global.store(1, Ordering::Release);
            let err = orch.message_subagent(&sub_id, "retry").unwrap_err();
            assert!(err.contains("Concurrent max cap reached"));
            assert_eq!(shared_global.load(Ordering::Acquire), 1);
            shared_global.store(0, Ordering::Release);
            orch.message_subagent(&sub_id, "now ok").unwrap();
            orch.shutdown();
        }

        // Case G: SendError rolls back global_active cleanly
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::SendError);
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx, None, spawner);
            let err = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "will fail"}))
                .unwrap_err();
            assert!(err.contains("mock send failure"));
            assert_eq!(orch.global_active_count(), 0);
            assert_eq!(orch.session_active_count(), 0);
            orch.shutdown();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subagent_start_and_stop_hooks_dispatch() {
        let dir = temp_dir("hooks");
        let plugin_dir = dir.join(".feather-code/plugins/guard-plugin");
        std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
        std::fs::write(
            plugin_dir.join(".feather-code/plugin.json"),
            r#"{"name": "guard-plugin"}"#,
        )
        .unwrap();

        let stop_marker = dir.join("stop_fired.txt");
        let hooks_json = json!({
            "hooks": {
                "SubagentStart": [
                    {
                        "matcher": "blocked-slot",
                        "hooks": [{"type": "command", "command": "echo 'nope from hook' >&2; exit 2"}]
                    },
                    {
                        "matcher": "ctx-slot",
                        "hooks": [{"type": "command", "command": r#"printf '%s' '{"additionalContext":"HOOK_CTX_LINE"}'"#}]
                    }
                ],
                "SubagentStop": [
                    {
                        "matcher": "ctx-slot",
                        "hooks": [{"type": "command", "command": format!("cat > '{}'", stop_marker.display())}]
                    }
                ]
            }
        });
        std::fs::write(
            plugin_dir.join("hooks/hooks.json"),
            serde_json::to_string_pretty(&hooks_json).unwrap(),
        )
        .unwrap();

        let mut schema = default_same_model();
        schema.workers = vec![
            WorkerSlot {
                id: "blocked-slot".into(),
                inherit_parent: true,
                ..Default::default()
            },
            WorkerSlot {
                id: "ctx-slot".into(),
                inherit_parent: true,
                ..Default::default()
            },
        ];

        // Untrusted project skips project hooks
        {
            let (spawner, _, prompts) =
                make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
            let (orch, _) = start_test_orch(
                &dir,
                schema.clone(),
                ParentContext {
                    backend: "claude".into(),
                    cwd: dir.to_string_lossy().into(),
                    trusted_project: false,
                    config_dir: dir.join("cfg"),
                    ..Default::default()
                },
                None,
                spawner,
            );
            orch.dispatch_rpc(
                "spawn_subagent",
                &json!({"slot_id": "blocked-slot", "prompt": "hi"}),
            )
            .unwrap();
            assert!(!stop_marker.exists());
            assert_eq!(prompts.lock().unwrap()[0], "hi");
            orch.shutdown();
        }

        // Trusted project runs SubagentStart (block + additionalContext) and SubagentStop
        {
            let (spawner, _, prompts) =
                make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
            let (orch, _) = start_test_orch(
                &dir,
                schema,
                ParentContext {
                    backend: "claude".into(),
                    cwd: dir.to_string_lossy().into(),
                    trusted_project: true,
                    config_dir: dir.join("cfg"),
                    ..Default::default()
                },
                None,
                spawner,
            );
            let err = orch
                .dispatch_rpc(
                    "spawn_subagent",
                    &json!({"slot_id": "blocked-slot", "prompt": "hi"}),
                )
                .unwrap_err();
            assert_eq!(err, "nope from hook");
            assert_eq!(orch.global_active_count(), 0);

            orch.dispatch_rpc(
                "spawn_subagent",
                &json!({"slot_id": "ctx-slot", "prompt": "run task"}),
            )
            .unwrap();
            assert!(prompts.lock().unwrap()[0].contains("HOOK_CTX_LINE"));
            assert!(stop_marker.is_file());
            let stop_payload: Value =
                serde_json::from_str(&std::fs::read_to_string(&stop_marker).unwrap()).unwrap();
            assert_eq!(stop_payload["event"], "SubagentStop");
            assert_eq!(stop_payload["slot_id"], "ctx-slot");
            assert_eq!(stop_payload["status"], "completed");
            orch.shutdown();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_def_attachment_and_cross_backend_permission_normalization() {
        let dir = temp_dir("agentdef");
        let agents_dir = dir.join(".feather-code/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("auditor.md"),
            "---\nname: auditor\ndescription: Audits code\nmodel: gpt-5.4\neffort: high\npermissionMode: bypassPermissions\n---\nAlways verify invariants.",
        )
        .unwrap();

        let mut schema = default_same_model();
        schema.workers = vec![
            WorkerSlot {
                id: "claude-auditor".into(),
                inherit_parent: false,
                backend: "claude".into(),
                agent_def: Some("auditor".into()),
                ..Default::default()
            },
            WorkerSlot {
                id: "codex-auditor".into(),
                inherit_parent: false,
                backend: "codex".into(),
                agent_def: Some("auditor".into()),
                ..Default::default()
            },
            WorkerSlot {
                id: "codex-plan".into(),
                inherit_parent: false,
                backend: "codex".into(),
                permission_mode: PermissionModePolicy::Inherit,
                ..Default::default()
            },
            WorkerSlot {
                id: "missing-agent".into(),
                inherit_parent: true,
                agent_def: Some("does-not-exist".into()),
                ..Default::default()
            },
        ];

        let (spawner, starts, prompts) =
            make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                mode: "plan".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        // Missing AgentDef fails loudly
        let err = orch
            .dispatch_rpc(
                "spawn_subagent",
                &json!({"slot_id": "missing-agent", "prompt": "hi"}),
            )
            .unwrap_err();
        assert!(err.contains("Configured agent definition 'does-not-exist' not found"));

        // Claude gets agents_json + opts.agent + fallbacks
        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "claude-auditor", "prompt": "audit A"}),
        )
        .unwrap();
        // Codex gets <agent_instructions> in prompt + danger-full-access from bypassPermissions
        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "codex-auditor", "prompt": "audit B"}),
        )
        .unwrap();
        // Codex inheriting parent's "plan" mode maps to "read-only"
        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "codex-plan", "prompt": "inspect C"}),
        )
        .unwrap();

        let recorded_starts = starts.lock().unwrap();
        assert_eq!(recorded_starts[0].backend, "claude");
        assert_eq!(recorded_starts[0].agent, "auditor");
        assert_eq!(recorded_starts[0].model, "gpt-5.4");
        assert_eq!(recorded_starts[0].effort, "high");
        assert_eq!(recorded_starts[0].permission_mode, "bypassPermissions");
        let agents_v: Value = serde_json::from_str(&recorded_starts[0].agents_json).unwrap();
        assert_eq!(agents_v["auditor"]["prompt"], "Always verify invariants.");

        assert_eq!(recorded_starts[1].backend, "codex");
        assert_eq!(recorded_starts[1].sandbox, "danger-full-access");
        assert_eq!(recorded_starts[1].model, "gpt-5.4");

        assert_eq!(recorded_starts[2].backend, "codex");
        assert_eq!(recorded_starts[2].sandbox, "read-only");
        assert_eq!(recorded_starts[2].model, "");

        let sent = prompts.lock().unwrap();
        assert!(!sent[0].contains("<agent_instructions"));
        assert!(sent[1].contains("<agent_instructions name=\"auditor\">\nAlways verify invariants.\n</agent_instructions>"));

        // Direct unit coverage for normalize_permission_mode
        assert_eq!(normalize_permission_mode("codex", "plan"), "read-only");
        assert_eq!(normalize_permission_mode("codex", "acceptEdits"), "workspace-write");
        assert_eq!(normalize_permission_mode("codex", "bypassPermissions"), "danger-full-access");
        assert_eq!(normalize_permission_mode("claude", "workspace-write"), "acceptEdits");
        assert_eq!(normalize_permission_mode("claude", "yolo"), "bypassPermissions");
        assert_eq!(normalize_permission_mode("gemini", "acceptEdits"), "auto_edit");
        assert_eq!(normalize_permission_mode("gemini", "danger-full-access"), "yolo");
        assert_eq!(normalize_permission_mode("acp", "acceptEdits"), "accept-edits");
        assert_eq!(normalize_permission_mode("acp", "yolo"), "auto");

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_gemini_state_idle_and_exited_failure_mapping() {
        let dir = temp_dir("failures");
        let pctx = ParentContext {
            backend: "codex".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        };

        // state: idle with failed: true -> failed
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::StateIdle { failed: true });
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "fail turn"}))
                .unwrap();
            let w = orch
                .dispatch_rpc("wait_subagents", &json!({"ids": [r["id"]], "wait_all": true}))
                .unwrap();
            assert_eq!(w["completed"][0]["status"], "failed");
            assert_eq!(orch.global_active_count(), 0);
            orch.shutdown();
        }

        // state: idle with failed: false -> completed
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::StateIdle { failed: false });
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "ok turn"}))
                .unwrap();
            let w = orch
                .dispatch_rpc("wait_subagents", &json!({"ids": [r["id"]], "wait_all": true}))
                .unwrap();
            assert_eq!(w["completed"][0]["status"], "completed");
            assert_eq!(w["completed"][0]["output"], "codex ok");
            orch.shutdown();
        }

        // state: exited with code != 0 -> failed
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::ExitedCrash { code: 127 });
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx, None, spawner);
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": "crash"}))
                .unwrap();
            let w = orch
                .dispatch_rpc("wait_subagents", &json!({"ids": [r["id"]], "wait_all": true}))
                .unwrap();
            assert_eq!(w["completed"][0]["status"], "failed");
            assert_eq!(orch.global_active_count(), 0);
            orch.shutdown();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_worktree_isolation_creates_isolates_and_cleans_up() {
        let dir = temp_dir("worktree");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let git = |args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repo.join("hello.txt"), "base\n").unwrap();
        git(&["add", "hello.txt"]);
        git(&["commit", "-m", "initial"]);

        let mut schema = default_same_model();
        schema.workers[0].worktree_isolation = true;

        let (spawner, starts, _) =
            make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: repo.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        let spawned = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "edit in isolation"}))
            .unwrap();
        let wt_path = PathBuf::from(spawned["worktree_path"].as_str().unwrap());
        assert!(wt_path.is_dir());
        assert_ne!(
            wt_path.canonicalize().unwrap(),
            repo.canonicalize().unwrap()
        );
        assert_eq!(starts.lock().unwrap()[0].cwd, wt_path.to_string_lossy());

        // Write a change inside the isolated worktree and verify main repo is untouched
        std::fs::write(wt_path.join("hello.txt"), "modified in worktree\n").unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("hello.txt")).unwrap(), "base\n");

        let tracked = orch.worktree_paths();
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].2, wt_path.to_string_lossy());

        let clean = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "only read"}))
            .unwrap();
        let clean_path = PathBuf::from(clean["worktree_path"].as_str().unwrap());

        // Closing removes the untouched worktree and keeps the one with work in it, on record
        orch.shutdown();
        let kept = orch.cleanup_worktrees();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, wt_path.to_string_lossy());
        assert_eq!(
            std::fs::read_to_string(wt_path.join("hello.txt")).unwrap(),
            "modified in worktree\n"
        );
        assert!(!clean_path.exists());
        assert_eq!(worktrees::list(&dir.join("worktrees")), kept);
        drop(orch);
        assert!(wt_path.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn telemetry_permissions_wait_partial_and_snapshots() {
        let dir = temp_dir("telemetry");
        let emits_by_sub: Arc<Mutex<Vec<(String, Emit)>>> = Arc::new(Mutex::new(Vec::new()));
        let responses: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let e_ref = Arc::clone(&emits_by_sub);
        let r_ref = Arc::clone(&responses);

        let spawner: BackendSpawner = Arc::new(move |opts, emit| {
            emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
            let prompt_slot = Arc::new(Mutex::new(Vec::new()));
            let resp_ref = Arc::clone(&r_ref);
            let e_clone = emit.clone();
            struct PermMock {
                emit: Emit,
                responses: Arc<Mutex<Vec<(String, String)>>>,
                prompts: Arc<Mutex<Vec<String>>>,
                emits_by_sub: Arc<Mutex<Vec<(String, Emit)>>>,
            }
            impl Backend for PermMock {
                fn send(&self, text: &str, _atts: &[Attachment]) -> Result<(), String> {
                    self.prompts.lock().unwrap().push(text.to_string());
                    self.emits_by_sub
                        .lock()
                        .unwrap()
                        .push((text.to_string(), self.emit.clone()));
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    if text == "ask-perm" {
                        (self.emit)(json!({
                            "kind": "permission",
                            "request_id": "req-42",
                            "tool": "Bash",
                            "reason": "run tests",
                            "input": {"command": "cargo test"},
                            "options": ["allow", "always", "deny"]
                        }));
                    } else if text == "finish-fast" {
                        (self.emit)(json!({"kind": "result", "is_error": false, "text": "fast done"}));
                    }
                    Ok(())
                }
                fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
                    self.responses
                        .lock()
                        .unwrap()
                        .push((request_id.to_string(), decision.to_string()));
                    Ok(())
                }
                fn interrupt(&self) -> Result<(), String> {
                    Ok(())
                }
                fn stop(&self) {}
                fn pids(&self) -> Vec<u32> {
                    vec![1]
                }
            }
            let _ = opts;
            Ok(Arc::new(PermMock {
                emit: e_clone,
                responses: resp_ref,
                prompts: prompt_slot,
                emits_by_sub: Arc::clone(&e_ref),
            }))
        });

        let (orch, events) = start_test_orch(
            &dir,
            default_same_model(),
            ParentContext {
                backend: "claude".into(),
                model: "sonnet".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        let r1 = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "ask-perm"}))
            .unwrap();
        let id1 = r1["id"].as_str().unwrap().to_string();
        let r2 = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "finish-fast"}))
            .unwrap();
        let id2 = r2["id"].as_str().unwrap().to_string();

        // Permission was queued and emitted to parent_emit
        let perms = orch.pending_permissions();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].subagent_id, id1);
        assert_eq!(perms[0].request_id, "req-42");
        assert_eq!(perms[0].tool, "Bash");

        orch.respond_permission(&id1, "req-42", "allow").unwrap();
        assert!(orch.pending_permissions().is_empty());
        assert_eq!(
            *responses.lock().unwrap(),
            vec![("req-42".to_string(), "allow".to_string())]
        );

        // wait_subagents with wait_all: false returns immediately with id2 completed and id1 still running
        let partial = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"ids": [id1, id2], "wait_all": false, "timeout_ms": 2000}),
            )
            .unwrap();
        assert_eq!(partial["timed_out"], false);
        assert_eq!(partial["completed"].as_array().unwrap().len(), 1);
        assert_eq!(partial["completed"][0]["id"], id2);
        assert_eq!(partial["still_running"], json!([id1]));

        // wait_subagents timeout while id1 is still running
        let timed = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"ids": [id1], "wait_all": true, "timeout_ms": 30}),
            )
            .unwrap();
        assert_eq!(timed["timed_out"], true);
        assert_eq!(timed["still_running"], json!([id1]));

        // Snapshot helpers
        let slots = orch.active_slot_counts();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].active, 1);
        assert_eq!(slots[0].limit, 10);
        assert_eq!(orch.subagent_snapshots().len(), 2);
        assert_eq!(orch.orchestrator_context().sock_path, orch.socket_path_str());
        let (slug, mut next_schema) = orch.schema_snapshot();
        assert_eq!(slug, "test-schema");
        next_schema.session_limit = 7;
        orch.update_schema("updated".into(), next_schema);
        assert_eq!(orch.schema_snapshot().0, "updated");
        assert!(orch.tab_id() > 0 || orch.tab_id() == 0);
        orch.update_parent_context(ParentContext {
            backend: "codex".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        });

        {
            let evs = events.lock().unwrap();
            assert!(evs.iter().any(|e| e["kind"] == "orch_permission"));
            assert!(evs.iter().any(|e| e["kind"] == "orch_permission_resolved"));
            assert!(evs.iter().any(|e| e["kind"] == "orch_subagent"));
            assert!(evs.iter().any(|e| e["kind"] == "orch_event"));
        }

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_tab_concurrent_global_cap_stress() {
        let dir = temp_dir("multi-tab-stress");
        let pctx = ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        };

        // Phase 1: two tabs sharing global_active with concurrent_cap = 5, 12 concurrent spawners
        {
            let shared_global = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = true;
            schema.concurrent_cap = 5;
            schema.session_limit = 10;

            let (spawner_a, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (spawner_b, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch_a, _) = start_test_orch(
                &dir,
                schema.clone(),
                pctx.clone(),
                Some(Arc::clone(&shared_global)),
                spawner_a,
            );
            let (orch_b, _) = start_test_orch(
                &dir,
                schema,
                pctx.clone(),
                Some(Arc::clone(&shared_global)),
                spawner_b,
            );
            let orch_a = Arc::new(orch_a);
            let orch_b = Arc::new(orch_b);

            let barrier = Arc::new(std::sync::Barrier::new(12));
            let mut handles = Vec::new();
            for i in 0..12 {
                let b = Arc::clone(&barrier);
                let target = if i % 2 == 0 {
                    Arc::clone(&orch_a)
                } else {
                    Arc::clone(&orch_b)
                };
                let g = Arc::clone(&shared_global);
                let pk = Arc::clone(&peak);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    let res = target.dispatch_rpc(
                        "spawn_subagent",
                        &json!({"prompt": format!("stress {i}")}),
                    );
                    let cur = g.load(Ordering::Acquire);
                    pk.fetch_max(cur, Ordering::AcqRel);
                    res
                }));
            }
            let mut ok_count = 0usize;
            let mut cap_err_count = 0usize;
            for h in handles {
                match h.join().unwrap() {
                    Ok(_) => ok_count += 1,
                    Err(e) if e.contains("Concurrent max cap reached") => cap_err_count += 1,
                    Err(other) => panic!("unexpected error: {other}"),
                }
            }
            assert_eq!(ok_count, 5);
            assert_eq!(cap_err_count, 7);
            assert_eq!(shared_global.load(Ordering::Acquire), 5);
            assert!(peak.load(Ordering::Acquire) <= 5);
            assert_eq!(orch_a.session_active_count() + orch_b.session_active_count(), 5);

            orch_a.shutdown();
            orch_b.shutdown();
            assert_eq!(shared_global.load(Ordering::Acquire), 0);
        }

        // Phase 2: concurrent_cap_enabled = false with concurrent_cap = 2, session_limit = 6 per tab
        {
            let shared_global = Arc::new(AtomicUsize::new(0));
            let mut schema = default_same_model();
            schema.concurrent_cap_enabled = false;
            schema.concurrent_cap = 2;
            schema.session_limit = 6;

            let (spawner_a, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (spawner_b, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch_a, _) = start_test_orch(
                &dir,
                schema.clone(),
                pctx.clone(),
                Some(Arc::clone(&shared_global)),
                spawner_a,
            );
            let (orch_b, _) = start_test_orch(
                &dir,
                schema,
                pctx,
                Some(Arc::clone(&shared_global)),
                spawner_b,
            );
            let orch_a = Arc::new(orch_a);
            let orch_b = Arc::new(orch_b);

            let barrier = Arc::new(std::sync::Barrier::new(14));
            let mut handles = Vec::new();
            for i in 0..14 {
                let b = Arc::clone(&barrier);
                let is_a = i < 7;
                let target = if is_a {
                    Arc::clone(&orch_a)
                } else {
                    Arc::clone(&orch_b)
                };
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    (
                        is_a,
                        target.dispatch_rpc(
                            "spawn_subagent",
                            &json!({"prompt": format!("nocap {i}")}),
                        ),
                    )
                }));
            }
            let mut a_ok = 0usize;
            let mut b_ok = 0usize;
            let mut sess_err = 0usize;
            for h in handles {
                let (is_a, res) = h.join().unwrap();
                match res {
                    Ok(_) if is_a => a_ok += 1,
                    Ok(_) => b_ok += 1,
                    Err(e) if e.contains("Per-session subagent limit reached") => sess_err += 1,
                    Err(other) => panic!("unexpected error: {other}"),
                }
            }
            assert_eq!(a_ok, 6);
            assert_eq!(b_ok, 6);
            assert_eq!(sess_err, 2);
            assert_eq!(shared_global.load(Ordering::Acquire), 12);

            orch_a.shutdown();
            orch_b.shutdown();
            assert_eq!(shared_global.load(Ordering::Acquire), 0);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn message_subagent_reincrements_global_active_respects_limits_and_refires_stop_hook() {
        let dir = temp_dir("msg-stop-hook");
        let plugin_dir = dir.join(".feather-code/plugins/stop-counter");
        std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
        std::fs::write(
            plugin_dir.join(".feather-code/plugin.json"),
            r#"{"name": "stop-counter"}"#,
        )
        .unwrap();

        let stop_log = dir.join("stops.log");
        let hooks_json = json!({
            "hooks": {
                "SubagentStop": [{
                    "matcher": "worker",
                    "hooks": [{"type": "command", "command": format!("echo stop >> '{}'", stop_log.display())}]
                }]
            }
        });
        std::fs::write(
            plugin_dir.join("hooks/hooks.json"),
            serde_json::to_string_pretty(&hooks_json).unwrap(),
        )
        .unwrap();

        let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
        let emits_ref = Arc::clone(&emits);
        let fail_next_send = Arc::new(AtomicBool::new(false));
        let fail_ref = Arc::clone(&fail_next_send);

        let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
            emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
            emits_ref.lock().unwrap().push(emit.clone());
            struct TwoTurnMock {
                emit: Emit,
                fail_send: Arc<AtomicBool>,
            }
            impl Backend for TwoTurnMock {
                fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                    if self.fail_send.swap(false, Ordering::AcqRel) {
                        return Err("turn send error".to_string());
                    }
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    Ok(())
                }
                fn respond(&self, _request_id: &str, _decision: &str) -> Result<(), String> {
                    Ok(())
                }
                fn interrupt(&self) -> Result<(), String> {
                    Ok(())
                }
                fn stop(&self) {}
                fn pids(&self) -> Vec<u32> {
                    vec![1]
                }
            }
            Ok(Arc::new(TwoTurnMock {
                emit,
                fail_send: Arc::clone(&fail_ref),
            }))
        });

        let mut schema = default_same_model();
        schema.concurrent_cap_enabled = true;
        schema.concurrent_cap = 2;
        schema.session_limit = 1;

        let shared_global = Arc::new(AtomicUsize::new(0));
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                trusted_project: true,
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            Some(Arc::clone(&shared_global)),
            spawner,
        );

        let spawned = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "turn 1"}))
            .unwrap();
        let sub_id = spawned["id"].as_str().unwrap().to_string();
        assert_eq!(shared_global.load(Ordering::Acquire), 1);

        // Messaging while still running must fail cleanly
        let running_err = orch.message_subagent(&sub_id, "too early").unwrap_err();
        assert!(running_err.contains("already running"));

        // Finish turn 1 -> global_active drops to 0 and SubagentStop fires (count = 1)
        let child_emit = emits.lock().unwrap()[0].clone();
        child_emit(json!({"kind": "result", "is_error": false, "text": "t1"}));
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
        assert_eq!(
            std::fs::read_to_string(&stop_log).unwrap().lines().count(),
            1
        );

        // Simulate SendError on turn 2 -> global_active rolls back to 0 and status remains completed
        fail_next_send.store(true, Ordering::Release);
        let send_err = orch.message_subagent(&sub_id, "will fail").unwrap_err();
        assert!(send_err.contains("turn send error"));
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
        assert_eq!(orch.subagent_snapshots()[0].status, "completed");

        // Now send turn 2 successfully -> global_active re-increments to 1
        orch.message_subagent(&sub_id, "turn 2").unwrap();
        assert_eq!(shared_global.load(Ordering::Acquire), 1);
        assert_eq!(orch.session_active_count(), 1);

        // Finish turn 2 -> global_active returns to 0 and SubagentStop fires AGAIN (count = 2)
        child_emit(json!({"kind": "result", "is_error": false, "text": "t2"}));
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
        assert_eq!(
            std::fs::read_to_string(&stop_log).unwrap().lines().count(),
            2
        );

        // Verify session_limit = 1 blocks messaging a completed subagent while another subagent is active
        let sub2 = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "occupies session"}))
            .unwrap();
        let sub2_id = sub2["id"].as_str().unwrap().to_string();
        assert_eq!(shared_global.load(Ordering::Acquire), 1);
        let sess_err = orch.message_subagent(&sub_id, "turn 3").unwrap_err();
        assert!(sess_err.contains("Per-session subagent limit reached"));
        assert_eq!(shared_global.load(Ordering::Acquire), 1);
        orch.stop_subagent(&sub2_id).unwrap();

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_subagents_concurrent_completions_wait_all_vs_any_and_empty_ids() {
        let dir = temp_dir("wait-conc");
        let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
        let emits_ref = Arc::clone(&emits);

        let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
            emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
            emits_ref.lock().unwrap().push(emit.clone());
            struct HoldMock {
                emit: Emit,
            }
            impl Backend for HoldMock {
                fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    Ok(())
                }
                fn respond(&self, _request_id: &str, _decision: &str) -> Result<(), String> {
                    Ok(())
                }
                fn interrupt(&self) -> Result<(), String> {
                    Ok(())
                }
                fn stop(&self) {}
                fn pids(&self) -> Vec<u32> {
                    vec![1]
                }
            }
            Ok(Arc::new(HoldMock { emit }))
        });

        let (orch, _) = start_test_orch(
            &dir,
            default_same_model(),
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );
        let orch = Arc::new(orch);

        // Explicit empty ids array when 0 subagents exist returns immediately
        let empty_arr = orch
            .dispatch_rpc("wait_subagents", &json!({"ids": [], "wait_all": true}))
            .unwrap();
        assert_eq!(empty_arr["timed_out"], false);
        assert_eq!(empty_arr["completed"], json!([]));
        assert_eq!(empty_arr["still_running"], json!([]));

        let id1 = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "w1"}))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let id2 = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "w2"}))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        // Unknown id mixed with valid id errors immediately
        let err = orch
            .dispatch_rpc("wait_subagents", &json!({"ids": [id1, "sub-missing"]}))
            .unwrap_err();
        assert!(err.contains("Unknown subagent id: sub-missing"));

        let e1 = emits.lock().unwrap()[0].clone();
        let e2 = emits.lock().unwrap()[1].clone();

        // Complete e1 after 25ms -> wait_all = false wakes up with 1 completed, 1 still_running
        let t1 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            e1(json!({"kind": "result", "is_error": false, "text": "one"}));
        });
        let any_res = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"wait_all": false, "timeout_ms": 2000}),
            )
            .unwrap();
        t1.join().unwrap();
        assert_eq!(any_res["timed_out"], false);
        assert_eq!(any_res["completed"].as_array().unwrap().len(), 1);
        assert_eq!(any_res["completed"][0]["id"], id1);
        assert_eq!(any_res["still_running"], json!([id2]));

        // Complete e2 after 25ms -> wait_all = true blocks until both are done
        let t2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            e2(json!({"kind": "result", "is_error": false, "text": "two"}));
        });
        let all_res = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"wait_all": true, "timeout_ms": 2000}),
            )
            .unwrap();
        t2.join().unwrap();
        assert_eq!(all_res["timed_out"], false);
        assert_eq!(all_res["completed"].as_array().unwrap().len(), 2);
        assert_eq!(all_res["still_running"], json!([]));

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_cleaned_up_when_spawner_fails() {
        let dir = temp_dir("wt-fail-cleanup");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let git = |args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "init"]);

        let mut schema = default_same_model();
        schema.workers[0].worktree_isolation = true;

        let failing_spawner: BackendSpawner =
            Arc::new(|_opts, _emit| Err("boom spawner failed".to_string()));
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: repo.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            failing_spawner,
        );

        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "fail after wt"}))
            .unwrap_err();
        assert!(err.contains("boom spawner failed"));
        assert_eq!(orch.global_active_count(), 0);
        assert!(orch.worktree_paths().is_empty());

        let wt_base = dir.join("worktrees");
        if wt_base.exists() {
            assert_eq!(std::fs::read_dir(&wt_base).unwrap().count(), 0);
        }
        let wt_list = Command::new("git")
            .args(["-C", repo.to_str().unwrap(), "worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let list_txt = String::from_utf8_lossy(&wt_list.stdout);
        assert_eq!(list_txt.matches("worktree ").count(), 1);

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subagent_stop_matches_agent_def_when_slot_id_differs() {
        let dir = temp_dir("stop-agent-def-matcher");
        let agents_dir = dir.join(".feather-code/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews\n---\nCheck carefully.",
        )
        .unwrap();

        let plugin_dir = dir.join(".feather-code/plugins/agent-matcher");
        std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
        std::fs::write(
            plugin_dir.join(".feather-code/plugin.json"),
            r#"{"name": "agent-matcher"}"#,
        )
        .unwrap();

        let start_marker = dir.join("start_hit.txt");
        let stop_marker = dir.join("stop_hit.txt");
        let hooks_json = json!({
            "hooks": {
                "SubagentStart": [{
                    "matcher": "reviewer",
                    "hooks": [{"type": "command", "command": format!("echo start > '{}'", start_marker.display())}]
                }],
                "SubagentStop": [{
                    "matcher": "reviewer",
                    "hooks": [{"type": "command", "command": format!("echo stop > '{}'", stop_marker.display())}]
                }]
            }
        });
        std::fs::write(
            plugin_dir.join("hooks/hooks.json"),
            serde_json::to_string_pretty(&hooks_json).unwrap(),
        )
        .unwrap();

        let mut schema = default_same_model();
        schema.workers = vec![WorkerSlot {
            id: "custom-slot".into(),
            inherit_parent: true,
            agent_def: Some("reviewer".into()),
            ..Default::default()
        }];

        let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                trusted_project: true,
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "custom-slot", "prompt": "review"}),
        )
        .unwrap();
        assert!(start_marker.is_file(), "SubagentStart should match agent_def");
        assert!(stop_marker.is_file(), "SubagentStop should match agent_def");

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interview_request_validation_and_normalization() {
        // Invalid payloads
        assert!(parse_interview_request(&json!({})).is_err());
        assert!(parse_interview_request(&json!({"questions": []})).is_err());
        let too_many: Vec<Value> = (0..17)
            .map(|i| json!({"prompt": format!("q{i}")}))
            .collect();
        assert!(parse_interview_request(&json!({"questions": too_many})).is_err());
        assert!(parse_interview_request(&json!({"questions": [{"prompt": "   "}]})).is_err());
        assert!(parse_interview_request(&json!({
            "questions": [
                {"id": "dup", "prompt": "A"},
                {"id": "dup", "prompt": "B"}
            ]
        }))
        .is_err());
        assert!(parse_interview_request(&json!({
            "questions": [{"prompt": "Pick", "kind": "single_choice", "options": []}]
        }))
        .is_err());
        assert!(parse_interview_request(&json!({
            "questions": [{"prompt": "Pick", "kind": "bogus"}]
        }))
        .is_err());
        assert!(parse_interview_request(&json!({
            "questions": [{"prompt": "Pick"}],
            "timeout_ms": -5
        }))
        .is_err());

        // Normalization of aliases, options, allow_other, timeout_ms
        let req = parse_interview_request(&json!({
            "title": "  Clarify  ",
            "timeout_ms": 200,
            "questions": [
                {
                    "question": "Which modules?",
                    "multi_select": true,
                    "options": ["auth", {"label": "Billing", "value": "billing", "description": "Stripe"}]
                },
                {
                    "prompt": "Why?",
                    "kind": "free_text"
                }
            ]
        }))
        .unwrap();
        assert_eq!(req.title, "Clarify");
        assert_eq!(req.timeout_ms, Some(1000));
        assert_eq!(req.questions[0].id, "q1");
        assert_eq!(req.questions[0].kind, QuestionKind::MultiChoice);
        assert!(req.questions[0].allow_other);
        assert_eq!(req.questions[0].options[0].label, "auth");
        assert_eq!(req.questions[0].options[1].value.as_deref(), Some("billing"));
        assert_eq!(req.questions[1].id, "q2");
        assert_eq!(req.questions[1].kind, QuestionKind::Text);
        assert!(!req.questions[1].allow_other);

        let no_timeout = parse_interview_request(&json!({
            "timeout_ms": 0,
            "questions": [{"prompt": "Wait forever?"}]
        }))
        .unwrap();
        assert_eq!(no_timeout.timeout_ms, Some(0));
    }

    #[test]
    fn ask_user_interview_rpc_caller_attribution_and_shutdown_unblock() {
        let dir = temp_dir("interview-rpc");
        let pctx = ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        };

        // 1. Without interview_handler -> clear error
        {
            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
            let err = orch
                .dispatch_rpc(
                    "ask_user_interview",
                    &json!({"questions": [{"prompt": "Ready?"}]}),
                )
                .unwrap_err();
            assert!(err.contains("not available"));
            orch.shutdown();
        }

        // 2. With mock handler -> caller attribution, answers, cancel/timeout summary clearing
        {
            let calls: Arc<Mutex<Vec<(String, InterviewRequest)>>> =
                Arc::new(Mutex::new(Vec::new()));
            let calls_ref = Arc::clone(&calls);
            let mode = Arc::new(Mutex::new("answer"));
            let mode_ref = Arc::clone(&mode);

            let handler: InterviewHandler = Arc::new(move |caller, req| {
                calls_ref
                    .lock()
                    .unwrap()
                    .push((caller.to_string(), req.clone()));
                let cur_mode = *mode_ref.lock().unwrap();
                match cur_mode {
                    "cancel" => Ok(InterviewResponse {
                        cancelled: true,
                        summary: "should be cleared".to_string(),
                        ..Default::default()
                    }),
                    "timeout" => Ok(InterviewResponse {
                        timed_out: true,
                        summary: "should be cleared".to_string(),
                        ..Default::default()
                    }),
                    _ => {
                        let mut answers = BTreeMap::new();
                        answers.insert(
                            req.questions[0].id.clone(),
                            InterviewAnswer {
                                selected: vec!["Yes".to_string()],
                                text: String::new(),
                                value: json!("Yes"),
                            },
                        );
                        Ok(InterviewResponse {
                            cancelled: false,
                            timed_out: false,
                            answers,
                            summary: String::new(),
                        })
                    }
                }
            });

            let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (emit, _) = noop_emit();
            let sock = dir.join("interview.sock");
            let orch = Orchestrator::start_with_options(OrchestratorOptions {
                tab_id: 9,
                schema_slug: "test".into(),
                schema: default_same_model(),
                parent_ctx: pctx.clone(),
                parent_emit: emit,
                spawner: Some(spawner),
                sock_path_override: Some(sock.clone()),
                worktree_base_override: Some(dir.join("wt")),
                interview_handler: Some(handler),
                ..Default::default()
            })
            .unwrap();

            let spawned = orch
                .dispatch_rpc(
                    "spawn_subagent",
                    &json!({"prompt": "ask", "label": "Spec Interviewer"}),
                )
                .unwrap();
            assert_eq!(spawned["status"], "running");

            // Main session caller
            let r_main = orch
                .dispatch_rpc(
                    "ask_user_interview",
                    &json!({"questions": [{"id": "go", "prompt": "Proceed?", "options": ["Yes", "No"]}]}),
                )
                .unwrap();
            assert_eq!(r_main["cancelled"], false);
            assert_eq!(r_main["answers"]["go"]["value"], "Yes");
            assert!(r_main["summary"]
                .as_str()
                .unwrap()
                .contains("Q: Proceed?\nA: Yes"));

            // Subagent caller attribution
            as_child(
                &orch,
                &starts,
                0,
                "ask_user_interview",
                json!({"questions": [{"prompt": "Proceed?", "options": ["Yes", "No"]}]}),
            )
            .unwrap();

            {
                let recorded = calls.lock().unwrap();
                assert_eq!(recorded[0].0, "Main session");
                assert_eq!(recorded[1].0, "Spec Interviewer");
            }

            // Cancel & timeout clear summary
            *mode.lock().unwrap() = "cancel";
            let r_cancel = orch
                .dispatch_rpc(
                    "ask_user_interview",
                    &json!({"questions": [{"prompt": "Cancel?"}]}),
                )
                .unwrap();
            assert_eq!(r_cancel["cancelled"], true);
            assert_eq!(r_cancel["summary"], "");

            *mode.lock().unwrap() = "timeout";
            let r_to = orch
                .dispatch_rpc(
                    "ask_user_interview",
                    &json!({"questions": [{"prompt": "Timeout?"}]}),
                )
                .unwrap();
            assert_eq!(r_to["timed_out"], true);
            assert_eq!(r_to["summary"], "");

            orch.shutdown();
        }

        // 3. Shutdown unblocks waiting interview handler via shutdown_signal()
        {
            let sig_holder: Arc<Mutex<Option<Arc<(Mutex<bool>, Condvar)>>>> =
                Arc::new(Mutex::new(None));
            let sig_ref = Arc::clone(&sig_holder);
            let entered = Arc::new((Mutex::new(false), Condvar::new()));
            let entered_ref = Arc::clone(&entered);

            let handler: InterviewHandler = Arc::new(move |_caller, _req| {
                {
                    let (lk, cv) = &*entered_ref;
                    *lk.lock().unwrap() = true;
                    cv.notify_all();
                }
                let sig = loop {
                    if let Some(s) = sig_ref.lock().unwrap().clone() {
                        break s;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                let (lock, cvar) = &*sig;
                let mut stopped = lock.lock().unwrap();
                while !*stopped {
                    stopped = cvar.wait(stopped).unwrap();
                }
                Ok(InterviewResponse {
                    cancelled: true,
                    ..Default::default()
                })
            });

            let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
            let (emit, _) = noop_emit();
            let sock = dir.join("interview-unblock.sock");
            let orch = Arc::new(
                Orchestrator::start_with_options(OrchestratorOptions {
                    tab_id: 10,
                    schema_slug: "test".into(),
                    schema: default_same_model(),
                    parent_ctx: pctx,
                    parent_emit: emit,
                    spawner: Some(spawner),
                    sock_path_override: Some(sock.clone()),
                    worktree_base_override: Some(dir.join("wt")),
                    interview_handler: Some(handler),
                    ..Default::default()
                })
                .unwrap(),
            );
            *sig_holder.lock().unwrap() = Some(orch.shutdown_signal());

            let orch_call = Arc::clone(&orch);
            let jh = std::thread::spawn(move || {
                orch_call.dispatch_rpc(
                    "ask_user_interview",
                    &json!({"questions": [{"prompt": "Wait for shutdown"}]}),
                )
            });

            {
                let (lk, cv) = &*entered;
                let mut g = lk.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
            }

            orch.shutdown();
            let resp = jh.join().unwrap().unwrap();
            assert_eq!(resp["cancelled"], true);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_base_oid_records_and_discard_worktree() {
        let dir = temp_dir("wt-discard");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| -> String {
            let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repo.join("file.txt"), "v1\n").unwrap();
        git(&["add", "file.txt"]);
        git(&["commit", "-m", "init"]);
        let head_oid = git(&["rev-parse", "HEAD"]);

        let mut schema = default_same_model();
        schema.workers[0].worktree_isolation = true;

        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, events) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: repo.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        let spawned = orch
            .dispatch_rpc(
                "spawn_subagent",
                &json!({"prompt": "work", "label": "WT Worker"}),
            )
            .unwrap();
        let sub_id = spawned["id"].as_str().unwrap().to_string();
        let wt_path = PathBuf::from(spawned["worktree_path"].as_str().unwrap());
        assert!(wt_path.is_dir());

        let snaps = orch.subagent_snapshots();
        assert_eq!(snaps[0].base_oid.as_deref(), Some(head_oid.as_str()));

        let records = orch.worktree_records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].subagent_id, sub_id);
        assert_eq!(records[0].label, "WT Worker");
        assert_eq!(records[0].base_oid.as_deref(), Some(head_oid.as_str()));

        orch.discard_worktree(&sub_id).unwrap();
        assert!(!wt_path.exists());
        assert!(orch.worktree_records().is_empty());
        assert!(orch.worktree_paths().is_empty());
        assert_eq!(orch.global_active_count(), 0);
        let snaps_after = orch.subagent_snapshots();
        assert_eq!(snaps_after[0].status, "stopped");
        assert!(snaps_after[0].worktree_path.is_none());
        assert!(snaps_after[0].repo_root.is_none());
        assert!(snaps_after[0].base_oid.is_none());
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "orch_subagent" && e["subagent"]["status"] == "stopped"));

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn budget_exceeded_gate_and_child_cost_usage_forwarding() {
        let dir = temp_dir("budget-gate");
        let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
        let emits_ref = Arc::clone(&emits);

        let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
            emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
            emits_ref.lock().unwrap().push(emit.clone());
            struct CostMock {
                emit: Emit,
            }
            impl Backend for CostMock {
                fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                    (self.emit)(json!({"kind": "state", "state": "running"}));
                    (self.emit)(json!({
                        "kind": "result",
                        "is_error": false,
                        "total_cost_usd": 0.125,
                        "usage": {"input_tokens": 300, "output_tokens": 75}
                    }));
                    Ok(())
                }
                fn respond(&self, _r: &str, _d: &str) -> Result<(), String> {
                    Ok(())
                }
                fn interrupt(&self) -> Result<(), String> {
                    Ok(())
                }
                fn stop(&self) {}
                fn pids(&self) -> Vec<u32> {
                    vec![1]
                }
            }
            Ok(Arc::new(CostMock { emit }))
        });

        let (orch, events) = start_test_orch(
            &dir,
            default_same_model(),
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );

        assert!(!orch.is_budget_exceeded());
        let spawned = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "run once"}))
            .unwrap();
        let sub_id = spawned["id"].as_str().unwrap().to_string();

        // Check forwarded cost and usage on orch_event
        {
            let evs = events.lock().unwrap();
            let res_ev = evs
                .iter()
                .find(|e| e["kind"] == "orch_event" && e["event"]["kind"] == "result")
                .expect("expected forwarded result orch_event");
            assert_eq!(res_ev["cost"], 0.125);
            assert_eq!(res_ev["event"]["cost"], 0.125);
            assert_eq!(res_ev["usage"]["input_tokens"], 300);
            assert_eq!(res_ev["event"]["usage"]["output_tokens"], 75);
        }

        // Trip budget gate -> blocks both spawn_subagent and message_subagent
        orch.set_budget_exceeded(true);
        assert!(orch.is_budget_exceeded());
        let spawn_err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "blocked"}))
            .unwrap_err();
        assert!(spawn_err.contains("budget cap exceeded"));
        let msg_err = orch.message_subagent(&sub_id, "blocked").unwrap_err();
        assert!(msg_err.contains("budget cap exceeded"));

        // Clear budget gate -> messaging resumes cleanly
        orch.set_budget_exceeded(false);
        assert!(!orch.is_budget_exceeded());
        orch.message_subagent(&sub_id, "resumed").unwrap();

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
