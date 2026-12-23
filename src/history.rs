//! Cross-backend session history indexing and replay:
//! - Claude Code: `~/.claude/projects/*/*.jsonl`
//! - Codex: `$CODEX_HOME/sessions/**/rollout-*.jsonl` and `archived_sessions/**/rollout-*.jsonl`
//! - Gemini CLI: `~/.gemini/tmp/*/chats/session-*.{json,jsonl}`
//! - OpenClaw / ACP: `~/.openclaw/agents/*/sessions/*.jsonl` and `~/.openclaw/sessions/*.jsonl`
//! - Antigravity: local archive + `~/.gemini/antigravity/brain/<uuid>/{.metadata.json,task.md}`
//! - Local feather-code archive: `<XDG_DATA_HOME|~/.local/share>/feather-code/history/<backend>/<id>.jsonl`

use crate::backends::{claude::Mapper, flatten_text, home};
use crate::platform::RealPath;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct HistoryDirs {
    pub claude_projects: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub gemini_home: Option<PathBuf>,
    pub openclaw_home: Option<PathBuf>,
    pub antigravity_brain: Option<PathBuf>,
    pub local_archive: Option<PathBuf>,
}

impl HistoryDirs {
    pub fn real() -> Self {
        let h = home();
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| h.join(".codex"));
        Self {
            claude_projects: Some(h.join(".claude/projects")),
            codex_home: Some(codex_home),
            gemini_home: Some(h.join(".gemini")),
            openclaw_home: Some(h.join(".openclaw")),
            antigravity_brain: Some(h.join(".gemini/antigravity/brain")),
            local_archive: Some(local_archive_dir()),
        }
    }

    fn allowed_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(p) = &self.claude_projects {
            roots.push(p.clone());
        }
        if let Some(p) = &self.codex_home {
            roots.push(p.join("sessions"));
            roots.push(p.join("archived_sessions"));
        }
        let default_codex = home().join(".codex");
        if self.codex_home.as_ref() != Some(&default_codex) {
            roots.push(default_codex.join("sessions"));
            roots.push(default_codex.join("archived_sessions"));
        }
        if let Some(p) = &self.gemini_home {
            roots.push(p.join("tmp"));
        }
        if let Some(p) = &self.openclaw_home {
            roots.push(p.clone());
        }
        if let Some(p) = &self.local_archive {
            roots.push(p.clone());
        }
        roots
    }
}

/// Root directory for feather-code's cross-backend local session archive.
pub fn local_archive_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| home().join(".local/share"))
        .join("feather-code/history")
}

fn sanitize_segment(s: &str, fallback: &str) -> String {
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

/// Appends one normalized JSON event line to the local archive.
/// `dir` may be either the target `.jsonl` file path or the base archive directory
/// (in which case `<dir>/<backend>/<session_key>.jsonl` is used).
pub fn append_local_record(dir: &Path, record: &Value) -> Result<(), String> {
    let target = if dir.extension().is_some_and(|e| e == "jsonl") {
        dir.to_path_buf()
    } else {
        let backend = sanitize_segment(record["backend"].as_str().unwrap_or("unknown"), "unknown");
        let key = sanitize_segment(
            record["session_key"]
                .as_str()
                .or(record["native_id"].as_str())
                .or(record["id"].as_str())
                .unwrap_or("session"),
            "session",
        );
        dir.join(backend).join(format!("{key}.jsonl"))
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut line = serde_json::to_string(record).map_err(|e| e.to_string())?;
    line.push('\n');
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&target)
        .map_err(|e| e.to_string())?;
    file.write_all(line.as_bytes()).map_err(|e| e.to_string())
}

/// The lines of a transcript up to the end of the file or a read error. Bytes that are not UTF-8 are replaced, so one
/// damaged line costs at most itself and not the rest of the conversation.
fn lines_lossy(mut r: impl BufRead) -> impl Iterator<Item = String> {
    let mut buf = Vec::new();
    std::iter::from_fn(move || {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(
                String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\n', '\r'])
                    .to_string(),
            ),
        }
    })
}

fn file_mtime_size(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some((t, m.len()))
}

fn walk_files(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    pred: &impl Fn(&Path) -> bool,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            walk_files(&path, depth + 1, max_depth, pred, out);
        } else if ft.is_file() && pred(&path) {
            out.push(path);
        }
    }
}

#[derive(Clone, Debug)]
struct DiscoveredEntry {
    backend: String,
    path: PathBuf,
    native_id: String,
    cwd: String,
    title: String,
    mtime: u64,
    size: u64,
    source: &'static str,
}

fn cwd_valid_if_present(cwd: &str) -> bool {
    cwd.is_empty() || Path::new(cwd).is_dir()
}

fn clip_title(s: &str) -> String {
    let line = s.trim().lines().next().unwrap_or("").trim();
    line.chars().take(140).collect()
}

pub fn list(limit: usize) -> Vec<Value> {
    list_with_dirs(limit, &HistoryDirs::real())
}

