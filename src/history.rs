//! Past Claude Code sessions, from the transcripts the CLI keeps in ~/.claude/projects/<folder>/<session>.jsonl.

use crate::backends::{claude::Mapper, home};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};

pub fn list(limit: usize) -> Vec<Value> {
    let mut files = Vec::new();
    let Ok(projects) = std::fs::read_dir(home().join(".claude/projects")) else { return vec![] };
    for p in projects.flatten() {
        let Ok(rd) = std::fs::read_dir(p.path()) else { continue };
        for f in rd.flatten() {
            let path = f.path();
            if path.extension().is_some_and(|e| e == "jsonl") {
                if let Ok(m) = f.metadata() {
                    let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
                    files.push((t.unwrap_or(0), m.len(), path));
                }
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .filter(|f| f.1 > 0)
        .take(limit)
        .filter_map(|(mtime, size, path)| {
            let (cwd, title, sidechain) = peek(&path);
            if sidechain {
                return None; // subagent transcripts
            }
            // A session whose folder is gone (scratch and temp folders) cannot be resumed usefully.
            if !cwd.is_empty() && !std::path::Path::new(&cwd).is_dir() {
                return None;
            }
            Some(json!({
                "backend": "claude",
                "path": path,
                "native_id": path.file_stem().map(|s| s.to_string_lossy().to_string()),
                "cwd": cwd, "title": title, "mtime": mtime, "size": size,
            }))
        })
        .collect()
}

/// The folder and the first thing the person typed, from the first 256 KB of a transcript.
fn peek(path: &std::path::Path) -> (String, String, bool) {
    let Ok(f) = std::fs::File::open(path) else { return Default::default() };
    let r = BufReader::new(f.take(256 * 1024));
    let (mut cwd, mut title, mut summary) = (String::new(), String::new(), String::new());
    for line in r.lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) {
            return (cwd, title, true);
        }
        match v["type"].as_str() {
            Some("summary") if summary.is_empty() => summary = v["summary"].as_str().unwrap_or("").to_string(),
            Some("custom-title") => summary = v["customTitle"].as_str().unwrap_or("").to_string(),
            Some("user") if title.is_empty() && v["isMeta"].as_bool() != Some(true) => {
                if cwd.is_empty() {
                    cwd = v["cwd"].as_str().unwrap_or("").to_string();
                }
                let c = &v["message"]["content"];
                let t = c.as_str().map(String::from).or_else(|| {
                    c.as_array()?.iter().find(|b| b["type"] == "text").and_then(|b| b["text"].as_str()).map(String::from)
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

/// Sends a transcript to the UI as the same events a live session produces. Returns the number of lines read.
pub fn replay(path: &str, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut m = Mapper::default();
    let mut n = 0;
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        n += 1;
        m.line(&v, emit, false);
    }
    Ok(n)
}

/// Replays the subagent transcripts of a session (`<session>/subagents/agent-*.jsonl`) as events whose `parent`
/// is the Agent tool call that started each one, so the UI can fill that agent's lane. With `tool_use_id`, only
/// the subagent that call started. Asked for lazily, when a lane is opened. Returns the number of lines read.
pub fn replay_subagents(path: &str, tool_use_id: Option<&str>, emit: &dyn Fn(Value)) -> Result<usize, String> {
    let dir = std::path::Path::new(path).with_extension("").join("subagents");
    let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(0) };
    let mut files: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("agent-")))
        .collect();
    files.sort();
    let mut n = 0;
    for f in files {
        let meta: Value = std::fs::read_to_string(f.with_extension("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let Some(tu) = meta["toolUseId"].as_str().filter(|s| !s.is_empty()) else { continue };
        if tool_use_id.is_some_and(|want| want != tu) {
            continue;
        }
        let Ok(file) = std::fs::File::open(&f) else { continue };
        let mut m = Mapper::default();
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(mut v) = serde_json::from_str::<Value>(&line) else { continue };
            // Lines of the subagent itself have no parent; nested agents' lines already name theirs.
            if v.get("parent_tool_use_id").map_or(true, Value::is_null) {
                v["parent_tool_use_id"] = json!(tu);
            }
            n += 1;
            m.line(&v, emit, false);
        }
    }
    Ok(n)
}

/// The transcript of a Claude Code session, by its id, in whichever project folder holds it.
pub fn find(id: &str) -> Option<std::path::PathBuf> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") || id.contains('\0') {
        return None;
    }
    let projects = std::fs::read_dir(home().join(".claude/projects")).ok()?;
    projects.flatten().map(|p| p.path().join(format!("{id}.jsonl"))).find(|f| f.is_file())
}
