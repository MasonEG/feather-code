//! Agent back ends. Each one turns a CLI's own protocol into one small event vocabulary the UI understands:
//!
//! | kind          | fields                                                        |
//! |---------------|---------------------------------------------------------------|
//! | `init`        | native_id (for resume), model, cwd, tools, mcp                |
//! | `delta`       | key, block ("text" or "thinking"), text  — streamed piece     |
//! | `block`       | key, block, text                         — whole block        |
//! | `user`        | text                                     — replayed history   |
//! | `tool`        | id, name, input, parent                                       |
//! | `tool_result` | id, content, is_error                                         |
//! | `permission`  | request_id, tool, input, options                              |
//! | `plan`        | entries                                                       |
//! | `result`      | cost, duration_ms, usage, is_error, text, stop_reason         |
//! | `commands`    | commands (slash commands the agent offers)                    |
//! | `limits`      | windows (rate-limit use)                                      |
//! | `stderr`      | text                                                          |
//! | `error`       | text                                                          |
//! | `state`       | state ("running", "idle", "exited"), code                     |

pub mod acp;
pub mod claude;
pub mod codex;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

/// What the UI asks a running session to do.
pub trait Backend: Send + Sync {
    fn send(&self, text: &str) -> Result<(), String>;
    /// decision: "allow", "always" or "deny".
    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String>;
    fn interrupt(&self) -> Result<(), String>;
    fn set_option(&self, _key: &str, _value: &str) -> Result<(), String> {
        Err("not supported by this back end".into())
    }
    fn stop(&self);
    fn pids(&self) -> Vec<u32>;
}

/// Options the UI passes when it opens a session.
#[derive(serde::Deserialize, Clone, Default, Debug)]
pub struct StartOpts {
    pub backend: String,
    pub cwd: String,
    #[serde(default)]
    pub model: String,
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