pub fn list_with_dirs(limit: usize, dirs: &HistoryDirs) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let mut raw_entries: Vec<DiscoveredEntry> = Vec::new();
    collect_claude(dirs, &mut raw_entries);
    collect_codex(dirs, &mut raw_entries);
    collect_gemini(dirs, &mut raw_entries);
    collect_openclaw(dirs, &mut raw_entries);
    collect_local_archive(dirs, &mut raw_entries);
    collect_antigravity_brain(dirs, &mut raw_entries);

    // Deduplicate by (backend, native_id). Prefer native transcripts with content over local archive,
    // keeping `local_path` when both exist.
    #[derive(Clone)]
    struct Merged {
        primary: DiscoveredEntry,
        local_path: Option<PathBuf>,
        max_mtime: u64,
    }

    let mut map: HashMap<(String, String), Merged> = HashMap::new();
    for entry in raw_entries {
        if entry.native_id.is_empty() {
            continue;
        }
        let key = (entry.backend.clone(), entry.native_id.clone());
        match map.get_mut(&key) {
            None => {
                let local_path = (entry.source == "local").then(|| entry.path.clone());
                let max_mtime = entry.mtime;
                map.insert(
                    key,
                    Merged {
                        primary: entry,
                        local_path,
                        max_mtime,
                    },
                );
            }
            Some(existing) => {
                existing.max_mtime = existing.max_mtime.max(entry.mtime);
                if entry.source == "local" {
                    if existing.local_path.is_none() {
                        existing.local_path = Some(entry.path.clone());
                    }
                    if existing.primary.title.is_empty() && !entry.title.is_empty() {
                        existing.primary.title = entry.title.clone();
                    }
                    if existing.primary.cwd.is_empty() && !entry.cwd.is_empty() {
                        existing.primary.cwd = entry.cwd.clone();
                    }
                    let replace = (existing.primary.source == "brain" && entry.size > 0)
                        || (existing.primary.size == 0 && entry.size > 0);
                    if replace {
                        let fallback_title = existing.primary.title.clone();
                        let fallback_cwd = existing.primary.cwd.clone();
                        existing.primary = entry;
                        if existing.primary.title.is_empty() {
                            existing.primary.title = fallback_title;
                        }
                        if existing.primary.cwd.is_empty() {
                            existing.primary.cwd = fallback_cwd;
                        }
                    }
                } else if entry.source == "brain" {
                    if existing.primary.title.is_empty() && !entry.title.is_empty() {
                        existing.primary.title = entry.title.clone();
                    }
                    if existing.primary.cwd.is_empty() && !entry.cwd.is_empty() {
                        existing.primary.cwd = entry.cwd.clone();
                    }
                    let replace = existing.primary.size == 0
                        || (existing.primary.source == "brain"
                            && entry.mtime > existing.primary.mtime
                            && entry.size > 0);
                    if replace {
                        let fallback_title = existing.primary.title.clone();
                        let fallback_cwd = existing.primary.cwd.clone();
                        existing.primary = entry;
                        if existing.primary.title.is_empty() {
                            existing.primary.title = fallback_title;
                        }
                        if existing.primary.cwd.is_empty() {
                            existing.primary.cwd = fallback_cwd;
                        }
                    }
                } else {
                    let entry_has_content = entry.size > 0;
                    let existing_is_native = existing.primary.source == "native";
                    let replace = if !existing_is_native {
                        entry_has_content || existing.primary.size == 0
                    } else {
                        entry.mtime > existing.primary.mtime && entry_has_content
                    };
                    if replace {
                        let fallback_title = existing.primary.title.clone();
                        let fallback_cwd = existing.primary.cwd.clone();
                        existing.primary = entry;
                        if existing.primary.title.is_empty() {
                            existing.primary.title = fallback_title;
                        }
                        if existing.primary.cwd.is_empty() {
                            existing.primary.cwd = fallback_cwd;
                        }
                    }
                }
            }
        }
    }

    let mut merged: Vec<Merged> = map.into_values().collect();
    merged.sort_by(|a, b| {
        b.max_mtime
            .cmp(&a.max_mtime)
            .then_with(|| a.primary.native_id.cmp(&b.primary.native_id))
    });

    merged
        .into_iter()
        .filter(|m| m.primary.size > 0 || m.primary.source == "brain")
        .filter(|m| cwd_valid_if_present(&m.primary.cwd))
        .take(limit)
        .map(|m| {
            let mut item = json!({
                "backend": m.primary.backend,
                "path": m.primary.path,
                "native_id": m.primary.native_id,
                "cwd": m.primary.cwd,
                "title": m.primary.title,
                "mtime": m.max_mtime,
                "size": m.primary.size,
                "source": m.primary.source,
            });
            if let Some(lp) = m.local_path {
                if lp != m.primary.path {
                    item["local_path"] = json!(lp);
                }
            }
            item
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

fn collect_claude(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(root) = &dirs.claude_projects else {
        return;
    };
    let Ok(projects) = fs::read_dir(root) else {
        return;
    };
    let mut files = Vec::new();
    for p in projects.flatten() {
        let Ok(rd) = fs::read_dir(p.path()) else {
            continue;
        };
        for f in rd.flatten() {
            let path = f.path();
            if path.extension().is_some_and(|e| e == "jsonl") {
                if let Some((mtime, size)) = file_mtime_size(&path) {
                    if size > 0 {
                        files.push((mtime, size, path));
                    }
                }
            }
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (mtime, size, path) in files {
        let (cwd, title, sidechain) = peek(&path);
        if sidechain || !cwd_valid_if_present(&cwd) {
            continue;
        }
        let Some(native_id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        out.push(DiscoveredEntry {
            backend: "claude".into(),
            path,
            native_id,
            cwd,
            title,
            mtime,
            size,
            source: "native",
        });
    }
}

/// The folder and the first thing the person typed, from the first 256 KB of a Claude transcript.
fn peek(path: &Path) -> (String, String, bool) {
    let Ok(f) = fs::File::open(path) else {
        return Default::default();
    };
    let r = BufReader::new(f.take(256 * 1024));
    let (mut cwd, mut title, mut summary) = (String::new(), String::new(), String::new());
    for line in lines_lossy(r) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            return (cwd, title, true);
        }
        match v["type"].as_str() {
            Some("summary") if summary.is_empty() => {
                summary = v["summary"].as_str().unwrap_or("").to_string()
            }
            Some("custom-title") => summary = v["customTitle"].as_str().unwrap_or("").to_string(),
            Some("user") if title.is_empty() && v["isMeta"].as_bool() != Some(true) => {
                if cwd.is_empty() {
                    cwd = v["cwd"].as_str().unwrap_or("").to_string();
                }
                let c = &v["message"]["content"];
                let t = c.as_str().map(String::from).or_else(|| {
                    c.as_array()?
                        .iter()
                        .find(|b| b["type"] == "text")
                        .and_then(|b| b["text"].as_str())
                        .map(String::from)
                });
                if let Some(t) = t {
                    let t = t.trim();
                    if !t.starts_with('<') && !t.starts_with("Caveat:") && !t.is_empty() {
                        title = t.chars().take(140).collect();
                    }
                }
            }
            _ => {
                if cwd.is_empty() {
                    if let Some(c) = v["cwd"].as_str() {
                        cwd = c.to_string();
                    }
                }
            }
        }
        if !title.is_empty() && !cwd.is_empty() && !summary.is_empty() {
            break;
        }
    }
    if !summary.is_empty() {
        title = summary;
    }
    (cwd, title, false)
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

fn is_codex_rollout(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-"))
}

/// Tokens in a Codex thread's context after its last request, and the size of the context (0 = not known).
pub fn codex_context(codex_home: &Path, thread: &str) -> Option<(u64, u64)> {
    use std::io::{Seek, SeekFrom};
    if thread.is_empty() {
        return None;
    }
    let ending = format!("-{thread}.jsonl");
    let mut files = Vec::new();
    let is_thread = |p: &Path| {
        is_codex_rollout(p)
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&ending))
    };
    walk_files(&codex_home.join("sessions"), 0, 8, &is_thread, &mut files);
    // Only the end: these files can be large, and the count comes after every request.
    const TAIL: u64 = 1024 * 1024;
    let mut f = fs::File::open(files.into_iter().max()?).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut last = None;
    for line in lines_lossy(BufReader::new(f)) {
        if !line.contains("token_count") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let info = &v["payload"]["info"];
        if v["payload"]["type"] == "token_count" {
            if let Some(used) = info["last_token_usage"]["total_tokens"].as_u64() {
                last = Some((used, info["model_context_window"].as_u64().unwrap_or(0)));
            }
        }
    }
    last
}

fn collect_codex(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(codex_home) = &dirs.codex_home else {
        return;
    };
    let mut files = Vec::new();
    for sub in ["sessions", "archived_sessions"] {
        let dir = codex_home.join(sub);
        if dir.is_dir() {
            walk_files(&dir, 0, 8, &is_codex_rollout, &mut files);
        }
    }
    for path in files {
        let Some((mtime, size)) = file_mtime_size(&path) else {
            continue;
        };
        if size == 0 {
            continue;
        }
        let (native_id, cwd, title) = peek_codex(&path);
        if !cwd_valid_if_present(&cwd) {
            continue;
        }
        out.push(DiscoveredEntry {
            backend: "codex".into(),
            path,
            native_id,
            cwd,
            title,
            mtime,
            size,
            source: "native",
        });
    }
}

fn is_codex_injected_text(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<app-context>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<skills_instructions>")
        || t.starts_with("# AGENTS.md instructions")
}

fn extract_codex_text_parts(content: &Value, filter_injected: bool) -> String {
    if let Some(s) = content.as_str() {
        let s = s.trim();
        if !s.is_empty() && (!filter_injected || !is_codex_injected_text(s)) {
            return s.to_string();
        }
        return String::new();
    }
    let Some(arr) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in arr {
        let ty = item["type"].as_str().unwrap_or("");
        if matches!(
            ty,
            "input_text" | "output_text" | "text" | "summary_text" | ""
        ) {
            if let Some(t) = item["text"].as_str() {
                let trimmed = t.trim();
                if !trimmed.is_empty() && (!filter_injected || !is_codex_injected_text(trimmed)) {
                    parts.push(t);
                }
            }
        }
    }
    parts.join("\n")
}

fn peek_codex(path: &Path) -> (String, String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(f) = fs::File::open(path) else {
        return (stem, String::new(), String::new());
    };
    let r = BufReader::new(f.take(512 * 1024));
    let mut native_id = String::new();
    let mut cwd = String::new();
    let mut title = String::new();
    for line in lines_lossy(r) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("session_meta") => {
                let p = &v["payload"];
                if native_id.is_empty() {
                    if let Some(id) = p["id"]
                        .as_str()
                        .or(p["session_id"].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        native_id = id.to_string();
                    }
                }
                if cwd.is_empty() {
                    if let Some(c) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
                        cwd = c.to_string();
                    }
                }
            }
            Some("response_item") if title.is_empty() => {
                let p = &v["payload"];
                if p["type"] == "message" && p["role"] == "user" {
                    let t = extract_codex_text_parts(&p["content"], true);
                    if !t.is_empty() {
                        title = clip_title(&t);
                    }
                }
            }
            Some("event_msg") if title.is_empty() => {
                let p = &v["payload"];
                if p["type"] == "user_message" {
                    if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                        if !is_codex_injected_text(msg) {
                            title = clip_title(msg);
                        }
                    }
                }
            }
            _ => {}
        }
        if !native_id.is_empty() && !cwd.is_empty() && !title.is_empty() {
            break;
        }
    }
    if native_id.is_empty() {
        native_id = stem;
    }
    (native_id, cwd, title)
}

