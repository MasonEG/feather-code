//! One tab owns a backend. Only the GUI thread mutates the tab; reader threads post events.
use crate::backends::{self, Attachment, Backend, Emit, StartOpts};
use crate::checkpoint::{CheckpointStorage, TurnCheckpoint, UsageSnapshot};
use crate::inspector::AgentAttribution;
use crate::orchestrator::{Orchestrator, ParentContext};
use crate::orchestrator_schema::{MultiAgentSchema, DEFAULT_SCHEMA_SLUG};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static ARCHIVE_SESSION_SEQ: AtomicU64 = AtomicU64::new(0);
static TURN_COMPLETED_SEQ: AtomicU64 = AtomicU64::new(0);

fn default_schema_slug() -> String {
    DEFAULT_SCHEMA_SLUG.to_string()
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn next_archive_session_key() -> String {
    let seq = ARCHIVE_SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("sess-{}-{seq}", std::process::id())
}

fn next_completed_seq() -> u64 {
    TURN_COMPLETED_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

fn sanitize_archive_segment(s: &str, fallback: &str) -> String {
    let clean: String = s
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let clean = clean.trim_matches('.');
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean.to_string()
    }
}

/// Returns `true` if `path` points inside a Claude Code `.claude/projects` directory.
pub fn is_claude_transcript_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let comps: Vec<_> = Path::new(trimmed)
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect();
    comps
        .windows(2)
        .any(|w| w[0] == ".claude" && w[1] == "projects")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingMainPermission {
    pub request_id: String,
    pub tool: String,
    pub reason: String,
    pub input: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub backend: String,
    pub model: String,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub is_error: bool,
    pub completed_seq: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default)]
    pub warn_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub warn_tokens: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub warned: bool,
    #[serde(default)]
    pub exceeded: bool,
    #[serde(default)]
    pub override_granted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetStatus {
    Ok,
    Warn(String),
    Exceeded(String),
}

impl BudgetConfig {
    pub fn evaluate(&self, cost_usd: f64, billed_tokens: u64) -> BudgetStatus {
        if let Some(max_c) = self.max_cost_usd.filter(|v| v.is_finite() && *v > 0.0) {
            if cost_usd >= max_c {
                return BudgetStatus::Exceeded(format!(
                    "Cost budget cap reached (${cost_usd:.4} / ${max_c:.4}). Raise or clear cap in Inspector → Status to continue."
                ));
            }
        }
        if let Some(max_t) = self.max_tokens.filter(|v| *v > 0) {
            if billed_tokens >= max_t {
                return BudgetStatus::Exceeded(format!(
                    "Token budget cap reached ({billed_tokens} / {max_t} billed tokens). Raise or clear cap in Inspector → Status to continue."
                ));
            }
        }
        if let Some(warn_c) = self.warn_cost_usd.filter(|v| v.is_finite() && *v > 0.0) {
            if cost_usd >= warn_c {
                return BudgetStatus::Warn(format!(
                    "Cost budget warning: ${cost_usd:.4} / ${warn_c:.4}"
                ));
            }
        }
        if let Some(warn_t) = self.warn_tokens.filter(|v| *v > 0) {
            if billed_tokens >= warn_t {
                return BudgetStatus::Warn(format!(
                    "Token budget warning: {billed_tokens} / {warn_t} billed tokens"
                ));
            }
        }
        BudgetStatus::Ok
    }
}

/// Resolve effective budget limits: `session_budget > active schema > global cfg defaults`.
pub fn effective_budget(
    session_budget: &BudgetConfig,
    schema: Option<&MultiAgentSchema>,
    cfg: &Value,
) -> BudgetConfig {
    let warn_cost_usd = session_budget
        .warn_cost_usd
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            schema
                .and_then(|s| s.warn_cost_usd)
                .filter(|v| v.is_finite() && *v > 0.0)
        })
        .or_else(|| cfg["warn_cost_usd"].as_f64().filter(|v| v.is_finite() && *v > 0.0));
    let max_cost_usd = session_budget
        .max_cost_usd
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            schema
                .and_then(|s| s.max_cost_usd)
                .filter(|v| v.is_finite() && *v > 0.0)
        })
        .or_else(|| cfg["max_cost_usd"].as_f64().filter(|v| v.is_finite() && *v > 0.0));
    let warn_tokens = session_budget
        .warn_tokens
        .filter(|v| *v > 0)
        .or_else(|| schema.and_then(|s| s.warn_tokens).filter(|v| *v > 0))
        .or_else(|| cfg["warn_tokens"].as_u64().filter(|v| *v > 0));
    let max_tokens = session_budget
        .max_tokens
        .filter(|v| *v > 0)
        .or_else(|| schema.and_then(|s| s.max_tokens).filter(|v| *v > 0))
        .or_else(|| cfg["max_tokens"].as_u64().filter(|v| *v > 0));

    BudgetConfig {
        warn_cost_usd,
        max_cost_usd,
        warn_tokens,
        max_tokens,
        warned: session_budget.warned,
        exceeded: session_budget.exceeded,
        override_granted: session_budget.override_granted,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionSnap {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub draft: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub resume: String,
    #[serde(default, rename = "historyPath")]
    pub history_path: String,
    #[serde(default)]
    pub selections: Value,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub fork_context: String,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default = "default_schema_slug")]
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_group: Option<String>,
    #[serde(default)]
    pub broadcast: bool,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub usage: UsageTotals,
}

/// What the conversation has used so far, kept across restarts so that a budget cap keeps counting.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageTotals {
    cost_usd: f64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    subagent_cost_usd: f64,
    subagent_input_tokens: u64,
    subagent_output_tokens: u64,
}

/// The last message handed to the backend, in case the backend reports that it never went out.
struct SentTurn {
    text: String,
    files: Vec<Attachment>,
    fork: bool,
    fork_context: String,
}

/// Most text kept of one subagent's transcript, and of its output.
const MAX_TRACE_TEXT: usize = 256 << 10;

/// Drops the oldest part of `text` once it passes the limit; a quarter at a time, so it is not done per token.
fn keep_tail(text: &mut String) {
    const CUT: &str = "[earlier text dropped]\n";
    if text.len() <= MAX_TRACE_TEXT {
        return;
    }
    let mut from = text.len() - MAX_TRACE_TEXT / 4 * 3;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    text.replace_range(..from, CUT);
}

impl NativeSubagentTrace {
    fn trim(&mut self) {
        keep_tail(&mut self.transcript);
        keep_tail(&mut self.output);
    }
}

#[derive(Clone, Debug, Default)]
pub struct NativeSubagentTrace {
    pub id: String,
    pub tool_use_id: String,
    pub task_id: String,
    pub label: String,
    pub subagent_type: String,
    pub status: String,
    pub model: String,
    pub transcript: String,
    pub output: String,
    pub error: Option<String>,
    pub tool_count: usize,
    pub duration_ms: u64,
    pub files_touched: Vec<String>,
    streaming_delta: bool,
}

#[derive(Clone, Debug)]
pub struct BgTask {
    pub id: String,
    pub label: String,
    pub status: String,
    pub tool_use_id: String,
}

#[derive(Clone, Debug)]
struct ArchiveDelta {
    key: String,
    block: String,
    text: String,
    parent: Value,
}

pub struct Session {
    pub backend: String,
    pub cwd: String,
    pub model: String,
    pub effort: String,
    pub acp_effort: Value,
    pub acp_modes: Value,
    pub claude_efforts: Value,
    pub mode: String,
    pub agent: String,
    pub schema: String,
    pub resume: String,
    pub history_path: String,
    pub title: String,
    pub draft: String,
    pub attachments: Vec<Attachment>,
    pub queue: VecDeque<(String, Vec<Attachment>)>,
    pub bg_tasks: Vec<BgTask>,
    pub native_subagents: HashMap<String, NativeSubagentTrace>,
    pub native_subagent_order: Vec<String>,
    pub rate_limits_summary: String,
    pub last_duration_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_cost_usd: f64,
    /// Part of `total_cost_usd` that the current Claude process has reported (it reports a running total).
    process_cost_usd: f64,
    pub subagent_cost_usd: f64,
    pub subagent_input_tokens: u64,
    pub subagent_output_tokens: u64,
    subagent_anon_cost_usd: f64,
    subagent_costs: HashMap<String, f64>,
    pub exited: bool,
    pub attribution: AgentAttribution,
    pub orchestrator: Option<Arc<Orchestrator>>,
    pub running: bool,
    pub live: Option<Arc<dyn Backend>>,
    selections: Value,
    pub fork: bool,
    pub fork_context: String,
    pub checkpoints: Vec<TurnCheckpoint>,
    pub pending_checkpoints: Vec<TurnCheckpoint>,
    pub turn_started_at: Option<Instant>,
    pub last_turn_duration: Option<Duration>,
    pub pending_main_perms: Vec<PendingMainPermission>,
    pub compare_group: Option<String>,
    pub broadcast: bool,
    pub last_turn_summary: Option<TurnSummary>,
    pub budget: BudgetConfig,
    last_sent: Option<SentTurn>,
    /// Whether an ACP agent's replay of the resumed conversation is the only copy to show; None = not checked yet.
    show_replay: Option<bool>,
    last_turn_is_error: bool,
    generation: u64,
    turns_sent: u64,
    plugin_registry: Option<crate::plugins::PluginRegistry>,
    trusted_project: bool,
    tool_names: crate::plugin_bridge::ToolNames,
    /// The generated --mcp-config file of the running backend; it may hold secrets.
    mcp_file: String,
    archive_key: String,
    archive_meta_written: bool,
    archive_delta_buf: Option<ArchiveDelta>,
    local_archive_dir: Option<PathBuf>,
    checkpoint_dir: Option<PathBuf>,
    /// Agents told to stop, and when: they may take a moment to exit.
    stopping: Vec<(u32, Instant)>,
    /// Prompt that the last rewind put into the draft.
    rewound_draft: String,
    /// The files from before the last rewind.
    pub rewind_undo: Option<CheckpointStorage>,
}

fn expand(path: &str) -> String {
    if path == "~" {
        backends::home().to_string_lossy().into_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        backends::home().join(rest).to_string_lossy().into_owned()
    } else {
        path.into()
    }
}

fn format_rate_limits(windows: &Value) -> String {
    fn format_pct(v: &Value) -> Option<String> {
        let num = v.as_f64()?;
        let pct = if num <= 1.0 && num >= 0.0 {
            num * 100.0
        } else {
            num
        };
        Some(format!("{pct:.0}%"))
    }

    match windows {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for item in arr {
                let name = item["label"]
                    .as_str()
                    .or(item["window"].as_str())
                    .or(item["name"].as_str())
                    .or(item["type"].as_str())
                    .or(item["id"].as_str())
                    .unwrap_or("");
                let pct = format_pct(&item["utilization"])
                    .or_else(|| format_pct(&item["usedPercent"]))
                    .or_else(|| format_pct(&item["percent"]));
                let status = item["status"].as_str().unwrap_or("");
                let piece = match (name.is_empty(), pct, status.is_empty()) {
                    (false, Some(p), _) => format!("{name}: {p}"),
                    (false, None, false) => format!("{name}: {status}"),
                    (true, Some(p), _) => p,
                    (_, None, false) => status.to_string(),
                    _ => continue,
                };
                parts.push(piece);
            }
            parts.join(" · ")
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut parts = Vec::new();
            for k in keys {
                let v = &map[k];
                if let Some(p) = format_pct(&v["utilization"])
                    .or_else(|| format_pct(&v["usedPercent"]))
                    .or_else(|| format_pct(&v["percent"]))
                    .or_else(|| format_pct(v))
                {
                    parts.push(format!("{k}: {p}"));
                } else if let Some(s) = v["status"].as_str().or(v.as_str()) {
                    if !s.is_empty() {
                        parts.push(format!("{k}: {s}"));
                    }
                }
            }
            parts.join(" · ")
        }
        _ => String::new(),
    }
}

impl Session {
    fn record_native_subagent(&mut self, trace: NativeSubagentTrace) {
        let key = trace.tool_use_id.clone();
        if key.is_empty() {
            return;
        }
        if !self.native_subagents.contains_key(&key) {
            self.native_subagent_order.push(key.clone());
        }
        self.native_subagents.insert(key, trace);
    }

    pub fn native_subagent_list(&self) -> Vec<&NativeSubagentTrace> {
        self.native_subagent_order
            .iter()
            .filter_map(|k| self.native_subagents.get(k))
            .collect()
    }

    pub fn find_native_subagent(&self, id: &str) -> Option<&NativeSubagentTrace> {
        self.native_subagents
            .get(id)
            .or_else(|| self.native_subagents.values().find(|t| t.task_id == id || t.id == id))
    }

    /// Stops all subagents and returns the worktrees that had to be kept.
    pub fn shutdown_orchestrator(&mut self) -> Vec<crate::worktrees::Record> {
        let Some(orch) = self.orchestrator.take() else {
            return Vec::new();
        };
        orch.shutdown();
        orch.cleanup_worktrees()
    }

    /// Backends in use here that report no USD cost, so a USD cap cannot stop them.
    pub fn unpriced_backends(&self) -> Vec<String> {
        let mut out = vec![self.backend.clone()];
        if let Some(orch) = &self.orchestrator {
            out.extend(orch.subagent_snapshots().into_iter().map(|s| s.backend));
        }
        out.retain(|b| !crate::orchestrator::reports_cost(b));
        out.sort();
        out.dedup();
        out
    }
    pub fn new(cfg: &Value) -> Self {
        Self::restore(&Value::Null, cfg)
    }

