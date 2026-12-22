//! Agent back ends. Each one turns a CLI's own protocol into one small event vocabulary the UI understands:
//!
//! | kind            | fields                                                                          |
//! |-----------------|---------------------------------------------------------------------------------|
//! | `init`          | native_id (for resume), model, cwd, tools, mcp                                  |
//! | `delta`         | key, block ("text" or "thinking"), text, parent  — streamed piece               |
//! | `block`         | key, block, text, parent                         — whole block                  |
//! | `user`          | text, images?                                    — replayed history             |
//! | `tool`          | id, name, input, parent                                                         |
//! | `tool_result`   | id, content, is_error, parent, images?, meta?                                   |
//! | `tool_progress` | id, secs, parent, task_id                        — Claude: a tool still running |
//! | `permission`    | request_id, tool, input, options, reason, tool_use_id, agent_id, title, description |
//! | `plan`          | entries                                                                         |
//! | `result`        | cost, duration_ms, usage, is_error, text, stop_reason                           |
//! | `commands`      | commands (slash commands the agent offers), models, agents                      |
//! | `task`          | op ("start", "progress", "update", "end"), task_id, … — Claude subagents and background work |
//! | `tasks`         | tasks — the full set of live background tasks (replaces the last one)           |
//! | `limits`        | windows (rate-limit use)                                                        |
//! | `stderr`        | text                                                                            |
//! | `error`         | text                                                                            |
//! | `note`          | text                                                                            |
//! | `state`         | state ("running", "idle", "exited"), code                                       |
//!
//! `images` is a list of `{path, mime}`: image blocks are decoded once into the image cache (`img_cache_dir`), so
//! events never carry base64. `meta` is the Agent tool's result summary (agentId, agentType, status, totals,
//! outputFile), or absent.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod gemini;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

/// What the UI asks a running session to do.
pub trait Backend: Send + Sync {
    /// One user turn: text plus attached files (images go as image blocks where the agent takes them).
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String>;
    /// decision: "allow", "always" or "deny".
    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String>;
    fn interrupt(&self) -> Result<(), String>;
    fn set_option(&self, _key: &str, _value: &str) -> Result<(), String> {
        Err("not supported by this back end".into())
    }
    /// Background work: action "stop" (arg = task id) or "background" (arg = tool use id, or empty for all).
    fn task(&self, _action: &str, _arg: &str) -> Result<(), String> {
        Err("not supported by this back end".into())
    }
    fn stop(&self);
    fn pids(&self) -> Vec<u32>;
}

/// A file attached to a message. An empty or non-image `mime` means a plain file reference.
#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Attachment {
    pub path: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub name: String,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// An image type the model APIs accept inline (png, jpeg, gif, webp). SVG, BMP and the rest go as file
    /// references instead.
    pub fn is_api_image(&self) -> bool {
        matches!(self.mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp")
    }
}

/// Options the UI passes when it opens a session.
#[derive(serde::Deserialize, Clone, Default, Debug)]
pub struct StartOpts {
    pub backend: String,
    pub cwd: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub permission_mode: String,
    #[serde(default)]
    pub resume: String,
    /// Path to the program; empty means detect.
    #[serde(default)]
    pub program: String,
    /// Extra command-line arguments, already split.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Claude only: an --mcp-config file, and whether to use only it.
    #[serde(default)]
    pub mcp_config: String,
    #[serde(default)]
    pub strict_mcp: bool,
    /// Codex only: sandbox mode (read-only, workspace-write, danger-full-access).
    #[serde(default)]
    pub sandbox: String,
    /// Claude only: --agent (an agent definition to run the session as).
    #[serde(default)]
    pub agent: String,
    /// ACP only: MCP server definitions passed to `session/new` and `session/load`.
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    /// Claude only: serialized JSON map passed to `--agents <json>`.
    #[serde(default)]
    pub agents_json: String,
    /// Extra environment variables applied to the backend child process.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// Extra system prompt appended when starting a session (e.g. Claude `--append-system-prompt`).
    #[serde(default)]
    pub system_prompt: String,
}

/// A child process with piped stdio, a reader thread per output stream and a lock-guarded stdin.
pub struct Proc {
    pub child: Mutex<Option<Child>>,
    pub stdin: Mutex<Option<ChildStdin>>,
    pub pid: u32,
}

impl Proc {
    /// Starts `cmd`; every stdout line goes to `on_line`, stderr lines become `stderr` events, and exit becomes
    /// a `state` event (`exited`) unless `quiet_exit`.
    pub fn spawn(
        mut cmd: Command,
        emit: Emit,
        mut on_line: impl FnMut(&str) + Send + 'static,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> Result<Arc<Proc>, String> {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // Own process group, so an interrupt or stop reaches the whole tree (MCP servers included).
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
        let pid = child.id();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stdin = child.stdin.take();
        let proc = Arc::new(Proc { child: Mutex::new(Some(child)), stdin: Mutex::new(stdin), pid });

        let e2 = emit.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut buf = Vec::new();
            let mut sent = 0usize;
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        // Keep a chatty child from flooding the UI.
                        if sent < 400 {
                            sent += 1;
                            let t = String::from_utf8_lossy(&buf).trim_end().to_string();
                            if !t.is_empty() {
                                e2(json!({"kind": "stderr", "text": t}));
                            }
                        }
                    }
                }
            }
        });

        let p2 = proc.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::with_capacity(1 << 16, stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let s = String::from_utf8_lossy(&buf);
                        let s = s.trim();
                        if !s.is_empty() {
                            on_line(s);
                        }
                    }
                }
            }
            // Drain anything left so the child can exit, then reap it.
            let _ = r.read_to_end(&mut Vec::new());
            let code = p2.child.lock().unwrap().as_mut().and_then(|c| c.wait().ok()).and_then(|s| s.code());
            on_exit(code);
        });
        Ok(proc)
    }

    pub fn write_line(&self, v: &Value) -> Result<(), String> {
        let mut g = self.stdin.lock().unwrap();
        let w = g.as_mut().ok_or("the agent's input is closed")?;
        let mut s = serde_json::to_string(v).map_err(|e| e.to_string())?;
        s.push('\n');
        w.write_all(s.as_bytes()).and_then(|_| w.flush()).map_err(|e| format!("write to agent failed: {e}"))
    }

    pub fn signal(&self, sig: i32) {
        #[cfg(unix)]
        unsafe {
            // Negative pid: the whole process group.
            libc_kill(-(self.pid as i32), sig);
        }
    }

    pub fn kill(&self) {
        self.stdin.lock().unwrap().take();
        self.signal(15);
        let pid = self.pid;
        // Hard kill shortly after if it ignored SIGTERM.
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            #[cfg(unix)]
            unsafe {
                libc_kill(-(pid as i32), 9);
            }
        });
    }
}

