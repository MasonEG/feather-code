//! Collapsible, drag-resizable Right Inspector Sidebar (`Status`, `Subagents`, `Changes`),
//! async/background git status + worktree diff collector, safe revert helpers, and
//! agent file attribution tracking.
//!
//! This module is intentionally decoupled from `Session` internals so it can be wired
//! cleanly via view-model structs and `InspectorCommand` callbacks.

use crate::{git_ops::ContextEntry, markdown, paint, sys, theme, transcript, Theme};
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    dialog, draw,
    enums::{Align, CallbackTrigger, Cursor, Event, Font, FrameType, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::Choice,
    misc::InputChoice,
    prelude::*,
    text::{TextBuffer, TextDisplay, TextEditor, WrapMode},
    window::Window,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    process::Command,
    rc::Rc,
};

pub const MIN_INSPECTOR_WIDTH: i32 = 220;
pub const MAX_INSPECTOR_WIDTH: i32 = 560;
pub const DEFAULT_INSPECTOR_WIDTH: i32 = 320;
const RESIZE_HANDLE_W: i32 = 5;
const MAX_DIFF_BYTES: usize = 256 * 1024;
const MAX_UNTRACKED_BYTES: usize = 64 * 1024;
const MAX_UNTRACKED_LINES: usize = 400;

// ---------------------------------------------------------------------------
// Decoupled View-Model & Command Types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Status,
    Subagents,
    Changes,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InspectorCommand {
    SetBackend(String),
    SetModel(String),
    SetEffort(String),
    SetMode(String),
    SetAgent(String),
    SelectSchema(String),
    OpenSchemas,
    RespondPermission {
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
    RewindCheckpoint(usize),
    SetBudget {
        warn_cost_usd: Option<f64>,
        max_cost_usd: Option<f64>,
        warn_tokens: Option<u64>,
        max_tokens: Option<u64>,
    },
    ClearBudgetCap,
    EditContextFile(PathBuf),
    RevealContextFile(PathBuf),
    WidthPreview(i32),
    WidthCommitted(i32),
    TabChanged(InspectorTab),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingPermissionItem {
    pub request_id: String,
    pub subagent_id: Option<String>,
    pub source_label: String,
    pub tool_name: String,
    pub summary: String,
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InspectorStatusData {
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub mode: String,
    pub plugin_agent: String,
    pub schema_slug: String,
    pub live_locked: bool,
    pub backend_choices: Vec<(String, String)>,
    pub model_choices: Vec<String>,
    pub effort_choices: Vec<(String, String)>,
    pub mode_choices: Vec<(String, String)>,
    pub agent_choices: Vec<String>,
    pub schema_choices: Vec<(String, String)>,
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
    pub budget_warn_cost: Option<f64>,
    pub budget_max_cost: Option<f64>,
    pub budget_warn_tokens: Option<u64>,
    pub budget_max_tokens: Option<u64>,
    pub budget_warned: bool,
    pub budget_exceeded: bool,
    pub plugins_summary: String,
    pub mcp_summary: String,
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentsViewData {
    pub usage_summary: String,
    pub slot_usage: Vec<(String, usize, usize)>,
    pub items: Vec<SubagentListItem>,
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
}

// ---------------------------------------------------------------------------
// Agent File Attribution Tracker
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct AgentAttribution {
    map: HashMap<String, String>,
}

impl AgentAttribution {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Record that `agent_label` modified `file_path` (resolved against `cwd` if relative).
    pub fn record(&mut self, agent_label: &str, file_path: &str, cwd: &str) {
        let label = agent_label.trim();
        let raw = file_path.trim();
        if label.is_empty() || raw.is_empty() {
            return;
        }
        let abs = resolve_path_against_cwd(raw, cwd);
        let lex_key = normalize_lexical(&abs).to_string_lossy().into_owned();
        self.map.insert(lex_key, label.to_string());
        if let Ok(canon) = abs.canonicalize() {
            let canon_key = canon.to_string_lossy().into_owned();
            self.map.insert(canon_key, label.to_string());
        }
    }

    /// Inspect a tool call (`Edit`, `Write`, `MultiEdit`, `NotebookEdit`, `apply_patch`, etc.)
    /// and attribute any modified file paths to `agent_label`.
    pub fn record_tool_file_edit(
        &mut self,
        agent_label: &str,
        tool_name: &str,
        input: &Value,
        cwd: &str,
    ) {
        for path in extract_tool_file_paths(tool_name, input) {
            self.record(agent_label, &path, cwd);
        }
    }

    /// Look up the attributing agent for `abs_path`, falling back to `worktree_label` if present.
    pub fn attribute(&self, abs_path: &Path, worktree_label: Option<&str>) -> String {
        let lex_key = normalize_lexical(abs_path).to_string_lossy().into_owned();
        if let Some(found) = self.map.get(&lex_key) {
            return found.clone();
        }
        if let Ok(canon) = abs_path.canonicalize() {
            let canon_key = canon.to_string_lossy().into_owned();
            if let Some(found) = self.map.get(&canon_key) {
                return found.clone();
            }
        }
        worktree_label.unwrap_or("").to_string()
    }
}

fn resolve_path_against_cwd(raw: &str, cwd: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() || cwd.trim().is_empty() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::RootDir) | None) {
                    if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                        out.pop();
                    } else {
                        out.push(comp);
                    }
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn push_unique(out: &mut Vec<String>, s: &str) {
    let trimmed = s.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn extract_paths_from_patch_text(text: &str, out: &mut Vec<String>) {
    for line in text.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File:",
            "*** Add File:",
            "*** Delete File:",
            "*** Move to:",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                push_unique(out, rest);
            }
        }
        if let Some(rest) = trimmed.strip_prefix("+++ ") {
            let clean = rest.strip_prefix("b/").unwrap_or(rest);
            if clean != "/dev/null" {
                push_unique(out, clean);
            }
        }
    }
}

/// Extract modified file paths from tool call inputs across Claude, Codex, Gemini, and ACP.
pub fn extract_tool_file_paths(tool_name: &str, input: &Value) -> Vec<String> {
    let lower = tool_name.trim().to_ascii_lowercase();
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
            | "create_file"
    );
    if !is_modifying {
        return Vec::new();
    }

    let mut paths = Vec::new();
    if let Some(raw_str) = input.as_str() {
        if lower == "apply_patch" {
            extract_paths_from_patch_text(raw_str, &mut paths);
        } else {
            push_unique(&mut paths, raw_str);
        }
        return paths;
    }

    for key in [
        "file_path",
        "path",
        "notebook_path",
        "target_file",
        "TargetFile",
        "filename",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            push_unique(&mut paths, s);
        }
    }

    for arr_key in ["changes", "edits", "files"] {
        if let Some(arr) = input.get(arr_key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_unique(&mut paths, s);
                } else {
                    for key in ["file_path", "path", "target_file", "TargetFile"] {
                        if let Some(s) = item.get(key).and_then(Value::as_str) {
                            push_unique(&mut paths, s);
                        }
                    }
                }
            }
        }
    }

    if lower == "apply_patch" {
        for key in ["patch", "input", "raw", "diff"] {
            if let Some(s) = input.get(key).and_then(Value::as_str) {
                extract_paths_from_patch_text(s, &mut paths);
            }
        }
    }

    paths
}

// ---------------------------------------------------------------------------
// Git Status Parsing, Snapshot Collection, Path Containment & Revert Helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedStatusLine {
    pub status_code: String,
    pub rel_path: String,
    pub old_path: Option<String>,
    pub is_untracked: bool,
}

fn unquote_git_c_string(s: &str) -> String {
    if !(s.starts_with('"') && s.ends_with('"') && s.len() >= 2) {
        return s.to_string();
    }
    let inner = &s[1..s.len() - 1];
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            match next {
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                b'0'..=b'7' if i + 3 < bytes.len()
                    && (b'0'..=b'7').contains(&bytes[i + 2])
                    && (b'0'..=b'7').contains(&bytes[i + 3]) =>
                {
                    let val = ((next - b'0') << 6)
                        | ((bytes[i + 2] - b'0') << 3)
                        | (bytes[i + 3] - b'0');
                    out.push(val);
                    i += 4;
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `git -c core.quotePath=false status --porcelain=v1 -uall` output.
pub fn parse_git_status_porcelain(output: &str) -> Vec<ParsedStatusLine> {
    let mut entries = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if line.len() < 4 || line.as_bytes()[2] != b' ' {
            continue;
        }
        let status_code = line[0..2].to_string();
        if status_code == "!!" {
            continue;
        }
        let is_untracked = status_code == "??";
        let rest = &line[3..];
        let (rel_path, old_path) = if status_code.starts_with('R') || status_code.starts_with('C') {
            if let Some((old, new)) = rest.rsplit_once(" -> ") {
                (
                    unquote_git_c_string(new),
                    Some(unquote_git_c_string(old)),
                )
            } else {
                (unquote_git_c_string(rest), None)
            }
        } else {
            (unquote_git_c_string(rest), None)
        };
        if rel_path.is_empty() {
            continue;
        }
        entries.push(ParsedStatusLine {
            status_code,
            rel_path,
            old_path,
            is_untracked,
        });
    }
    entries
}

fn cap_text(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut cut = max_bytes;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let omitted = s.len() - cut;
    s.truncate(cut);
    s.push_str(&format!("\n\n… ({omitted} bytes omitted) …\n"));
    s
}

fn preview_untracked_file(abs_path: &Path, rel_path: &str) -> String {
    let Ok(bytes) = std::fs::read(abs_path) else {
        return format!("(untracked file: {rel_path})\n");
    };
    if bytes.is_empty() {
        return format!("--- /dev/null\n+++ b/{rel_path}\n(empty file)\n");
    }
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return format!("(binary untracked file: {rel_path}, {} bytes)\n", bytes.len());
    }
    let capped = if bytes.len() > MAX_UNTRACKED_BYTES {
        &bytes[..MAX_UNTRACKED_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(capped);
    let lines: Vec<&str> = text.lines().take(MAX_UNTRACKED_LINES).collect();
    let total_lines = text.lines().count();
    let mut out = format!(
        "--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if bytes.len() > MAX_UNTRACKED_BYTES || total_lines > MAX_UNTRACKED_LINES {
        out.push_str("… (untracked preview truncated) …\n");
    }
    out
}

fn git_has_head(root: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_git_diff(root: &Path, args: &[&str], rel_path: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .arg("--")
        .arg(rel_path)
        .output();
    match out {
        Ok(o) if o.status.success() || o.status.code() == Some(1) => {
            String::from_utf8_lossy(&o.stdout).into_owned()
        }
        _ => String::new(),
    }
}

fn git_ref_exists(root: &Path, rev: &str) -> bool {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return false;
    }
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", trimmed])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn parse_diff_name_status_z(bytes: &[u8]) -> Vec<(String, String)> {
    let tokens: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let status = &tokens[i];
        if status.starts_with('R') || status.starts_with('C') {
            if i + 2 < tokens.len() {
                out.push((status.clone(), tokens[i + 2].clone()));
                i += 3;
                continue;
            }
        } else if i + 1 < tokens.len() {
            out.push((status.clone(), tokens[i + 1].clone()));
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

fn collect_root_changes(
    root: &Path,
    wt_label: Option<&str>,
    base_oid: Option<&str>,
    attribution: &AgentAttribution,
    entries_out: &mut Vec<ChangeEntry>,
    full_diff_out: &mut String,
) -> Result<(), String> {
    let status_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "-uall",
        ])
        .output()
        .map_err(|e| format!("Failed to run git status: {e}"))?;
    if !status_out.status.success() {
        let stderr = String::from_utf8_lossy(&status_out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git status failed for {}", root.display())
        } else {
            stderr
        });
    }

    let parsed_porcelain = parse_git_status_porcelain(&String::from_utf8_lossy(&status_out.stdout));

    if let Some(base) = base_oid.map(str::trim).filter(|s| git_ref_exists(root, s)) {
        let status_map: HashMap<String, String> = parsed_porcelain
            .iter()
            .filter(|p| !p.is_untracked)
            .map(|p| (p.rel_path.clone(), p.status_code.clone()))
            .collect();

        let ns_out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "core.quotePath=false", "diff", "--name-status", "-z", base])
            .output()
            .map_err(|e| format!("Failed to run git diff --name-status: {e}"))?;

        if ns_out.status.success() {
            for (raw_status, rel_path) in parse_diff_name_status_z(&ns_out.stdout) {
                let abs_path = root.join(&rel_path);
                let status_code = status_map.get(&rel_path).cloned().unwrap_or_else(|| {
                    let ch = raw_status.chars().next().unwrap_or('M');
                    format!("{ch} ")
                });
                let d = run_git_diff(root, &["diff", "--binary", base], &rel_path);
                let diff_text = if d.trim().is_empty() {
                    format!(
                        "({} — no textual diff against base: {})\n",
                        status_code.trim(),
                        rel_path
                    )
                } else {
                    cap_text(d, MAX_DIFF_BYTES)
                };
                let attr = attribution.attribute(&abs_path, wt_label);
                if !full_diff_out.is_empty() && !full_diff_out.ends_with('\n') {
                    full_diff_out.push('\n');
                }
                if let Some(lbl) = wt_label {
                    full_diff_out.push_str(&format!("=== [{lbl}] {rel_path} ===\n"));
                }
                full_diff_out.push_str(&diff_text);

                entries_out.push(ChangeEntry {
                    status_code,
                    rel_path,
                    abs_path,
                    root: root.to_path_buf(),
                    worktree_label: wt_label.map(String::from),
                    attribution: attr,
                    diff_text,
                    is_untracked: false,
                });
            }

            for item in parsed_porcelain.into_iter().filter(|p| p.is_untracked) {
                let abs_path = root.join(&item.rel_path);
                let diff_text = preview_untracked_file(&abs_path, &item.rel_path);
                let attr = attribution.attribute(&abs_path, wt_label);
                if !full_diff_out.is_empty() && !full_diff_out.ends_with('\n') {
                    full_diff_out.push('\n');
                }
                if let Some(lbl) = wt_label {
                    full_diff_out.push_str(&format!("=== [{lbl}] {} ===\n", item.rel_path));
                }
                full_diff_out.push_str(&diff_text);

                entries_out.push(ChangeEntry {
                    status_code: item.status_code,
                    rel_path: item.rel_path,
                    abs_path,
                    root: root.to_path_buf(),
                    worktree_label: wt_label.map(String::from),
                    attribution: attr,
                    diff_text,
                    is_untracked: true,
                });
            }
            return Ok(());
        }
    }

    let has_head = git_has_head(root);
    for item in parsed_porcelain {
        let abs_path = root.join(&item.rel_path);
        let diff_text = if item.is_untracked {
            preview_untracked_file(&abs_path, &item.rel_path)
        } else if has_head {
            let mut d = run_git_diff(root, &["diff", "--binary", "HEAD"], &item.rel_path);
            if d.trim().is_empty() {
                d = run_git_diff(root, &["diff", "--binary", "--cached"], &item.rel_path);
            }
            if d.trim().is_empty() {
                format!(
                    "({} — no textual diff against HEAD: {})\n",
                    item.status_code.trim(),
                    item.rel_path
                )
            } else {
                cap_text(d, MAX_DIFF_BYTES)
            }
        } else {
            let mut combined = run_git_diff(root, &["diff", "--binary", "--cached"], &item.rel_path);
            let unstaged = run_git_diff(root, &["diff", "--binary"], &item.rel_path);
            if !unstaged.trim().is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&unstaged);
            }
            if combined.trim().is_empty() {
                preview_untracked_file(&abs_path, &item.rel_path)
            } else {
                cap_text(combined, MAX_DIFF_BYTES)
            }
        };

        let attr = attribution.attribute(&abs_path, wt_label);
        if !full_diff_out.is_empty() && !full_diff_out.ends_with('\n') {
            full_diff_out.push('\n');
        }
        if let Some(lbl) = wt_label {
            full_diff_out.push_str(&format!("=== [{lbl}] {} ===\n", item.rel_path));
        }
        full_diff_out.push_str(&diff_text);

        entries_out.push(ChangeEntry {
            status_code: item.status_code,
            rel_path: item.rel_path,
            abs_path,
            root: root.to_path_buf(),
            worktree_label: wt_label.map(String::from),
            attribution: attr,
            diff_text,
            is_untracked: item.is_untracked,
        });
    }
    Ok(())
}