    pub fn restore(s: &Value, cfg: &Value) -> Self {
        let backend = s["backend"]
            .as_str()
            .or(cfg["backend"].as_str())
            .unwrap_or("claude");
        let cwd = s["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(cfg["cwd"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("~");
        let schema = s
            .get("schema")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(DEFAULT_SCHEMA_SLUG)
            .to_string();
        let fork_context = s["fork_context"].as_str().unwrap_or_default().to_string();
        let compare_group = s
            .get("compare_group")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from);
        let broadcast = s["broadcast"] == true;
        let budget: BudgetConfig = s
            .get("budget")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        // A fork starts its own count.
        let usage: UsageTotals = s
            .get("usage")
            .filter(|_| s["fork"] != true)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        #[cfg(not(test))]
        let local_archive_dir = Some(crate::history::local_archive_dir());
        #[cfg(test)]
        let local_archive_dir = None;

        let mut tab = Self {
            cwd: expand(cwd),
            title: s["title"].as_str().unwrap_or_default().into(),
            draft: s["draft"].as_str().unwrap_or_default().into(),
            history_path: s["historyPath"]
                .as_str()
                .or(s["path"].as_str())
                .unwrap_or_default()
                .into(),
            agent: s["agent"].as_str().unwrap_or_default().into(),
            schema,
            selections: s["selections"]
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into(),
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            acp_effort: Value::Null,
            acp_modes: Value::Null,
            claude_efforts: Value::Null,
            mode: String::new(),
            resume: String::new(),
            attachments: Vec::new(),
            queue: VecDeque::new(),
            bg_tasks: Vec::new(),
            native_subagents: HashMap::new(),
            native_subagent_order: Vec::new(),
            rate_limits_summary: String::new(),
            last_duration_ms: 0,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            total_cost_usd: usage.cost_usd,
            process_cost_usd: 0.0,
            subagent_cost_usd: usage.subagent_cost_usd,
            subagent_input_tokens: usage.subagent_input_tokens,
            subagent_output_tokens: usage.subagent_output_tokens,
            // Not under their ids: a new orchestrator numbers its subagents from the start again.
            subagent_anon_cost_usd: usage.subagent_cost_usd,
            subagent_costs: HashMap::new(),
            exited: false,
            attribution: AgentAttribution::new(),
            orchestrator: None,
            live: None,
            running: false,
            fork: false,
            fork_context,
            checkpoints: Vec::new(),
            pending_checkpoints: Vec::new(),
            turn_started_at: None,
            last_turn_duration: None,
            pending_main_perms: Vec::new(),
            compare_group,
            broadcast,
            last_turn_summary: None,
            budget,
            last_sent: None,
            show_replay: None,
            last_turn_is_error: false,
            generation: 0,
            turns_sent: 0,
            plugin_registry: None,
            trusted_project: false,
            tool_names: Default::default(),
            mcp_file: String::new(),
            archive_key: String::new(),
            archive_meta_written: false,
            archive_delta_buf: None,
            local_archive_dir,
            checkpoint_dir: None,
            stopping: Vec::new(),
            rewound_draft: String::new(),
            rewind_undo: None,
        };
        tab.select(backend, s, cfg);
        // A few older snapshots kept the Claude transcript ID after switching CLIs.
        // Only clear `resume` when `history_path` is a Claude `.claude/projects` path,
        // preserving resume IDs for local archive and Codex/Gemini/Antigravity/ACP transcripts.
        if backend != "claude" && is_claude_transcript_path(&tab.history_path) {
            let transcript_id = Path::new(&tab.history_path)
                .file_stem()
                .and_then(|x| x.to_str());
            if transcript_id == Some(tab.resume.as_str()) {
                tab.resume.clear();
                if backend == "codex" && tab.model == "gpt-5.2-codex" {
                    let models = backends::codex::models();
                    if !models.is_empty() && !models.contains(&tab.model) {
                        tab.model = cfg["codex_model"].as_str().unwrap_or_default().into();
                    }
                }
            }
            let source = s["sourceId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .or(transcript_id);
            if let Some(id) = source.filter(|_| tab.selections["claude"]["resume"].is_null()) {
                tab.selections["claude"]["resume"] = json!(id);
            }
        } else if backend != "claude" {
            if let Some(id) = s["sourceId"]
                .as_str()
                .filter(|v| !v.is_empty() && tab.selections["claude"]["resume"].is_null())
            {
                tab.selections["claude"]["resume"] = json!(id);
            }
        }
        tab.archive_key = if !tab.resume.trim().is_empty() {
            tab.resume.trim().to_string()
        } else {
            next_archive_session_key()
        };
        if let Some(attachments) = s.get("attachments") {
            tab.attachments = serde_json::from_value(attachments.clone()).unwrap_or_default();
        }
        tab
    }

    fn select(&mut self, backend: &str, saved: &Value, cfg: &Value) {
        self.backend = backend.into();
        let mode = match backend {
            "codex" => cfg["sandbox"].as_str().unwrap_or("workspace-write"),
            "claude" => cfg["permission_mode"].as_str().unwrap_or("default"),
            "gemini" => cfg["gemini_mode"].as_str().unwrap_or("auto_edit"),
            "antigravity" => cfg["antigravity_mode"].as_str().unwrap_or("default"),
            _ => "default",
        };
        self.mode = saved["mode"].as_str().unwrap_or(mode).into();
        self.model = saved["model"]
            .as_str()
            .or(cfg[format!("{backend}_model")].as_str())
            .unwrap_or_default()
            .into();
        self.effort = saved["effort"].as_str().unwrap_or_default().into();
        self.resume = saved["resume"]
            .as_str()
            .or(saved["native_id"].as_str())
            .unwrap_or_default()
            .into();
        self.fork = saved["fork"] == true;
        self.show_replay = None;
    }

    pub fn switch_backend(&mut self, backend: &str, cfg: &Value) {
        if self.backend == backend {
            return;
        }
        self.stop();
        self.selections[&self.backend] = json!({
            "resume": self.resume, "model": self.model, "effort": self.effort, "mode": self.mode, "fork": self.fork
        });
        self.select(backend, &self.selections[backend].clone(), cfg);
    }

    pub fn to_snap(&self) -> SessionSnap {
        let draft = self
            .queue
            .iter()
            .map(|(s, _)| s.as_str())
            .chain([self.draft.as_str()])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let attachments: Vec<_> = self
            .queue
            .iter()
            .flat_map(|(_, a)| a)
            .chain(&self.attachments)
            .map(|a| json!({"path":a.path, "mime":a.mime, "name":a.name}))
            .collect();
        let schema = if self.schema.trim().is_empty() {
            DEFAULT_SCHEMA_SLUG.to_string()
        } else {
            self.schema.clone()
        };
        SessionSnap {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            title: self.title.clone(),
            draft,
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: self.mode.clone(),
            agent: self.agent.clone(),
            resume: self.resume.clone(),
            history_path: self.history_path.clone(),
            selections: self.selections.clone(),
            fork: self.fork,
            fork_context: self.fork_context.clone(),
            attachments,
            schema,
            compare_group: self.compare_group.clone(),
            broadcast: self.broadcast,
            budget: self.budget.clone(),
            usage: UsageTotals {
                cost_usd: self.total_cost_usd,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cache_read_tokens: self.cache_read_tokens,
                cache_write_tokens: self.cache_write_tokens,
                subagent_cost_usd: self.subagent_cost_usd,
                subagent_input_tokens: self.subagent_input_tokens,
                subagent_output_tokens: self.subagent_output_tokens,
            },
        }
    }

    // Unsent turns become drafts on restart. Never auto-submit a saved message.
    pub fn snapshot(&self) -> Value {
        serde_json::to_value(self.to_snap()).unwrap_or_else(|_| json!({}))
    }

    pub fn set_model(&mut self, value: &str) -> Result<(), String> {
        let model = value.trim();
        if model != self.model {
            if let Some(b) = &self.live {
                b.set_option(
                    "model",
                    if model.is_empty() && self.backend == "claude" {
                        "default"
                    } else {
                        model
                    },
                )?;
            }
            self.model = model.into();
        }
        Ok(())
    }

    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        if let Some(b) = &self.live {
            if !value.is_empty() || !matches!(self.backend.as_str(), "acp" | "antigravity") {
                b.set_option("effort", value)?;
            }
        }
        self.effort = value.into();
        if let Some(obj) = self.acp_effort.as_object_mut() {
            obj.insert("current".into(), json!(value));
        }
        Ok(())
    }

    pub fn set_mode(&mut self, value: &str) -> Result<(), String> {
        if value != self.mode {
            if let Some(b) = &self.live {
                b.set_option(
                    if matches!(self.backend.as_str(), "acp" | "antigravity") {
                        "mode"
                    } else {
                        "permission_mode"
                    },
                    value,
                )?;
            }
            self.mode = value.into();
            if let Some(obj) = self.acp_modes.as_object_mut() {
                obj.insert("current".into(), json!(value));
            }
        }
        Ok(())
    }