#[cfg(unix)]
extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

/// Text of a tool result or content value, whichever shape it comes in.
pub fn flatten_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| match x.get("type").and_then(|t| t.as_str()) {
                Some("text") => x.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string(),
                Some("image") => "[image]".to_string(),
                Some("content") => flatten_text(x.get("content").unwrap_or(&Value::Null)),
                Some("diff") => format!(
                    "--- {}\n{}",
                    x.get("path").and_then(|p| p.as_str()).unwrap_or(""),
                    x.get("newText").and_then(|p| p.as_str()).unwrap_or("")
                ),
                _ => flatten_text(x),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(o) => {
            if let Some(t) = o.get("text").and_then(|t| t.as_str()) {
                t.to_string()
            } else {
                serde_json::to_string_pretty(v).unwrap_or_default()
            }
        }
        Value::Null => String::new(),
        _ => v.to_string(),
    }
}

/// Finds a program: an explicit path, then $PATH, then the given fallbacks (newest last after a version sort).
pub fn find_program(explicit: &str, name: &str, fallbacks: &[String]) -> Option<String> {
    if !explicit.is_empty() {
        return Some(explicit.to_string());
    }
    if let Some(p) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&p) {
            let c = d.join(name);
            if c.is_file() {
                return Some(c.to_string_lossy().into_owned());
            }
        }
    }
    fallbacks.iter().rev().find(|p| std::path::Path::new(p).is_file()).cloned()
}

pub fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").map(Into::into).unwrap_or_else(|| "/".into())
}

/// Splits a version-like string into comparable numeric chunks ("2.1.347" -> [2,1,347]).
pub fn version_key(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()
}

// ---------------------------------------------------------------- images

pub fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// 64-bit FNV-1a: stable across builds, so cache names stay the same from one run to the next.
pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3))
}

/// $XDG_CACHE_HOME/feather-code/img (default ~/.cache/feather-code/img), created on demand.
pub fn img_cache_dir() -> std::path::PathBuf {
    let d = std::env::var_os("XDG_CACHE_HOME").map(Into::into).unwrap_or_else(|| home().join(".cache"))
        .join("feather-code/img");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn ext_of_mime(m: &str) -> &'static str {
    match m {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        _ => "",
    }
}

/// Writes one base64 image into the cache once (named by a hash of its text) and returns `{path, mime}`.
fn cache_b64(data: &str, mime: &str) -> Option<Value> {
    let ext = ext_of_mime(mime);
    if ext.is_empty() || data.is_empty() {
        return None;
    }
    let path = img_cache_dir().join(format!("{:016x}.{ext}", fnv(data.as_bytes())));
    if !path.is_file() {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
        crate::sys::write_atomic(&path, &bytes).ok()?;
    } else {
        crate::sys::touch(&path);
    }
    Some(json!({"path": path, "mime": mime}))
}

/// Finds image blocks in any content shape (Anthropic `{type:image, source:{type:base64, media_type, data}}`,
/// MCP/ACP `{type:image, data, mimeType}`, nested in arrays, `content` fields and ACP `{type:content}`),
/// caches each one and returns their `{path, mime}`. URL sources are skipped.
pub fn extract_images(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    walk_images(v, &mut out, 0);
    out
}

fn walk_images(v: &Value, out: &mut Vec<Value>, depth: u32) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Array(a) => a.iter().for_each(|x| walk_images(x, out, depth + 1)),
        Value::Object(o) => {
            if o.get("type").and_then(Value::as_str) == Some("image") {
                let src = &v["source"];
                let found = if src.is_object() {
                    if src["type"] == "base64" {
                        cache_b64(src["data"].as_str().unwrap_or(""), src["media_type"].as_str().unwrap_or(""))
                    } else {
                        None
                    }
                } else {
                    cache_b64(v["data"].as_str().unwrap_or(""), v["mimeType"].as_str().unwrap_or(""))
                };
                out.extend(found);
            } else if let Some(c) = o.get("content") {
                walk_images(c, out, depth + 1);
            }
        }
        _ => {}
    }
}

/// `@path` mentions for Claude Code (quoted when the path has spaces), joined by spaces.
pub fn at_mentions<'a>(paths: impl Iterator<Item = &'a str>) -> String {
    paths.map(|p| if p.contains(char::is_whitespace) { format!("@\"{p}\"") } else { format!("@{p}") }).collect::<Vec<_>>().join(" ")
}