/// Collect git status + per-file/full diffs for `cwd` and any isolated worktrees.
pub fn collect_changes_snapshot(
    cwd: &str,
    worktrees: &[(String, PathBuf)],
    attribution: &AgentAttribution,
) -> ChangesSnapshot {
    let converted: Vec<(String, String, PathBuf, Option<String>)> = worktrees
        .iter()
        .map(|(label, path)| (label.clone(), label.clone(), path.clone(), None))
        .collect();
    collect_changes_snapshot_with_base(cwd, &converted, attribution)
}

/// Collect git status + per-file/full diffs for `cwd` and isolated worktrees,
/// diffing each worktree against `base_oid` (with `--binary`) when present.
/// Each tuple in `worktrees` is `(id, label, worktree_path, base_oid)`.
pub fn collect_changes_snapshot_with_base(
    cwd: &str,
    worktrees: &[(String, String, PathBuf, Option<String>)],
    attribution: &AgentAttribution,
) -> ChangesSnapshot {
    let trimmed_cwd = cwd.trim();
    if trimmed_cwd.is_empty() {
        return ChangesSnapshot {
            cwd: String::new(),
            entries: Vec::new(),
            full_diff: String::new(),
            error: Some("No working folder set.".to_string()),
            refreshed_label: "—".to_string(),
            worktrees: Vec::new(),
        };
    }

    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
    let mut main_error: Option<String> = None;
    let mut main_repo_root: Option<PathBuf> = None;

    let top_out = Command::new("git")
        .args(["-C", trimmed_cwd, "rev-parse", "--show-toplevel"])
        .output();
    match top_out {
        Ok(o) if o.status.success() => {
            let repo_root = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
            let canon = repo_root.canonicalize().unwrap_or_else(|_| repo_root.clone());
            seen_roots.insert(canon.clone());
            main_repo_root = Some(canon);
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            main_error = Some(if stderr.is_empty() {
                "Not a git repository.".to_string()
            } else {
                stderr
            });
        }
        Err(e) => {
            main_error = Some(format!("Failed to run git: {e}"));
        }
    }

    let mut wt_targets: Vec<(String, String, PathBuf, Option<String>)> = Vec::new();
    for (id, label, wt_path, base_oid) in worktrees {
        if !wt_path.is_dir() {
            continue;
        }
        let canon = wt_path.canonicalize().unwrap_or_else(|_| wt_path.clone());
        if seen_roots.insert(canon.clone()) {
            wt_targets.push((id.clone(), label.clone(), canon, base_oid.clone()));
        }
    }

    if main_repo_root.is_none() && wt_targets.is_empty() {
        return ChangesSnapshot {
            cwd: trimmed_cwd.to_string(),
            entries: Vec::new(),
            full_diff: String::new(),
            error: main_error.or_else(|| Some("Not a git repository.".to_string())),
            refreshed_label: "Error".to_string(),
            worktrees: Vec::new(),
        };
    }

    let mut entries = Vec::new();
    let mut full_diff = String::new();
    let mut worktree_infos = Vec::new();

    if let Some(ref root) = main_repo_root {
        if let Err(err) = collect_root_changes(
            root,
            None,
            None,
            attribution,
            &mut entries,
            &mut full_diff,
        ) {
            if main_error.is_none() {
                main_error = Some(err);
            }
        }
    }

    let fallback_repo_root = main_repo_root
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| trimmed_cwd.to_string());

    for (id, label, wt_root, base_oid) in wt_targets {
        let before = entries.len();
        if let Err(err) = collect_root_changes(
            &wt_root,
            Some(label.as_str()),
            base_oid.as_deref(),
            attribution,
            &mut entries,
            &mut full_diff,
        ) {
            if main_error.is_none() {
                main_error = Some(err);
            }
        }
        let changed_count = entries.len().saturating_sub(before);
        worktree_infos.push(WorktreeInfo {
            id,
            label,
            repo_root: fallback_repo_root.clone(),
            worktree_path: wt_root.to_string_lossy().into_owned(),
            base_oid,
            changed_count,
        });
    }

    let refreshed_label = if entries.is_empty() {
        "Clean".to_string()
    } else if entries.len() == 1 {
        "1 changed file".to_string()
    } else {
        format!("{} changed files", entries.len())
    };

    let no_entries = entries.is_empty();
    ChangesSnapshot {
        cwd: trimmed_cwd.to_string(),
        entries,
        full_diff: cap_text(full_diff, MAX_DIFF_BYTES * 2),
        error: if no_entries { main_error } else { None },
        refreshed_label,
        worktrees: worktree_infos,
    }
}