    fn start(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        let folder = expand(if self.cwd.trim().is_empty() {
            "~"
        } else {
            self.cwd.trim()
        });
        self.cwd = Path::new(&folder)
            .canonicalize()
            .map_err(|e| format!("{folder}: {e}"))?
            .to_string_lossy()
            .into();
        if !Path::new(&self.cwd).is_dir() {
            return Err(format!("Not a folder: {}", self.cwd));
        }
        let path_key = match self.backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "antigravity" => "agy_path",
            "gemini" => "gemini_path",
            "acp" => "acp_command",
            other => return Err(format!("Unknown backend: {other}")),
        };
        let args = cfg[format!("{}_args", self.backend)]
            .as_str()
            .unwrap_or_default();
        let mut opts = StartOpts {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            resume: self.resume.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            program: expand(cfg[path_key].as_str().unwrap_or_default()),
            extra_args: shell_words::split(args)
                .map_err(|e| format!("Invalid extra arguments: {e}"))?,
            ..Default::default()
        };
        // A stopped child may still be draining stdout when its replacement starts.
        let generation = self.generation;
        let notes = emit.clone();
        let post: Emit = Arc::new(move |mut event| {
            event["generation"] = json!(generation);
            emit(event);
        });
        let registry = crate::plugins::PluginRegistry::discover(&self.cwd, cfg);
        let trusted = crate::plugins::is_project_trusted(cfg, &self.cwd);
        match self.backend.as_str() {
            "claude" => {
                opts.permission_mode = self.mode.clone();
                opts.agent = self.agent.clone();
                if self.fork && !self.resume.is_empty() {
                    opts.extra_args.push("--fork-session".into());
                }
            }
            "codex" => {
                opts.sandbox = self.mode.clone();
            }
            _ => {
                opts.permission_mode = self.mode.clone();
            }
        }
        let config_dir = crate::config_dir();
        let warnings = crate::plugin_bridge::prepare_start_opts(
            &self.backend,
            &mut opts,
            &registry,
            cfg,
            &config_dir,
        )?;
        self.mcp_file = opts.mcp_config.clone();
        for w in warnings {
            notes(json!({"kind": "note", "text": w, "generation": generation}));
        }
        if let Some(orch) = &self.orchestrator {
            orch.update_parent_context(ParentContext {
                backend: self.backend.clone(),
                model: self.model.clone(),
                effort: self.effort.clone(),
                mode: self.mode.clone(),
                cwd: self.cwd.clone(),
                trusted_project: trusted,
                cfg: cfg.clone(),
                config_dir: config_dir.clone(),
            });
            let orch_ctx = orch.orchestrator_context();
            let extra_servers = crate::mcp::merged_servers_for_session(&registry, cfg);
            let tab_key = orch.main_config_key();
            crate::plugin_bridge::inject_orchestrator_opts(
                &self.backend,
                &mut opts,
                &orch_ctx,
                &tab_key,
                &extra_servers,
                &config_dir,
            )?;
            self.mcp_file = opts.mcp_config.clone();
        }
        opts.show_replay = self.needs_agent_replay();
        self.process_cost_usd = 0.0;
        let live: Arc<dyn Backend> = match self.backend.as_str() {
            "claude" => Arc::new(backends::claude::Claude::start(&opts, post)?),
            "codex" => Arc::new(backends::codex::Codex::start(&opts, post)?),
            "gemini" => Arc::new(backends::gemini::Gemini::start(&opts, post)?),
            _ => Arc::new(backends::acp::Acp::start(&opts, post)?),
        };
        crate::plugin_bridge::fire_session_start(&registry, &self.backend, &self.cwd, trusted);
        self.plugin_registry = Some(registry);
        self.trusted_project = trusted;
        self.turns_sent = 0;
        self.live = Some(live);
        Ok(())
    }

    /// Looked up once, before this run writes its own archive of the conversation, which would then be found.
    fn needs_agent_replay(&mut self) -> bool {
        if self.resume.is_empty() || !matches!(self.backend.as_str(), "acp" | "antigravity") {
            return false;
        }
        let (path, backend, resume) = (&self.history_path, &self.backend, &self.resume);
        *self.show_replay.get_or_insert_with(|| {
            path.is_empty()
                && (cfg!(test) || crate::history::find_for_backend(backend, resume).is_none())
        })
    }

    /// Adds a `result` event's cost. Claude reports the running total of its process; the others start a process
    /// per turn, so theirs is the cost of that turn.
    fn add_cost(&mut self, cost: f64) {
        if !cost.is_finite() || cost <= 0.0 {
            return;
        }
        if self.backend != "claude" {
            self.total_cost_usd += cost;
            return;
        }
        // Less than before means its count started again.
        let counted = if cost < self.process_cost_usd { 0.0 } else { self.process_cost_usd };
        self.total_cost_usd += cost - counted;
        self.process_cost_usd = cost;
    }

    /// The backend never delivered the last message: put it back in the draft, as if it had not been sent.
    fn take_back_last_sent(&mut self) {
        let Some(turn) = self.last_sent.take() else {
            return;
        };
        self.turns_sent = self.turns_sent.saturating_sub(1);
        self.fork = turn.fork;
        self.fork_context = turn.fork_context;
        self.queue.push_front((turn.text, turn.files));
        self.unqueue();
    }

    pub fn set_local_archive_dir(&mut self, dir: Option<PathBuf>) {
        self.local_archive_dir = dir;
        self.archive_meta_written = false;
    }

    pub fn reset_archive_key_for_fork(&mut self) {
        self.archive_key.clear();
        self.archive_meta_written = false;
    }

    fn ensure_archive_key(&mut self) {
        if self.archive_key.trim().is_empty() {
            let seq = ARCHIVE_SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            let prefix = if self.fork { "fork" } else { "sess" };
            let backend = sanitize_archive_segment(&self.backend, "session");
            self.archive_key = format!("{prefix}-{backend}-{}-{seq}", std::process::id());
        }
    }

    pub fn set_checkpoint_dir(&mut self, dir: Option<PathBuf>) {
        self.checkpoint_dir = dir;
    }

    pub fn archive_path(&self) -> Option<PathBuf> {
        let base = self.local_archive_dir.as_ref()?;
        if self.archive_key.trim().is_empty() {
            return None;
        }
        let backend = sanitize_archive_segment(&self.backend, "unknown");
        let key = sanitize_archive_segment(&self.archive_key, "session");
        Some(base.join(backend).join(format!("{key}.jsonl")))
    }

    fn append_archive_record(&self, record: &Value) {
        let Some(target) = self.archive_path() else {
            return;
        };
        let _ = crate::history::append_local_record(&target, record);
    }

    fn write_archive_meta(&mut self) {
        if self.local_archive_dir.is_none() {
            return;
        }
        self.ensure_archive_key();
        let native_id = if self.resume.trim().is_empty() || self.fork {
            self.archive_key.as_str()
        } else {
            self.resume.trim()
        };
        let meta = json!({
            "type": "meta",
            "backend": self.backend,
            "native_id": native_id,
            "cwd": self.cwd,
            "title": self.title,
            "model": self.model,
            "updated_at": unix_now_secs(),
        });
        self.append_archive_record(&meta);
        self.archive_meta_written = true;
    }

    fn flush_archive_deltas(&mut self) {
        let Some(buf) = self.archive_delta_buf.take() else {
            return;
        };
        if buf.text.is_empty() || self.local_archive_dir.is_none() {
            return;
        }
        if !self.archive_meta_written {
            self.write_archive_meta();
        }
        let mut rec = json!({
            "kind": "block",
            "key": buf.key,
            "block": buf.block,
            "text": buf.text,
        });
        if !buf.parent.is_null() {
            rec["parent"] = buf.parent;
        }
        self.append_archive_record(&rec);
    }

    fn archive_event(&mut self, ev: &Value) {
        if self.local_archive_dir.is_none() {
            return;
        }
        let kind = ev["kind"].as_str().unwrap_or("");
        if kind == "delta" {
            let key = ev["key"].as_str().unwrap_or("stream").to_string();
            let block = ev["block"].as_str().unwrap_or("text").to_string();
            let text = ev["text"].as_str().unwrap_or("");
            let parent = ev.get("parent").cloned().unwrap_or(Value::Null);
            if text.is_empty() {
                return;
            }
            if let Some(buf) = self.archive_delta_buf.as_mut() {
                if buf.key == key && buf.block == block && buf.parent == parent {
                    buf.text.push_str(text);
                    return;
                }
            }
            self.flush_archive_deltas();
            self.archive_delta_buf = Some(ArchiveDelta {
                key,
                block,
                text: text.to_string(),
                parent,
            });
            return;
        }

        if matches!(
            kind,
            "user" | "block" | "tool" | "tool_result" | "plan" | "result" | "error" | "note"
        ) {
            self.flush_archive_deltas();
            if !self.archive_meta_written {
                self.write_archive_meta();
            }
            let mut clean = ev.clone();
            if let Some(obj) = clean.as_object_mut() {
                obj.remove("generation");
                obj.remove("archive");
            }
            self.append_archive_record(&clean);
        } else if matches!(kind, "state")
            && matches!(ev["state"].as_str(), Some("idle" | "exited"))
        {
            self.flush_archive_deltas();
        }
    }

    fn next_turn_index(&self) -> usize {
        let max_ckpt = self
            .checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .map(|c| c.turn_index)
            .max()
            .unwrap_or(0);
        max_ckpt.max(self.turns_sent as usize) + 1
    }

    fn capture_checkpoint_storage(&self) -> CheckpointStorage {
        if let Some(base) = &self.checkpoint_dir {
            crate::checkpoint::capture_checkpoint_fs_in(&self.cwd, base)
        } else {
            crate::checkpoint::capture_checkpoint_fs(&self.cwd)
        }
    }

    /// Finalize a staged turn checkpoint with the exact `Transcript::block_count()`
    /// right before the `"user"` event is pushed into the transcript.
    pub fn finalize_checkpoint_blocks(&mut self, turn_index: usize, block_count: usize) -> bool {
        let Some(pos) = self
            .pending_checkpoints
            .iter()
            .position(|c| c.turn_index == turn_index)
        else {
            return false;
        };
        let mut cp = self.pending_checkpoints.remove(pos);
        cp.transcript_blocks = block_count;
        self.checkpoints.push(cp);
        self.checkpoints.sort_by_key(|c| c.turn_index);
        true
    }

    pub fn find_checkpoint(&self, turn_index: usize) -> Option<&TurnCheckpoint> {
        self.checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .find(|c| c.turn_index == turn_index)
    }

    /// Reset session state when rewinding to before `turn_index`.
    /// Stops any live backend, puts the target turn's prompt back into `draft` (before what is written or queued there),
    /// resets `turns_sent = turn_index - 1`, sets `fork_context` (for turns > 1),
    /// clears `resume`/`history_path`, and drops checkpoints `>= turn_index`.
    pub fn rewind_to_checkpoint(
        &mut self,
        turn_index: usize,
        summary_context: String,
    ) -> Option<TurnCheckpoint> {
        let cp = self
            .checkpoints
            .iter()
            .chain(self.pending_checkpoints.iter())
            .find(|c| c.turn_index == turn_index)
            .cloned()?;
        self.stop();
        self.turns_sent = cp.turn_index.saturating_sub(1) as u64;
        let mine = std::mem::take(&mut self.draft);
        self.draft = cp.prompt_text.clone();
        // Keep unsent text, except the untouched prompt of an earlier rewind.
        if !mine.trim().is_empty() && mine != self.rewound_draft && mine != cp.prompt_text {
            self.draft.push_str("\n\n");
            self.draft.push_str(&mine);
        }
        self.rewound_draft = cp.prompt_text.clone();
        self.fork = false;
        self.fork_context = if cp.turn_index > 1 {
            summary_context
        } else {
            String::new()
        };
        self.resume.clear();
        self.history_path.clear();
        self.checkpoints.retain(|c| c.turn_index < turn_index);
        self.pending_checkpoints.clear();
        self.last_turn_summary = None;
        Some(cp)
    }

    pub fn queue_main_permission(&mut self, ev: &Value) {
        let request_id = ev["request_id"].as_str().unwrap_or("").to_string();
        let tool = ev["tool"].as_str().unwrap_or("tool").to_string();
        let reason = ev["reason"].as_str().unwrap_or("").to_string();
        let input = ev["input"].clone();
        if !request_id.is_empty()
            && self
                .pending_main_perms
                .iter()
                .any(|p| p.request_id == request_id)
        {
            return;
        }
        self.pending_main_perms.push(PendingMainPermission {
            request_id,
            tool,
            reason,
            input,
        });
    }

    #[allow(dead_code)]
    pub fn take_main_permission(&mut self, request_id: &str) -> Option<PendingMainPermission> {
        let pos = self
            .pending_main_perms
            .iter()
            .position(|p| p.request_id == request_id)?;
        Some(self.pending_main_perms.remove(pos))
    }

    pub fn resolve_main_permission(
        &mut self,
        request_id: &str,
        decision: &str,
    ) -> Result<(), String> {
        let live = self
            .live
            .clone()
            .ok_or_else(|| "No live agent".to_string())?;
        let idx = self
            .pending_main_perms
            .iter()
            .position(|p| p.request_id == request_id)
            .ok_or_else(|| format!("Unknown permission request: {request_id}"))?;
        live.respond(request_id, decision)?;
        self.pending_main_perms.remove(idx);
        Ok(())
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.total_cost_usd + self.subagent_cost_usd
    }

    pub fn total_billed_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.subagent_input_tokens)
            .saturating_add(self.subagent_output_tokens)
    }

    pub fn record_subagent_usage(
        &mut self,
        cost_usd: f64,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.subagent_anon_cost_usd += cost_usd;
        }
        self.subagent_cost_usd =
            self.subagent_anon_cost_usd + self.subagent_costs.values().sum::<f64>();
        self.subagent_input_tokens = self.subagent_input_tokens.saturating_add(input_tokens);
        self.subagent_output_tokens = self.subagent_output_tokens.saturating_add(output_tokens);
    }

    pub fn record_subagent_usage_for(
        &mut self,
        subagent_id: &str,
        cost_usd: f64,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        let key = subagent_id.trim();
        if key.is_empty() {
            self.record_subagent_usage(cost_usd, input_tokens, output_tokens);
            return;
        }
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.subagent_costs.insert(key.to_string(), cost_usd);
        }
        self.subagent_cost_usd =
            self.subagent_anon_cost_usd + self.subagent_costs.values().sum::<f64>();
        self.subagent_input_tokens = self.subagent_input_tokens.saturating_add(input_tokens);
        self.subagent_output_tokens = self.subagent_output_tokens.saturating_add(output_tokens);
    }

    pub fn effective_budget(&self, cfg: &Value) -> BudgetConfig {
        let schema = self
            .orchestrator
            .as_ref()
            .map(|o| o.schema_snapshot().1);
        effective_budget(&self.budget, schema.as_ref(), cfg)
    }

    pub fn is_budget_exceeded(&self) -> bool {
        self.budget.exceeded && !self.budget.override_granted
    }

    fn sync_orchestrator_budget(&self) {
        if let Some(orch) = &self.orchestrator {
            orch.set_budget_exceeded(self.is_budget_exceeded());
        }
    }

    pub fn evaluate_budget(&mut self, cfg: &Value, emit: &Emit) -> BudgetStatus {
        if self.budget.override_granted {
            self.budget.exceeded = false;
            self.sync_orchestrator_budget();
            return BudgetStatus::Ok;
        }
        let eff = self.effective_budget(cfg);
        let status = eff.evaluate(self.total_cost_usd(), self.total_billed_tokens());
        match &status {
            BudgetStatus::Ok => {
                if self.budget.exceeded {
                    self.budget.exceeded = false;
                    self.sync_orchestrator_budget();
                }
            }
            BudgetStatus::Warn(msg) => {
                if self.budget.exceeded {
                    self.budget.exceeded = false;
                    self.sync_orchestrator_budget();
                }
                if !self.budget.warned {
                    self.budget.warned = true;
                    emit(json!({"kind": "note", "text": msg}));
                }
            }
            BudgetStatus::Exceeded(msg) => {
                let was_exceeded = self.budget.exceeded;
                self.budget.exceeded = true;
                self.sync_orchestrator_budget();
                self.unqueue();
                if !was_exceeded {
                    emit(json!({"kind": "error", "text": msg}));
                }
            }
        }
        status
    }

    pub fn set_budget(
        &mut self,
        warn_cost_usd: Option<f64>,
        max_cost_usd: Option<f64>,
        warn_tokens: Option<u64>,
        max_tokens: Option<u64>,
    ) {
        self.budget.warn_cost_usd = warn_cost_usd.filter(|v| v.is_finite() && *v > 0.0);
        self.budget.max_cost_usd = max_cost_usd.filter(|v| v.is_finite() && *v > 0.0);
        self.budget.warn_tokens = warn_tokens.filter(|v| *v > 0);
        self.budget.max_tokens = max_tokens.filter(|v| *v > 0);
        self.budget.warned = false;
        self.budget.override_granted = false;
        let status = self
            .budget
            .evaluate(self.total_cost_usd(), self.total_billed_tokens());
        self.budget.exceeded = matches!(status, BudgetStatus::Exceeded(_));
        self.sync_orchestrator_budget();
    }

    pub fn clear_budget_cap(&mut self) {
        self.budget.max_cost_usd = None;
        self.budget.max_tokens = None;
        self.budget.exceeded = false;
        self.budget.override_granted = true;
        self.sync_orchestrator_budget();
    }

    #[allow(dead_code)]
    pub fn grant_budget_override(&mut self) {
        self.budget.exceeded = false;
        self.budget.override_granted = true;
        self.sync_orchestrator_budget();
    }

    pub fn send(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if self.draft.trim().is_empty() && self.attachments.is_empty() {
            return Ok(());
        }
        if !self.budget.override_granted {
            let eff = self.effective_budget(cfg);
            match eff.evaluate(self.total_cost_usd(), self.total_billed_tokens()) {
                BudgetStatus::Exceeded(msg) => {
                    self.budget.exceeded = true;
                    self.sync_orchestrator_budget();
                    return Err(msg);
                }
                BudgetStatus::Ok | BudgetStatus::Warn(_) => {
                    if self.budget.exceeded {
                        self.budget.exceeded = false;
                        self.sync_orchestrator_budget();
                    }
                }
            }
        }
        self.queue.push_back((
            std::mem::take(&mut self.draft),
            std::mem::take(&mut self.attachments),
        ));
        if self.running {
            return Ok(());
        }
        self.dispatch(cfg, emit)
    }

    /// Brings a running session's hooks, commands and skills up to date after plugins or trust changed.
    pub fn refresh_plugins(&mut self, cfg: &Value) {
        if self.plugin_registry.is_some() {
            let registry = crate::plugins::PluginRegistry::discover(&self.cwd, cfg);
            self.trusted_project = registry.project_trusted;
            self.plugin_registry = Some(registry);
        }
    }

    fn dispatch(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if !self.budget.override_granted {
            let eff = self.effective_budget(cfg);
            match eff.evaluate(self.total_cost_usd(), self.total_billed_tokens()) {
                BudgetStatus::Exceeded(msg) => {
                    self.budget.exceeded = true;
                    self.sync_orchestrator_budget();
                    self.unqueue();
                    return Err(msg);
                }
                BudgetStatus::Ok | BudgetStatus::Warn(_) => {
                    if self.budget.exceeded {
                        self.budget.exceeded = false;
                        self.sync_orchestrator_budget();
                    }
                }
            }
        }
        if self.live.is_none() {
            if let Err(err) = self.start(cfg, emit.clone()) {
                self.stop();
                return Err(err);
            }
        }
        let (text, files) = {
            let front = self.queue.front().unwrap();
            (front.0.clone(), front.1.clone())
        };
        self.refresh_plugins(cfg);
        let trusted = self.trusted_project;
        let is_first_turn = self.turns_sent == 0;
        let prepared = if let Some(reg) = &self.plugin_registry {
            let selected_agent = if self.agent.is_empty() {
                None
            } else {
                reg.find_agent(&self.cwd, &self.agent)
            };
            match crate::plugin_bridge::transform_prompt(
                &self.backend,
                &text,
                is_first_turn,
                reg,
                selected_agent.as_ref(),
                &self.cwd,
                trusted,
            ) {
                Ok(p) => Some(p),
                Err(err) => {
                    self.unqueue();
                    return Err(err);
                }
            }
        } else {
            None
        };
        let mut send_text = prepared
            .as_ref()
            .map(|p| p.text.clone())
            .unwrap_or_else(|| text.clone());
        let inject_fork_ctx = is_first_turn
            && !self.fork_context.trim().is_empty()
            && (self.backend != "claude" || self.resume.is_empty());
        if inject_fork_ctx {
            let ctx = self.fork_context.trim();
            if send_text.trim().is_empty() {
                send_text = ctx.to_string();
            } else {
                send_text = format!("{ctx}\n\n{send_text}");
            }
        }
        if let Some(orch) = &self.orchestrator {
            let orch_ctx = orch.orchestrator_context();
            send_text = crate::plugin_bridge::prepend_orchestrator_instructions(
                &self.backend,
                &send_text,
                is_first_turn,
                &orch_ctx,
            );
        }

        self.ensure_archive_key();

        let next_turn_index = self.next_turn_index();
        let fs_snap = self.capture_checkpoint_storage();

        if let Err(err) = self.live.as_ref().unwrap().send(&send_text, &files) {
            fs_snap.discard();
            self.stop();
            return Err(err);
        }

        self.last_sent = Some(SentTurn {
            text: text.clone(),
            files: files.clone(),
            fork: self.fork,
            fork_context: self.fork_context.clone(),
        });
        if inject_fork_ctx || (is_first_turn && self.backend != "claude") {
            self.fork = false;
            self.fork_context.clear();
        }
        self.turns_sent += 1;
        self.running = true;
        self.turn_started_at = Some(Instant::now());
        self.last_turn_duration = None;
        self.last_turn_summary = None;
        self.last_turn_is_error = false;

        let stats = UsageSnapshot {
            cost_usd: self.total_cost_usd(),
            input_tokens: self.input_tokens.saturating_add(self.subagent_input_tokens),
            output_tokens: self.output_tokens.saturating_add(self.subagent_output_tokens),
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
        };
        let label = {
            let first_line = text.trim().lines().next().unwrap_or("").trim();
            let short: String = first_line.chars().take(48).collect();
            if short.is_empty() {
                format!("Turn {next_turn_index}")
            } else {
                format!("Turn {next_turn_index}: {short}")
            }
        };
        self.pending_checkpoints.push(TurnCheckpoint {
            turn_index: next_turn_index,
            label,
            prompt_text: text.clone(),
            timestamp_secs: unix_now_secs(),
            transcript_blocks: 0,
            backend: self.backend.clone(),
            resume_id: self.resume.clone(),
            stats,
            storage: fs_snap,
        });

        if let Some(p) = prepared {
            if let Some(note) = p.display_note {
                emit(json!({"kind": "note", "text": note}));
            }
            for w in p.hook_warnings {
                emit(json!({"kind": "note", "text": w}));
            }
        }
        if self.title.is_empty() {
            self.title = text
                .trim()
                .lines()
                .next()
                .or_else(|| files.first().map(|a| a.name.as_str()))
                .unwrap_or_default()
                .chars()
                .take(60)
                .collect();
        }
        let (mut message, files) = self.queue.pop_front().unwrap();
        let mut images = Vec::new();
        for file in files {
            if file.mime.starts_with("image/") {
                images.push(json!({"path":file.path,"mime":file.mime}));
                continue;
            }
            if !message.is_empty() {
                message.push('\n');
            }
            message.push_str(&file.path);
        }
        if !self.archive_meta_written {
            self.write_archive_meta();
        }
        let mut archive_user = json!({"kind": "user", "text": message});
        if !images.is_empty() {
            archive_user["images"] = json!(images);
        }
        self.flush_archive_deltas();
        self.append_archive_record(&archive_user);

        emit(json!({
            "kind": "user",
            "text": message,
            "images": images,
            "turn_index": next_turn_index,
        }));
        Ok(())
    }

    pub fn accepts(&self, ev: &Value) -> bool {
        ev["generation"]
            .as_u64()
            .is_none_or(|g| g == self.generation)
    }

    pub fn event(&mut self, ev: &Value, cfg: &Value, emit: Emit) {
        if !self.accepts(ev) || ev["replay"] == true {
            // History an agent replayed because nothing here had it: keep it, so that next time it is here.
            if self.accepts(ev) && ev["archive"] == true {
                self.archive_event(ev);
            }
            return;
        }
        let kind_str = ev["kind"].as_str().unwrap_or("");
        if kind_str != "user" || ev.get("turn_index").is_none() {
            self.archive_event(ev);
        }
        if let Some(reg) = &self.plugin_registry {
            crate::plugin_bridge::on_session_event(
                ev,
                reg,
                &self.backend,
                &self.cwd,
                self.trusted_project,
                &mut self.tool_names,
            );
        }
        match ev["kind"].as_str() {
            Some("init") => {
                if let Some(id) = ev["native_id"].as_str().filter(|s| !s.is_empty()) {
                    self.resume = id.into();
                    self.show_replay = Some(false);
                    if self.fork {
                        self.history_path.clear();
                        self.fork = false;
                    }
                    if !self.archive_meta_written {
                        self.archive_key = id.to_string();
                    }
                    self.write_archive_meta();
                }
                if matches!(self.backend.as_str(), "acp" | "antigravity") {
                    if let Some(mode) = ev["modes"]["currentModeId"].as_str() {
                        self.mode = mode.into();
                    }
                }
            }
            Some("commands") if self.backend == "claude" => {
                self.claude_efforts = ev["efforts"].clone()
            }
            Some("effort") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                self.acp_effort = ev.clone();
                if let Some(cur) = ev["current"].as_str().filter(|s| !s.is_empty()) {
                    self.effort = cur.into();
                }
            }
            Some("modes") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                self.acp_modes = ev.clone();
                if let Some(cur) = ev["current"].as_str().filter(|s| !s.is_empty()) {
                    self.mode = cur.into();
                }
            }
            Some("mode_changed") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                if let Some(cur) = ev["mode"].as_str().filter(|s| !s.is_empty()) {
                    self.mode = cur.into();
                    if let Some(obj) = self.acp_modes.as_object_mut() {
                        obj.insert("current".into(), json!(cur));
                    }
                }
            }
            Some("delta") | Some("block") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                if !parent.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(parent) {
                        let block = ev["block"].as_str().unwrap_or("text");
                        let text = ev["text"].as_str().unwrap_or("");
                        if block == "text" && !text.is_empty() {
                            if ev["kind"].as_str() == Some("delta") {
                                trace.output.push_str(text);
                                if !trace.streaming_delta
                                    && !trace.transcript.is_empty()
                                    && !trace.transcript.ends_with('\n')
                                {
                                    trace.transcript.push('\n');
                                }
                                trace.transcript.push_str(text);
                                trace.streaming_delta = true;
                            } else {
                                trace.streaming_delta = false;
                                if !trace.output.is_empty() && !trace.output.ends_with('\n') {
                                    trace.output.push('\n');
                                }
                                trace.output.push_str(text);
                                if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                                    trace.transcript.push('\n');
                                }
                                trace.transcript.push_str(text);
                            }
                            trace.trim();
                        }
                    }
                }
            }
            Some("tool") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                let raw_name = ev["name"].as_str().unwrap_or("");
                let id = ev["id"].as_str().unwrap_or("");
                let input = &ev["input"];
                if parent.is_empty() {
                    if matches!(raw_name, "Agent" | "Task") && !id.is_empty() {
                        let sub_type = input["subagent_type"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(raw_name);
                        let desc = input["description"]
                            .as_str()
                            .or(input["prompt"].as_str())
                            .unwrap_or("")
                            .trim();
                        let short_desc: String =
                            desc.lines().next().unwrap_or("").chars().take(60).collect();
                        let label = if short_desc.is_empty() {
                            sub_type.to_string()
                        } else {
                            format!("{sub_type}: {short_desc}")
                        };
                        let model = input["model"].as_str().unwrap_or("").trim().to_string();
                        let mut transcript = String::new();
                        if let Some(prompt) =
                            input["prompt"].as_str().filter(|s| !s.trim().is_empty())
                        {
                            transcript.push_str(&format!("[prompt] {}\n", prompt.trim()));
                        }
                        self.record_native_subagent(NativeSubagentTrace {
                            id: id.to_string(),
                            tool_use_id: id.to_string(),
                            task_id: String::new(),
                            label,
                            subagent_type: sub_type.to_string(),
                            status: "running".to_string(),
                            model,
                            transcript,
                            output: String::new(),
                            error: None,
                            tool_count: 0,
                            duration_ms: 0,
                            files_touched: Vec::new(),
                            streaming_delta: false,
                        });
                    } else {
                        self.attribution
                            .record_tool_file_edit("Main", raw_name, input, &self.cwd);
                    }
                } else if let Some(trace) = self.native_subagents.get_mut(parent) {
                    trace.streaming_delta = false;
                    trace.tool_count += 1;
                    if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                        trace.transcript.push('\n');
                    }
                    trace.transcript.push_str(&format!("[tool] {raw_name}\n"));
                    trace.trim();
                    let attr_label = format!("Task:{}", trace.subagent_type);
                    for p in crate::inspector::extract_tool_file_paths(raw_name, input) {
                        if !trace.files_touched.iter().any(|existing| existing == &p) {
                            trace.files_touched.push(p.clone());
                        }
                        self.attribution.record(&attr_label, &p, &self.cwd);
                    }
                }
            }
            Some("tool_result") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                let id = ev["id"].as_str().unwrap_or("");
                let failed = ev["is_error"] == true;
                let content = ev["content"].as_str().unwrap_or("");
                if !parent.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(parent) {
                        trace.streaming_delta = false;
                        let snippet: String =
                            content.lines().next().unwrap_or("").chars().take(120).collect();
                        let prefix = if failed { "[tool error]" } else { "[tool ok]" };
                        if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                            trace.transcript.push('\n');
                        }
                        if snippet.is_empty() {
                            trace.transcript.push_str(&format!("{prefix}\n"));
                        } else {
                            trace.transcript.push_str(&format!("{prefix} {snippet}\n"));
                        }
                        trace.trim();
                    }
                } else if !id.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(id) {
                        if let Some(n) = ev["meta"]["totalToolUseCount"].as_u64() {
                            trace.tool_count = trace.tool_count.max(n as usize);
                        }
                        if let Some(ms) = ev["meta"]["totalDurationMs"].as_u64() {
                            trace.duration_ms = ms;
                        }
                        if let Some(m) = ev["meta"]["resolvedModel"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                        {
                            trace.model = m.to_string();
                        }
                        let async_launched =
                            ev["meta"]["status"].as_str() == Some("async_launched");
                        if !async_launched && trace.status == "running" {
                            trace.status = if failed { "failed" } else { "completed" }.to_string();
                        }
                        if failed {
                            let err_snip: String = content
                                .lines()
                                .next()
                                .unwrap_or("Subagent failed")
                                .chars()
                                .take(200)
                                .collect();
                            trace.error = Some(err_snip);
                        }
                        if !async_launched
                            && !content.trim().is_empty()
                            && trace.output.trim().is_empty()
                        {
                            trace.output = content.to_string();
                            if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                                trace.transcript.push('\n');
                            }
                            trace.transcript.push_str(content);
                            trace.trim();
                        }
                    }
                }
            }
            Some("task") => {
                let id = ev["task_id"].as_str().unwrap_or("");
                let op = ev["op"].as_str().unwrap_or("");
                let tuid = ev["tool_use_id"].as_str().unwrap_or("");
                if !id.is_empty() {
                    let status = match op {
                        "end" => ev["status"].as_str().unwrap_or("completed"),
                        "completed" | "stopped" => op,
                        "update" => ev["patch"]["status"].as_str().unwrap_or("running"),
                        _ => "running",
                    };
                    let label = ev["description"]
                        .as_str()
                        .or(ev["summary"].as_str())
                        .unwrap_or("")
                        .trim();
                    if let Some(t) = self.bg_tasks.iter_mut().find(|t| t.id == id) {
                        t.status = status.into();
                        if !label.is_empty() {
                            t.label = label.chars().take(60).collect();
                        }
                        if !tuid.is_empty() {
                            t.tool_use_id = tuid.into();
                        }
                    } else if ev["ambient"] != true {
                        self.bg_tasks.push(BgTask {
                            id: id.into(),
                            label: if label.is_empty() {
                                id.into()
                            } else {
                                label.chars().take(60).collect()
                            },
                            status: status.into(),
                            tool_use_id: tuid.into(),
                        });
                    }
                }

                // Update matching NativeSubagentTrace (or create when started directly via task event).
                let trace_key = if !tuid.is_empty() {
                    Some(tuid.to_string())
                } else if !id.is_empty() {
                    self.native_subagents
                        .iter()
                        .find(|(_, t)| t.task_id == id || t.id == id)
                        .map(|(k, _)| k.clone())
                } else {
                    None
                };
                if let Some(key) = trace_key {
                    if !self.native_subagents.contains_key(&key)
                        && ev["ambient"] != true
                        && matches!(op, "start" | "started" | "progress" | "")
                    {
                        let sub_type = ev["subagent_type"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Task");
                        let desc = ev["description"]
                            .as_str()
                            .or(ev["summary"].as_str())
                            .unwrap_or("")
                            .trim();
                        let short: String = desc.chars().take(60).collect();
                        let label = if short.is_empty() {
                            sub_type.to_string()
                        } else {
                            format!("{sub_type}: {short}")
                        };
                        self.record_native_subagent(NativeSubagentTrace {
                            id: key.clone(),
                            tool_use_id: key.clone(),
                            task_id: id.to_string(),
                            label,
                            subagent_type: sub_type.to_string(),
                            status: "running".to_string(),
                            model: String::new(),
                            transcript: String::new(),
                            output: String::new(),
                            error: None,
                            tool_count: 0,
                            duration_ms: 0,
                            files_touched: Vec::new(),
                            streaming_delta: false,
                        });
                    }
                    if let Some(trace) = self.native_subagents.get_mut(&key) {
                        if !id.is_empty() {
                            trace.task_id = id.to_string();
                        }
                        if let Some(n) = ev["tools"].as_u64() {
                            trace.tool_count = trace.tool_count.max(n as usize);
                        }
                        if let Some(ms) = ev["ms"].as_u64() {
                            trace.duration_ms = ms;
                        }
                        match op {
                            "start" | "started" => {
                                trace.status = "running".to_string();
                            }
                            "progress" => {
                                trace.status = "running".to_string();
                                if let Some(s) = ev["summary"].as_str().filter(|s| !s.trim().is_empty()) {
                                    let line = format!("[progress] {}", s.trim());
                                    if !trace.transcript.ends_with(&line) {
                                        if !trace.transcript.is_empty()
                                            && !trace.transcript.ends_with('\n')
                                        {
                                            trace.transcript.push('\n');
                                        }
                                        trace.transcript.push_str(&format!("{line}\n"));
                                    }
                                }
                            }
                            "update" => {
                                if let Some(st) = ev["patch"]["status"].as_str() {
                                    trace.status = st.to_string();
                                }
                            }
                            "end" | "completed" | "stopped" => {
                                let st = if op == "end" {
                                    ev["status"].as_str().unwrap_or("completed")
                                } else {
                                    op
                                };
                                trace.status = st.to_string();
                                if let Some(sum) =
                                    ev["summary"].as_str().filter(|s| !s.trim().is_empty())
                                {
                                    if trace.output.trim().is_empty() {
                                        trace.output = sum.to_string();
                                    }
                                    if st == "failed" && trace.error.is_none() {
                                        trace.error = Some(sum.to_string());
                                    }
                                    if !trace.transcript.contains(sum.trim()) {
                                        if !trace.transcript.is_empty()
                                            && !trace.transcript.ends_with('\n')
                                        {
                                            trace.transcript.push('\n');
                                        }
                                        trace.transcript.push_str(sum);
                                    }
                                }
                            }
                            _ => {}
                        }
                        trace.trim();
                    }
                }
            }
            Some("tasks") => {
                if let Some(arr) = ev["tasks"].as_array() {
                    self.bg_tasks = arr
                        .iter()
                        .filter_map(|v| {
                            let id = v["task_id"].as_str().or(v["id"].as_str())?;
                            let status = v["status"].as_str().unwrap_or("running");
                            let label = v["description"]
                                .as_str()
                                .or(v["summary"].as_str())
                                .unwrap_or(id);
                            Some(BgTask {
                                id: id.into(),
                                label: label.chars().take(60).collect(),
                                status: status.into(),
                                tool_use_id: v["tool_use_id"].as_str().unwrap_or("").into(),
                            })
                        })
                        .collect();
                }
            }
            Some("permission_cancelled") => {
                let id = ev["request_id"].as_str().unwrap_or("");
                self.pending_main_perms.retain(|p| p.request_id != id);
            }
            Some("limits") => {
                let formatted = format_rate_limits(&ev["windows"]);
                if !formatted.is_empty() {
                    self.rate_limits_summary = formatted;
                }
            }
            Some("orch_event") => {
                if let Some(sub_ev) = ev.get("event") {
                    match sub_ev["kind"].as_str() {
                        Some("tool") => {
                            let sub_id = ev["subagent_id"].as_str().unwrap_or("");
                            let tool_name = sub_ev["name"].as_str().unwrap_or("");
                            let input = &sub_ev["input"];
                            let (label, sub_cwd) = self
                                .orchestrator
                                .as_ref()
                                .and_then(|o| {
                                    o.subagent_snapshots()
                                        .into_iter()
                                        .find(|s| s.id == sub_id)
                                        .map(|s| {
                                            let lbl = if s.label.trim().is_empty() {
                                                s.id
                                            } else {
                                                s.label
                                            };
                                            (lbl, s.cwd)
                                        })
                                })
                                .unwrap_or_else(|| (sub_id.to_string(), self.cwd.clone()));
                            self.attribution
                                .record_tool_file_edit(&label, tool_name, input, &sub_cwd);
                        }
                        Some("result") => {
                            let sub_id = ev["subagent_id"].as_str().unwrap_or("");
                            let cost = ev["cost"]
                                .as_f64()
                                .or_else(|| sub_ev["cost"].as_f64())
                                .or_else(|| sub_ev["total_cost_usd"].as_f64())
                                .or_else(|| sub_ev["cost_usd"].as_f64())
                                .unwrap_or(0.0);
                            // Gemini runs a process per turn, so each result is that turn's cost alone.
                            let per_turn = self.orchestrator.as_ref().is_some_and(|o| {
                                o.subagent_snapshots().iter().any(|s| s.id == sub_id && s.backend == "gemini")
                            });
                            let cost = if per_turn {
                                cost + self.subagent_costs.get(sub_id).copied().unwrap_or(0.0)
                            } else {
                                cost
                            };
                            let usage = ev
                                .get("usage")
                                .filter(|v| v.is_object())
                                .or_else(|| sub_ev.get("usage").filter(|v| v.is_object()));
                            let in_tok = usage
                                .and_then(|u| u["input_tokens"].as_u64())
                                .unwrap_or(0);
                            let out_tok = usage
                                .and_then(|u| u["output_tokens"].as_u64())
                                .unwrap_or(0);
                            self.record_subagent_usage_for(sub_id, cost, in_tok, out_tok);
                            self.evaluate_budget(cfg, &emit);
                        }
                        _ => {}
                    }
                }
            }
            Some("error") => {
                self.last_turn_is_error = true;
            }
            Some("result") => {
                if let Some(started) = self.turn_started_at.take() {
                    self.last_turn_duration = Some(started.elapsed());
                }
                let result_ms = ev["duration_ms"]
                    .as_u64()
                    .or_else(|| ev["duration_ms"].as_f64().map(|v| v.max(0.0) as u64));
                if let Some(ms) = result_ms {
                    self.last_duration_ms = ms;
                }
                if let Some(cost) = ev["cost"].as_f64() {
                    self.add_cost(cost);
                }
                if let Some(u) = ev.get("usage").filter(|v| v.is_object()) {
                    self.input_tokens += u["input_tokens"].as_u64().unwrap_or(0);
                    self.output_tokens += u["output_tokens"].as_u64().unwrap_or(0);
                    self.cache_read_tokens += u["cache_read_input_tokens"]
                        .as_u64()
                        .or_else(|| u["cached_input_tokens"].as_u64())
                        .unwrap_or(0);
                    self.cache_write_tokens +=
                        u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                }
                if ev["is_error"] == true {
                    self.last_turn_is_error = true;
                    self.unqueue();
                }
                let summary_ms = result_ms.unwrap_or_else(|| {
                    self.last_turn_duration
                        .map_or(0, |d| d.as_millis() as u64)
                });
                self.last_turn_summary = Some(TurnSummary {
                    backend: self.backend.clone(),
                    model: self.model.clone(),
                    duration_ms: summary_ms,
                    cost_usd: self.total_cost_usd(),
                    is_error: self.last_turn_is_error,
                    completed_seq: next_completed_seq(),
                });
                self.evaluate_budget(cfg, &emit);
            }
            Some("state") => match ev["state"].as_str() {
                Some("running" | "waiting") => {
                    self.running = true;
                    self.exited = false;
                    if self.turn_started_at.is_none() {
                        self.turn_started_at = Some(Instant::now());
                    }
                }
                Some("exited") => {
                    if ev["unsent"] == true {
                        self.take_back_last_sent();
                    }
                    if ev["resume_lost"] == true {
                        self.resume.clear();
                    }
                    self.exited = true;
                    // `live` stays for stop() to see, or the SessionEnd hooks would not run.
                    self.stop();
                }
                // The initial idle announcement precedes the first running event.
                Some("idle") if ev.get("program").is_none() => {
                    if ev["unsent"] == true {
                        self.take_back_last_sent();
                    }
                    let was_running = self.running;
                    self.running = false;
                    self.exited = false;
                    if let Some(started) = self.turn_started_at.take() {
                        self.last_turn_duration = Some(started.elapsed());
                    }
                    if ev["failed"] == true {
                        self.last_turn_is_error = true;
                    }
                    if self.last_turn_summary.is_none() && (was_running || self.turns_sent > 0) {
                        let summary_ms = self
                            .last_turn_duration
                            .map_or(self.last_duration_ms, |d| d.as_millis() as u64);
                        self.last_turn_summary = Some(TurnSummary {
                            backend: self.backend.clone(),
                            model: self.model.clone(),
                            duration_ms: summary_ms,
                            cost_usd: self.total_cost_usd(),
                            is_error: self.last_turn_is_error,
                            completed_seq: next_completed_seq(),
                        });
                    } else if ev["failed"] == true {
                        if let Some(summary) = &mut self.last_turn_summary {
                            summary.is_error = true;
                        }
                    }
                    if ev["failed"] == true {
                        self.unqueue();
                    } else if !self.queue.is_empty() {
                        if let Err(err) = self.dispatch(cfg, emit.clone()) {
                            emit(json!({"kind":"error","text":err}));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn unqueue(&mut self) {
        while let Some((mut text, mut files)) = self.queue.pop_back() {
            if !text.is_empty() && !self.draft.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&self.draft);
            self.draft = text;
            files.append(&mut self.attachments);
            self.attachments = files;
        }
    }

    pub fn running_bg(&self) -> usize {
        self.bg_tasks.iter().filter(|t| t.status == "running").count()
    }

    pub fn task_action(&self, action: &str, task_id: &str) -> Result<(), String> {
        self.live
            .as_ref()
            .ok_or_else(|| "No live agent".to_string())?
            .task(action, task_id)
    }

    pub fn interrupt(&mut self) -> Result<(), String> {
        self.unqueue();
        if let Some(b) = &self.live {
            b.interrupt()?;
        }
        // The interrupted turn no longer waits for an answer.
        self.pending_main_perms.clear();
        Ok(())
    }

    /// Whether agents of this chat work, or have not exited yet after a stop.
    pub fn busy(&self) -> bool {
        self.running
            || self.orchestrator.as_ref().is_some_and(|o| {
                o.subagent_snapshots().iter().any(|s| s.status == "running")
            })
            || !crate::sys::wait_stopped(&self.stopping_pids(), &[], Duration::ZERO).0
    }

    /// Agents stopped lately. A stop kills them within two seconds, and later their ids may belong to others.
    fn stopping_pids(&self) -> Vec<u32> {
        self.stopping.iter().filter(|(_, t)| t.elapsed() < Duration::from_secs(10)).map(|(p, _)| *p).collect()
    }

    /// Stops the chat and its subagents and waits until they are gone, so that none writes files any more. Returns how
    /// many processes they started run on by themselves.
    pub fn stop_and_wait(&mut self) -> Result<usize, String> {
        let mut pids = self.live.as_ref().map(|b| b.pids()).unwrap_or_default();
        if let Some(orch) = &self.orchestrator {
            pids.extend(orch.live_pids());
        }
        let below = crate::sys::descendants(&pids);
        self.stop();
        if let Some(orch) = &self.orchestrator {
            orch.stop_all();
        }
        self.stopping.extend(pids.into_iter().map(|p| (p, Instant::now())));
        match crate::sys::wait_stopped(&self.stopping_pids(), &below, Duration::from_secs(4)) {
            (true, left) => Ok(left),
            _ => Err("The agent has not exited yet, so no files were changed. Try again in a moment.".into()),
        }
    }

    pub fn stop(&mut self) {
        self.flush_archive_deltas();
        self.generation += 1;
        self.acp_effort = Value::Null;
        self.claude_efforts = Value::Null;
        self.running = false;
        self.turn_started_at = None;
        self.turns_sent = 0;
        self.bg_tasks.clear();
        self.pending_main_perms.clear();
        for trace in self.native_subagents.values_mut() {
            if trace.status == "running" {
                trace.status = "stopped".to_string();
            }
        }
        self.unqueue();
        if let Some(b) = self.live.take() {
            if let Some(reg) = self.plugin_registry.take() {
                crate::plugin_bridge::fire_session_end(
                    &reg,
                    &self.backend,
                    &self.cwd,
                    self.trusted_project,
                );
            }
            self.stopping.retain(|(_, t)| t.elapsed() < Duration::from_secs(10));
            self.stopping.extend(b.pids().into_iter().map(|p| (p, Instant::now())));
            b.stop();
        } else {
            self.plugin_registry = None;
        }
        crate::mcp::remove_generated(&std::mem::take(&mut self.mcp_file));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(b) = self.live.take() {
            b.stop();
        }
        crate::mcp::remove_generated(&self.mcp_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_preserves_the_right_thread_and_model() {
        let cfg = json!({"codex_model":"test-model", "sandbox":"read-only"});
        let saved =
            json!({"backend":"claude","resume":"original","model":"sonnet","effort":"medium"});
        let mut tab = Session::restore(&saved, &cfg);
        tab.switch_backend("codex", &cfg);
        assert!(tab.resume.is_empty());
        assert_eq!(tab.model, "test-model");
        assert_eq!(tab.mode, "read-only");
        assert!(tab.effort.is_empty());
        tab.set_effort("high").unwrap();
        tab.resume = "second".into();
        let mut restored = Session::restore(&tab.snapshot(), &cfg);
        restored.switch_backend("claude", &cfg);
        assert_eq!(restored.resume, "original");
        assert_eq!(restored.model, "sonnet");
        assert_eq!(restored.effort, "medium");
        restored.switch_backend("codex", &cfg);
        assert_eq!(restored.resume, "second");
        assert_eq!(restored.effort, "high");
    }

    #[test]
    fn queued_messages_reopen_as_a_draft_in_order() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.running = true;
        tab.draft = "first".into();
        tab.attachments.push(Attachment {
            path: "/tmp/test.png".into(),
            ..Default::default()
        });
        tab.send(&cfg, Arc::new(|_| panic!("queued turns must wait")))
            .unwrap();
        tab.draft = "second".into();
        let restored = Session::restore(&tab.snapshot(), &cfg);
        assert_eq!(restored.draft, "first\n\nsecond");
        assert_eq!(restored.attachments[0].path, "/tmp/test.png");
        assert!(restored.queue.is_empty());
        assert!(restored.live.is_none());
    }

    #[test]
    fn failed_start_preserves_input_and_invalidates_stale_events() {
        let cfg = json!({"backend":"codex","codex_path":"/dev/null/missing-cli"});
        let mut tab = Session::new(&cfg);
        tab.draft = "retry me".into();
        let old = json!({"kind":"state","state":"idle","generation":tab.generation});
        assert!(tab.send(&cfg, Arc::new(|_| {})).is_err());
        assert_eq!(tab.draft, "retry me");
        assert!(!tab.running);
        assert!(tab.live.is_none());
        assert!(!tab.accepts(&old));
    }

    #[test]
    fn snapshot_and_restore_preserves_schema_and_loads_legacy_snapshots() {
        let cfg = json!({});

        // 1. Custom schema survives snapshot() -> SessionSnap / Session::restore()
        let mut tab = Session::new(&cfg);
        assert_eq!(tab.schema, DEFAULT_SCHEMA_SLUG);
        tab.schema = "custom-team".to_string();
        let snap_val = tab.snapshot();
        assert_eq!(snap_val["schema"], "custom-team");

        let snap_struct: SessionSnap = serde_json::from_value(snap_val.clone()).unwrap();
        assert_eq!(snap_struct.schema, "custom-team");

        let restored = Session::restore(&snap_val, &cfg);
        assert_eq!(restored.schema, "custom-team");

        // 2. Legacy snapshot without `schema` field deserializes cleanly with default-same-model
        let legacy = json!({
            "backend": "claude",
            "cwd": "/tmp",
            "title": "Legacy chat",
            "draft": "hello",
            "model": "sonnet",
            "effort": "high",
            "mode": "acceptEdits",
            "agent": "",
            "resume": "abc-123",
            "historyPath": "/tmp/hist.jsonl",
            "selections": {},
            "fork": false,
            "attachments": []
        });
        let legacy_struct: SessionSnap = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(legacy_struct.schema, DEFAULT_SCHEMA_SLUG);

        let restored_legacy = Session::restore(&legacy, &cfg);
        assert_eq!(restored_legacy.schema, DEFAULT_SCHEMA_SLUG);
        assert_eq!(restored_legacy.resume, "abc-123");
    }

    #[test]
    fn native_subagent_trace_tracks_agent_tool_children_and_tasks() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});

        // 1. Start native Agent tool
        tab.event(
            &json!({
                "kind": "tool",
                "id": "toolu_1",
                "name": "Agent",
                "input": {
                    "subagent_type": "reviewer",
                    "description": "Audit auth module",
                    "prompt": "Check auth.rs",
                    "model": "sonnet"
                }
            }),
            &cfg,
            emit.clone(),
        );
        let tr = tab.native_subagents.get("toolu_1").unwrap();
        assert_eq!(tr.status, "running");
        assert_eq!(tr.subagent_type, "reviewer");
        assert!(tr.label.contains("Audit auth module"));

        // 2. Child delta, tool, tool_result, and task progress
        tab.event(
            &json!({
                "kind": "delta",
                "parent": "toolu_1",
                "block": "text",
                "text": "Scanning files..."
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "tool",
                "id": "child_t1",
                "parent": "toolu_1",
                "name": "Edit",
                "input": {"file_path": "src/auth.rs"}
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "tool_result",
                "id": "child_t1",
                "parent": "toolu_1",
                "is_error": false,
                "content": "Edited src/auth.rs"
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "task",
                "op": "progress",
                "task_id": "task_99",
                "tool_use_id": "toolu_1",
                "tools": 2,
                "ms": 420,
                "summary": "Reviewed auth.rs"
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "task",
                "op": "end",
                "task_id": "task_99",
                "tool_use_id": "toolu_1",
                "status": "completed",
                "tools": 2,
                "ms": 500,
                "summary": "All good"
            }),
            &cfg,
            emit,
        );

        let tr = tab.native_subagents.get("toolu_1").unwrap();
        assert_eq!(tr.task_id, "task_99");
        assert_eq!(tr.status, "completed");
        assert_eq!(tr.tool_count, 2);
        assert_eq!(tr.duration_ms, 500);
        assert!(tr.output.contains("Scanning files..."));
        assert!(tr.transcript.contains("[tool] Edit"));
        assert_eq!(tr.files_touched, vec!["src/auth.rs".to_string()]);
        assert_eq!(
            tab.attribution
                .attribute(&Path::new(&tab.cwd).join("src/auth.rs"), None),
            "Task:reviewer"
        );
    }

    struct MockBackend {
        sent: std::sync::Mutex<Vec<String>>,
        responses: std::sync::Mutex<Vec<(String, String)>>,
        fail_send: std::sync::atomic::AtomicBool,
    }

    impl MockBackend {
        fn new(fail_send: bool) -> Arc<Self> {
            Arc::new(Self {
                sent: std::sync::Mutex::new(Vec::new()),
                responses: std::sync::Mutex::new(Vec::new()),
                fail_send: std::sync::atomic::AtomicBool::new(fail_send),
            })
        }

        fn sent_prompts(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }

        fn perm_responses(&self) -> Vec<(String, String)> {
            self.responses.lock().unwrap().clone()
        }
    }

    impl Backend for MockBackend {
        fn send(&self, text: &str, _atts: &[Attachment]) -> Result<(), String> {
            if self.fail_send.load(Ordering::Acquire) {
                return Err("mock send failure".to_string());
            }
            self.sent.lock().unwrap().push(text.to_string());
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
            Vec::new()
        }
    }

    static TEST_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_session_dir(tag: &str) -> PathBuf {
        let seq = TEST_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-session-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn restore_preserves_non_claude_resume_fork_and_cleans_only_claude_paths() {
        let cfg = json!({});

        // Codex local archive path with stem == resume MUST NOT clear resume, and fork is preserved.
        let codex_saved = json!({
            "backend": "codex",
            "cwd": "/tmp",
            "resume": "rollout-123",
            "historyPath": "/home/user/.local/share/feather-code/history/codex/rollout-123.jsonl",
            "fork": true,
            "fork_context": "Prior codex context",
            "compare_group": "cmp-1",
            "broadcast": true,
            "budget": {
                "warn_cost_usd": 1.25,
                "max_cost_usd": 5.0,
                "warn_tokens": 1000,
                "max_tokens": 5000
            }
        });
        let codex = Session::restore(&codex_saved, &cfg);
        assert_eq!(codex.resume, "rollout-123");
        assert!(codex.fork);
        assert_eq!(codex.fork_context, "Prior codex context");
        assert_eq!(codex.compare_group.as_deref(), Some("cmp-1"));
        assert!(codex.broadcast);
        assert_eq!(codex.budget.max_cost_usd, Some(5.0));

        // Roundtrip through snapshot() -> Session::restore()
        let codex_rt = Session::restore(&codex.snapshot(), &cfg);
        assert_eq!(codex_rt.resume, "rollout-123");
        assert!(codex_rt.fork);
        assert_eq!(codex_rt.fork_context, "Prior codex context");
        assert_eq!(codex_rt.compare_group.as_deref(), Some("cmp-1"));
        assert!(codex_rt.broadcast);
        assert_eq!(codex_rt.budget.warn_tokens, Some(1000));

        // Gemini, ACP, Antigravity paths with stem == resume MUST NOT clear resume.
        for (backend, path, id) in [
            ("gemini", "/home/u/.gemini/tmp/hash/chats/session-g1.json", "session-g1"),
            ("acp", "/home/u/.openclaw/sessions/acp-42.jsonl", "acp-42"),
            (
                "antigravity",
                "/home/u/.local/share/feather-code/history/antigravity/agy-9.jsonl",
                "agy-9",
            ),
        ] {
            let s = Session::restore(
                &json!({
                    "backend": backend,
                    "resume": id,
                    "historyPath": path,
                    "fork": true,
                }),
                &cfg,
            );
            assert_eq!(s.resume, id, "backend {backend} should keep resume");
            assert!(s.fork, "backend {backend} should preserve fork");
        }

        // Legacy Claude transcript path under .claude/projects DOES clear resume when switched to another CLI.
        let legacy = Session::restore(
            &json!({
                "backend": "codex",
                "resume": "claude-uuid-1",
                "historyPath": "/home/u/.claude/projects/proj-a/claude-uuid-1.jsonl",
            }),
            &cfg,
        );
        assert!(legacy.resume.is_empty());
        assert_eq!(legacy.selections["claude"]["resume"], "claude-uuid-1");
    }

    #[test]
    fn fork_context_injected_once_and_preserved_on_failure() {
        let cfg = json!({});
        let emit: Emit = Arc::new(|_| {});

        // Failure on send preserves fork, fork_context, and draft.
        let mut failing = Session::new(&cfg);
        failing.backend = "codex".into();
        failing.fork = true;
        failing.fork_context = "Forked summary".into();
        failing.draft = "Hello".into();
        let mock_fail = MockBackend::new(true);
        failing.live = Some(mock_fail);
        assert!(failing.send(&cfg, emit.clone()).is_err());
        assert!(failing.fork);
        assert_eq!(failing.fork_context, "Forked summary");
        assert_eq!(failing.draft, "Hello");

        // Success injects fork_context once on turn 1, clears fork & fork_context, does not repeat on turn 2.
        let mut tab = Session::new(&cfg);
        tab.backend = "gemini".into();
        tab.fork = true;
        tab.fork_context = "Forked conversation context (from gemini):\nUser: hi".into();
        let mock_ok = MockBackend::new(false);
        tab.live = Some(mock_ok.clone());

        tab.draft = "First forked prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(!tab.fork);
        assert!(tab.fork_context.is_empty());

        // Finish turn 1, send turn 2
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, emit.clone());
        tab.draft = "Second prompt".into();
        tab.send(&cfg, emit).unwrap();

        let sent = mock_ok.sent_prompts();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].starts_with("Forked conversation context (from gemini):"));
        assert!(sent[0].ends_with("First forked prompt"));
        assert_eq!(sent[1], "Second prompt");
    }

    #[test]
    fn local_archive_emits_normalized_records_without_spam_or_failing_turns() {
        let tmp = temp_session_dir("archive");
        let cfg = json!({});

        for backend in ["claude", "codex", "gemini", "antigravity", "acp"] {
            let mut tab = Session::new(&cfg);
            tab.backend = backend.into();
            tab.cwd = tmp.to_string_lossy().into_owned();
            tab.model = "test-model".into();
            tab.set_local_archive_dir(Some(tmp.clone()));
            let mock = MockBackend::new(false);
            tab.live = Some(mock);

            let emitted = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
            let e_clone = emitted.clone();
            let emit: Emit = Arc::new(move |v| e_clone.lock().unwrap().push(v));

            tab.draft = format!("Hello {backend}");
            tab.send(&cfg, emit.clone()).unwrap();

            // Simulate Desktop::event forwarding the emitted "user" event back into Session::event
            let user_ev = emitted
                .lock()
                .unwrap()
                .iter()
                .find(|v| v["kind"] == "user")
                .unwrap()
                .clone();
            tab.event(&user_ev, &cfg, emit.clone());

            tab.event(
                &json!({"kind": "init", "native_id": format!("{backend}-id-1")}),
                &cfg,
                emit.clone(),
            );
            // Stream deltas -> coalesced into one block without spamming disk
            tab.event(
                &json!({"kind": "delta", "key": "k1", "block": "text", "text": "Part 1 "}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "delta", "key": "k1", "block": "text", "text": "Part 2"}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "tool", "id": "t1", "name": "Read", "input": {"file_path": "a.rs"}}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "tool_result", "id": "t1", "content": "ok", "is_error": false}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "plan", "entries": [{"content": "step 1", "status": "completed"}]}),
                &cfg,
                emit.clone(),
            );
            tab.event(&json!({"kind": "note", "text": "Note text"}), &cfg, emit.clone());
            tab.event(
                &json!({"kind": "result", "duration_ms": 100, "cost": 0.01, "is_error": false}),
                &cfg,
                emit.clone(),
            );
            tab.event(&json!({"kind": "error", "text": "Minor err"}), &cfg, emit.clone());
            // Replayed events must never be re-archived
            tab.event(
                &json!({"kind": "note", "text": "Replayed only", "replay": true}),
                &cfg,
                emit.clone(),
            );

            let archive_file = tab.archive_path().unwrap();
            let replayed = std::cell::RefCell::new(Vec::new());
            crate::history::replay_for_backend(
                backend,
                archive_file.to_str().unwrap(),
                &|ev| replayed.borrow_mut().push(ev),
            )
            .unwrap();
            let replayed = replayed.into_inner();

            assert_eq!(
                replayed.iter().filter(|v| v["kind"] == "user").count(),
                1,
                "user event must not be duplicated for {backend}"
            );
            let blocks: Vec<_> = replayed.iter().filter(|v| v["kind"] == "block").collect();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0]["text"], "Part 1 Part 2");
            assert!(replayed.iter().any(|v| v["kind"] == "tool"));
            assert!(replayed.iter().any(|v| v["kind"] == "tool_result"));
            assert!(replayed.iter().any(|v| v["kind"] == "plan"));
            assert!(replayed.iter().any(|v| v["kind"] == "note" && v["text"] == "Note text"));
            assert!(replayed.iter().any(|v| v["kind"] == "result"));
            assert!(replayed.iter().any(|v| v["kind"] == "error"));
            assert!(!replayed.iter().any(|v| v["text"] == "Replayed only"));
        }

        // Disk failure (local_archive_dir points to a regular file) must not fail turns.
        let bad_dir = tmp.join("not-a-dir");
        std::fs::write(&bad_dir, b"file").unwrap();
        let mut resilient = Session::new(&cfg);
        resilient.set_local_archive_dir(Some(bad_dir));
        resilient.live = Some(MockBackend::new(false));
        resilient.draft = "Should succeed".into();
        resilient.send(&cfg, Arc::new(|_| {})).unwrap();

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rewind_keeps_queued_and_typed_text() {
        let work = temp_session_dir("rewind-draft");
        let base = temp_session_dir("rewind-draft-base");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = work.to_string_lossy().into_owned();
        tab.set_checkpoint_dir(Some(base.clone()));
        tab.live = Some(MockBackend::new(false));
        for text in ["first prompt", "queued"] {
            tab.draft = text.into();
            tab.send(&cfg, Arc::new(|_| {})).unwrap();
        }
        tab.draft = "typed".into();
        assert_eq!(tab.stop_and_wait(), Ok(0));
        assert!(!tab.busy());
        tab.rewind_to_checkpoint(1, String::new()).unwrap();
        assert_eq!(tab.draft, "first prompt\n\nqueued\n\ntyped");

        // Again, with that text still unsent.
        tab.live = Some(MockBackend::new(false));
        let unsent = std::mem::replace(&mut tab.draft, "second prompt".into());
        tab.send(&cfg, Arc::new(|_| {})).unwrap();
        tab.draft = unsent.clone();
        tab.rewind_to_checkpoint(1, String::new()).unwrap();
        assert_eq!(tab.draft, format!("second prompt\n\n{unsent}"));
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn checkpoints_stage_finalize_discard_on_fail_and_rewind() {
        let work = temp_session_dir("ckpt-work");
        let ckpt_base = temp_session_dir("ckpt-base");
        std::fs::write(work.join("main.txt"), "v1\n").unwrap();

        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = work.to_string_lossy().into_owned();
        tab.resume = "thread-1".into();
        tab.set_checkpoint_dir(Some(ckpt_base.clone()));

        // 1. Failed send must NOT leave an orphan checkpoint.
        tab.live = Some(MockBackend::new(true));
        tab.draft = "failing prompt".into();
        assert!(tab.send(&cfg, Arc::new(|_| {})).is_err());
        assert!(tab.checkpoints.is_empty());
        assert!(tab.pending_checkpoints.is_empty());

        // 2. Successful Turn 1 + Queued Turn 2
        let mock = MockBackend::new(false);
        tab.live = Some(mock);
        let events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ev_clone = events.clone();
        let emit: Emit = Arc::new(move |v| ev_clone.lock().unwrap().push(v));

        tab.draft = "turn 1 prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        {
            let evs = events.lock().unwrap();
            let u = evs.iter().find(|v| v["kind"] == "user").unwrap();
            assert_eq!(u["turn_index"], 1);
        }
        assert!(tab.finalize_checkpoint_blocks(1, 0));
        assert_eq!(tab.checkpoints.len(), 1);
        assert_eq!(tab.checkpoints[0].transcript_blocks, 0);

        // Mutate disk before queued turn 2 dispatches
        std::fs::write(work.join("main.txt"), "v2\n").unwrap();
        tab.draft = "turn 2 prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.pending_checkpoints.is_empty());

        // Dispatch queued turn 2 on idle
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, emit.clone());
        {
            let evs = events.lock().unwrap();
            let users: Vec<_> = evs.iter().filter(|v| v["kind"] == "user").collect();
            assert_eq!(users.len(), 2);
            assert_eq!(users[1]["turn_index"], 2);
        }
        assert!(tab.finalize_checkpoint_blocks(2, 5));
        assert_eq!(tab.checkpoints.len(), 2);
        assert_eq!(tab.checkpoints[1].transcript_blocks, 5);

        // 3. Rewind to before Turn 2 -> keeps Turn 1 checkpoint, sets fork_context & draft
        let cp2 = tab
            .rewind_to_checkpoint(2, "Summary of turn 1".to_string())
            .unwrap();
        assert_eq!(cp2.turn_index, 2);
        assert_eq!(tab.turns_sent, 1);
        assert_eq!(tab.draft, "turn 2 prompt");
        assert_eq!(tab.fork_context, "Summary of turn 1");
        assert!(tab.resume.is_empty());
        assert_eq!(tab.checkpoints.len(), 1);
        assert_eq!(tab.checkpoints[0].turn_index, 1);
        assert_eq!(tab.next_turn_index(), 2);

        // 4. Rewind to before Turn 1 -> clears fork_context and all checkpoints
        let cp1 = tab
            .rewind_to_checkpoint(1, "Ignored context".to_string())
            .unwrap();
        assert_eq!(cp1.turn_index, 1);
        assert_eq!(tab.turns_sent, 0);
        assert_eq!(tab.draft, "turn 1 prompt");
        assert!(tab.fork_context.is_empty());
        assert!(tab.checkpoints.is_empty());
        assert_eq!(tab.next_turn_index(), 1);

        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&ckpt_base);
    }

    #[test]
    fn pending_main_permissions_queue_resolve_and_clear_on_stop() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());

        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-1",
            "tool": "Bash",
            "reason": "Run tests",
            "input": {"command": "cargo test"}
        }));
        // Duplicate request_id is ignored
        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-1",
            "tool": "Bash",
        }));
        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-2",
            "tool": "Edit",
        }));
        assert_eq!(tab.pending_main_perms.len(), 2);

        tab.resolve_main_permission("req-1", "allow").unwrap();
        assert_eq!(mock.perm_responses(), vec![("req-1".into(), "allow".into())]);
        assert_eq!(tab.pending_main_perms.len(), 1);
        assert!(tab.resolve_main_permission("missing", "deny").is_err());

        tab.stop();
        assert!(tab.pending_main_perms.is_empty());
        assert!(tab.turn_started_at.is_none());
    }

    #[test]
    fn interrupt_clears_pending_permissions() {
        let mut tab = Session::new(&json!({}));
        tab.queue_main_permission(&json!({"request_id": "r1", "tool": "Bash"}));
        tab.interrupt().unwrap();
        assert!(tab.pending_main_perms.is_empty());
    }

    #[test]
    fn turn_duration_and_compare_turn_summary_lifecycle() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.backend = "claude".into();
        tab.model = "sonnet".into();
        tab.live = Some(MockBackend::new(false));
        let emit: Emit = Arc::new(|_| {});

        tab.draft = "Compare turn 1".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.turn_started_at.is_some());
        assert!(tab.last_turn_summary.is_none());

        tab.event(
            &json!({"kind": "result", "duration_ms": 1234, "cost": 0.042, "is_error": false}),
            &cfg,
            emit.clone(),
        );
        assert!(tab.last_turn_duration.is_some());
        let s1 = tab.last_turn_summary.clone().unwrap();
        assert_eq!(s1.backend, "claude");
        assert_eq!(s1.model, "sonnet");
        assert_eq!(s1.duration_ms, 1234);
        assert!((s1.cost_usd - 0.042).abs() < 1e-9);
        assert!(!s1.is_error);
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, emit.clone());
        assert!(!tab.running);
        assert_eq!(tab.last_turn_summary.as_ref().unwrap().completed_seq, s1.completed_seq);

        // Idle without result also populates summary on error/completion
        tab.draft = "Compare turn 2".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.running);
        assert!(tab.last_turn_summary.is_none());
        tab.event(
            &json!({"kind": "state", "state": "idle", "failed": true}),
            &cfg,
            emit,
        );
        let s2 = tab.last_turn_summary.clone().unwrap();
        assert!(s2.is_error);
        assert!(s2.completed_seq > s1.completed_seq);
    }

    #[test]
    fn budget_guardrails_warn_cap_subagent_usage_orch_sync_and_override() {
        let tmp = temp_session_dir("budget");
        let sock = tmp.join("orch.sock");

        // 1. Precedence: session > schema > cfg
        let mut schema = MultiAgentSchema::default();
        schema.warn_cost_usd = Some(2.0);
        schema.max_cost_usd = Some(5.0);
        schema.warn_tokens = Some(500);
        schema.max_tokens = Some(1000);
        let cfg = json!({
            "warn_cost_usd": 10.0,
            "max_cost_usd": 20.0,
            "warn_tokens": 9000,
            "max_tokens": 18000,
        });
        let sess_budget = BudgetConfig {
            warn_cost_usd: Some(0.50),
            max_cost_usd: None,
            warn_tokens: None,
            max_tokens: Some(300),
            ..Default::default()
        };
        let eff = effective_budget(&sess_budget, Some(&schema), &cfg);
        assert_eq!(eff.warn_cost_usd, Some(0.50));
        assert_eq!(eff.max_cost_usd, Some(5.0));
        assert_eq!(eff.warn_tokens, Some(500));
        assert_eq!(eff.max_tokens, Some(300));

        // 2. Wire real Orchestrator to verify set_budget_exceeded sync
        let orch = Arc::new(
            Orchestrator::start_with_options(crate::orchestrator::OrchestratorOptions {
                tab_id: 99,
                schema_slug: "budget-test".into(),
                schema,
                parent_ctx: ParentContext {
                    cwd: tmp.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                parent_emit: Arc::new(|_| {}),
                sock_path_override: Some(sock),
                worktree_base_override: Some(tmp.join("wt")),
                spawner: Some(Arc::new(|_, _| Ok(MockBackend::new(false)))),
                ..Default::default()
            })
            .unwrap(),
        );

        let mut tab = Session::new(&cfg);
        tab.orchestrator = Some(orch.clone());
        tab.live = Some(MockBackend::new(false));
        tab.set_budget(Some(0.50), Some(1.00), Some(100), Some(250));

        let emitted = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let e_clone = emitted.clone();
        let emit: Emit = Arc::new(move |v| e_clone.lock().unwrap().push(v));

        // Main result crosses warn threshold ($0.60, 120 billed tokens)
        tab.event(
            &json!({
                "kind": "result",
                "cost": 0.60,
                "usage": {"input_tokens": 80, "output_tokens": 40, "cache_read_input_tokens": 500}
            }),
            &cfg,
            emit.clone(),
        );
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());
        assert_eq!(
            emitted.lock().unwrap().iter().filter(|v| v["kind"] == "note").count(),
            1
        );

        // Queue a pending draft while running, then subagent result pushes over max threshold
        tab.running = true;
        tab.draft = "queued prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert_eq!(tab.queue.len(), 1);

        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.45,
                "usage": {"input_tokens": 100, "output_tokens": 40},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.total_cost_usd() - 1.05).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 260);
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());
        assert!(tab.queue.is_empty());
        assert_eq!(tab.draft, "queued prompt");
        assert!(emitted.lock().unwrap().iter().any(|v| v["kind"] == "error"));

        // Subsequent send is blocked while preserving draft
        let err = tab.send(&cfg, emit.clone()).unwrap_err();
        assert!(err.contains("budget cap"));
        assert_eq!(tab.draft, "queued prompt");

        // Clearing cap unlocks Session::send and Orchestrator
        tab.clear_budget_cap();
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());
        tab.running = false;
        tab.send(&cfg, emit).unwrap();
        assert!(tab.draft.is_empty());

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn raising_cap_via_schema_switch_clears_exceeded_flag_and_unblocks_orch() {
        let tmp = temp_session_dir("schema-switch-budget");
        let sock = tmp.join("orch.sock");

        let mut capped_schema = MultiAgentSchema::default();
        capped_schema.max_cost_usd = Some(1.0);
        let orch = Arc::new(
            Orchestrator::start_with_options(crate::orchestrator::OrchestratorOptions {
                tab_id: 101,
                schema_slug: "capped".into(),
                schema: capped_schema,
                parent_ctx: ParentContext {
                    cwd: tmp.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                parent_emit: Arc::new(|_| {}),
                sock_path_override: Some(sock),
                worktree_base_override: Some(tmp.join("wt")),
                spawner: Some(Arc::new(|_, _| Ok(MockBackend::new(false)))),
                ..Default::default()
            })
            .unwrap(),
        );

        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.orchestrator = Some(orch.clone());
        tab.live = Some(MockBackend::new(false));
        let emit: Emit = Arc::new(|_| {});

        // Exceed the $1.00 schema cap
        tab.event(
            &json!({"kind": "result", "cost": 1.25, "usage": {"input_tokens": 10, "output_tokens": 10}}),
            &cfg,
            emit.clone(),
        );
        tab.event(&json!({"kind": "state", "state": "idle"}), &cfg, emit.clone());
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());

        // 1. Switch to a schema with a higher cap that puts us in Warn ($1.25 >= $1.10 warn, < $5.00 max)
        let mut higher_schema = MultiAgentSchema::default();
        higher_schema.warn_cost_usd = Some(1.10);
        higher_schema.max_cost_usd = Some(5.00);
        orch.update_schema("higher".into(), higher_schema);
        let status = tab.evaluate_budget(&cfg, &emit);
        assert!(matches!(status, BudgetStatus::Warn(_)));
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());

        // Re-exceed $5.00 cap, then switch to an uncapped schema (BudgetStatus::Ok)
        tab.event(
            &json!({"kind": "result", "cost": 5.50, "usage": {"input_tokens": 10, "output_tokens": 10}}),
            &cfg,
            emit.clone(),
        );
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());

        orch.update_schema("uncapped".into(), MultiAgentSchema::default());
        let status = tab.evaluate_budget(&cfg, &emit);
        assert_eq!(status, BudgetStatus::Ok);
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());

        // Session::send is unblocked again
        tab.draft = "Continue after schema switch".into();
        tab.send(&cfg, emit).unwrap();
        assert!(tab.draft.is_empty());

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_turn_subagent_cumulative_cost_does_not_double_count() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});

        // Turn 1 of sub-1 reports cumulative $0.40
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.40,
                "usage": {"input_tokens": 100, "output_tokens": 50},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.subagent_cost_usd - 0.40).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 150);

        // Turn 2 of sub-1 (via message_subagent) reports cumulative $0.65 (not $0.40 + $0.65!)
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.65,
                "usage": {"input_tokens": 80, "output_tokens": 20},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.subagent_cost_usd - 0.65).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 250);

        // Separate subagent sub-2 adds its own cumulative $0.30 -> total $0.95
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-2",
                "cost": 0.30,
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit,
        );
        assert!((tab.subagent_cost_usd - 0.95).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 300);
    }

    #[test]
    fn reset_archive_key_for_fork_isolates_local_archive() {
        let tmp = temp_session_dir("fork-archive-iso");
        let cfg = json!({});

        // Seed an original archive file for "orig-123"
        let orig_path = tmp.join("codex").join("orig-123.jsonl");
        crate::history::append_local_record(
            &orig_path,
            &json!({"type": "meta", "backend": "codex", "native_id": "orig-123", "title": "Original"}),
        )
        .unwrap();
        crate::history::append_local_record(
            &orig_path,
            &json!({"kind": "user", "text": "Original message"}),
        )
        .unwrap();
        let orig_before = std::fs::read_to_string(&orig_path).unwrap();

        // Restore as a forked session and isolate its archive key
        let mut forked = Session::restore(
            &json!({
                "backend": "codex",
                "cwd": tmp.to_string_lossy(),
                "resume": "orig-123",
                "fork": true,
                "fork_context": "Prior context",
            }),
            &cfg,
        );
        forked.set_local_archive_dir(Some(tmp.clone()));
        forked.reset_archive_key_for_fork();
        assert!(forked.archive_path().is_none());

        forked.live = Some(MockBackend::new(false));
        forked.draft = "Forked turn 1".into();
        forked.send(&cfg, Arc::new(|_| {})).unwrap();

        let fork_path = forked.archive_path().expect("fork should allocate a fresh archive path");
        assert_ne!(fork_path, orig_path);
        assert!(fork_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("fork-codex-")));

        // Original archive file is completely untouched
        let orig_after = std::fs::read_to_string(&orig_path).unwrap();
        assert_eq!(orig_before, orig_after);

        // A second fork allocates a distinct archive path (never collides)
        let mut forked2 = Session::restore(
            &json!({
                "backend": "codex",
                "cwd": tmp.to_string_lossy(),
                "resume": "orig-123",
                "fork": true,
                "fork_context": "Prior context",
            }),
            &cfg,
        );
        forked2.set_local_archive_dir(Some(tmp.clone()));
        forked2.reset_archive_key_for_fork();
        forked2.live = Some(MockBackend::new(false));
        forked2.draft = "Forked2 turn 1".into();
        forked2.send(&cfg, Arc::new(|_| {})).unwrap();
        let fork2_path = forked2.archive_path().unwrap();
        assert_ne!(fork2_path, orig_path);
        assert_ne!(fork2_path, fork_path);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cost_adds_up_across_processes_and_restarts() {
        let cfg = json!({"max_cost_usd": 1.0});
        let emit: Emit = Arc::new(|_| {});
        let cost = |tab: &mut Session, c: f64| {
            tab.event(&json!({"kind": "result", "cost": c, "usage": {"input_tokens": 10}}), &cfg, emit.clone())
        };
        // Claude reports a running total, which starts again with a new process.
        let mut tab = Session::new(&cfg);
        cost(&mut tab, 0.2);
        cost(&mut tab, 0.5);
        assert!((tab.total_cost_usd() - 0.5).abs() < 1e-9);
        cost(&mut tab, 0.1);
        assert!((tab.total_cost_usd() - 0.6).abs() < 1e-9);
        tab.record_subagent_usage_for("sub-1", 0.3, 1, 2);

        let snap = tab.snapshot();
        let mut tab = Session::restore(&snap, &cfg);
        assert!((tab.total_cost_usd() - 0.9).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 33);
        // A new subagent with an old id adds to the old one instead of replacing it.
        tab.record_subagent_usage_for("sub-1", 0.05, 0, 0);
        cost(&mut tab, 0.04);
        assert!((tab.total_cost_usd() - 0.99).abs() < 1e-9);
        assert!(!tab.is_budget_exceeded());
        cost(&mut tab, 0.06);
        assert!(tab.is_budget_exceeded());

        let mut fork = snap.clone();
        fork["fork"] = json!(true);
        assert_eq!(Session::restore(&fork, &cfg).total_cost_usd(), 0.0);
        let mut old = snap;
        old.as_object_mut().unwrap().remove("usage");
        assert_eq!(Session::restore(&old, &cfg).total_cost_usd(), 0.0);

        // Gemini: one process, and so one separate cost, per turn.
        let mut tab = Session::new(&json!({"backend": "gemini"}));
        cost(&mut tab, 0.3);
        cost(&mut tab, 0.2);
        assert!((tab.total_cost_usd() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn subagent_text_is_bounded_and_keeps_the_newest() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});
        tab.event(&json!({"kind": "tool", "id": "a", "name": "Agent", "input": {}}), &cfg, emit.clone());
        let chunk = "é".repeat(50_000);
        for _ in 0..20 {
            tab.event(&json!({"kind": "delta", "parent": "a", "block": "text", "text": chunk}), &cfg, emit.clone());
        }
        tab.event(&json!({"kind": "delta", "parent": "a", "block": "text", "text": "the end"}), &cfg, emit);
        let t = &tab.native_subagents["a"];
        for s in [&t.transcript, &t.output] {
            assert!(s.len() <= MAX_TRACE_TEXT, "{}", s.len());
            assert!(s.starts_with("[earlier text dropped]") && s.ends_with("the end"));
        }
    }

    #[test]
    fn an_undelivered_message_returns_to_the_draft_with_its_context() {
        let tmp = temp_session_dir("unsent");
        let cfg = json!({"backend": "acp", "cwd": tmp});
        for end in [
            json!({"kind": "state", "state": "exited", "unsent": true, "resume_lost": true}),
            json!({"kind": "state", "state": "idle", "unsent": true}),
        ] {
            let mut tab = Session::new(&cfg);
            let mock = MockBackend::new(false);
            tab.live = Some(mock.clone());
            tab.set_checkpoint_dir(Some(tmp.join("ckpt")));
            tab.resume = "gone".into();
            tab.fork_context = "earlier work".into();
            tab.draft = "first".into();
            tab.attachments.push(Attachment { path: "/tmp/a.png".into(), ..Default::default() });
            let emit: Emit = Arc::new(|_| {});
            tab.send(&cfg, emit.clone()).unwrap();
            tab.draft = "second".into();
            tab.send(&cfg, emit.clone()).unwrap();
            tab.event(&end, &cfg, emit);
            assert_eq!(tab.draft, "first\n\nsecond");
            assert_eq!(tab.attachments.len(), 1);
            assert_eq!(tab.fork_context, "earlier work");
            assert!(!tab.running && tab.queue.is_empty());
            assert_eq!(tab.live.is_none(), end["state"] == "exited");
            assert_eq!(tab.resume.is_empty(), end["resume_lost"] == true);
            assert_eq!(mock.sent_prompts().len(), 1);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_replayed_conversation_is_archived_once_and_a_cancelled_permission_forgotten() {
        let tmp = temp_session_dir("replay");
        let cfg = json!({"backend": "acp"});
        let emit: Emit = Arc::new(|_| {});
        let mut tab = Session::new(&cfg);
        tab.set_local_archive_dir(Some(tmp.clone()));
        tab.resume = "s1".into();
        assert!(tab.needs_agent_replay());
        tab.event(&json!({"kind": "user", "text": "old", "replay": true, "archive": true}), &cfg, emit.clone());
        // From disk: already there.
        tab.event(&json!({"kind": "user", "text": "disk", "replay": true}), &cfg, emit.clone());
        let saved = std::fs::read_to_string(tab.archive_path().unwrap()).unwrap();
        assert_eq!(saved.matches("\"old\"").count(), 1);
        assert!(!saved.contains("disk"));
        // Once it has been opened here, restarting the agent must not show it again.
        tab.event(&json!({"kind": "init", "native_id": "s1"}), &cfg, emit.clone());
        assert!(!tab.needs_agent_replay());

        tab.queue_main_permission(&json!({"request_id": "p1", "tool": "Run"}));
        tab.event(&json!({"kind": "permission_cancelled", "request_id": "p1"}), &cfg, emit);
        assert!(tab.pending_main_perms.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn session_end_hooks_run_when_the_agent_exits_by_itself() {
        let tmp = temp_session_dir("session-end");
        let marker = tmp.join("ended");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = tmp.to_string_lossy().into_owned();
        tab.live = Some(MockBackend::new(false));
        let hook = crate::plugins::HookEntry {
            event: "SessionEnd".into(),
            matcher: "*".into(),
            plugin_root: tmp.clone(),
            hooks: vec![crate::plugins::HookCommand {
                kind: "command".into(),
                command: format!("touch '{}'", marker.display()),
                timeout_secs: 5,
            }],
            ..Default::default()
        };
        tab.plugin_registry = Some(crate::plugins::PluginRegistry {
            plugins: vec![crate::plugins::Plugin { enabled: true, hooks: vec![hook], ..Default::default() }],
            ..Default::default()
        });
        tab.trusted_project = true;
        tab.event(&json!({"kind": "state", "state": "exited"}), &cfg, Arc::new(|_| {}));
        let end = Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(Instant::now() < end, "SessionEnd hook did not run");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