fn replay_codex(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let f = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut n = 0usize;
    let mut seen_response_user = false;
    for (line_idx, line) in lines_lossy(BufReader::new(f)).enumerate() {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        n += 1;
        match v["type"].as_str() {
            Some("response_item") => {
                let p = &v["payload"];
                match p["type"].as_str() {
                    Some("message") => match p["role"].as_str() {
                        Some("user") => {
                            let text = extract_codex_text_parts(&p["content"], true);
                            if !text.is_empty() {
                                seen_response_user = true;
                                emit(json!({"kind": "user", "text": text}));
                            }
                        }
                        Some("assistant") => {
                            let text = extract_codex_text_parts(&p["content"], false);
                            if !text.is_empty() {
                                emit(json!({
                                    "kind": "block",
                                    "key": format!("codex:{line_idx}:text"),
                                    "block": "text",
                                    "text": text,
                                }));
                            }
                        }
                        _ => {}
                    },
                    Some("reasoning") => {
                        let summary_text = extract_codex_text_parts(&p["summary"], false);
                        let content_text = extract_codex_text_parts(&p["content"], false);
                        let text = if !summary_text.is_empty() {
                            summary_text
                        } else if !content_text.is_empty() {
                            content_text
                        } else {
                            p["text"].as_str().unwrap_or("").to_string()
                        };
                        if !text.is_empty() {
                            emit(json!({
                                "kind": "block",
                                "key": format!("codex:{line_idx}:think"),
                                "block": "thinking",
                                "text": text,
                            }));
                        }
                    }
                    Some("function_call") | Some("custom_tool_call") => {
                        let id = p["call_id"]
                            .as_str()
                            .or(p["id"].as_str())
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .unwrap_or_else(|| format!("codex-call-{line_idx}"));
                        let name = p["name"].as_str().unwrap_or("tool");
                        let raw_args = p
                            .get("arguments")
                            .or_else(|| p.get("input"))
                            .unwrap_or(&Value::Null);
                        let input = match raw_args.as_str() {
                            Some(s) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!(s))
                            }
                            None => raw_args.clone(),
                        };
                        emit(json!({"kind": "tool", "id": id, "name": name, "input": input}));
                    }
                    Some("function_call_output") | Some("custom_tool_call_output") => {
                        let id = p["call_id"]
                            .as_str()
                            .or(p["id"].as_str())
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .unwrap_or_else(|| format!("codex-call-{line_idx}"));
                        let raw_out = p
                            .get("output")
                            .or_else(|| p.get("content"))
                            .unwrap_or(&Value::Null);
                        let content = flatten_text(raw_out);
                        let is_error = p["is_error"].as_bool().unwrap_or(false)
                            || p["status"].as_str() == Some("error");
                        emit(json!({
                            "kind": "tool_result",
                            "id": id,
                            "content": content,
                            "is_error": is_error,
                        }));
                    }
                    _ => {}
                }
            }
            Some("event_msg") => {
                let p = &v["payload"];
                if p["type"] == "user_message" && !seen_response_user {
                    if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                        if !is_codex_injected_text(msg) {
                            emit(json!({"kind": "user", "text": msg}));
                        }
                    }
                } else if p["type"] == "turn_aborted" {
                    let reason = p["reason"].as_str().unwrap_or("Turn interrupted");
                    emit(json!({"kind": "note", "text": reason}));
                }
            }
            _ => {}
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// Gemini CLI
// ---------------------------------------------------------------------------

fn load_gemini_projects_map(gemini_home: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(bytes) = fs::read(gemini_home.join("projects.json")) else {
        return map;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return map;
    };
    let obj = v
        .get("projects")
        .and_then(Value::as_object)
        .or_else(|| v.as_object());
    let Some(obj) = obj else {
        return map;
    };
    for (k, val) in obj {
        if let Some(s) = val.as_str() {
            if k.starts_with('/') {
                map.insert(s.to_string(), k.clone());
            } else if s.starts_with('/') {
                map.insert(k.clone(), s.to_string());
            }
        }
    }
    map
}

fn is_gemini_session_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with("session-")
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "json" || e == "jsonl")
}

fn collect_gemini(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(gemini_home) = &dirs.gemini_home else {
        return;
    };
    let tmp_dir = gemini_home.join("tmp");
    let Ok(proj_dirs) = fs::read_dir(&tmp_dir) else {
        return;
    };
    let projects_map = load_gemini_projects_map(gemini_home);
    for proj in proj_dirs.flatten() {
        let proj_path = proj.path();
        if !proj_path.is_dir() {
            continue;
        }
        let proj_key = proj.file_name().to_string_lossy().into_owned();
        let dot_project_root = fs::read_to_string(proj_path.join(".project_root"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let chats_dir = proj_path.join("chats");
        let Ok(chats) = fs::read_dir(&chats_dir) else {
            continue;
        };
        for f in chats.flatten() {
            let path = f.path();
            if !is_gemini_session_file(&path) {
                continue;
            }
            let Some((mtime, size)) = file_mtime_size(&path) else {
                continue;
            };
            if size == 0 {
                continue;
            }
            let (native_id, mut cwd, project_hash, title) = peek_gemini(&path);
            if cwd.is_empty() {
                cwd = projects_map
                    .get(&project_hash)
                    .or_else(|| projects_map.get(&proj_key))
                    .cloned()
                    .or_else(|| dot_project_root.clone())
                    .unwrap_or_default();
            }
            if !cwd_valid_if_present(&cwd) {
                continue;
            }
            out.push(DiscoveredEntry {
                backend: "gemini".into(),
                path,
                native_id,
                cwd,
                title,
                mtime,
                size,
                source: "native",
            });
        }
    }
}

fn gemini_message_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut out = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            } else if let Some(t) = item["text"].as_str() {
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
        }
        return out.join("\n");
    }
    flatten_text(content)
}

fn peek_gemini(path: &Path) -> (String, String, String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(bytes) = fs::read(path) else {
        return (stem, String::new(), String::new(), String::new());
    };
    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
        let native_id = v["sessionId"]
            .as_str()
            .or(v["session_id"].as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| stem.clone());
        let cwd = v["cwd"]
            .as_str()
            .or(v["projectPath"].as_str())
            .or(v["workspacePath"].as_str())
            .unwrap_or("")
            .to_string();
        let project_hash = v["projectHash"].as_str().unwrap_or("").to_string();
        let mut title = String::new();
        if let Some(msgs) = v["messages"].as_array() {
            for m in msgs {
                let ty = m["type"].as_str().or(m["role"].as_str()).unwrap_or("");
                if ty == "user" {
                    let t = gemini_message_text(&m["content"]);
                    if !t.trim().is_empty() {
                        title = clip_title(&t);
                        break;
                    }
                }
            }
        }
        return (native_id, cwd, project_hash, title);
    }

    // JSONL fallback
    let text = String::from_utf8_lossy(&bytes);
    let mut native_id = String::new();
    let mut cwd = String::new();
    let mut project_hash = String::new();
    let mut title = String::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if native_id.is_empty() {
            if let Some(id) = v["sessionId"]
                .as_str()
                .or(v["session_id"].as_str())
                .filter(|s| !s.is_empty())
            {
                native_id = id.to_string();
            }
        }
        if cwd.is_empty() {
            if let Some(c) = v["cwd"].as_str().filter(|s| !s.is_empty()) {
                cwd = c.to_string();
            }
        }
        if project_hash.is_empty() {
            if let Some(h) = v["projectHash"].as_str().filter(|s| !s.is_empty()) {
                project_hash = h.to_string();
            }
        }
        if title.is_empty() {
            let ty = v["type"].as_str().or(v["role"].as_str()).unwrap_or("");
            if ty == "user" || (ty == "message" && v["role"].as_str() == Some("user")) {
                let t = gemini_message_text(&v["content"]);
                if !t.trim().is_empty() {
                    title = clip_title(&t);
                }
            }
        }
    }
    if native_id.is_empty() {
        native_id = stem;
    }
    (native_id, cwd, project_hash, title)
}