/// Validate that `rel_path` is strictly relative and resolves inside canonical `root`.
pub fn validate_path_inside_root(root: &Path, rel_path: &str) -> Result<(PathBuf, PathBuf), String> {
    if rel_path.is_empty() || rel_path.trim().is_empty() {
        return Err("Refusing empty file path".to_string());
    }
    if rel_path.contains('\0') {
        return Err("Refusing file path containing NUL".to_string());
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(format!("Refusing absolute path outside root: {rel_path}"));
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Refusing path traversal outside repository root: {rel_path}"
                ));
            }
        }
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Invalid repository root {}: {e}", root.display()))?;
    let candidate = canon_root.join(rel);

    // Verify deepest existing ancestor is inside canonical root (prevents symlink parent escape).
    let mut probe = candidate.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => {
                return Err(format!(
                    "Path has no valid ancestor inside root: {}",
                    candidate.display()
                ));
            }
        }
    }
    let canon_ancestor = probe
        .canonicalize()
        .map_err(|e| format!("Failed to resolve path {}: {e}", probe.display()))?;
    if !canon_ancestor.starts_with(&canon_root) {
        return Err(format!(
            "Refusing to access path outside {}: {}",
            canon_root.display(),
            canon_ancestor.display()
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if !meta.file_type().is_symlink() {
            let canon_file = candidate
                .canonicalize()
                .map_err(|e| format!("Failed to resolve {}: {e}", candidate.display()))?;
            if !canon_file.starts_with(&canon_root) {
                return Err(format!(
                    "Refusing to access path outside {}: {}",
                    canon_root.display(),
                    canon_file.display()
                ));
            }
        }
    }
    Ok((canon_root, candidate))
}

fn git_file_in_head(root: &Path, rel_path: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e"])
        .arg(format!("HEAD:{rel_path}"))
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Safely revert a changed file inside `root`.
/// - Validates path containment inside `root`.
/// - Untracked (`??`): moves to Trash via `sys::trash`.
/// - Staged-new (`A ` / `AM` / etc., or renamed target not in `HEAD`): unstages (`git reset HEAD`
///   or `git rm --cached -f` when no `HEAD` exists) and moves to Trash via `sys::trash`.
/// - Tracked in `HEAD` (`M`, `D`, `MM`, etc.): restores index & worktree via `git checkout HEAD --`.
pub fn revert_changed_file(
    root: &Path,
    rel_path: &str,
    status_code: &str,
    is_untracked: bool,
) -> Result<(), String> {
    let (canon_root, abs_path) = validate_path_inside_root(root, rel_path)?;

    if is_untracked || status_code == "??" {
        if std::fs::symlink_metadata(&abs_path).is_ok() {
            sys::trash(&[abs_path])?;
        }
        return Ok(());
    }

    let is_new_staged = status_code.starts_with('A')
        || ((status_code.starts_with('R') || status_code.starts_with('C'))
            && !git_file_in_head(&canon_root, rel_path));

    if is_new_staged {
        let out = if git_has_head(&canon_root) {
            Command::new("git")
                .arg("-C")
                .arg(&canon_root)
                .args(["reset", "HEAD", "--", rel_path])
                .output()
        } else {
            Command::new("git")
                .arg("-C")
                .arg(&canon_root)
                .args(["rm", "--cached", "-f", "--", rel_path])
                .output()
        }
        .map_err(|e| format!("Failed to unstage {rel_path}: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git unstage failed for {rel_path}: {stderr}"));
        }
        if std::fs::symlink_metadata(&abs_path).is_ok() {
            sys::trash(&[abs_path])?;
        }
        return Ok(());
    }

    let out = if git_has_head(&canon_root) {
        Command::new("git")
            .arg("-C")
            .arg(&canon_root)
            .args(["checkout", "HEAD", "--", rel_path])
            .output()
    } else {
        Command::new("git")
            .arg("-C")
            .arg(&canon_root)
            .args(["checkout", "--", rel_path])
            .output()
    }
    .map_err(|e| format!("Failed to run git checkout: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git checkout failed for {rel_path}: {stderr}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Formatting Helpers
// ---------------------------------------------------------------------------

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

fn escape_menu_label(label: &str) -> String {
    label
        .replace(['|', '\t'], " ")
        .replace('\\', "\\\\")
        .replace('/', "\\/")
        .replace('&', "&&")
}

fn format_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_duration_ms(ms: u64) -> String {
    if ms == 0 {
        "—".to_string()
    } else if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_rss_kb(rss_kb: Option<u64>) -> String {
    match rss_kb {
        None => "—".to_string(),
        Some(kb) if kb >= 1024 => format!("{:.1} MiB", kb as f64 / 1024.0),
        Some(kb) => format!("{kb} KiB"),
    }
}

// ---------------------------------------------------------------------------
// Pure View-Model Helpers (Test Seams)
// ---------------------------------------------------------------------------

pub const PERM_BEHAVIOR_ALLOW: &str = "allow";
pub const PERM_BEHAVIOR_ALWAYS: &str = "always";
pub const PERM_BEHAVIOR_DENY: &str = "deny";

/// Canonical permission response behavior values expected by `Backend::respond` and `Orchestrator`.
pub fn permission_button_behaviors() -> [&'static str; 3] {
    [PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY]
}

/// Return `true` when git porcelain v1 `status_code` indicates staged index changes.
pub fn is_entry_staged(status_code: &str) -> bool {
    let Some(&x) = status_code.as_bytes().first() else {
        return false;
    };
    x != b' ' && x != b'?'
}

/// Produce `(display_text, style_text)` with guaranteed equal UTF-8 byte lengths.
pub fn compute_diff_display_buffers(
    diff_text: &str,
    is_diff: bool,
    is_error: bool,
) -> (String, String) {
    let sanitized = if diff_text.contains('\0') {
        std::borrow::Cow::Owned(diff_text.replace('\0', "?"))
    } else {
        std::borrow::Cow::Borrowed(diff_text)
    };
    if sanitized.is_empty() {
        return (String::new(), String::new());
    }
    if is_diff {
        let (text, styles) = markdown::highlight_diff(&sanitized);
        debug_assert_eq!(text.len(), styles.len());
        (text, styles)
    } else {
        let style_ch = if is_error {
            markdown::ERROR
        } else {
            markdown::DIM
        };
        let styles: String = std::iter::repeat_n(style_ch, sanitized.len()).collect();
        debug_assert_eq!(sanitized.len(), styles.len());
        (sanitized.into_owned(), styles)
    }
}

/// Parse user-entered budget text fields into `BudgetInputValues`.
pub fn parse_budget_inputs(
    warn_cost: &str,
    max_cost: &str,
    warn_tokens: &str,
    max_tokens: &str,
) -> Result<BudgetInputValues, String> {
    let parse_opt_f64 = |raw: &str, label: &str| -> Result<Option<f64>, String> {
        let t = raw.trim().trim_start_matches('$').trim();
        if t.is_empty() {
            return Ok(None);
        }
        let v: f64 = t
            .parse()
            .map_err(|_| format!("Invalid {label}: '{raw}'"))?;
        if !v.is_finite() || v <= 0.0 {
            return Err(format!("{label} must be a positive number"));
        }
        Ok(Some(v))
    };
    let parse_opt_u64 = |raw: &str, label: &str| -> Result<Option<u64>, String> {
        let cleaned = raw.trim().replace([',', '_'], "");
        if cleaned.is_empty() {
            return Ok(None);
        }
        let v: u64 = cleaned
            .parse()
            .map_err(|_| format!("Invalid {label}: '{raw}'"))?;
        if v == 0 {
            return Err(format!("{label} must be greater than 0"));
        }
        Ok(Some(v))
    };

    let warn_cost_usd = parse_opt_f64(warn_cost, "Warn cost (USD)")?;
    let max_cost_usd = parse_opt_f64(max_cost, "Max cost (USD)")?;
    let warn_tokens_val = parse_opt_u64(warn_tokens, "Warn tokens")?;
    let max_tokens_val = parse_opt_u64(max_tokens, "Max tokens")?;

    if let (Some(w), Some(m)) = (warn_cost_usd, max_cost_usd) {
        if w > m {
            return Err("Warn cost cannot exceed max cost".to_string());
        }
    }
    if let (Some(w), Some(m)) = (warn_tokens_val, max_tokens_val) {
        if w > m {
            return Err("Warn tokens cannot exceed max tokens".to_string());
        }
    }

    Ok(BudgetInputValues {
        warn_cost_usd,
        max_cost_usd,
        warn_tokens: warn_tokens_val,
        max_tokens: max_tokens_val,
    })
}

/// Format the budget/guardrail line and theme color key (`"bad"`, `"exec"`, or `"dim"`).
pub fn format_budget_status_line(data: &InspectorStatusData) -> (String, &'static str) {
    let billed = if data.billed_tokens > 0 {
        data.billed_tokens
    } else {
        data.input_tokens.saturating_add(data.output_tokens)
    };
    let billed_str = format_commas(billed);

    let mut caps = Vec::new();
    if let Some(m) = data.budget_max_cost {
        caps.push(format!("max ${m:.2}"));
    } else if let Some(w) = data.budget_warn_cost {
        caps.push(format!("warn ${w:.2}"));
    }
    if let Some(m) = data.budget_max_tokens {
        caps.push(format!("max {} tok", format_commas(m)));
    } else if let Some(w) = data.budget_warn_tokens {
        caps.push(format!("warn {} tok", format_commas(w)));
    }

    let cap_part = if caps.is_empty() {
        "No budget cap".to_string()
    } else {
        caps.join(" / ")
    };

    if data.budget_exceeded {
        (
            format!("CAP EXCEEDED · Billed: {billed_str} tok ({cap_part})"),
            "bad",
        )
    } else if data.budget_warned {
        (
            format!("Budget warning · Billed: {billed_str} tok ({cap_part})"),
            "exec",
        )
    } else {
        (format!("Billed: {billed_str} tok · {cap_part}"), "dim")
    }
}

pub fn format_checkpoint_row(cp: &CheckpointListItem) -> String {
    let ts = if cp.timestamp_label.trim().is_empty() {
        String::new()
    } else {
        format!(" · {}", cp.timestamp_label.trim())
    };
    let fs_note = if cp.has_storage { "" } else { " [no fs]" };
    format!("Turn {} · {}{ts}{fs_note}", cp.turn_index, cp.label)
}

pub fn format_context_row(entry: &ContextEntry) -> String {
    let marker = if entry.active_for_backend { "●" } else { "○" };
    format!(
        "{marker} [{}] {} ({})",
        entry.kind.as_str(),
        entry.label,
        entry.scope
    )
}

// ---------------------------------------------------------------------------
// FLTK Right Inspector Widget
// ---------------------------------------------------------------------------

struct ChoiceState {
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
    selected_perm_key: Option<(Option<String>, String)>,
    budget_current: BudgetInputValues,
    budget_warned: bool,
    budget_exceeded: bool,
    checkpoints: Vec<CheckpointListItem>,
    selected_checkpoint_turn: Option<usize>,
    context_entries: Vec<ContextEntry>,
    selected_context_path: Option<PathBuf>,

    // Subagents tab state
    subagents: Vec<SubagentListItem>,
    selected_subagent_key: Option<(bool, String)>,
    last_subagent_text: String,

    // Changes tab state
    changes: ChangesSnapshot,
    wt_state: ChoiceState,
    selected_wt_id: Option<String>,
    selected_change_key: Option<(PathBuf, String)>,
    last_diff_text: String,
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
            selected_perm_key: None,
            budget_current: BudgetInputValues::default(),
            budget_warned: false,
            budget_exceeded: false,
            checkpoints: Vec::new(),
            selected_checkpoint_turn: None,
            context_entries: Vec::new(),
            selected_context_path: None,
            subagents: Vec::new(),
            selected_subagent_key: None,
            last_subagent_text: String::new(),
            changes: ChangesSnapshot::default(),
            wt_state: ChoiceState {
                values: Vec::new(),
                labels: Vec::new(),
            },
            selected_wt_id: None,
            selected_change_key: None,
            last_diff_text: String::new(),
        }
    }
}

pub struct Inspector {
    pub root: Group,
    pub resize_handle: Frame,

    tab_status: Button,
    tab_subagents: Button,
    tab_changes: Button,

    // Status tab widgets
    status_scroll: Scroll,
    lbl_backend: Frame,
    choice_backend: Choice,
    lbl_model: Frame,
    input_model: InputChoice,
    lbl_effort: Frame,
    choice_effort: Choice,
    lbl_mode: Frame,
    choice_mode: Choice,
    lbl_agent: Frame,
    choice_agent: Choice,
    lbl_schema: Frame,
    choice_schema: Choice,
    btn_manage_schemas: Button,

    card_session: Frame,
    hdr_session: Frame,
    lbl_state: Frame,
    lbl_session_id: Frame,
    lbl_pid_mem: Frame,

    card_usage: Frame,
    hdr_usage: Frame,
    lbl_tokens: Frame,
    lbl_cache_tokens: Frame,
    lbl_cost_dur: Frame,
    lbl_budget: Frame,
    btn_budget: Button,
    btn_clear_budget: Button,
    lbl_rate_limits: Frame,

    card_ext: Frame,
    hdr_ext: Frame,
    lbl_plugins: Frame,
    lbl_mcp: Frame,

    card_perms: Frame,
    hdr_perms: Frame,
    lbl_perms_empty: Frame,
    list_perms: HoldBrowser,
    lbl_perm_detail: Frame,
    btn_perm_allow: Button,
    btn_perm_always: Button,
    btn_perm_deny: Button,

    card_checkpoints: Frame,
    hdr_checkpoints: Frame,
    lbl_checkpoints_empty: Frame,
    list_checkpoints: HoldBrowser,
    btn_rewind_checkpoint: Button,

    card_context: Frame,
    hdr_context: Frame,
    lbl_context_empty: Frame,
    list_context: HoldBrowser,
    btn_ctx_edit: Button,
    btn_ctx_reveal: Button,

    // Subagents tab widgets
    subagents_group: Group,
    card_sub_usage: Frame,
    lbl_sub_usage: Frame,
    lbl_sub_slots: Frame,
    list_subagents: HoldBrowser,
    lbl_sub_meta: Frame,
    sub_display: TextDisplay,
    sub_buf: TextBuffer,
    input_sub_msg: Input,
    btn_sub_msg: Button,
    btn_sub_stop: Button,
    btn_sub_copy: Button,
    btn_sub_open: Button,

    // Changes tab widgets
    changes_group: Group,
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

    state: Rc<RefCell<SharedState>>,
    #[allow(dead_code)]
    on_cmd: Rc<RefCell<Box<dyn FnMut(InspectorCommand)>>>,
}

fn make_row_label(text: &str) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

fn make_card() -> Frame {
    let mut f = Frame::default();
    f.set_frame(FrameType::NoBox);
    f
}

fn make_card_header(text: &str) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f
}

fn make_info_line(wrap: bool) -> Frame {
    let mut f = Frame::default();
    f.set_align(if wrap {
        Align::Left | Align::Top | Align::Inside | Align::Wrap
    } else {
        Align::Left | Align::Inside | Align::Clip
    });
    f
}

fn style_browser(b: &mut HoldBrowser, t: &Theme) {
    b.set_color(t.color("field"));
    b.set_label_color(t.color("field_fg"));
    b.set_selection_color(t.color("sel_bg"));
    b.set_text_size((t.size - 1).max(11));
    b.set_frame(FrameType::ThinDownBox);
    b.set_scrollbar_size((t.size - 2).clamp(9, 16));
}

fn style_text_display(d: &mut TextDisplay, t: &Theme, mono: bool) {
    d.set_frame(FrameType::ThinDownBox);
    d.set_color(t.color("field"));
    d.set_text_color(t.color("field_fg"));
    d.set_selection_color(t.color("sel_bg"));
    d.set_text_font(if mono { Font::Courier } else { Font::Helvetica });
    d.set_text_size((t.size - 1).max(11));
    d.set_scrollbar_size((t.size - 2).clamp(9, 16));
}

impl Inspector {
    pub fn new<F>(on_command: F) -> Self
    where
        F: FnMut(InspectorCommand) + 'static,
    {
        let on_cmd: Rc<RefCell<Box<dyn FnMut(InspectorCommand)>>> =
            Rc::new(RefCell::new(Box::new(on_command)));
        let state = Rc::new(RefCell::new(SharedState::default()));

        let root = Group::default();
        root.begin();

        let mut resize_handle = Frame::default();
        resize_handle.set_tooltip("Drag to resize inspector");

        let mut tab_status = Button::default().with_label("Status");
        let mut tab_subagents = Button::default().with_label("Subagents");
        let mut tab_changes = Button::default().with_label("Changes");
        for b in [&mut tab_status, &mut tab_subagents, &mut tab_changes] {
            b.clear_visible_focus();
        }

        // --- Status Tab ---
        let mut status_scroll = Scroll::default();
        status_scroll.set_type(ScrollType::Vertical);
        status_scroll.begin();

        let lbl_backend = make_row_label("Backend");
        let mut choice_backend = Choice::default();
        choice_backend.set_tooltip("Active session backend");

        let lbl_model = make_row_label("Model");
        let mut input_model = InputChoice::default();
        input_model.set_tooltip("Model ID (blank or Default for backend default)");
        input_model.set_trigger(CallbackTrigger::Release | CallbackTrigger::EnterKey);
        input_model
            .input()
            .set_trigger(CallbackTrigger::Release | CallbackTrigger::EnterKey);

        let lbl_effort = make_row_label("Effort");
        let mut choice_effort = Choice::default();
        choice_effort.set_tooltip("Reasoning effort level");

        let lbl_mode = make_row_label("Mode");
        let mut choice_mode = Choice::default();
        choice_mode.set_tooltip("Permission / approval mode");

        let lbl_agent = make_row_label("Agent");
        let mut choice_agent = Choice::default();
        choice_agent.set_tooltip("Claude plugin/standalone agent");

        let lbl_schema = make_row_label("Schema");
        let mut choice_schema = Choice::default();
        choice_schema.set_tooltip("Multi-agent orchestration schema");
        let mut btn_manage_schemas = Button::default().with_label("Manage…");
        btn_manage_schemas.set_tooltip("Open Multi-Agent Schema Manager");

        let card_session = make_card();
        let hdr_session = make_card_header("Live Session");
        let lbl_state = make_info_line(false);
        let lbl_session_id = make_info_line(false);
        let lbl_pid_mem = make_info_line(false);

        let card_usage = make_card();
        let hdr_usage = make_card_header("Tokens, Cost & Rate Limits");
        let lbl_tokens = make_info_line(false);
        let lbl_cache_tokens = make_info_line(false);
        let lbl_cost_dur = make_info_line(false);
        let lbl_budget = make_info_line(true);
        let mut btn_budget = Button::default().with_label("Budget…");
        btn_budget.set_tooltip("Configure session cost & token guardrails");
        let mut btn_clear_budget = Button::default().with_label("Raise / Clear Cap");
        btn_clear_budget.set_tooltip("Clear or raise active cost/token cap");
        btn_clear_budget.deactivate();
        let lbl_rate_limits = make_info_line(true);

        let card_ext = make_card();
        let hdr_ext = make_card_header("Plugins & MCP");
        let lbl_plugins = make_info_line(true);
        let lbl_mcp = make_info_line(true);

        let card_perms = make_card();
        let hdr_perms = make_card_header("Pending Permissions");
        let mut lbl_perms_empty = make_info_line(false);
        lbl_perms_empty.set_label("No pending permission requests.");
        let list_perms = HoldBrowser::default();
        let lbl_perm_detail = make_info_line(true);
        let btn_perm_allow = Button::default().with_label("Allow");
        let btn_perm_always = Button::default().with_label("Always");
        let btn_perm_deny = Button::default().with_label("Deny");

        let card_checkpoints = make_card();
        let hdr_checkpoints = make_card_header("Turn Checkpoints");
        let mut lbl_checkpoints_empty = make_info_line(false);
        lbl_checkpoints_empty.set_label("No turn checkpoints yet.");
        let list_checkpoints = HoldBrowser::default();
        let mut btn_rewind_checkpoint = Button::default().with_label("Rewind to Before Turn");
        btn_rewind_checkpoint.set_tooltip("Restore files and transcript to before selected turn");
        btn_rewind_checkpoint.deactivate();

        let card_context = make_card();
        let hdr_context = make_card_header("Active Context & Rules");
        let mut lbl_context_empty = make_info_line(false);
        lbl_context_empty.set_label("No context or rule files found.");
        let list_context = HoldBrowser::default();
        let mut btn_ctx_edit = Button::default().with_label("Edit…");
        btn_ctx_edit.set_tooltip("Open selected context or rule file in editor");
        btn_ctx_edit.deactivate();
        let mut btn_ctx_reveal = Button::default().with_label("Reveal");
        btn_ctx_reveal.set_tooltip("Reveal selected file in file manager");
        btn_ctx_reveal.deactivate();

        status_scroll.end();

        // --- Subagents Tab ---
        let mut subagents_group = Group::default();
        subagents_group.begin();

        let card_sub_usage = make_card();
        let lbl_sub_usage = make_info_line(false);
        let lbl_sub_slots = make_info_line(true);
        let list_subagents = HoldBrowser::default();
        let lbl_sub_meta = make_info_line(false);

        let mut sub_buf = TextBuffer::default();
        sub_buf.can_undo(false);
        let mut sub_display = TextDisplay::default();
        sub_display.set_buffer(sub_buf.clone());
        sub_display.wrap_mode(WrapMode::AtBounds, 0);
        sub_display.show_cursor(false);

        let mut input_sub_msg = Input::default();
        input_sub_msg.set_tooltip("Send follow-up message to selected orchestrated subagent");
        let mut btn_sub_msg = Button::default().with_label("Message");
        btn_sub_msg.set_tooltip("Send follow-up message (or prompt if input is empty)");
        let mut btn_sub_stop = Button::default().with_label("Stop");
        btn_sub_stop.set_tooltip("Stop selected running subagent");
        let mut btn_sub_copy = Button::default().with_label("Copy output");
        btn_sub_copy.set_tooltip("Copy selected subagent transcript/output");
        let mut btn_sub_open = Button::default().with_label("Open in tab");
        btn_sub_open.set_tooltip("Open selected subagent in a new tab");

        subagents_group.end();
        subagents_group.hide();

        // --- Changes Tab ---
        let mut changes_group = Group::default();
        changes_group.begin();

        let lbl_chg_summary = make_info_line(false);
        let mut btn_chg_refresh = Button::default().with_label("Refresh");
        btn_chg_refresh.set_tooltip("Refresh git status and diffs");

        let mut choice_wt = Choice::default();
        choice_wt.set_tooltip("Select isolated subagent worktree");
        let mut btn_wt_apply = Button::default().with_label("Apply");
        btn_wt_apply.set_tooltip("Apply selected worktree changes to repository");
        let mut btn_wt_patch = Button::default().with_label("Save Patch…");
        btn_wt_patch.set_tooltip("Export worktree changes as a git patch file");
        let mut btn_wt_discard = Button::default().with_label("Discard");
        btn_wt_discard.set_tooltip("Discard and remove selected worktree");

        let list_changes = HoldBrowser::default();
        let lbl_chg_meta = make_info_line(false);

        let mut chg_buf = TextBuffer::default();
        chg_buf.can_undo(false);
        let mut chg_styles = TextBuffer::default();
        chg_styles.can_undo(false);
        let mut chg_display = TextDisplay::default();
        chg_display.set_buffer(chg_buf.clone());
        chg_display.wrap_mode(WrapMode::AtBounds, 0);
        chg_display.show_cursor(false);

        let mut btn_chg_copy = Button::default().with_label("Copy diff");
        btn_chg_copy.set_tooltip("Copy diff preview to clipboard");
        let mut btn_chg_open = Button::default().with_label("Open file");
        btn_chg_open.set_tooltip("Open/reveal selected file");
        let mut btn_chg_revert = Button::default().with_label("Revert file");
        btn_chg_revert.set_tooltip("Discard changes to selected file");

        let mut btn_chg_stage = Button::default().with_label("Stage");
        btn_chg_stage.set_tooltip("Stage or unstage selected file");
        btn_chg_stage.deactivate();
        let mut btn_chg_stage_all = Button::default().with_label("Stage All");
        btn_chg_stage_all.set_tooltip("Stage all repository changes");
        let mut btn_chg_unstage_all = Button::default().with_label("Unstage All");
        btn_chg_unstage_all.set_tooltip("Unstage all staged changes");
        let mut btn_chg_commits = Button::default().with_label("Commits…");
        btn_chg_commits.set_tooltip("Browse recent commits and diffs");

        let mut input_commit_msg = Input::default();
        input_commit_msg.set_tooltip("Commit message for staged changes");
        let mut btn_chg_draft = Button::default().with_label("Draft");
        btn_chg_draft.set_tooltip("Draft commit message from current diff");
        let mut btn_chg_commit = Button::default().with_label("Commit");
        btn_chg_commit.set_tooltip("Commit staged changes");

        changes_group.end();
        changes_group.hide();

        root.end();

        let mut insp = Self {
            root,
            resize_handle,
            tab_status,
            tab_subagents,
            tab_changes,
            status_scroll,
            lbl_backend,
            choice_backend,
            lbl_model,
            input_model,
            lbl_effort,
            choice_effort,
            lbl_mode,
            choice_mode,
            lbl_agent,
            choice_agent,
            lbl_schema,
            choice_schema,
            btn_manage_schemas,
            card_session,
            hdr_session,
            lbl_state,
            lbl_session_id,
            lbl_pid_mem,
            card_usage,
            hdr_usage,
            lbl_tokens,
            lbl_cache_tokens,
            lbl_cost_dur,
            lbl_budget,
            btn_budget,
            btn_clear_budget,
            lbl_rate_limits,
            card_ext,
            hdr_ext,
            lbl_plugins,
            lbl_mcp,
            card_perms,
            hdr_perms,
            lbl_perms_empty,
            list_perms,
            lbl_perm_detail,
            btn_perm_allow,
            btn_perm_always,
            btn_perm_deny,
            card_checkpoints,
            hdr_checkpoints,
            lbl_checkpoints_empty,
            list_checkpoints,
            btn_rewind_checkpoint,
            card_context,
            hdr_context,
            lbl_context_empty,
            list_context,
            btn_ctx_edit,
            btn_ctx_reveal,
            subagents_group,
            card_sub_usage,
            lbl_sub_usage,
            lbl_sub_slots,
            list_subagents,
            lbl_sub_meta,
            sub_display,
            sub_buf,
            input_sub_msg,
            btn_sub_msg,
            btn_sub_stop,
            btn_sub_copy,
            btn_sub_open,
            changes_group,
            lbl_chg_summary,
            btn_chg_refresh,
            choice_wt,
            btn_wt_apply,
            btn_wt_patch,
            btn_wt_discard,
            list_changes,
            lbl_chg_meta,
            chg_display,
            chg_buf,
            chg_styles,
            btn_chg_copy,
            btn_chg_open,
            btn_chg_revert,
            btn_chg_stage,
            btn_chg_stage_all,
            btn_chg_unstage_all,
            btn_chg_commits,
            input_commit_msg,
            btn_chg_draft,
            btn_chg_commit,
            state,
            on_cmd,
        };

        insp.wire_callbacks();
        insp
    }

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
                let prompt = format!(
                    "Rewind files and transcript to before Turn {}?\n\n{}",
                    cp.turn_index, cp.label
                );
                if dialog::choice2_default(&theme::safe_dialog_text(&prompt), "Cancel", "Rewind", "")
                    == Some(1)
                {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::RewindCheckpoint(cp.turn_index));
                    }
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
            let mut lbl = self.lbl_perm_detail.clone();
            let mut b_allow = self.btn_perm_allow.clone();
            let mut b_always = self.btn_perm_always.clone();
            let mut b_deny = self.btn_perm_deny.clone();
            self.list_perms.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                if line > 0 {
                    if let Some(item) = s.pending_permissions.get((line - 1) as usize).cloned() {
                        s.selected_perm_key =
                            Some((item.subagent_id.clone(), item.request_id.clone()));
                        lbl.set_label(&esc(&format!(
                            "[{}] {} — {}",
                            item.source_label, item.tool_name, item.summary
                        )));
                        b_allow.activate();
                        b_always.activate();
                        b_deny.activate();
                        lbl.redraw();
                        return;
                    }
                }
                lbl.set_label("");
                b_allow.deactivate();
                b_always.deactivate();
                b_deny.deactivate();
                lbl.redraw();
            });
        }
        for (btn, behavior) in [
            (&mut self.btn_perm_allow, PERM_BEHAVIOR_ALLOW),
            (&mut self.btn_perm_always, PERM_BEHAVIOR_ALWAYS),
            (&mut self.btn_perm_deny, PERM_BEHAVIOR_DENY),
        ] {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_perms.clone();
            let beh = behavior.to_string();
            btn.set_callback(move |_| {
                let line = list.value();
                let item = {
                    let s = st.borrow();
                    if line > 0 {
                        s.pending_permissions.get((line - 1) as usize).cloned()
                    } else {
                        s.pending_permissions.first().cloned()
                    }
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

        // 5. Subagents Tab callbacks
        {
            let st = self.state.clone();
            let mut lbl_meta = self.lbl_sub_meta.clone();
            let mut buf = self.sub_buf.clone();
            let mut disp = self.sub_display.clone();
            let mut inp_msg = self.input_sub_msg.clone();
            let mut b_msg = self.btn_sub_msg.clone();
            let mut b_stop = self.btn_sub_stop.clone();
            let mut b_copy = self.btn_sub_copy.clone();
            let mut b_open = self.btn_sub_open.clone();
            self.list_subagents.set_callback(move |br| {
                let line = br.value();
                let mut s = st.borrow_mut();
                if line > 0 {
                    if let Some(item) = s.subagents.get((line - 1) as usize).cloned() {
                        s.selected_subagent_key = Some((item.is_native, item.id.clone()));
                        let text = format_subagent_detail_text(&item);
                        s.last_subagent_text = text.clone();
                        drop(s);
                        update_subagent_widgets(
                            Some(&item),
                            &text,
                            true,
                            &mut lbl_meta,
                            &mut buf,
                            &mut disp,
                            &mut inp_msg,
                            &mut b_msg,
                            &mut b_stop,
                            &mut b_copy,
                            &mut b_open,
                        );
                        return;
                    }
                }
                s.selected_subagent_key = None;
                s.last_subagent_text.clear();
                drop(s);
                update_subagent_widgets(
                    None,
                    "",
                    false,
                    &mut lbl_meta,
                    &mut buf,
                    &mut disp,
                    &mut inp_msg,
                    &mut b_msg,
                    &mut b_stop,
                    &mut b_copy,
                    &mut b_open,
                );
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            let mut inp = self.input_sub_msg.clone();
            self.input_sub_msg.handle(move |w, ev| {
                if ev == Event::KeyDown && matches!(app::event_key(), Key::Enter | Key::KPEnter) {
                    let text = w.value().trim().to_string();
                    if text.is_empty() {
                        return true;
                    }
                    let line = list.value();
                    if line <= 0 {
                        return true;
                    }
                    let item = st.borrow().subagents.get((line - 1) as usize).cloned();
                    if let Some(it) = item.filter(|i| !i.is_native) {
                        w.set_value("");
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::MessageSubagent {
                                id: it.id,
                                is_native: it.is_native,
                                text,
                            });
                        }
                    }
                    return true;
                }
                false
            });
            let st2 = self.state.clone();
            let cmd_cb2 = self.on_cmd.clone();
            let list2 = self.list_subagents.clone();
            self.btn_sub_msg.set_callback(move |_| {
                let line = list2.value();
                if line <= 0 {
                    return;
                }
                let item = st2.borrow().subagents.get((line - 1) as usize).cloned();
                let Some(it) = item.filter(|i| !i.is_native) else {
                    return;
                };
                let inline_text = inp.value().trim().to_string();
                let text = if !inline_text.is_empty() {
                    inp.set_value("");
                    inline_text
                } else {
                    let Some(entered) = dialog::input_default("Message subagent", "") else {
                        return;
                    };
                    let t = entered.trim().to_string();
                    if t.is_empty() {
                        return;
                    }
                    t
                };
                if let Ok(mut cb) = cmd_cb2.try_borrow_mut() {
                    (cb)(InspectorCommand::MessageSubagent {
                        id: it.id,
                        is_native: it.is_native,
                        text,
                    });
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_stop.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize).cloned() {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::StopSubagent {
                            id: it.id,
                            is_native: it.is_native,
                        });
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_copy.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize) {
                    let text = if !it.output.is_empty() {
                        &it.output
                    } else {
                        &it.transcript
                    };
                    app::copy(text);
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_open.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize).cloned() {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::OpenSubagentTab {
                            id: it.id,
                            is_native: it.is_native,
                        });
                    }
                }
            });
        }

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
                    let diff = entry.diff_text.clone();
                    s.last_diff_text = diff.clone();
                    drop(s);
                    update_changes_widgets(
                        Some(&entry),
                        &diff,
                        true,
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
                };
                let Some(entry) = entry else {
                    return;
                };
                if let Err(err) = validate_path_inside_root(&entry.root, &entry.rel_path) {
                    dialog::alert_default(&theme::safe_dialog_text(&err));
                    return;
                }
                let prompt = if entry.is_untracked {
                    format!("Move untracked file to Trash?\n\n{}", entry.rel_path)
                } else if entry.status_code.starts_with('A') {
                    format!(
                        "Unstage and move newly added file to Trash?\n\n{}",
                        entry.rel_path
                    )
                } else {
                    format!(
                        "Revert uncommitted changes to this file?\n\n{}",
                        entry.rel_path
                    )
                };
                if dialog::choice2_default(&theme::safe_dialog_text(&prompt), "Cancel", "Revert", "")
                    == Some(1)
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
                let cmd = if is_entry_staged(&entry.status_code) {
                    InspectorCommand::UnstageFile(entry.rel_path)
                } else {
                    InspectorCommand::StageFile(entry.rel_path)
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

    pub fn apply_theme(&mut self, t: &Theme) {
        self.state.borrow_mut().theme = Some(t.clone());

        self.root.set_frame(FrameType::FlatBox);
        self.root.set_color(t.color("panel"));

        self.status_scroll.set_frame(FrameType::NoBox);
        self.status_scroll.set_color(t.color("panel"));
        self.status_scroll.set_scrollbar_size((t.size - 2).clamp(9, 16));
        self.subagents_group.set_frame(FrameType::NoBox);
        self.subagents_group.set_color(t.color("panel"));
        self.changes_group.set_frame(FrameType::NoBox);
        self.changes_group.set_color(t.color("panel"));

        // Left-edge resize handle divider
        {
            let theme = t.clone();
            self.resize_handle.set_frame(FrameType::NoBox);
            self.resize_handle.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                draw::draw_rect_fill(x, y, w, h, theme.color("panel"));
                let hovered = app::event_inside_widget(f);
                draw::draw_rect_fill(
                    x,
                    y,
                    if hovered { 2 } else { 1 },
                    h,
                    theme.color(if hovered { "accent" } else { "grid" }),
                );
            });
        }

        // Top tab buttons
        for (btn, tab_kind) in [
            (&mut self.tab_status, InspectorTab::Status),
            (&mut self.tab_subagents, InspectorTab::Subagents),
            (&mut self.tab_changes, InspectorTab::Changes),
        ] {
            let st = self.state.clone();
            let theme = t.clone();
            btn.set_frame(FrameType::NoBox);
            btn.handle(|w, ev| {
                if matches!(ev, Event::Enter | Event::Leave | Event::Focus | Event::Unfocus) {
                    w.redraw();
                }
                false
            });
            btn.draw(move |b| {
                let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
                let active = st.borrow().active_tab == tab_kind;
                let hover = app::event_inside_widget(b);
                let bg = if active {
                    theme.color("bg")
                } else if hover {
                    theme.color("section")
                } else {
                    theme.color("panel")
                };
                paint::surface(x, y, w, h, bg, theme.color("outline"), theme.radius);
                if active {
                    draw::draw_rect_fill(x + 2, y + h - 2, (w - 4).max(1), 2, theme.color("accent"));
                }
                draw::set_font(
                    if active {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    (theme.size - 1).max(11),
                );
                paint::label(
                    &b.label(),
                    x + 2,
                    y,
                    w - 4,
                    h,
                    theme.color(if active { "text" } else { "dim" }),
                    Align::Center,
                );
            });
        }

        // Row labels
        for lbl in [
            &mut self.lbl_backend,
            &mut self.lbl_model,
            &mut self.lbl_effort,
            &mut self.lbl_mode,
            &mut self.lbl_agent,
            &mut self.lbl_schema,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 1).max(11));
            lbl.set_label_color(t.color("dim"));
        }

        // Keep Choice labels dynamically synced with SharedState inside draw callbacks
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_backend.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.backend_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_effort.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.effort_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_mode.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.mode_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_agent.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.agent_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_schema.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.schema_state.labels, &theme);
            });
        }
        {
            let st_ref = self.state.clone();
            let mut ch = self.choice_wt.clone();
            let theme = t.clone();
            ch.set_text_size(t.size - 1);
            ch.set_text_color(t.color("text"));
            ch.set_frame(FrameType::ThinUpBox);
            ch.draw(move |w| {
                let st = st_ref.borrow();
                draw_choice_widget(w, &st.wt_state.labels, &theme);
            });
        }

        // InputChoice (Model) & Inputs (Subagent message, Commit message)
        self.input_model.set_frame(FrameType::ThinDownBox);
        self.input_model.set_color(t.color("button"));
        self.input_model.input().set_color(t.color("button"));
        self.input_model.input().set_text_color(t.color("button_fg"));
        self.input_model.input().set_text_size((t.size - 1).max(11));
        self.input_model.menu_button().set_label_color(t.color("dim"));
        self.input_model.menu_button().set_text_size((t.size - 1).max(11));

        for inp in [&mut self.input_sub_msg, &mut self.input_commit_msg] {
            inp.set_frame(FrameType::ThinDownBox);
            inp.set_color(t.color("field"));
            inp.set_text_color(t.color("field_fg"));
            inp.set_cursor_color(t.color("cursor"));
            inp.set_text_size((t.size - 1).max(11));
        }

        // Cards
        for card in [
            &mut self.card_session,
            &mut self.card_usage,
            &mut self.card_ext,
            &mut self.card_perms,
            &mut self.card_checkpoints,
            &mut self.card_context,
            &mut self.card_sub_usage,
        ] {
            let theme = t.clone();
            card.set_frame(FrameType::NoBox);
            card.draw(move |f| {
                paint::surface(
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    theme.color("bg"),
                    theme.color("outline"),
                    theme.radius,
                );
            });
        }

        // Card headers
        for hdr in [
            &mut self.hdr_session,
            &mut self.hdr_usage,
            &mut self.hdr_ext,
            &mut self.hdr_perms,
            &mut self.hdr_checkpoints,
            &mut self.hdr_context,
        ] {
            hdr.set_frame(FrameType::NoBox);
            hdr.set_label_font(Font::HelveticaBold);
            hdr.set_label_size((t.size - 1).max(11));
            hdr.set_label_color(t.color("heading"));
        }

        // Info lines
        for lbl in [
            &mut self.lbl_state,
            &mut self.lbl_session_id,
            &mut self.lbl_pid_mem,
            &mut self.lbl_tokens,
            &mut self.lbl_cache_tokens,
            &mut self.lbl_cost_dur,
            &mut self.lbl_budget,
            &mut self.lbl_rate_limits,
            &mut self.lbl_plugins,
            &mut self.lbl_mcp,
            &mut self.lbl_perms_empty,
            &mut self.lbl_perm_detail,
            &mut self.lbl_checkpoints_empty,
            &mut self.lbl_context_empty,
            &mut self.lbl_sub_usage,
            &mut self.lbl_sub_slots,
            &mut self.lbl_sub_meta,
            &mut self.lbl_chg_summary,
            &mut self.lbl_chg_meta,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 2).max(10));
            lbl.set_label_color(t.color("text"));
        }
        self.lbl_perms_empty.set_label_color(t.color("dim"));
        self.lbl_checkpoints_empty.set_label_color(t.color("dim"));
        self.lbl_context_empty.set_label_color(t.color("dim"));
        self.lbl_sub_meta.set_label_color(t.color("dim"));
        self.lbl_chg_meta.set_label_color(t.color("dim"));
        self.lbl_sub_usage.set_label_font(Font::HelveticaBold);
        self.lbl_chg_summary.set_label_font(Font::HelveticaBold);

        // Buttons
        paint::button(&mut self.btn_perm_allow, t, true);
        for b in [
            &mut self.btn_manage_schemas,
            &mut self.btn_budget,
            &mut self.btn_clear_budget,
            &mut self.btn_perm_always,
            &mut self.btn_perm_deny,
            &mut self.btn_rewind_checkpoint,
            &mut self.btn_ctx_edit,
            &mut self.btn_ctx_reveal,
            &mut self.btn_sub_msg,
            &mut self.btn_sub_stop,
            &mut self.btn_sub_copy,
            &mut self.btn_sub_open,
            &mut self.btn_chg_refresh,
            &mut self.btn_wt_apply,
            &mut self.btn_wt_patch,
            &mut self.btn_wt_discard,
            &mut self.btn_chg_copy,
            &mut self.btn_chg_open,
            &mut self.btn_chg_revert,
            &mut self.btn_chg_stage,
            &mut self.btn_chg_stage_all,
            &mut self.btn_chg_unstage_all,
            &mut self.btn_chg_commits,
            &mut self.btn_chg_draft,
            &mut self.btn_chg_commit,
        ] {
            paint::button(b, t, false);
        }

        // Browsers & TextDisplays
        style_browser(&mut self.list_perms, t);
        style_browser(&mut self.list_checkpoints, t);
        style_browser(&mut self.list_context, t);
        style_browser(&mut self.list_subagents, t);
        style_browser(&mut self.list_changes, t);
        style_text_display(&mut self.sub_display, t, false);
        style_text_display(&mut self.chg_display, t, true);
        self.chg_display
            .set_highlight_data_ext(self.chg_styles.clone(), transcript::style_table(t));

        self.root.redraw();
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
        let cw = (w - RESIZE_HANDLE_W - 12).max(60);
        let cy = y + 4;
        let tab_h = (t_size + 13).max(26);
        let gap = 4;
        let tab_w = ((cw - gap * 2) / 3).max(40);

        self.tab_status.resize(cx, cy, tab_w, tab_h);
        self.tab_subagents.resize(cx + tab_w + gap, cy, tab_w, tab_h);
        self.tab_changes.resize(
            cx + (tab_w + gap) * 2,
            cy,
            (cw - (tab_w + gap) * 2).max(40),
            tab_h,
        );

        let body_y = cy + tab_h + 6;
        let body_h = (y + h - body_y - 4).max(80);

        self.layout_status_tab(cx, body_y, cw, body_h, t_size);
        self.layout_subagents_tab(cx, body_y, cw, body_h, t_size);
        self.layout_changes_tab(cx, body_y, cw, body_h, t_size);

        let active = self.state.borrow().active_tab;
        self.set_active_tab(active);
        self.root.redraw();
    }

    fn layout_status_tab(&mut self, cx: i32, body_y: i32, cw: i32, body_h: i32, t_size: i32) {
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

        for (lbl, ch) in [
            (&mut self.lbl_backend, &mut self.choice_backend),
        ] {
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
        let usage_h = card_pad * 2 + line_h * 4 + budget_lbl_h + row_h + rate_h + 12;
        self.card_usage.resize(cx, sy, sw, usage_h);
        self.hdr_usage
            .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
        self.lbl_tokens
            .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
        self.lbl_cache_tokens
            .resize(cx + card_pad, sy + card_pad + line_h * 2, inner_w, line_h);
        self.lbl_cost_dur
            .resize(cx + card_pad, sy + card_pad + line_h * 3, inner_w, line_h);
        let budget_y = sy + card_pad + line_h * 4 + 2;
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
        self.lbl_rate_limits.resize(
            cx + card_pad,
            bbtn_y + row_h + 4,
            inner_w,
            rate_h,
        );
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
            let detail_h = line_h * 2 + 4;
            let perms_h = card_pad * 2 + line_h + list_h + detail_h + row_h + 12;
            self.card_perms.resize(cx, sy, sw, perms_h);
            self.hdr_perms
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, line_h);
            self.lbl_perms_empty.hide();
            self.list_perms
                .resize(cx + card_pad, sy + card_pad + line_h + 2, inner_w, list_h);
            self.list_perms.show();
            let det_y = sy + card_pad + line_h + list_h + 6;
            self.lbl_perm_detail
                .resize(cx + card_pad, det_y, inner_w, detail_h);
            self.lbl_perm_detail.show();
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
            self.lbl_perm_detail.hide();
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
            self.list_checkpoints
                .resize(cx + card_pad, sy + card_pad + line_h + 2, inner_w, list_h);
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
            self.lbl_checkpoints_empty
                .resize(cx + card_pad, sy + card_pad + line_h, inner_w, line_h);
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

    fn layout_subagents_tab(&mut self, cx: i32, body_y: i32, cw: i32, body_h: i32, t_size: i32) {
        self.subagents_group.resize(cx, body_y, cw, body_h);
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let pad = 6;
        let mut sy = body_y;

        let usage_h = line_h * 2 + pad * 2 + 6;
        self.card_sub_usage.resize(cx, sy, cw, usage_h);
        self.lbl_sub_usage
            .resize(cx + pad, sy + pad - 1, (cw - pad * 2).max(40), line_h);
        self.lbl_sub_slots.resize(
            cx + pad,
            sy + pad + line_h,
            (cw - pad * 2).max(40),
            line_h + 6,
        );
        sy += usage_h + 6;

        let list_h = ((body_h - usage_h - row_h * 2 - line_h - 32) * 35 / 100).clamp(70, 170);
        self.list_subagents.resize(cx, sy, cw, list_h);
        sy += list_h + 4;

        self.lbl_sub_meta.resize(cx, sy, cw, line_h);
        sy += line_h + 4;

        let bottom_controls_h = row_h * 2 + 10;
        let disp_h = (body_y + body_h - sy - bottom_controls_h).max(50);
        self.sub_display.resize(cx, sy, cw, disp_h);
        sy += disp_h + 6;

        let msg_btn_w = (t_size * 5 + 8).min(cw / 3).max(62);
        self.input_sub_msg
            .resize(cx, sy, (cw - msg_btn_w - 4).max(50), row_h);
        self.btn_sub_msg
            .resize(cx + cw - msg_btn_w, sy, msg_btn_w, row_h);
        sy += row_h + 4;

        let bw = ((cw - 8) / 3).max(48);
        self.btn_sub_stop.resize(cx, sy, bw, row_h);
        self.btn_sub_copy.resize(cx + bw + 4, sy, bw, row_h);
        self.btn_sub_open
            .resize(cx + (bw + 4) * 2, sy, (cw - (bw + 4) * 2).max(48), row_h);
    }

    fn layout_changes_tab(&mut self, cx: i32, body_y: i32, cw: i32, body_h: i32, t_size: i32) {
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
        if has_wt {
            let btn_apply_w = (t_size * 4 + 6).min(cw / 5).max(44);
            let btn_patch_w = (t_size * 6 + 10).min(cw / 4).max(64);
            let btn_disc_w = (t_size * 4 + 10).min(cw / 5).max(52);
            let btns_w = btn_apply_w + btn_patch_w + btn_disc_w + 12;
            let ch_w = (cw - btns_w).max(52);
            self.choice_wt.resize(cx, sy, ch_w, row_h);
            self.btn_wt_apply.resize(cx + ch_w + 4, sy, btn_apply_w, row_h);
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

        // Row B: Git actions
        let gw = ((cw - 12) / 4).max(42);
        self.btn_chg_stage.resize(cx, sy, gw, row_h);
        self.btn_chg_stage_all.resize(cx + gw + 4, sy, gw, row_h);
        self.btn_chg_unstage_all.resize(cx + (gw + 4) * 2, sy, gw, row_h);
        self.btn_chg_commits.resize(
            cx + (gw + 4) * 3,
            sy,
            (cw - (gw + 4) * 3).max(44),
            row_h,
        );
        sy += row_h + 4;

        // Row C: Commit message + Draft + Commit
        let draft_w = (t_size * 4 + 10).min(cw / 5).max(46);
        let commit_w = (t_size * 5 + 8).min(cw / 4).max(54);
        let inp_w = (cw - draft_w - commit_w - 8).max(48);
        self.input_commit_msg.resize(cx, sy, inp_w, row_h);
        self.btn_chg_draft.resize(cx + inp_w + 4, sy, draft_w, row_h);
        self.btn_chg_commit.resize(
            cx + inp_w + 4 + draft_w + 4,
            sy,
            (cw - inp_w - draft_w - 8).max(48),
            row_h,
        );
    }

    /// Synchronize only the dropdown selections and lock states (e.g. when composer options change).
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

    pub fn set_status(&mut self, data: &InspectorStatusData) {
        let had_perms = !self.state.borrow().pending_permissions.is_empty();
        let had_checkpoints = !self.state.borrow().checkpoints.is_empty();
        let had_context = !self.state.borrow().context_entries.is_empty();
        let has_perms = !data.pending_permissions.is_empty();
        let has_checkpoints = !data.checkpoints.is_empty();
        let has_context = !data.context_entries.is_empty();

        self.state.borrow_mut().updating = true;

        // Backend choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_backend,
                &mut st.backend_state,
                &data.backend_choices,
                &data.backend,
            );
        }

        // Model choices (avoid clobbering in-progress typing when focused, and only rebuild menu on change)
        let model_focused = self.input_model.has_focus()
            || self.input_model.input().has_focus()
            || self.input_model.menu_button().has_focus();
        if !model_focused {
            let need_rebuild = {
                let st = self.state.borrow();
                !st.model_choices_initialized || st.model_choices != data.model_choices
            };
            if need_rebuild {
                self.input_model.clear();
                self.input_model.add("Default");
                for m in &data.model_choices {
                    self.input_model.add(&escape_menu_label(m));
                }
                let mut st = self.state.borrow_mut();
                st.model_choices = data.model_choices.clone();
                st.model_choices_initialized = true;
            }
            let target_model = if data.model.trim().is_empty() {
                "Default"
            } else {
                data.model.trim()
            };
            if need_rebuild || self.input_model.value().as_deref() != Some(target_model) {
                self.input_model.set_value(target_model);
            }
        }

        // Effort choices
        {
            let mut st = self.state.borrow_mut();
            if data.effort_choices.is_empty() {
                let fallback = [(String::new(), "Default".to_string())];
                sync_choice_items(
                    &mut self.choice_effort,
                    &mut st.effort_state,
                    &fallback,
                    "",
                );
                if self.choice_effort.active() {
                    self.choice_effort.deactivate();
                }
            } else {
                sync_choice_items(
                    &mut self.choice_effort,
                    &mut st.effort_state,
                    &data.effort_choices,
                    &data.effort,
                );
                if !self.choice_effort.active() {
                    self.choice_effort.activate();
                }
            }
        }

        // Mode choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_mode,
                &mut st.mode_state,
                &data.mode_choices,
                &data.mode,
            );
        }

        // Agent choices
        {
            let mut agent_items: Vec<(String, String)> = Vec::with_capacity(data.agent_choices.len() + 2);
            agent_items.push((String::new(), "Default agent".to_string()));
            for a in &data.agent_choices {
                agent_items.push((a.clone(), a.clone()));
            }
            if !data.plugin_agent.is_empty()
                && !agent_items.iter().any(|(v, _)| v == &data.plugin_agent)
            {
                agent_items.push((data.plugin_agent.clone(), data.plugin_agent.clone()));
            }
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_agent,
                &mut st.agent_state,
                &agent_items,
                &data.plugin_agent,
            );
        }

        // Schema choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_schema,
                &mut st.schema_state,
                &data.schema_choices,
                &data.schema_slug,
            );
        }

        if data.live_locked {
            self.choice_backend.deactivate();
            self.choice_agent.deactivate();
        } else {
            self.choice_backend.activate();
            self.choice_agent.activate();
        }

        // Live Session State
        let state_txt = if data.state_label.trim().is_empty() {
            "Ready"
        } else {
            data.state_label.trim()
        };
        let state_glyph = match state_txt {
            "Running" | "Waiting" => "●",
            "Loading history" => "◌",
            "Not connected" | "Exited" => "○",
            _ => "●",
        };
        self.lbl_state
            .set_label(&esc(&format!("State: {state_glyph} {state_txt}")));
        if let Some(theme) = self.state.borrow().theme.clone() {
            let color_key = match state_txt {
                "Running" | "Waiting" => "good",
                "Not connected" | "Exited" => "bad",
                "Loading history" => "accent",
                _ => "text",
            };
            self.lbl_state.set_label_color(theme.color(color_key));
        }

        let sid = if data.native_session_id.trim().is_empty() {
            "—"
        } else {
            data.native_session_id.trim()
        };
        self.lbl_session_id
            .set_label(&esc(&format!("Session ID: {sid}")));
        self.lbl_session_id
            .set_tooltip(&format!("Session ID: {sid}"));

        let pid_str = data
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "—".to_string());
        let mem_str = format_rss_kb(data.rss_kb);
        self.lbl_pid_mem
            .set_label(&esc(&format!("PID: {pid_str}  ·  Memory: {mem_str}")));

        // Tokens, Cost & Rate Limits
        self.lbl_tokens.set_label(&esc(&format!(
            "In: {}  ·  Out: {}",
            format_commas(data.input_tokens),
            format_commas(data.output_tokens)
        )));
        self.lbl_cache_tokens.set_label(&esc(&format!(
            "Cache R: {}  ·  W: {}",
            format_commas(data.cache_read_tokens),
            format_commas(data.cache_write_tokens)
        )));
        let cost_str = if data.total_cost_usd > 0.0 {
            format!("${:.4}", data.total_cost_usd)
        } else {
            "—".to_string()
        };
        self.lbl_cost_dur.set_label(&esc(&format!(
            "Cost: {cost_str}  ·  Last: {}",
            format_duration_ms(data.last_duration_ms)
        )));
        let rl = if data.rate_limits_summary.trim().is_empty() {
            "Limits: —".to_string()
        } else {
            format!("Limits: {}", data.rate_limits_summary.trim())
        };
        self.lbl_rate_limits.set_label(&esc(&rl));

        // Cost & Token Guardrails
        {
            let mut st = self.state.borrow_mut();
            st.budget_current = BudgetInputValues {
                warn_cost_usd: data.budget_warn_cost,
                max_cost_usd: data.budget_max_cost,
                warn_tokens: data.budget_warn_tokens,
                max_tokens: data.budget_max_tokens,
            };
            st.budget_warned = data.budget_warned;
            st.budget_exceeded = data.budget_exceeded;
        }
        let (budget_txt, budget_color_key) = format_budget_status_line(data);
        self.lbl_budget.set_label(&esc(&budget_txt));
        if let Some(theme) = self.state.borrow().theme.clone() {
            self.lbl_budget.set_label_color(theme.color(budget_color_key));
        }
        let has_any_budget = data.budget_exceeded
            || data.budget_warned
            || data.budget_warn_cost.is_some()
            || data.budget_max_cost.is_some()
            || data.budget_warn_tokens.is_some()
            || data.budget_max_tokens.is_some();
        if has_any_budget {
            self.btn_clear_budget.activate();
        } else {
            self.btn_clear_budget.deactivate();
        }

        // Plugins & MCP
        let plugs = if data.plugins_summary.trim().is_empty() {
            "Plugins: None".to_string()
        } else {
            format!("Plugins: {}", data.plugins_summary.trim())
        };
        self.lbl_plugins.set_label(&esc(&plugs));
        let mcps = if data.mcp_summary.trim().is_empty() {
            "MCP: None".to_string()
        } else {
            format!("MCP: {}", data.mcp_summary.trim())
        };
        self.lbl_mcp.set_label(&esc(&mcps));

        // Pending Permissions
        {
            let mut st = self.state.borrow_mut();
            st.pending_permissions = data.pending_permissions.clone();
        }
        let n_perms = data.pending_permissions.len();
        self.tab_status.set_label(&if n_perms == 0 {
            "Status".to_string()
        } else {
            format!("Status ({n_perms})")
        });
        self.hdr_perms.set_label(&if n_perms == 0 {
            "Pending Permissions".to_string()
        } else {
            format!("Pending Permissions ({n_perms})")
        });

        self.list_perms.clear();
        for p in &data.pending_permissions {
            self.list_perms.add(&esc(&format!(
                "[{}] {} — {}",
                p.source_label, p.tool_name, p.summary
            )));
        }
        if !data.pending_permissions.is_empty() {
            let sel_key = self.state.borrow().selected_perm_key.clone();
            let idx = sel_key
                .and_then(|(sid, rid)| {
                    data.pending_permissions
                        .iter()
                        .position(|p| p.subagent_id == sid && p.request_id == rid)
                })
                .unwrap_or(0);
            self.list_perms.select((idx + 1) as i32);
            let item = &data.pending_permissions[idx];
            self.state.borrow_mut().selected_perm_key =
                Some((item.subagent_id.clone(), item.request_id.clone()));
            self.lbl_perm_detail.set_label(&esc(&format!(
                "[{}] {} — {}",
                item.source_label, item.tool_name, item.summary
            )));
            self.btn_perm_allow.activate();
            self.btn_perm_always.activate();
            self.btn_perm_deny.activate();
        } else {
            self.state.borrow_mut().selected_perm_key = None;
            self.lbl_perm_detail.set_label("");
            self.btn_perm_allow.deactivate();
            self.btn_perm_always.deactivate();
            self.btn_perm_deny.deactivate();
        }

        // Turn Checkpoints
        {
            let mut st = self.state.borrow_mut();
            st.checkpoints = data.checkpoints.clone();
        }
        self.hdr_checkpoints.set_label(&if data.checkpoints.is_empty() {
            "Turn Checkpoints".to_string()
        } else {
            format!("Turn Checkpoints ({})", data.checkpoints.len())
        });
        self.list_checkpoints.clear();
        for cp in &data.checkpoints {
            self.list_checkpoints.add(&esc(&format_checkpoint_row(cp)));
        }
        if !data.checkpoints.is_empty() {
            let prev_turn = self.state.borrow().selected_checkpoint_turn;
            let idx = prev_turn
                .and_then(|t| data.checkpoints.iter().position(|c| c.turn_index == t))
                .unwrap_or(data.checkpoints.len() - 1);
            self.list_checkpoints.select((idx + 1) as i32);
            self.state.borrow_mut().selected_checkpoint_turn =
                Some(data.checkpoints[idx].turn_index);
            self.btn_rewind_checkpoint.activate();
        } else {
            self.state.borrow_mut().selected_checkpoint_turn = None;
            self.btn_rewind_checkpoint.deactivate();
        }

        // Active Context & Rules
        {
            let mut st = self.state.borrow_mut();
            st.context_entries = data.context_entries.clone();
        }
        self.hdr_context.set_label(&if data.context_entries.is_empty() {
            "Active Context & Rules".to_string()
        } else {
            format!("Active Context & Rules ({})", data.context_entries.len())
        });
        self.list_context.clear();
        for entry in &data.context_entries {
            self.list_context.add(&esc(&format_context_row(entry)));
        }
        if !data.context_entries.is_empty() {
            let prev_path = self.state.borrow().selected_context_path.clone();
            let idx = prev_path
                .and_then(|p| data.context_entries.iter().position(|e| e.path == p))
                .unwrap_or(0);
            self.list_context.select((idx + 1) as i32);
            self.state.borrow_mut().selected_context_path =
                Some(data.context_entries[idx].path.clone());
            self.btn_ctx_edit.activate();
            self.btn_ctx_reveal.activate();
        } else {
            self.state.borrow_mut().selected_context_path = None;
            self.btn_ctx_edit.deactivate();
            self.btn_ctx_reveal.deactivate();
        }

        self.state.borrow_mut().updating = false;

        if had_perms != has_perms
            || had_checkpoints != has_checkpoints
            || had_context != has_context
        {
            let (bx, by, bw, bh) = self.state.borrow().last_bounds;
            if bw > 0 && bh > 0 {
                self.layout(bx, by, bw, bh);
            }
        }
        self.tab_status.redraw();
        self.status_scroll.redraw();
    }

    pub fn set_subagents(&mut self, data: &SubagentsViewData) {
        let usage = if data.usage_summary.trim().is_empty() {
            "Cap: — · Session: —".to_string()
        } else {
            data.usage_summary.trim().to_string()
        };
        self.lbl_sub_usage.set_label(&esc(&usage));

        let slots_txt = if data.slot_usage.is_empty() {
            "No worker slots".to_string()
        } else {
            data.slot_usage
                .iter()
                .map(|(name, active, limit)| format!("{name}: {active}/{limit}"))
                .collect::<Vec<_>>()
                .join("  ·  ")
        };
        self.lbl_sub_slots.set_label(&esc(&slots_txt));

        let running_count = data
            .items
            .iter()
            .filter(|i| i.status == "running")
            .count();
        self.tab_subagents.set_label(&if running_count == 0 {
            "Subagents".to_string()
        } else {
            format!("Subagents ({running_count})")
        });

        let prev_key = self.state.borrow().selected_subagent_key.clone();
        self.list_subagents.clear();
        for item in &data.items {
            let glyph = match item.status.as_str() {
                "running" => "●",
                "failed" => "✕",
                "stopped" => "■",
                _ => "✓",
            };
            let scope = if item.is_native {
                "Task"
            } else {
                item.slot_id.as_str()
            };
            let wt = if item.worktree_path.is_some() {
                " [wt]"
            } else {
                ""
            };
            self.list_subagents.add(&esc(&format!(
                "{glyph} [{scope}] {} · {} · {}t{wt}",
                item.label, item.status, item.tool_count
            )));
        }

        let (selected_idx, switched) = if data.items.is_empty() {
            (None, prev_key.is_some())
        } else if let Some((was_native, ref old_id)) = prev_key {
            if let Some(pos) = data
                .items
                .iter()
                .position(|i| i.is_native == was_native && &i.id == old_id)
            {
                (Some(pos), false)
            } else {
                (Some(0), true)
            }
        } else {
            (Some(0), true)
        };

        {
            let mut st = self.state.borrow_mut();
            st.subagents = data.items.clone();
            st.selected_subagent_key =
                selected_idx.map(|i| (data.items[i].is_native, data.items[i].id.clone()));
        }

        if let Some(idx) = selected_idx {
            self.list_subagents.select((idx + 1) as i32);
            let item = &data.items[idx];
            let next_text = format_subagent_detail_text(item);
            let text_changed = self.state.borrow().last_subagent_text != next_text;
            let at_bottom = self.sub_buf.length() == 0
                || !self.sub_display.visible_r()
                || self.sub_display.position_to_xy(self.sub_buf.length()) != (0, 0);
            if text_changed {
                self.state.borrow_mut().last_subagent_text = next_text.clone();
            }
            update_subagent_widgets(
                Some(item),
                &next_text,
                switched || (text_changed && at_bottom),
                &mut self.lbl_sub_meta,
                &mut self.sub_buf,
                &mut self.sub_display,
                &mut self.input_sub_msg,
                &mut self.btn_sub_msg,
                &mut self.btn_sub_stop,
                &mut self.btn_sub_copy,
                &mut self.btn_sub_open,
            );
        } else {
            self.state.borrow_mut().last_subagent_text.clear();
            update_subagent_widgets(
                None,
                "",
                false,
                &mut self.lbl_sub_meta,
                &mut self.sub_buf,
                &mut self.sub_display,
                &mut self.input_sub_msg,
                &mut self.btn_sub_msg,
                &mut self.btn_sub_stop,
                &mut self.btn_sub_copy,
                &mut self.btn_sub_open,
            );
        }

        self.tab_subagents.redraw();
        self.subagents_group.redraw();
    }

    pub fn set_commit_message(&mut self, msg: &str) {
        self.input_commit_msg.set_value(msg);
        self.input_commit_msg.redraw();
    }

    pub fn commit_message(&self) -> String {
        self.input_commit_msg.value()
    }

    pub fn selected_worktree(&self) -> Option<WorktreeInfo> {
        let s = self.state.borrow();
        let id = s
            .wt_state
            .values
            .get(self.choice_wt.value() as usize)
            .cloned()
            .or_else(|| s.selected_wt_id.clone())?;
        s.changes.worktrees.iter().find(|w| w.id == id).cloned()
    }

    pub fn set_changes(&mut self, snap: &ChangesSnapshot) {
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
                .map(|w| {
                    (
                        w.id.clone(),
                        format!("{} ({})", w.label, w.changed_count),
                    )
                })
                .collect();
            let mut st = self.state.borrow_mut();
            let prev_wt = st.selected_wt_id.clone().unwrap_or_default();
            sync_choice_items(&mut self.choice_wt, &mut st.wt_state, &wt_items, &prev_wt);
            st.selected_wt_id = st
                .wt_state
                .values
                .get(self.choice_wt.value() as usize)
                .cloned();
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
            self.list_changes.add(&esc(&format!("All changes ({count})")));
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
            st.selected_change_key = selected_entry_idx
                .map(|idx| (snap.entries[idx].root.clone(), snap.entries[idx].rel_path.clone()));
        }

        if let Some(idx) = selected_entry_idx {
            let row = if count > 1 { idx + 2 } else { idx + 1 };
            self.list_changes.select(row as i32);
            let entry = &snap.entries[idx];
            if self.state.borrow().last_diff_text != entry.diff_text {
                self.state.borrow_mut().last_diff_text = entry.diff_text.clone();
            }
            update_changes_widgets(
                Some(entry),
                &entry.diff_text,
                true,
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

fn sync_choice_items(
    choice: &mut Choice,
    state: &mut ChoiceState,
    items: &[(String, String)],
    selected_value: &str,
) {
    let unchanged = state.values.len() == items.len()
        && state
            .values
            .iter()
            .zip(state.labels.iter())
            .zip(items.iter())
            .all(|((sv, sl), (iv, il))| sv == iv && sl == il);
    if !unchanged {
        choice.clear();
        state.values.clear();
        state.labels.clear();
        for (val, label) in items {
            choice.add_choice(&escape_menu_label(label));
            state.values.push(val.clone());
            state.labels.push(label.clone());
        }
    }
    if !state.values.is_empty() {
        let idx = state
            .values
            .iter()
            .position(|v| v == selected_value)
            .unwrap_or(0) as i32;
        if !unchanged || choice.value() != idx {
            choice.set_value(idx);
        }
    }
}

fn draw_choice_widget(w: &Choice, labels: &[String], theme: &Theme) {
    let (x, y, width, h) = (w.x(), w.y(), w.w(), w.h());
    paint::surface(
        x,
        y,
        width,
        h,
        theme.color("button"),
        theme.color(if w.has_focus() { "accent" } else { "outline" }),
        theme.radius,
    );
    draw::set_font(Font::Helvetica, theme.size - 1);
    let idx = w.value();
    let text = if idx >= 0 {
        labels
            .get(idx as usize)
            .cloned()
            .or_else(|| w.choice())
            .unwrap_or_default()
    } else {
        w.choice().unwrap_or_default()
    };
    paint::label(
        &paint::truncate(&text, width - 26),
        x + 8,
        y,
        width - 24,
        h,
        theme.color(if w.active() { "text" } else { "dim" }),
        Align::Left,
    );
    draw::set_draw_color(theme.color("dim"));
    let cx = x + width - 12;
    let cy = y + h / 2;
    draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
    draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
}

fn format_subagent_detail_text(item: &SubagentListItem) -> String {
    let mut out = if !item.transcript.trim().is_empty() {
        item.transcript.clone()
    } else if !item.output.trim().is_empty() {
        item.output.clone()
    } else {
        format!("({}) — waiting for output…", item.status)
    };
    if let Some(err) = &item.error {
        if !err.trim().is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("\n[error] {err}\n"));
        }
    }
    if !item.files_touched.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("\nFiles touched: {}", item.files_touched.join(", ")));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn update_subagent_widgets(
    item: Option<&SubagentListItem>,
    text: &str,
    scroll_to_end: bool,
    lbl_meta: &mut Frame,
    buf: &mut TextBuffer,
    disp: &mut TextDisplay,
    inp_msg: &mut Input,
    btn_msg: &mut Button,
    btn_stop: &mut Button,
    btn_copy: &mut Button,
    btn_open: &mut Button,
) {
    if let Some(it) = item {
        let dur = format_duration_ms(it.duration_ms);
        let mut parts = Vec::new();
        if !it.backend.is_empty() {
            parts.push(it.backend.as_str());
        }
        if !it.model.is_empty() {
            parts.push(it.model.as_str());
        }
        parts.push(&dur);
        let meta = if let Some(wt) = &it.worktree_path {
            format!("{} · wt: {wt}", parts.join(" · "))
        } else {
            parts.join(" · ")
        };
        lbl_meta.set_label(&esc(&meta));
        lbl_meta.set_tooltip(&format!("cwd: {}", it.cwd));

        if buf.text() != text {
            buf.set_text(text);
        }
        if scroll_to_end {
            disp.set_insert_position(buf.length());
            disp.show_insert_position();
        }

        if it.status == "running" {
            btn_stop.activate();
        } else {
            btn_stop.deactivate();
        }
        if !it.is_native && it.status != "stopped" {
            inp_msg.activate();
            btn_msg.activate();
        } else {
            inp_msg.deactivate();
            btn_msg.deactivate();
        }
        btn_copy.activate();
        btn_open.activate();
    } else {
        lbl_meta.set_label("No subagents yet.");
        lbl_meta.set_tooltip("");
        if buf.length() > 0 {
            buf.set_text("");
        }
        inp_msg.deactivate();
        btn_msg.deactivate();
        btn_stop.deactivate();
        btn_copy.deactivate();
        btn_open.deactivate();
    }
    lbl_meta.redraw();
    disp.redraw();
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
        btn_revert.activate();
        if e.worktree_label.is_none() {
            btn_stage.activate();
            if is_entry_staged(&e.status_code) {
                btn_stage.set_label("Unstage");
                btn_stage.set_tooltip("Unstage selected file");
            } else {
                btn_stage.set_label("Stage");
                btn_stage.set_tooltip("Stage selected file");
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

// ---------------------------------------------------------------------------
// Modal Dialog Helpers for Inspector & Main Integration
// ---------------------------------------------------------------------------

/// Built-in FLTK `TextEditor` modal for editing a context/rule file and saving atomically.
/// Returns `Ok(true)` if saved, `Ok(false)` if cancelled.
pub fn edit_context_file_dialog(path: &Path, theme: &Theme) -> Result<bool, String> {
    let initial = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Context file");
    let title = format!("Edit {fname}");

    let mut win = Window::new(0, 0, 740, 540, "").center_screen();
    win.set_label(&title);
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(460, 320, 1400, 1000);
    win.set_color(theme.color("panel"));

    let mut path_lbl = Frame::new(14, 10, 712, 22, "");
    path_lbl.set_label(&esc(&path.display().to_string()));
    path_lbl.set_align(Align::Left | Align::Inside | Align::Clip);
    path_lbl.set_label_size((theme.size - 2).max(11));
    path_lbl.set_label_color(theme.color("dim"));

    let mut buf = TextBuffer::default();
    buf.can_undo(true);
    buf.set_text(&initial);

    let mut editor = TextEditor::new(14, 36, 712, 446, None);
    editor.set_buffer(buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    editor.set_frame(FrameType::ThinDownBox);
    editor.set_color(theme.color("field"));
    editor.set_text_color(theme.color("field_fg"));
    editor.set_cursor_color(theme.color("cursor"));
    editor.set_selection_color(theme.color("sel_bg"));
    editor.set_text_font(Font::Courier);
    editor.set_text_size((theme.size - 1).max(11));
    editor.set_scrollbar_size((theme.size - 2).clamp(10, 16));
    win.resizable(&editor);

    let mut btn_cancel = Button::new(518, 494, 98, 32, "Cancel");
    let mut btn_save = Button::new(626, 494, 100, 32, "Save");
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_save, theme, true);
    win.end();

    let saved = Rc::new(Cell::new(false));
    let target_path = path.to_path_buf();
    let mut do_save = {
        let saved = saved.clone();
        let buf = buf.clone();
        let mut win_ref = win.clone();
        move || match sys::write_atomic(&target_path, buf.text().as_bytes()) {
            Ok(()) => {
                saved.set(true);
                win_ref.hide();
            }
            Err(e) => {
                dialog::alert_default(&theme::safe_dialog_text(&format!("Failed to save: {e}")));
            }
        }
    };

    {
        let mut do_save_btn = do_save.clone();
        btn_save.set_callback(move |_| do_save_btn());
    }
    btn_cancel.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    win.set_callback(|w| w.hide());
    win.handle(move |w, ev| {
        if ev == Event::KeyDown {
            let key = app::event_key();
            if key == Key::Escape {
                w.hide();
                return true;
            }
            if app::is_event_ctrl() && (key == Key::from_char('s') || key == Key::from_char('S')) {
                do_save();
                return true;
            }
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    editor.set_buffer(None);
    app::delete_widget(win);
    Ok(saved.get())
}

/// Modal browser for recent git commits with syntax-highlighted `git show --stat --patch` diff preview.
pub fn show_recent_commits_dialog(root: &Path, theme: &Theme) {
    let commits = match crate::git_ops::recent_commits(root, 30) {
        Ok(list) => list,
        Err(e) => {
            dialog::alert_default(&theme::safe_dialog_text(&e));
            return;
        }
    };
    if commits.is_empty() {
        dialog::message_default("No commits found in this repository.");
        return;
    }

    let mut win = Window::new(0, 0, 840, 580, "Recent Commits").center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(540, 380, 1400, 1000);
    win.set_color(theme.color("panel"));

    let mut list = HoldBrowser::new(14, 14, 812, 168, None);
    style_browser(&mut list, theme);
    for c in &commits {
        list.add(&esc(&format!(
            "{} · {} · {} ({})",
            c.short_hash, c.subject, c.author, c.relative_time
        )));
    }

    let mut diff_buf = TextBuffer::default();
    diff_buf.can_undo(false);
    let mut style_buf = TextBuffer::default();
    style_buf.can_undo(false);

    let mut disp = TextDisplay::new(14, 190, 812, 332, None);
    disp.set_buffer(diff_buf.clone());
    disp.wrap_mode(WrapMode::AtBounds, 0);
    disp.show_cursor(false);
    style_text_display(&mut disp, theme, true);
    disp.set_highlight_data_ext(style_buf.clone(), transcript::style_table(theme));
    win.resizable(&disp);

    let mut btn_copy = Button::new(606, 534, 106, 32, "Copy diff");
    let mut btn_close = Button::new(722, 534, 104, 32, "Close");
    paint::button(&mut btn_copy, theme, false);
    paint::button(&mut btn_close, theme, true);
    win.end();

    let mut load_commit = {
        let root_pb = root.to_path_buf();
        let commits = commits.clone();
        let mut diff_buf = diff_buf.clone();
        let mut style_buf = style_buf.clone();
        let mut disp = disp.clone();
        move |idx: usize| {
            if let Some(c) = commits.get(idx) {
                let (text, styles) = match crate::git_ops::commit_diff(&root_pb, &c.hash) {
                    Ok(raw) => compute_diff_display_buffers(&raw, true, false),
                    Err(e) => compute_diff_display_buffers(&e, false, true),
                };
                debug_assert_eq!(text.len(), styles.len());
                diff_buf.set_text("");
                style_buf.set_text(&styles);
                diff_buf.set_text(&text);
                disp.set_insert_position(0);
                disp.show_insert_position();
                disp.redraw();
            }
        }
    };

    list.select(1);
    load_commit(0);

    {
        let mut load_cb = load_commit.clone();
        list.set_callback(move |br| {
            let line = br.value();
            if line > 0 {
                load_cb((line - 1) as usize);
            }
        });
    }
    {
        let diff_buf = diff_buf.clone();
        btn_copy.set_callback(move |_| {
            app::copy(&diff_buf.text());
        });
    }
    btn_close.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    disp.set_buffer(None);
    app::delete_widget(win);
}

/// Modal prompt for configuring session cost and token guardrails.
pub fn prompt_budget_dialog(
    current: &BudgetInputValues,
    theme: &Theme,
) -> Option<BudgetInputValues> {
    let mut win = Window::new(0, 0, 440, 260, "Session Budget & Guardrails").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    let mut hdr = Frame::new(16, 12, 408, 22, "Configure optional cost & billed-token limits");
    hdr.set_align(Align::Left | Align::Inside);
    hdr.set_label_font(Font::HelveticaBold);
    hdr.set_label_size(theme.size);
    hdr.set_label_color(theme.color("heading"));

    let mut hint = Frame::new(
        16,
        34,
        408,
        18,
        "Billed tokens = input + output. Leave blank to disable.",
    );
    hint.set_align(Align::Left | Align::Inside);
    hint.set_label_size((theme.size - 2).max(10));
    hint.set_label_color(theme.color("dim"));

    let make_field = |y: i32, label: &str, val: String| -> Input {
        let mut lbl = Frame::new(16, y, 176, 28, "");
        lbl.set_label(label);
        lbl.set_align(Align::Left | Align::Inside);
        lbl.set_label_size((theme.size - 1).max(11));
        lbl.set_label_color(theme.color("text"));

        let mut inp = Input::new(196, y, 228, 28, None);
        inp.set_frame(FrameType::ThinDownBox);
        inp.set_color(theme.color("field"));
        inp.set_text_color(theme.color("field_fg"));
        inp.set_cursor_color(theme.color("cursor"));
        inp.set_text_size((theme.size - 1).max(11));
        inp.set_value(&val);
        inp
    };

    let inp_warn_cost = make_field(
        62,
        "Warn cost (USD $)",
        current
            .warn_cost_usd
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default(),
    );
    let inp_max_cost = make_field(
        96,
        "Max cost cap (USD $)",
        current
            .max_cost_usd
            .map(|v| format!("{v:.2}"))
            .unwrap_or_default(),
    );
    let inp_warn_tok = make_field(
        130,
        "Warn tokens",
        current.warn_tokens.map(|v| v.to_string()).unwrap_or_default(),
    );
    let inp_max_tok = make_field(
        164,
        "Max tokens cap",
        current.max_tokens.map(|v| v.to_string()).unwrap_or_default(),
    );

    let mut btn_clear = Button::new(16, 212, 108, 32, "Clear All");
    let mut btn_cancel = Button::new(220, 212, 96, 32, "Cancel");
    let mut btn_apply = Button::new(324, 212, 100, 32, "Apply");
    paint::button(&mut btn_clear, theme, false);
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_apply, theme, true);
    win.end();

    let result: Rc<RefCell<Option<BudgetInputValues>>> = Rc::new(RefCell::new(None));
    {
        let res = result.clone();
        btn_clear.set_callback(move |b| {
            *res.borrow_mut() = Some(BudgetInputValues::default());
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
    }
    btn_cancel.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    {
        let res = result.clone();
        let wc = inp_warn_cost.clone();
        let mc = inp_max_cost.clone();
        let wt = inp_warn_tok.clone();
        let mt = inp_max_tok.clone();
        btn_apply.set_callback(move |b| {
            match parse_budget_inputs(&wc.value(), &mc.value(), &wt.value(), &mt.value()) {
                Ok(parsed) => {
                    *res.borrow_mut() = Some(parsed);
                    if let Some(mut w) = b.window() {
                        w.hide();
                    }
                }
                Err(msg) => {
                    dialog::alert_default(&theme::safe_dialog_text(&msg));
                }
            }
        });
    }
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    win.show();
    while win.shown() {
        app::wait();
    }
    let out = result.borrow_mut().take();
    app::delete_widget(win);
    out
}

// ---------------------------------------------------------------------------
// Headless Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_repo_dir(prefix: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-insp-test-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn porcelain_v1_parses_spaces_utf8_staged_new_and_renames() {
        let raw = concat!(
            " M src/main.rs\n",
            "M  src/lib.rs\n",
            "A  docs/new file (draft).md\n",
            "AM src/café.txt\n",
            "?? untracked/with spaces & unicode — α.rs\n",
            "R  old/foo.rs -> new/bar baz.rs\n",
            "!! ignored.log\n",
        );
        let parsed = parse_git_status_porcelain(raw);
        assert_eq!(parsed.len(), 6);

        assert_eq!(parsed[0].status_code, " M");
        assert_eq!(parsed[0].rel_path, "src/main.rs");
        assert!(!parsed[0].is_untracked);

        assert_eq!(parsed[1].status_code, "M ");
        assert_eq!(parsed[1].rel_path, "src/lib.rs");

        assert_eq!(parsed[2].status_code, "A ");
        assert_eq!(parsed[2].rel_path, "docs/new file (draft).md");
        assert!(!parsed[2].is_untracked);

        assert_eq!(parsed[3].status_code, "AM");
        assert_eq!(parsed[3].rel_path, "src/café.txt");

        assert_eq!(parsed[4].status_code, "??");
        assert_eq!(
            parsed[4].rel_path,
            "untracked/with spaces & unicode — α.rs"
        );
        assert!(parsed[4].is_untracked);

        assert_eq!(parsed[5].status_code, "R ");
        assert_eq!(parsed[5].rel_path, "new/bar baz.rs");
        assert_eq!(parsed[5].old_path.as_deref(), Some("old/foo.rs"));
    }

    #[test]
    fn agent_attribution_tracks_edit_write_multiedit_and_apply_patch() {
        let root = temp_repo_dir("attr");
        let sub = root.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.rs"), "fn a() {}\n").unwrap();

        let mut attr = AgentAttribution::new();
        let cwd = root.to_str().unwrap();

        attr.record_tool_file_edit("Main", "Edit", &json!({"file_path": "src/a.rs"}), cwd);
        attr.record_tool_file_edit(
            "worker#1",
            "Write",
            &json!({"file_path": root.join("src/b.rs").to_str().unwrap()}),
            cwd,
        );
        attr.record_tool_file_edit(
            "Task:reviewer",
            "MultiEdit",
            &json!({"edits": [{"file_path": "./src/c.rs"}]}),
            cwd,
        );
        attr.record_tool_file_edit(
            "coder",
            "apply_patch",
            &json!({"patch": "*** Begin Patch\n*** Update File: src/d.rs\n*** Add File: src/e.rs\n*** End Patch"}),
            cwd,
        );

        assert_eq!(attr.attribute(&root.join("src/a.rs"), None), "Main");
        assert_eq!(attr.attribute(&root.join("src/b.rs"), None), "worker#1");
        assert_eq!(
            attr.attribute(&root.join("src/c.rs"), None),
            "Task:reviewer"
        );
        assert_eq!(attr.attribute(&root.join("src/d.rs"), None), "coder");
        assert_eq!(attr.attribute(&root.join("src/e.rs"), None), "coder");
        // Worktree fallback attribution when no explicit tool edit was recorded
        assert_eq!(
            attr.attribute(&root.join("src/other.rs"), Some("worker#2")),
            "worker#2"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn path_containment_rejects_traversal_and_outside_symlinks() {
        let base = temp_repo_dir("contain");
        let repo = base.join("repo");
        let outside = base.join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "nope").unwrap();

        for bad in ["", "   ", "../outside/secret.txt", "a/../../outside/secret.txt", "/etc/passwd", "a\0b"] {
            assert!(
                validate_path_inside_root(&repo, bad).is_err(),
                "expected containment failure for {bad:?}"
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("link_dir")).unwrap();
            assert!(validate_path_inside_root(&repo, "link_dir/secret.txt").is_err());
        }

        std::fs::write(repo.join("ok.txt"), "ok").unwrap();
        assert!(validate_path_inside_root(&repo, "ok.txt").is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_snapshot_and_revert_tracked_staged_new_and_worktree() {
        let base = temp_repo_dir("git");
        let repo = base.join("repo");
        let wt = base.join("wt-worker");
        let trash_data = base.join("xdg-data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&trash_data).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);
        std::fs::write(repo.join("tracked.txt"), "hello\n").unwrap();
        git(&repo, &["add", "tracked.txt"]);
        git(&repo, &["commit", "-m", "initial"]);

        // Add worktree and make a change inside it
        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
        );
        std::fs::write(wt.join("tracked.txt"), "hello from worktree\n").unwrap();

        // Main repo changes: modified tracked, staged-new, and untracked
        std::fs::write(repo.join("tracked.txt"), "hello modified\n").unwrap();
        std::fs::write(repo.join("staged_new.txt"), "brand new staged\n").unwrap();
        git(&repo, &["add", "staged_new.txt"]);
        std::fs::write(repo.join("untracked file.txt"), "untracked content\n").unwrap();

        let mut attr = AgentAttribution::new();
        attr.record("Main", "tracked.txt", repo.to_str().unwrap());
        attr.record("Main", "staged_new.txt", repo.to_str().unwrap());

        let snap = collect_changes_snapshot(
            repo.to_str().unwrap(),
            &[("worker#1".to_string(), wt.clone())],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.entries.len(), 4);

        let main_tracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "tracked.txt" && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_tracked.attribution, "Main");
        assert!(main_tracked.diff_text.contains("-hello"));
        assert!(main_tracked.diff_text.contains("+hello modified"));

        let staged_new = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "staged_new.txt")
            .unwrap();
        assert_eq!(staged_new.status_code, "A ");
        assert!(!staged_new.is_untracked);
        assert!(staged_new.diff_text.contains("+brand new staged"));

        let untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "untracked file.txt")
            .unwrap();
        assert!(untracked.is_untracked);
        assert!(untracked.diff_text.contains("+untracked content"));

        let wt_entry = snap
            .entries
            .iter()
            .find(|e| e.worktree_label.as_deref() == Some("worker#1"))
            .unwrap();
        assert_eq!(wt_entry.attribution, "worker#1");
        assert!(wt_entry.diff_text.contains("+hello from worktree"));

        // Revert tracked file
        revert_changed_file(&repo, "tracked.txt", " M", false).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("tracked.txt")).unwrap(), "hello\n");

        // Revert staged-new (if gio trash works in this environment; verify unstage regardless)
        let staged_res = revert_changed_file(&repo, "staged_new.txt", "A ", false);
        if staged_res.is_ok() {
            assert!(!repo.join("staged_new.txt").exists());
        }
        // Revert untracked (if gio trash works in this environment)
        let untracked_res = revert_changed_file(&repo, "untracked file.txt", "??", true);
        if untracked_res.is_ok() {
            assert!(!repo.join("untracked file.txt").exists());
        }

        // Cleanup worktree before removing temp dir
        git(&repo, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn changes_snapshot_and_revert_spaces_utf8_staged_new_and_worktree_end_to_end() {
        let base = temp_repo_dir("git-utf8");
        let repo = base.join("repo");
        let wt = base.join("wt-utf8");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("notes")).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);

        let tracked_rel = "docs/café notes (v1).md";
        std::fs::write(repo.join(tracked_rel), "initial line\n").unwrap();
        git(&repo, &["add", tracked_rel]);
        git(&repo, &["commit", "-m", "initial utf8"]);

        // Worktree with modified tracked, staged-new, and untracked files
        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
        );
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(wt.join("notes")).unwrap();
        std::fs::write(wt.join(tracked_rel), "worktree edited line\n").unwrap();
        std::fs::write(wt.join("src/wt staged — α.rs"), "pub fn alpha() {}\n").unwrap();
        git(&wt, &["add", "src/wt staged — α.rs"]);
        std::fs::write(wt.join("notes/wt untracked.txt"), "wt scratch\n").unwrap();

        // Main repo: modified tracked, staged-new, untracked with spaces + UTF-8
        let staged_rel = "src/new module α.rs";
        let untracked_rel = "notes/todo item — β.txt";
        std::fs::write(repo.join(tracked_rel), "main edited line\n").unwrap();
        std::fs::write(repo.join(staged_rel), "pub fn beta() {}\n").unwrap();
        git(&repo, &["add", staged_rel]);
        std::fs::write(repo.join(untracked_rel), "buy coffee\n").unwrap();

        let attr = AgentAttribution::new();
        let snap = collect_changes_snapshot(
            repo.to_str().unwrap(),
            &[("worker-wt".to_string(), wt.clone())],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.entries.len(), 6);

        let main_mod = snap
            .entries
            .iter()
            .find(|e| e.rel_path == tracked_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_mod.status_code, " M");
        assert!(main_mod.diff_text.contains("+main edited line"));

        let main_staged = snap
            .entries
            .iter()
            .find(|e| e.rel_path == staged_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_staged.status_code, "A ");
        assert!(main_staged.diff_text.contains("+pub fn beta() {}"));

        let main_untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == untracked_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_untracked.status_code, "??");
        assert!(main_untracked.is_untracked);
        assert!(main_untracked.diff_text.contains("+buy coffee"));

        let wt_staged = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "src/wt staged — α.rs" && e.worktree_label.as_deref() == Some("worker-wt"))
            .unwrap();
        assert_eq!(wt_staged.status_code, "A ");
        assert!(wt_staged.diff_text.contains("+pub fn alpha() {}"));

        let wt_untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "notes/wt untracked.txt" && e.worktree_label.as_deref() == Some("worker-wt"))
            .unwrap();
        assert!(wt_untracked.is_untracked);

        // Traversal rejection on revert_changed_file
        assert!(revert_changed_file(&repo, "../outside.txt", " M", false).is_err());
        assert!(revert_changed_file(&repo, "/etc/passwd", " M", false).is_err());

        // Revert tracked file with spaces + UTF-8
        revert_changed_file(&repo, tracked_rel, " M", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join(tracked_rel)).unwrap(),
            "initial line\n"
        );

        // Revert staged-new file with spaces + UTF-8: verify index is unstaged even if gio trash fails on tmpfs
        let _ = revert_changed_file(&repo, staged_rel, "A ", false);
        let status_after = git(&repo, &["-c", "core.quotePath=false", "status", "--porcelain=v1", "-uall"]);
        assert!(
            !status_after.lines().any(|l| l.starts_with("A ") && l.contains(staged_rel)),
            "staged-new file should be unstaged from index, got:\n{status_after}"
        );

        git(&repo, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_changes_snapshot_with_base_tracks_worktree_commits_binary_and_untracked() {
        let base = temp_repo_dir("wt-base");
        let repo = base.join("repo");
        let wt = base.join("wt-impl");
        std::fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);
        std::fs::write(repo.join("lib.rs"), "pub fn v1() {}\n").unwrap();
        std::fs::write(repo.join("blob.bin"), &[1u8, 2, 3, 4]).unwrap();
        git(&repo, &["add", "lib.rs", "blob.bin"]);
        git(&repo, &["commit", "-m", "base"]);
        let base_oid = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), &base_oid],
        );

        // Committed edit inside detached worktree (only visible when diffing against base_oid)
        std::fs::write(wt.join("lib.rs"), "pub fn v2() {}\n").unwrap();
        git(&wt, &["add", "lib.rs"]);
        git(&wt, &["commit", "-m", "subagent committed change"]);

        // Uncommitted binary edit + untracked UTF-8 file
        std::fs::write(wt.join("blob.bin"), &[0u8, 255, 254, 9]).unwrap();
        std::fs::write(wt.join("notes — α.txt"), "new note\n").unwrap();

        let attr = AgentAttribution::new();
        let snap = collect_changes_snapshot_with_base(
            repo.to_str().unwrap(),
            &[(
                "sub-1".to_string(),
                "implementer#1".to_string(),
                wt.clone(),
                Some(base_oid.clone()),
            )],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.worktrees.len(), 1);
        assert_eq!(snap.worktrees[0].id, "sub-1");
        assert_eq!(snap.worktrees[0].label, "implementer#1");
        assert_eq!(snap.worktrees[0].base_oid.as_deref(), Some(base_oid.as_str()));
        assert_eq!(snap.worktrees[0].changed_count, 3);

        let committed = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "lib.rs")
            .unwrap();
        assert_eq!(committed.worktree_label.as_deref(), Some("implementer#1"));
        assert_eq!(committed.attribution, "implementer#1");
        assert!(committed.diff_text.contains("+pub fn v2() {}"));

        let bin_entry = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "blob.bin")
            .unwrap();
        assert!(bin_entry.diff_text.contains("GIT binary patch"));

        let untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "notes — α.txt")
            .unwrap();
        assert!(untracked.is_untracked);
        assert!(untracked.diff_text.contains("+new note"));

        git(&repo, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn diff_display_buffers_preserve_utf8_byte_lockstep() {
        let diff = "--- a/café.rs\n+++ b/café.rs\n@@ -1,2 +1,2 @@\n-let x = \"α\";\n+let x = \"🚀\";\n context café\n";
        let (text, styles) = compute_diff_display_buffers(diff, true, false);
        assert_eq!(text, diff);
        assert_eq!(text.len(), styles.len());
        let h_idx = text.find("@@ -1,2").unwrap();
        assert_eq!(styles.as_bytes()[h_idx] as char, markdown::DIFF_HUNK);
        let del_str = "-let x = \"α\";";
        let del_idx = text.find(del_str).unwrap();
        assert!(styles[del_idx..del_idx + del_str.len()]
            .chars()
            .all(|c| c == markdown::DIFF_DEL));
        let add_str = "+let x = \"🚀\";";
        let add_idx = text.find(add_str).unwrap();
        assert!(styles[add_idx..add_idx + add_str.len()]
            .chars()
            .all(|c| c == markdown::DIFF_ADD));

        // Clean message
        let (clean_txt, clean_sty) =
            compute_diff_display_buffers("Working tree is clean. — ✓", false, false);
        assert_eq!(clean_txt.len(), clean_sty.len());
        assert!(clean_sty.chars().all(|c| c == markdown::DIM));

        // Error message
        let (err_txt, err_sty) =
            compute_diff_display_buffers("Not a git repository — café", false, true);
        assert_eq!(err_txt.len(), err_sty.len());
        assert!(err_sty.chars().all(|c| c == markdown::ERROR));

        // Empty message
        let (empty_txt, empty_sty) = compute_diff_display_buffers("", false, false);
        assert_eq!(empty_txt, "");
        assert_eq!(empty_sty, "");

        // NUL sanitization preserves byte lockstep
        let (nul_txt, nul_sty) = compute_diff_display_buffers("+a\0b 🚀\n", true, false);
        assert!(!nul_txt.contains('\0'));
        assert_eq!(nul_txt.len(), nul_sty.len());
    }

    #[test]
    fn stage_toggle_budget_checkpoints_and_context_view_models() {
        assert!(!is_entry_staged(" M"));
        assert!(!is_entry_staged("??"));
        assert!(!is_entry_staged(""));
        assert!(is_entry_staged("A "));
        assert!(is_entry_staged("M "));
        assert!(is_entry_staged("MM"));
        assert!(is_entry_staged("D "));
        assert!(is_entry_staged("R "));

        let parsed = parse_budget_inputs("1.50", "5", "80,000", "100_000").unwrap();
        assert_eq!(parsed.warn_cost_usd, Some(1.5));
        assert_eq!(parsed.max_cost_usd, Some(5.0));
        assert_eq!(parsed.warn_tokens, Some(80_000));
        assert_eq!(parsed.max_tokens, Some(100_000));

        let cleared = parse_budget_inputs("", "  ", "", "").unwrap();
        assert_eq!(cleared, BudgetInputValues::default());

        assert!(parse_budget_inputs("-1", "", "", "").is_err());
        assert!(parse_budget_inputs("", "", "0", "").is_err());
        assert!(parse_budget_inputs("10", "5", "", "").is_err());
        assert!(parse_budget_inputs("", "", "200", "100").is_err());

        let mut status = InspectorStatusData::default();
        assert!(status.checkpoints.is_empty());
        assert!(status.context_entries.is_empty());
        status.input_tokens = 1200;
        status.output_tokens = 300;
        let (line_ok, col_ok) = format_budget_status_line(&status);
        assert_eq!(col_ok, "dim");
        assert!(line_ok.contains("1,500 tok"));
        assert!(line_ok.contains("No budget cap"));

        status.billed_tokens = 85_000;
        status.budget_warn_tokens = Some(80_000);
        status.budget_max_tokens = Some(100_000);
        status.budget_warned = true;
        let (line_warn, col_warn) = format_budget_status_line(&status);
        assert_eq!(col_warn, "exec");
        assert!(line_warn.contains("Budget warning"));
        assert!(line_warn.contains("85,000 tok"));

        status.budget_exceeded = true;
        status.budget_max_cost = Some(2.5);
        let (line_bad, col_bad) = format_budget_status_line(&status);
        assert_eq!(col_bad, "bad");
        assert!(line_bad.contains("CAP EXCEEDED"));
        assert!(line_bad.contains("$2.50"));

        let cp = CheckpointListItem {
            turn_index: 3,
            label: "Refactor parser".into(),
            timestamp_label: "12:04".into(),
            has_storage: true,
        };
        assert_eq!(format_checkpoint_row(&cp), "Turn 3 · Refactor parser · 12:04");

        let cp_no_fs = CheckpointListItem {
            turn_index: 1,
            label: "Init".into(),
            timestamp_label: String::new(),
            has_storage: false,
        };
        assert_eq!(format_checkpoint_row(&cp_no_fs), "Turn 1 · Init [no fs]");

        let ctx_active = ContextEntry {
            label: "CLAUDE.md".into(),
            kind: crate::git_ops::ContextKind::Rules,
            scope: "project".into(),
            path: PathBuf::from("/tmp/CLAUDE.md"),
            active_for_backend: true,
            size_bytes: 128,
        };
        assert_eq!(format_context_row(&ctx_active), "● [rules] CLAUDE.md (project)");

        let ctx_inactive = ContextEntry {
            label: "AGENTS.md".into(),
            kind: crate::git_ops::ContextKind::Rules,
            scope: "ancestor".into(),
            path: PathBuf::from("/tmp/AGENTS.md"),
            active_for_backend: false,
            size_bytes: 64,
        };
        assert_eq!(
            format_context_row(&ctx_inactive),
            "○ [rules] AGENTS.md (ancestor)"
        );

        let snap = ChangesSnapshot::default();
        assert!(snap.worktrees.is_empty());
    }

    #[test]
    fn permission_button_behaviors_match_backend_decisions() {
        assert_eq!(PERM_BEHAVIOR_ALLOW, "allow");
        assert_eq!(PERM_BEHAVIOR_ALWAYS, "always");
        assert_eq!(PERM_BEHAVIOR_DENY, "deny");
        assert_eq!(permission_button_behaviors(), ["allow", "always", "deny"]);
    }
}