fn emit_gemini_message(m: &Value, idx: usize, emit: &dyn Fn(Value)) {
    let ty = m["type"].as_str().or(m["role"].as_str()).unwrap_or("");
    match ty {
        "user" => {
            let text = gemini_message_text(&m["content"]);
            if !text.is_empty() {
                emit(json!({"kind": "user", "text": text}));
            }
        }
        "gemini" | "model" | "assistant" => {
            if let Some(thoughts) = m["thoughts"].as_array() {
                let mut t_parts = Vec::new();
                for th in thoughts {
                    let s = th["description"]
                        .as_str()
                        .or(th["subject"].as_str())
                        .or(th["text"].as_str())
                        .or_else(|| th.as_str())
                        .unwrap_or("");
                    if !s.trim().is_empty() {
                        t_parts.push(s);
                    }
                }
                if !t_parts.is_empty() {
                    emit(json!({
                        "kind": "block",
                        "key": format!("gemini:{idx}:think"),
                        "block": "thinking",
                        "text": t_parts.join("\n"),
                    }));
                }
            }
            let text = gemini_message_text(&m["content"]);
            if !text.is_empty() {
                emit(json!({
                    "kind": "block",
                    "key": format!("gemini:{idx}:text"),
                    "block": "text",
                    "text": text,
                }));
            }
            if let Some(tcs) = m["toolCalls"].as_array() {
                for (tc_idx, tc) in tcs.iter().enumerate() {
                    let id = tc["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| format!("gemini-{idx}-{tc_idx}"));
                    let name = tc["name"]
                        .as_str()
                        .or(tc["displayName"].as_str())
                        .unwrap_or("tool");
                    let input = tc
                        .get("args")
                        .or_else(|| tc.get("input"))
                        .or_else(|| tc.get("parameters"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    emit(json!({"kind": "tool", "id": id, "name": name, "input": input}));
                    if !tc["result"].is_null()
                        || !tc["resultDisplay"].is_null()
                        || !tc["status"].is_null()
                    {
                        let is_error = tc["status"].as_str() == Some("error")
                            || tc["isError"] == true
                            || tc["result"]["error"].is_object();
                        let content = if !tc["result"].is_null() {
                            flatten_text(&tc["result"])
                        } else {
                            flatten_text(&tc["resultDisplay"])
                        };
                        emit(json!({
                            "kind": "tool_result",
                            "id": id,
                            "content": content,
                            "is_error": is_error,
                        }));
                    }
                }
            }
        }
        "info" | "note" => {
            let text = gemini_message_text(&m["content"]);
            if !text.is_empty() {
                emit(json!({"kind": "note", "text": text}));
            }
        }
        "error" => {
            let text = gemini_message_text(&m["content"]);
            if !text.is_empty() {
                emit(json!({"kind": "error", "text": text}));
            }
        }
        _ => {}
    }
}

fn replay_gemini(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
        if let Some(msgs) = v["messages"].as_array() {
            for (idx, m) in msgs.iter().enumerate() {
                emit_gemini_message(m, idx, emit);
            }
            return Ok(msgs.len());
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut n = 0usize;
    for (idx, line) in text.lines().enumerate() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        n += 1;
        if let Some(msgs) = v["messages"].as_array() {
            for (mi, m) in msgs.iter().enumerate() {
                emit_gemini_message(m, idx * 1000 + mi, emit);
            }
        } else {
            match v["type"].as_str() {
                Some("message") => {
                    let role = v["role"].as_str().unwrap_or("");
                    if role == "user" {
                        let t = gemini_message_text(&v["content"]);
                        if !t.is_empty() {
                            emit(json!({"kind": "user", "text": t}));
                        }
                    } else if matches!(role, "assistant" | "model") {
                        let t = gemini_message_text(&v["content"]);
                        if !t.is_empty() {
                            emit(
                                json!({"kind": "block", "key": format!("gemini:{idx}"), "block": "text", "text": t}),
                            );
                        }
                    }
                }
                Some("tool_use") => {
                    let id = v["tool_id"].as_str().unwrap_or("");
                    let name = v["tool_name"]
                        .as_str()
                        .or(v["name"].as_str())
                        .unwrap_or("tool");
                    let input = v
                        .get("parameters")
                        .or_else(|| v.get("input"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    emit(json!({"kind": "tool", "id": id, "name": name, "input": input}));
                }
                Some("tool_result") => {
                    let id = v["tool_id"].as_str().unwrap_or("");
                    let is_error = v["status"].as_str() == Some("error") || v["is_error"] == true;
                    let raw = v
                        .get("output")
                        .or_else(|| v.get("content"))
                        .unwrap_or(&Value::Null);
                    emit(
                        json!({"kind": "tool_result", "id": id, "content": flatten_text(raw), "is_error": is_error}),
                    );
                }
                _ => emit_gemini_message(&v, idx, emit),
            }
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// OpenClaw / ACP
// ---------------------------------------------------------------------------

fn collect_openclaw(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(openclaw) = &dirs.openclaw_home else {
        return;
    };
    let mut candidate_dirs = Vec::new();
    let direct = openclaw.join("sessions");
    if direct.is_dir() {
        candidate_dirs.push(direct);
    }
    if let Ok(agents) = fs::read_dir(openclaw.join("agents")) {
        for agent in agents.flatten() {
            let sdir = agent.path().join("sessions");
            if sdir.is_dir() {
                candidate_dirs.push(sdir);
            }
        }
    }
    for dir in candidate_dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for f in rd.flatten() {
            let path = f.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some((mtime, size)) = file_mtime_size(&path) else {
                continue;
            };
            if size == 0 {
                continue;
            }
            let (native_id, cwd, title) = peek_acp(&path);
            if !cwd_valid_if_present(&cwd) {
                continue;
            }
            out.push(DiscoveredEntry {
                backend: "acp".into(),
                path,
                native_id,
                cwd,
                title,
                mtime,
                size,
                source: "native",
            });
        }
    }
}

fn acp_text_from_content(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for p in arr {
            let ty = p["type"].as_str().unwrap_or("");
            if ty == "text" || ty.is_empty() {
                if let Some(t) = p["text"].as_str() {
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
        }
        return parts.join("\n");
    }
    flatten_text(content)
}

fn peek_acp(path: &Path) -> (String, String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(f) = fs::File::open(path) else {
        return (stem, String::new(), String::new());
    };
    let r = BufReader::new(f.take(256 * 1024));
    let mut native_id = String::new();
    let mut cwd = String::new();
    let mut title = String::new();
    for line in lines_lossy(r) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("session") => {
                if native_id.is_empty() {
                    if let Some(id) = v["id"]
                        .as_str()
                        .or(v["sessionId"].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        native_id = id.to_string();
                    }
                }
                if cwd.is_empty() {
                    if let Some(c) = v["cwd"].as_str().filter(|s| !s.is_empty()) {
                        cwd = c.to_string();
                    }
                }
            }
            Some("message") if title.is_empty() => {
                let msg = v.get("message").unwrap_or(&v);
                if msg["role"].as_str() == Some("user") {
                    let t = acp_text_from_content(&msg["content"]);
                    if !t.trim().is_empty() {
                        title = clip_title(&t);
                    }
                }
            }
            _ => {}
        }
        if !native_id.is_empty() && !cwd.is_empty() && !title.is_empty() {
            break;
        }
    }
    if native_id.is_empty() {
        native_id = stem;
    }
    (native_id, cwd, title)
}

fn replay_acp(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let f = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut n = 0usize;
    for (line_idx, line) in lines_lossy(BufReader::new(f)).enumerate() {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        n += 1;
        match v["type"].as_str() {
            Some("message") => {
                let msg = v.get("message").unwrap_or(&v);
                let role = msg["role"].as_str().unwrap_or("");
                let content = &msg["content"];
                match role {
                    "user" => {
                        let text = acp_text_from_content(content);
                        if !text.is_empty() {
                            emit(json!({"kind": "user", "text": text}));
                        }
                    }
                    "assistant" => {
                        if let Some(s) = content.as_str() {
                            if !s.is_empty() {
                                emit(json!({
                                    "kind": "block",
                                    "key": format!("acp:{line_idx}:text"),
                                    "block": "text",
                                    "text": s,
                                }));
                            }
                        } else if let Some(arr) = content.as_array() {
                            for (pi, part) in arr.iter().enumerate() {
                                match part["type"].as_str() {
                                    Some("text") => {
                                        let t = part["text"].as_str().unwrap_or("");
                                        if !t.is_empty() {
                                            emit(json!({
                                                "kind": "block",
                                                "key": format!("acp:{line_idx}:{pi}:text"),
                                                "block": "text",
                                                "text": t,
                                            }));
                                        }
                                    }
                                    Some("thinking") => {
                                        let t = part["thinking"]
                                            .as_str()
                                            .or(part["text"].as_str())
                                            .unwrap_or("");
                                        if !t.is_empty() {
                                            emit(json!({
                                                "kind": "block",
                                                "key": format!("acp:{line_idx}:{pi}:think"),
                                                "block": "thinking",
                                                "text": t,
                                            }));
                                        }
                                    }
                                    Some("toolCall") | Some("tool_use") => {
                                        let id = part["id"]
                                            .as_str()
                                            .or(part["toolCallId"].as_str())
                                            .filter(|s| !s.is_empty())
                                            .map(String::from)
                                            .unwrap_or_else(|| format!("acp-tool-{line_idx}-{pi}"));
                                        let name = part["name"].as_str().unwrap_or("tool");
                                        let input = part
                                            .get("arguments")
                                            .or_else(|| part.get("input"))
                                            .cloned()
                                            .unwrap_or(Value::Null);
                                        emit(
                                            json!({"kind": "tool", "id": id, "name": name, "input": input}),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "toolResult" | "tool_result" => {
                        let id = msg["toolCallId"]
                            .as_str()
                            .or(msg["tool_use_id"].as_str())
                            .or(msg["id"].as_str())
                            .unwrap_or("");
                        let is_error = msg["isError"].as_bool().unwrap_or(false)
                            || msg["is_error"].as_bool().unwrap_or(false);
                        emit(json!({
                            "kind": "tool_result",
                            "id": id,
                            "content": flatten_text(content),
                            "is_error": is_error,
                        }));
                    }
                    _ => {}
                }
            }
            Some("tool_result") => {
                let id = v["toolCallId"]
                    .as_str()
                    .or(v["tool_use_id"].as_str())
                    .or(v["id"].as_str())
                    .unwrap_or("");
                let is_error = v["isError"].as_bool().unwrap_or(false)
                    || v["is_error"].as_bool().unwrap_or(false);
                emit(json!({
                    "kind": "tool_result",
                    "id": id,
                    "content": flatten_text(&v["content"]),
                    "is_error": is_error,
                }));
            }
            _ => {}
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// Antigravity Brain Discovery & Replay
// ---------------------------------------------------------------------------

fn collect_antigravity_brain(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(brain_dir) = &dirs.antigravity_brain else {
        return;
    };
    let Ok(rd) = fs::read_dir(brain_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let uuid = entry.file_name().to_string_lossy().into_owned();
        if uuid.starts_with('.') || uuid.is_empty() {
            continue;
        }
        let meta_path = dir.join(".metadata.json");
        let task_path = dir.join("task.md");
        let primary_path = if meta_path.is_file() {
            meta_path.clone()
        } else if task_path.is_file() {
            task_path.clone()
        } else {
            continue;
        };
        let Some((mtime, size)) = file_mtime_size(&primary_path) else {
            continue;
        };
        let mut cwd = String::new();
        let mut title = String::new();
        if let Ok(bytes) = fs::read(&meta_path) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                cwd = v["cwd"]
                    .as_str()
                    .or(v["workspacePath"].as_str())
                    .or(v["workspace"].as_str())
                    .unwrap_or("")
                    .to_string();
                title = v["title"]
                    .as_str()
                    .or(v["summary"].as_str())
                    .or(v["name"].as_str())
                    .map(clip_title)
                    .unwrap_or_default();
            }
        }
        if title.is_empty() {
            if let Ok(md) = fs::read_to_string(&task_path) {
                for line in md.lines() {
                    let t = line.trim().trim_start_matches('#').trim();
                    if !t.is_empty() {
                        title = clip_title(t);
                        break;
                    }
                }
            }
        }
        if !cwd_valid_if_present(&cwd) {
            continue;
        }
        out.push(DiscoveredEntry {
            backend: "antigravity".into(),
            path: primary_path,
            native_id: uuid,
            cwd,
            title,
            mtime,
            size,
            source: "brain",
        });
    }
}

fn replay_antigravity(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let p = Path::new(path);
    if p.extension().is_some_and(|e| e == "jsonl") {
        return replay_local(path, emit);
    }
    let dir = if p.is_file() {
        p.parent().unwrap_or(p)
    } else {
        p
    };
    let task_path = dir.join("task.md");
    let mut lines = 0usize;
    emit(json!({
        "kind": "note",
        "text": "Antigravity native binary transcript; showing discovered brain summary.",
    }));
    if let Ok(md) = fs::read_to_string(&task_path) {
        if !md.trim().is_empty() {
            lines = md.lines().count().max(1);
            emit(json!({
                "kind": "block",
                "key": "agy:task",
                "block": "text",
                "text": md,
            }));
        }
    } else if let Ok(raw) = fs::read_to_string(p) {
        lines = raw.lines().count().max(1);
        emit(json!({
            "kind": "block",
            "key": "agy:meta",
            "block": "text",
            "text": raw,
        }));
    }
    Ok(lines)
}

// ---------------------------------------------------------------------------
// Local Archive
// ---------------------------------------------------------------------------

fn collect_local_archive(dirs: &HistoryDirs, out: &mut Vec<DiscoveredEntry>) {
    let Some(root) = &dirs.local_archive else {
        return;
    };
    let Ok(backends) = fs::read_dir(root) else {
        return;
    };
    for b_entry in backends.flatten() {
        let b_dir = b_entry.path();
        if !b_dir.is_dir() {
            continue;
        }
        let dir_backend = b_entry.file_name().to_string_lossy().into_owned();
        let Ok(files) = fs::read_dir(&b_dir) else {
            continue;
        };
        for f in files.flatten() {
            let path = f.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some((mtime, size)) = file_mtime_size(&path) else {
                continue;
            };
            if size == 0 {
                continue;
            }
            let (backend, native_id, cwd, title) = peek_local(&path, &dir_backend);
            if !cwd_valid_if_present(&cwd) {
                continue;
            }
            out.push(DiscoveredEntry {
                backend,
                path,
                native_id,
                cwd,
                title,
                mtime,
                size,
                source: "local",
            });
        }
    }
}

fn peek_local(path: &Path, dir_backend: &str) -> (String, String, String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut backend = dir_backend.to_string();
    let mut native_id = String::new();
    let mut cwd = String::new();
    let mut title = String::new();
    let mut user_fallback = String::new();
    let Ok(f) = fs::File::open(path) else {
        return (backend, stem, cwd, title);
    };
    for line in lines_lossy(BufReader::new(f.take(512 * 1024))) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["type"].as_str() == Some("meta") || v["kind"].as_str() == Some("meta") {
            if let Some(b) = v["backend"].as_str().filter(|s| !s.is_empty()) {
                backend = b.to_string();
            }
            if let Some(id) = v["native_id"].as_str().filter(|s| !s.is_empty()) {
                native_id = id.to_string();
            }
            if let Some(c) = v["cwd"].as_str().filter(|s| !s.is_empty()) {
                cwd = c.to_string();
            }
            if let Some(t) = v["title"].as_str().filter(|s| !s.trim().is_empty()) {
                title = clip_title(t);
            }
        } else if user_fallback.is_empty() && v["kind"].as_str() == Some("user") {
            if let Some(t) = v["text"].as_str().filter(|s| !s.trim().is_empty()) {
                user_fallback = clip_title(t);
            }
        }
    }
    if native_id.is_empty() {
        native_id = stem;
    }
    if title.is_empty() {
        title = user_fallback;
    }
    (backend, native_id, cwd, title)
}

fn is_local_archive_file(path: &Path) -> bool {
    let Ok(f) = fs::File::open(path) else {
        return false;
    };
    for line in lines_lossy(BufReader::new(f.take(32 * 1024))) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["type"].as_str() == Some("meta") || v["kind"].as_str() == Some("meta") {
            return true;
        }
        if v.get("kind").and_then(Value::as_str).is_some_and(|k| {
            matches!(
                k,
                "user"
                    | "block"
                    | "delta"
                    | "tool"
                    | "tool_result"
                    | "plan"
                    | "result"
                    | "error"
                    | "note"
            )
        }) {
            return true;
        }
        break;
    }
    false
}

fn replay_local(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let f = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut n = 0usize;
    for line in lines_lossy(BufReader::new(f)) {
        let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        n += 1;
        if v["type"].as_str() == Some("meta") || v["kind"].as_str() == Some("meta") {
            continue;
        }
        if v.get("kind").is_some() {
            v["replay"] = json!(true);
            emit(v);
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// Public Replay, Find, Summarize & Trash Safety
// ---------------------------------------------------------------------------

fn replay_claude(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let f = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut m = Mapper::default();
    let mut n = 0;
    for line in lines_lossy(BufReader::new(f)) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        n += 1;
        m.line(&v, emit, false);
    }
    Ok(n)
}

/// Backend-aware replay routing for Claude, Codex, Gemini, OpenClaw/ACP, Antigravity, and local archive files.
pub fn replay_for_backend(
    backend: &str,
    path: &str,
    emit: &dyn Fn(Value),
) -> Result<usize, String> {
    if path.trim().is_empty() {
        return Err("No transcript path available".into());
    }
    if is_local_archive_file(Path::new(path)) {
        return replay_local(path, emit);
    }
    match backend {
        "claude" => replay_claude(path, emit),
        "codex" => replay_codex(path, emit),
        "gemini" => replay_gemini(path, emit),
        "acp" => replay_acp(path, emit),
        "antigravity" => replay_antigravity(path, emit),
        _ => replay_local(path, emit),
    }
}

/// Replays the subagent transcripts of a session (`<session>/subagents/agent-*.jsonl`) as events whose `parent`
/// is the Agent tool call that started each one, so the UI can fill that agent's lane. With `tool_use_id`, only
/// the subagent that call started. Asked for lazily, when a lane is opened. Returns the number of lines read.
pub fn replay_subagents(
    path: &str,
    tool_use_id: Option<&str>,
    emit: &dyn Fn(Value),
) -> Result<usize, String> {
    let dir = Path::new(path).with_extension("").join("subagents");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut files: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("agent-"))
        })
        .collect();
    files.sort();
    let mut n = 0;
    for f in files {
        let meta: Value = fs::read_to_string(f.with_extension("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let Some(tu) = meta["toolUseId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if tool_use_id.is_some_and(|want| want != tu) {
            continue;
        }
        let Ok(file) = fs::File::open(&f) else {
            continue;
        };
        let mut m = Mapper::default();
        for line in lines_lossy(BufReader::new(file)) {
            let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            // Lines of the subagent itself have no parent; nested agents' lines already name theirs.
            if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                v["parent_tool_use_id"] = json!(tu);
            }
            n += 1;
            m.line(&v, emit, false);
        }
    }
    Ok(n)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && !id.contains('\0')
}

/// Finds a session transcript by backend and native id, checking native roots first and then local archive.
pub fn find_for_backend(backend: &str, id: &str) -> Option<PathBuf> {
    find_for_backend_in(backend, id, &HistoryDirs::real())
}

pub fn find_for_backend_in(backend: &str, id: &str, dirs: &HistoryDirs) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    match backend {
        "claude" => {
            if let Some(root) = &dirs.claude_projects {
                if let Ok(projects) = fs::read_dir(root) {
                    if let Some(p) = projects
                        .flatten()
                        .map(|p| p.path().join(format!("{id}.jsonl")))
                        .find(|f| f.is_file())
                    {
                        return Some(p);
                    }
                }
            }
        }
        "codex" => {
            let mut entries = Vec::new();
            collect_codex(dirs, &mut entries);
            if let Some(e) = entries.into_iter().find(|e| e.native_id == id) {
                return Some(e.path);
            }
        }
        "gemini" => {
            let mut entries = Vec::new();
            collect_gemini(dirs, &mut entries);
            if let Some(e) = entries.into_iter().find(|e| e.native_id == id) {
                return Some(e.path);
            }
        }
        "acp" => {
            let mut entries = Vec::new();
            collect_openclaw(dirs, &mut entries);
            if let Some(e) = entries.into_iter().find(|e| e.native_id == id) {
                return Some(e.path);
            }
        }
        "antigravity" => {
            let mut entries = Vec::new();
            collect_local_archive(dirs, &mut entries);
            if let Some(e) = entries
                .into_iter()
                .find(|e| e.backend == "antigravity" && e.native_id == id)
            {
                return Some(e.path);
            }
            let mut brain = Vec::new();
            collect_antigravity_brain(dirs, &mut brain);
            if let Some(e) = brain.into_iter().find(|e| e.native_id == id) {
                return Some(e.path);
            }
            return None;
        }
        _ => {}
    }
    // Fallback: local archive `<archive>/<backend>/<id>.jsonl` or matching `meta.native_id`.
    if let Some(archive) = &dirs.local_archive {
        let direct = archive.join(backend).join(format!("{id}.jsonl"));
        if direct.is_file() {
            return Some(direct);
        }
        let mut entries = Vec::new();
        collect_local_archive(dirs, &mut entries);
        if let Some(e) = entries
            .into_iter()
            .find(|e| e.backend == backend && e.native_id == id)
        {
            return Some(e.path);
        }
    }
    None
}

/// What a new conversation is told about a saved one, see `handoff`.
pub fn summarize_for_fork(backend: &str, path: &str, max_chars: usize) -> String {
    use crate::handoff::Entry;
    // Streamed pieces of one message share a key.
    let found = std::cell::RefCell::new((Vec::<Entry>::new(), HashMap::<String, usize>::new()));
    let _ = replay_for_backend(backend, path, &|ev| {
        let text = ev["text"].as_str().unwrap_or("");
        let of_subagent = ev["parent"].as_str().is_some_and(|p| !p.is_empty());
        if text.is_empty() || of_subagent {
            return;
        }
        let who = match ev["kind"].as_str() {
            Some("user") => "User",
            Some("block" | "delta") if ev["block"].as_str().unwrap_or("text") == "text" => {
                "Assistant"
            }
            _ => return,
        };
        let (entries, streams) = &mut *found.borrow_mut();
        if ev["kind"] == "delta" {
            let key = ev["key"].as_str().unwrap_or("").to_string();
            if let Some(&i) = streams.get(&key) {
                entries[i].text.push_str(text);
                return;
            }
            streams.insert(key, entries.len());
        }
        entries.push(Entry {
            who: who.into(),
            text: text.into(),
            detail: false,
        });
    });
    crate::handoff::summary(&found.into_inner().0, max_chars)
}

/// Every saved copy of a chat that may go to the Trash: `primary`, plus each native or archived transcript with the
/// same backend and id. One left behind would bring the chat back into the list.
pub fn session_copies(backend: &str, id: &str, primary: &Path) -> Vec<PathBuf> {
    session_copies_in(backend, id, primary, &HistoryDirs::real())
}

pub fn session_copies_in(
    backend: &str,
    id: &str,
    primary: &Path,
    dirs: &HistoryDirs,
) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if !id.is_empty() {
        match backend {
            "claude" => collect_claude(dirs, &mut entries),
            "codex" => collect_codex(dirs, &mut entries),
            "gemini" => collect_gemini(dirs, &mut entries),
            "acp" => collect_openclaw(dirs, &mut entries),
            _ => {}
        }
        collect_local_archive(dirs, &mut entries);
    }
    let mut out = vec![primary.to_path_buf()];
    out.extend(
        entries
            .into_iter()
            .filter(|e| e.backend == backend && e.native_id == id)
            .map(|e| e.path),
    );
    out.retain(|p| is_allowed_session_path_in(p, dirs));
    out.sort();
    out.dedup();
    out
}

/// Validates that `path` is a regular file (never a symlink) inside one of the known session roots
/// before allowing Trash operations.
pub fn is_allowed_session_path(path: &Path) -> bool {
    is_allowed_session_path_in(path, &HistoryDirs::real())
}

pub fn is_allowed_session_path_in(path: &Path, dirs: &HistoryDirs) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return false;
    }
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e == "jsonl" || e == "json")
    {
        return false;
    }
    let Ok(canon_path) = path.real_path() else {
        return false;
    };
    for root in dirs.allowed_roots() {
        if let Ok(canon_root) = root.real_path() {
            if canon_path != canon_root && canon_path.starts_with(&canon_root) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::temp_dir;

    #[test]
    fn a_codex_threads_context_is_read_from_the_end_of_its_file() {
        let home = std::env::temp_dir().join(format!("feather-codex-ctx-{}", std::process::id()));
        let day = home.join("sessions/2026/01/02");
        fs::create_dir_all(&day).unwrap();
        let count = |n: u64| {
            json!({"type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": {"total_tokens": 999_999}, "last_token_usage": {"total_tokens": n},
                "model_context_window": 272_000}}})
        };
        let filler = json!({"type": "response_item", "payload": {"text": "x".repeat(1_500_000)}});
        let empty = json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}});
        fs::write(
            day.join("rollout-2026-01-02T03-04-05-abc.jsonl"),
            format!("{}\n{filler}\n{}\n{empty}\n", count(1_000), count(68_000)),
        )
        .unwrap();
        assert_eq!(codex_context(&home, "abc"), Some((68_000, 272_000)));
        assert_eq!(codex_context(&home, "bc"), None);
        assert_eq!(codex_context(&home, ""), None);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn replay_goes_on_after_a_damaged_line() {
        let root = temp_dir("damaged");
        let path = root.join("s.jsonl");
        let user = |t: &str| {
            json!({"type": "user", "message": {"role": "user", "content": t}}).to_string()
        };
        let text = [
            user("one"),
            "@ not json".into(),
            "{\"type\":".into(),
            user("two"),
            user("caf@"),
        ]
        .join("\n");
        let bytes: Vec<u8> = text
            .bytes()
            .map(|b| if b == b'@' { 0xe9 } else { b })
            .collect();
        fs::write(&path, bytes).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let n = replay_for_backend("claude", &path.to_string_lossy(), &|ev| {
            seen.borrow_mut()
                .push(ev["text"].as_str().unwrap_or("").to_string());
        });
        assert_eq!(n, Ok(3));
        assert_eq!(seen.into_inner(), ["one", "two", "caf\u{fffd}"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn trashing_a_chat_finds_every_copy() {
        let root = temp_dir("copies");
        let dirs = HistoryDirs {
            claude_projects: Some(root.join("claude")),
            local_archive: Some(root.join("archive")),
            ..Default::default()
        };
        let put = |rel: &str, line: Value| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, format!("{line}\n")).unwrap();
            p
        };
        let user = json!({"type": "user", "message": {"role": "user", "content": "hi"}});
        let meta = |id: &str| json!({"kind": "meta", "backend": "claude", "native_id": id});
        let native = put("claude/p/id-1.jsonl", user.clone());
        put("claude/p/id-2.jsonl", user);
        let mut want = vec![
            native.clone(),
            put("archive/claude/run-a.jsonl", meta("id-1")),
            put("archive/claude/run-b.jsonl", meta("id-1")),
        ];
        put("archive/claude/run-c.jsonl", meta("id-2"));
        want.sort();
        assert_eq!(session_copies_in("claude", "id-1", &native, &dirs), want);
        for p in want {
            fs::remove_file(p).unwrap();
        }
        let left = list_with_dirs(10, &dirs);
        assert!(
            left.len() == 1 && left[0]["native_id"] == "id-2",
            "{left:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lists_dedupes_and_replays_all_backends() {
        let root = temp_dir("all-backends");
        let work_dir = root.join("workspace");
        fs::create_dir_all(&work_dir).unwrap();
        let work_str = work_dir.to_string_lossy().into_owned();

        // 1. Claude
        let claude_proj = root.join("claude_projects/proj1");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("cl-1.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"type": "user", "cwd": work_str, "message": {"role": "user", "content": "Claude prompt"}}),
                json!({"type": "assistant", "message": {"id": "m1", "content": [{"type": "text", "text": "Claude reply"}]}})
            ),
        )
        .unwrap();

        // 2. Codex rollout-*.jsonl
        let codex_dir = root.join("codex/sessions/2025/05/01");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("rollout-2025-05-01-cx-1.jsonl"),
            format!(
                "{}\n{}\n{}\n{}\n{}\n",
                json!({"type": "session_meta", "payload": {"id": "cx-1", "cwd": work_str}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>skip</environment_context>"}, {"type": "input_text", "text": "Codex task"}]}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Working on it"}]}}),
                json!({"type": "response_item", "payload": {"type": "function_call", "call_id": "call-1", "name": "shell", "arguments": "{\"command\":\"ls\"}"}}),
                json!({"type": "response_item", "payload": {"type": "function_call_output", "call_id": "call-1", "output": "Cargo.toml"}}),
            ),
        )
        .unwrap();

        // 3. Gemini session-*.json with empty cwd resolved via projects.json AND one with empty cwd kept
        let gemini_home = root.join("gemini");
        let gem_chats = gemini_home.join("tmp/projhash1/chats");
        let gem_chats_nocwd = gemini_home.join("tmp/nocwd/chats");
        fs::create_dir_all(&gem_chats).unwrap();
        fs::create_dir_all(&gem_chats_nocwd).unwrap();
        fs::write(
            gemini_home.join("projects.json"),
            json!({"projects": { &work_str: "projhash1" }}).to_string(),
        )
        .unwrap();
        fs::write(
            gem_chats.join("session-gem1.json"),
            json!({
                "sessionId": "gem-1",
                "projectHash": "projhash1",
                "messages": [
                    {"type": "user", "content": "Gemini question"},
                    {"type": "gemini", "content": "Gemini answer", "toolCalls": [
                        {"id": "gt1", "name": "read_file", "args": {"path": "a.rs"}, "status": "success", "result": "fn main() {}"}
                    ]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            gem_chats_nocwd.join("session-gem2.json"),
            json!({
                "sessionId": "gem-2",
                "messages": [{"type": "user", "content": "No cwd still listed"}]
            })
            .to_string(),
        )
        .unwrap();

        // 4. OpenClaw / ACP
        let oc_dir = root.join("openclaw/agents/default/sessions");
        fs::create_dir_all(&oc_dir).unwrap();
        fs::write(
            oc_dir.join("oc-1.jsonl"),
            format!(
                "{}\n{}\n{}\n",
                json!({"type": "session", "id": "oc-1", "cwd": work_str}),
                json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "OpenClaw prompt"}]}}),
                json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "OpenClaw reply"}]}}),
            ),
        )
        .unwrap();

        // 5. Local archive (both duplicate of cx-1 to verify dedup and a unique antigravity record)
        let archive = root.join("local_archive");
        append_local_record(
            &archive,
            &json!({"type": "meta", "backend": "codex", "native_id": "cx-1", "cwd": work_str, "title": "Codex local"}),
        )
        .unwrap();
        append_local_record(
            &archive,
            &json!({"backend": "antigravity", "native_id": "agy-1", "type": "meta", "cwd": work_str, "title": "Agy session"}),
        )
        .unwrap();
        append_local_record(
            &archive,
            &json!({"backend": "antigravity", "native_id": "agy-1", "kind": "user", "text": "Hello Agy"}),
        )
        .unwrap();
        append_local_record(
            &archive,
            &json!({"backend": "antigravity", "native_id": "agy-1", "kind": "block", "key": "b1", "block": "text", "text": "Hi from Agy"}),
        )
        .unwrap();

        // 6. Antigravity brain fallback (for agy-2 without local archive, plus agy-1 which should be deduped by local archive)
        let brain = root.join("brain");
        fs::create_dir_all(brain.join("agy-1")).unwrap();
        fs::write(
            brain.join("agy-1/task.md"),
            "# Brain fallback should not overwrite local\n",
        )
        .unwrap();
        fs::create_dir_all(brain.join("agy-2")).unwrap();
        fs::write(
            brain.join("agy-2/task.md"),
            "# Brain task title\n- step 1\n",
        )
        .unwrap();

        let dirs = HistoryDirs {
            claude_projects: Some(root.join("claude_projects")),
            codex_home: Some(root.join("codex")),
            gemini_home: Some(gemini_home),
            openclaw_home: Some(root.join("openclaw")),
            antigravity_brain: Some(brain),
            local_archive: Some(archive.clone()),
        };

        let items = list_with_dirs(50, &dirs);
        // Should have: cl-1, cx-1 (deduped), gem-1, gem-2, oc-1, agy-1, agy-2 => 7 items
        assert_eq!(items.len(), 7, "items = {items:?}");

        let cx = items.iter().find(|v| v["native_id"] == "cx-1").unwrap();
        assert_eq!(cx["backend"], "codex");
        assert_eq!(cx["source"], "native");
        assert!(cx.get("local_path").is_some());
        assert_eq!(cx["title"], "Codex task");

        let gem1 = items.iter().find(|v| v["native_id"] == "gem-1").unwrap();
        assert_eq!(gem1["cwd"], work_str);
        assert_eq!(gem1["title"], "Gemini question");

        let gem2 = items.iter().find(|v| v["native_id"] == "gem-2").unwrap();
        assert_eq!(gem2["cwd"], "");
        assert_eq!(gem2["title"], "No cwd still listed");

        let agy2 = items.iter().find(|v| v["native_id"] == "agy-2").unwrap();
        assert_eq!(agy2["title"], "Brain task title");
        assert_eq!(agy2["source"], "brain");

        // Replay tests
        let codex_evs = std::cell::RefCell::new(Vec::new());
        replay_for_backend("codex", cx["path"].as_str().unwrap(), &|ev| {
            codex_evs.borrow_mut().push(ev)
        })
        .unwrap();
        let codex_evs = codex_evs.into_inner();
        assert!(codex_evs
            .iter()
            .any(|e| e["kind"] == "user" && e["text"] == "Codex task"));
        assert!(codex_evs
            .iter()
            .any(|e| e["kind"] == "tool" && e["name"] == "shell"));
        assert!(codex_evs
            .iter()
            .any(|e| e["kind"] == "tool_result" && e["content"] == "Cargo.toml"));

        let gem_evs = std::cell::RefCell::new(Vec::new());
        replay_for_backend("gemini", gem1["path"].as_str().unwrap(), &|ev| {
            gem_evs.borrow_mut().push(ev)
        })
        .unwrap();
        let gem_evs = gem_evs.into_inner();
        assert!(gem_evs
            .iter()
            .any(|e| e["kind"] == "user" && e["text"] == "Gemini question"));
        assert!(gem_evs
            .iter()
            .any(|e| e["kind"] == "tool" && e["name"] == "read_file"));
        assert!(gem_evs
            .iter()
            .any(|e| e["kind"] == "tool_result" && e["content"] == "fn main() {}"));

        let oc_evs = std::cell::RefCell::new(Vec::new());
        let oc = items.iter().find(|v| v["native_id"] == "oc-1").unwrap();
        replay_for_backend("acp", oc["path"].as_str().unwrap(), &|ev| {
            oc_evs.borrow_mut().push(ev)
        })
        .unwrap();
        let oc_evs = oc_evs.into_inner();
        assert!(oc_evs
            .iter()
            .any(|e| e["kind"] == "user" && e["text"] == "OpenClaw prompt"));
        assert!(oc_evs
            .iter()
            .any(|e| e["kind"] == "block" && e["text"] == "OpenClaw reply"));

        let agy1 = items.iter().find(|v| v["native_id"] == "agy-1").unwrap();
        assert_eq!(agy1["source"], "local");
        assert!(agy1["path"].as_str().unwrap().ends_with("agy-1.jsonl"));
        let agy_evs = std::cell::RefCell::new(Vec::new());
        replay_for_backend("antigravity", agy1["path"].as_str().unwrap(), &|ev| {
            agy_evs.borrow_mut().push(ev)
        })
        .unwrap();
        let agy_evs = agy_evs.into_inner();
        assert!(agy_evs.iter().all(|e| e["replay"] == true));
        assert!(agy_evs
            .iter()
            .any(|e| e["kind"] == "user" && e["text"] == "Hello Agy"));

        // summarize_for_fork
        let summary = summarize_for_fork("antigravity", agy1["path"].as_str().unwrap(), 200);
        assert!(summary.contains("Hello Agy"));
        assert!(summary.contains("Hi from Agy"));

        // find_for_backend_in
        assert!(find_for_backend_in("codex", "cx-1", &dirs).is_some());
        assert!(find_for_backend_in("gemini", "gem-1", &dirs).is_some());
        assert!(find_for_backend_in("antigravity", "agy-1", &dirs).is_some());
        assert!(find_for_backend_in("claude", "../etc/passwd", &dirs).is_none());

        // Trash safety check
        assert!(is_allowed_session_path_in(
            Path::new(cx["path"].as_str().unwrap()),
            &dirs
        ));
        assert!(is_allowed_session_path_in(
            Path::new(agy1["path"].as_str().unwrap()),
            &dirs
        ));
        assert!(!is_allowed_session_path_in(&work_dir, &dirs));
        let outside = root.join("outside.jsonl");
        fs::write(&outside, "{}").unwrap();
        assert!(!is_allowed_session_path_in(&outside, &dirs));

        #[cfg(unix)]
        {
            let link = root.join("claude_projects/proj1/evil.jsonl");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(!is_allowed_session_path_in(&link, &dirs));
        }

        let _ = fs::remove_dir_all(root);
    }
}
