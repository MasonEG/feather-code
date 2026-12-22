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
//! | `permission_cancelled` | request_id                                — the agent no longer waits for that answer |
//! | `plan`          | entries                                                                         |
//! | `result`        | cost, duration_ms, usage, is_error, text, stop_reason                           |
//! | `commands`      | commands (slash commands the agent offers), models, agents                      |
//! | `task`          | op ("start", "progress", "update", "end"), task_id, … — Claude subagents and background work |
//! | `tasks`         | tasks — the full set of live background tasks (replaces the last one)           |
//! | `limits`        | windows (rate-limit use)                                                        |
//! | `stderr`        | text                                                                            |
//! | `error`         | text                                                                            |
//! | `note`          | text                                                                            |
//! | `state`         | state ("running", "idle", "exited"), code, unsent?, resume_lost?                |
//!
//! `unsent` on a state means the last message never reached the agent and goes back to the draft; `resume_lost`
//! means the conversation to resume cannot be opened, so the next message starts a new one. Events with
//! `replay` are old history: shown, but no hooks run for them.
//!
//! `images` is a list of `{path, mime}`: image blocks are decoded once into the image cache (`img_cache_dir`), so
//! events never carry base64. `meta` is the Agent tool's result summary (agentId, agentType, status, totals,
//! outputFile), or absent.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod gemini;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

/// `Backend::respond` error for a permission request that has already ended; asking again cannot help.
pub const NOT_WAITING: &str = "The agent is no longer waiting for this answer";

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

/// Whether a `result` event's cost is that of its turn alone, because the agent runs a process per turn. Otherwise it
/// is the running total of the process.
pub fn cost_is_per_turn(backend: &str) -> bool {
    backend == "gemini"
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
    /// ACP only: no local transcript exists, so show the one the agent replays while it loads the conversation.
    #[serde(default)]
    pub show_replay: bool,
    /// Extra system prompt appended when starting a session (e.g. Claude `--append-system-prompt`).
    #[serde(default)]
    pub system_prompt: String,
}

/// Input that may wait for an agent that is not reading. One message always fits, whatever its size.
const MAX_QUEUED_INPUT: usize = 32 << 20;
/// How long a stopped agent has to exit by itself before SIGKILL.
const KILL_AFTER: Duration = Duration::from_millis(1500);
/// After the agent exits: give up on its stdout once it has been quiet this long, or after `DRAIN_MAX` in any
/// case. A tool it left running may hold the pipe open for hours.
const DRAIN_IDLE: Duration = Duration::from_millis(300);
const DRAIN_MAX: Duration = Duration::from_secs(3);
/// How long processes an exited agent left in its group have between SIGTERM and SIGKILL.
const SWEEP_AFTER: Duration = Duration::from_millis(500);

/// Most groups remembered per tab after their turn ended; past this the oldest is stopped.
const MAX_LEFTOVERS: usize = 32;

/// Every process group we started that still exists, so quitting can wait for all of them, subagents included.
static GROUPS: Mutex<Vec<Arc<Group>>> = Mutex::new(Vec::new());

/// The agent's process group. The leader stays unreaped (a zombie keeps its pid, so nobody else can get it) until
/// `live` is false, and nothing is signalled after that: a signal cannot reach a stranger with a reused pid.
struct Group {
    pid: u32,
    live: Mutex<bool>,
    gone: Condvar,
}

impl Group {
    fn signal(&self, sig: i32) {
        let live = self.live.lock().unwrap();
        if *live {
            #[cfg(unix)]
            unsafe {
                // Negative pid: the whole process group.
                libc_kill(-(self.pid as i32), sig);
            }
        }
    }

    /// Waits until the group is gone; false when `limit` passes first.
    fn wait_gone(&self, limit: Duration) -> bool {
        let live = self.live.lock().unwrap();
        !*self.gone.wait_timeout_while(live, limit, |live| *live).unwrap().0
    }

    /// Ends what the exited leader left behind in its group.
    fn sweep(&self, patience: Duration) {
        if !group_has_others(self.pid) {
            return;
        }
        self.signal(SIGTERM);
        let end = Instant::now() + patience;
        while group_has_others(self.pid) {
            if Instant::now() >= end {
                self.signal(SIGKILL);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn reap(&self, child: &mut Child) {
        let mut live = self.live.lock().unwrap();
        let _ = child.wait();
        *live = false;
        self.gone.notify_all();
        drop(live);
        GROUPS.lock().unwrap().retain(|g| !std::ptr::eq(&**g, self));
    }
}

/// Process groups that outlived their turn: a server the agent started must still be there in the next one. They
/// end when the person stops the agent, or when this is dropped.
///
/// A group id cannot be reused while the group has members, but it can the moment the last one exits, which nobody
/// tells us. So the exited leader is kept as a zombie for as long as its group is remembered: that holds the id, and
/// signalling the group is safe at any time. Empty groups are dropped, and their leaders reaped, on the next turn.
#[derive(Default)]
pub struct Leftovers {
    list: Mutex<Vec<(Arc<Group>, Child)>>,
    closed: AtomicBool,
}

impl Leftovers {
    fn keep(&self, group: Arc<Group>, child: Child) {
        let mut list = self.list.lock().unwrap();
        list.push((group, child));
        self.prune(&mut list);
        let extra = list.len().saturating_sub(MAX_LEFTOVERS);
        end_groups(list.drain(..extra).collect());
        // Under the lock that `stop` takes after setting `closed`, so no group slips past a stop.
        if self.closed.load(Ordering::Acquire) {
            end_groups(std::mem::take(&mut *list));
        }
    }

    /// Forgets groups whose last member is gone.
    fn prune(&self, list: &mut Vec<(Arc<Group>, Child)>) {
        list.retain_mut(|(g, child)| {
            let used = group_has_others(g.pid);
            if !used {
                g.reap(child);
            }
            used
        });
    }

    /// Ends the remembered groups in the background; later turns may leave new ones.
    pub fn sweep(&self) {
        end_groups(std::mem::take(&mut *self.list.lock().unwrap()));
    }

    /// Like `sweep`, and also ends whatever the current turn still leaves.
    pub fn stop(&self) {
        self.closed.store(true, Ordering::Release);
        self.sweep();
    }
}

impl Drop for Leftovers {
    fn drop(&mut self) {
        self.stop();
    }
}

fn end_groups(groups: Vec<(Arc<Group>, Child)>) {
    // Signalled before returning, so that quitting right after this has reached all of them.
    for (g, _) in &groups {
        g.signal(SIGTERM);
    }
    for (g, mut child) in groups {
        std::thread::spawn(move || {
            g.sweep(KILL_AFTER);
            g.reap(&mut child);
        });
    }
}

/// Whether the group has running members besides its leader.
fn group_has_others(pid: u32) -> bool {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        let name = e.file_name();
        let Some(other) = name.to_str().and_then(|n| n.parse::<u32>().ok()).filter(|p| *p != pid) else { return false };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{other}/stat")) else { return false };
        // "pid (name) state ppid pgrp …"; the name may itself hold spaces and brackets.
        let mut f = stat.rsplit(')').next().unwrap_or("").split_whitespace();
        !matches!(f.next(), Some("Z" | "X")) && f.nth(1).and_then(|p| p.parse().ok()) == Some(pid)
    })
}

/// Stops every agent still running: signals all of them, waits up to `limit` in total, then kills the rest.
/// For quitting, when no background thread will be left to follow up on `Proc::kill`.
pub fn stop_all_and_wait(limit: Duration) {
    let groups = GROUPS.lock().unwrap().clone();
    stop_and_wait(&groups, limit);
}

fn stop_and_wait(groups: &[Arc<Group>], limit: Duration) {
    let end = Instant::now() + limit;
    for g in groups {
        g.signal(SIGTERM);
    }
    for g in groups {
        if !g.wait_gone(end.saturating_duration_since(Instant::now())) {
            g.signal(SIGKILL);
        }
    }
}

/// A child process with piped stdio. Writing never blocks the caller: a thread owns the child's stdin and works
/// through a queue, so an agent that stops reading cannot freeze the app.
pub struct Proc {
    pub pid: u32,
    group: Arc<Group>,
    /// None once the input is closed; dropping it ends the writer thread, which closes the pipe (EOF).
    input: Mutex<Option<Sender<Vec<u8>>>>,
    /// Bytes accepted but not yet written.
    queued: Arc<AtomicUsize>,
    write_error: Arc<Mutex<Option<String>>>,
    stopping: Arc<AtomicBool>,
    /// Interrupted or stopped by the person: end the whole group at exit, whatever `Leftovers` says.
    end_group: Arc<AtomicBool>,
}

impl Proc {
    /// Starts `cmd`; every stdout line goes to `on_line`, stderr lines become `stderr` events. `on_exit` runs once,
    /// after the last `on_line`, when the process itself is gone, even if a tool it started keeps stdout open.
    /// What the process leaves running in its group is ended with it.
    pub fn spawn(
        cmd: Command,
        emit: Emit,
        on_line: impl FnMut(&str) + Send + 'static,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> Result<Arc<Proc>, String> {
        Self::spawn_with(cmd, emit, None, on_line, on_exit)
    }

    /// For agents that run one process per turn: what it leaves running goes to `leftovers` instead.
    pub fn spawn_turn(
        cmd: Command,
        emit: Emit,
        leftovers: &Arc<Leftovers>,
        on_line: impl FnMut(&str) + Send + 'static,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> Result<Arc<Proc>, String> {
        Self::spawn_with(cmd, emit, Some(leftovers.clone()), on_line, on_exit)
    }

    fn spawn_with(
        mut cmd: Command,
        emit: Emit,
        leftovers: Option<Arc<Leftovers>>,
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
        let mut stdin = child.stdin.take().unwrap();
        let group = Arc::new(Group { pid, live: Mutex::new(true), gone: Condvar::new() });
        GROUPS.lock().unwrap().push(group.clone());
        let (input, chunks) = channel::<Vec<u8>>();
        let proc = Arc::new(Proc {
            pid,
            group: group.clone(),
            input: Mutex::new(Some(input)),
            queued: Default::default(),
            write_error: Default::default(),
            stopping: Default::default(),
            end_group: Default::default(),
        });
        let end_group = proc.end_group.clone();

        let (queued, write_error, stopping) = (proc.queued.clone(), proc.write_error.clone(), proc.stopping.clone());
        let (g2, e2) = (group.clone(), emit.clone());
        std::thread::spawn(move || {
            for chunk in chunks {
                if let Err(e) = stdin.write_all(&chunk).and_then(|_| stdin.flush()) {
                    let msg = format!("write to agent failed: {e}");
                    *write_error.lock().unwrap() = Some(msg.clone());
                    // Normally the agent is exiting and says why itself; speak up only if it lives on.
                    if !g2.wait_gone(Duration::from_secs(1)) && !stopping.load(Ordering::Acquire) {
                        e2(json!({"kind": "error", "text": msg}));
                    }
                    break;
                }
                queued.fetch_sub(chunk.len(), Ordering::AcqRel);
            }
        });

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

        // `open` is held while a line is handled and turns false before `on_exit`, so no line can follow it.
        let open = Arc::new(Mutex::new(true));
        let lines = Arc::new(AtomicUsize::new(0));
        let (eof_tx, eof) = channel::<()>();
        let (open2, lines2) = (open.clone(), lines.clone());
        std::thread::spawn(move || {
            let _eof = eof_tx; // dropped, and so noticed below, when this thread ends
            let mut r = BufReader::with_capacity(1 << 16, stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let open = open2.lock().unwrap();
                        if !*open {
                            // Keep the pipe open and empty, or a server left running dies of its next log line.
                            drop(open);
                            let _ = std::io::copy(&mut r, &mut std::io::sink());
                            break;
                        }
                        let s = String::from_utf8_lossy(&buf);
                        let s = s.trim();
                        if !s.is_empty() {
                            on_line(s);
                        }
                        lines2.fetch_add(1, Ordering::AcqRel);
                    }
                }
            }
        });

        std::thread::spawn(move || {
            let code = wait_exit_unreaped(pid);
            let end = Instant::now() + DRAIN_MAX;
            loop {
                let seen = lines.load(Ordering::Acquire);
                if !matches!(eof.recv_timeout(DRAIN_IDLE), Err(RecvTimeoutError::Timeout)) {
                    break;
                }
                let busy = open.try_lock().is_err() || lines.load(Ordering::Acquire) != seen;
                if !busy || Instant::now() >= end {
                    break;
                }
            }
            let leftovers = leftovers.filter(|_| !end_group.load(Ordering::Acquire) && group_has_others(pid));
            if leftovers.is_none() {
                group.sweep(SWEEP_AFTER);
            }
            // Not `if let`: the lock must be released before on_exit runs. A panicked on_line only poisons it.
            *open.lock().unwrap_or_else(|e| e.into_inner()) = false;
            match leftovers {
                Some(l) => l.keep(group, child),
                None => group.reap(&mut child),
            }
            on_exit(code);
        });
        Ok(proc)
    }

    /// Queues one JSON line for the agent. Fails when its input is closed or broken, or when too much is waiting.
    pub fn write_line(&self, v: &Value) -> Result<(), String> {
        let mut s = serde_json::to_string(v).map_err(|e| e.to_string())?;
        s.push('\n');
        self.write(s.into_bytes())
    }

    fn write(&self, bytes: Vec<u8>) -> Result<(), String> {
        let input = self.input.lock().unwrap();
        let tx = input.as_ref().ok_or("the agent's input is closed")?;
        if let Some(e) = &*self.write_error.lock().unwrap() {
            return Err(e.clone());
        }
        let n = bytes.len();
        let waiting = self.queued.load(Ordering::Acquire);
        if waiting > 0 && waiting + n > MAX_QUEUED_INPUT {
            return Err("the agent is not reading its input; restart it to continue".into());
        }
        self.queued.fetch_add(n, Ordering::AcqRel);
        tx.send(bytes).map_err(|_| "the agent's input is closed".to_string())
    }

    /// For one-shot agents: the whole prompt (may be empty), then EOF.
    pub fn write_and_close(&self, text: String) -> Result<(), String> {
        let sent = if text.is_empty() { Ok(()) } else { self.write(text.into_bytes()) };
        self.input.lock().unwrap().take();
        sent
    }

    /// SIGINT to the whole group; what survives it is ended once the agent has exited.
    pub fn interrupt(&self) {
        self.end_group.store(true, Ordering::Release);
        self.group.signal(SIGINT);
    }

    /// Asks the whole group to end and kills it shortly after if it did not. Returns at once.
    pub fn kill(&self) {
        self.end_group.store(true, Ordering::Release);
        // Signal first: a hung agent must be stoppable whatever state its input is in.
        self.group.signal(SIGTERM);
        self.input.lock().unwrap().take();
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        let group = self.group.clone();
        std::thread::spawn(move || {
            if !group.wait_gone(KILL_AFTER) {
                group.signal(SIGKILL);
            }
        });
    }
}

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

#[cfg(unix)]
extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
    fn waitid(idtype: i32, id: u32, info: *mut SigInfo, options: i32) -> i32;
}

/// siginfo_t as `waitid` fills it in; `rest` makes it at least as large as the real one (128 bytes).
#[repr(C)]
#[derive(Default)]
struct SigInfo {
    signo: i32,
    errno: i32,
    code: i32,
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    pad: i32,
    pid: i32,
    uid: u32,
    status: i32,
    rest: [u64; 16],
}

/// Blocks until the child has exited but leaves it a zombie, so its pid and group id stay taken. Returns its exit
/// status, None if a signal ended it.
fn wait_exit_unreaped(pid: u32) -> Option<i32> {
    const CLD_EXITED: i32 = 1;
    const P_PID: i32 = 1;
    const WEXITED: i32 = 4;
    const WNOWAIT: i32 = if cfg!(target_os = "macos") { 0x20 } else { 0x0100_0000 };
    let mut info = SigInfo::default();
    #[cfg(unix)]
    while unsafe { waitid(P_PID, pid, &mut info, WEXITED | WNOWAIT) } != 0
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
    (info.code == CLD_EXITED).then_some(info.status)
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

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// Collects events and lets a test wait for the one it needs.
    #[derive(Clone, Default)]
    pub struct Events(Arc<(Mutex<Vec<Value>>, Condvar)>);

    impl Events {
        pub fn emit(&self) -> Emit {
            let me = self.clone();
            Arc::new(move |v| {
                me.0 .0.lock().unwrap().push(v);
                me.0 .1.notify_all();
            })
        }

        pub fn all(&self) -> Vec<Value> {
            self.0 .0.lock().unwrap().clone()
        }

        pub fn count(&self, want: impl Fn(&Value) -> bool) -> usize {
            self.all().iter().filter(|v| want(v)).count()
        }

        pub fn wait(&self, what: &str, want: impl Fn(&Value) -> bool) -> Value {
            let (g, _) = self.0 .1
                .wait_timeout_while(self.0 .0.lock().unwrap(), Duration::from_secs(10), |v| !v.iter().any(&want))
                .unwrap();
            g.iter().find(|v| want(v)).cloned().unwrap_or_else(|| panic!("no {what} event in {g:#?}"))
        }
    }

    pub struct TempDir(pub std::path::PathBuf);

    impl TempDir {
        pub fn new() -> TempDir {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("feather-backend-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            TempDir(d)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Events;
    use super::*;

    /// Runs a shell script; stdout lines become `line` events and the exit an `exit` event.
    fn sh(script: &str) -> (Arc<Proc>, Events) {
        let ev = Events::default();
        let (e1, e2) = (ev.emit(), ev.emit());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        let p = Proc::spawn(
            cmd,
            ev.emit(),
            move |l| e1(json!({"kind": "line", "text": l})),
            move |code| e2(json!({"kind": "exit", "code": code})),
        )
        .unwrap();
        (p, ev)
    }

    fn is(kind: &'static str) -> impl Fn(&Value) -> bool {
        move |v| v["kind"] == kind
    }

    #[test]
    fn a_child_that_never_reads_neither_blocks_writes_nor_survives_kill() {
        let (p, ev) = sh("trap '' TERM; echo up; while :; do sleep 1; done");
        ev.wait("line", is("line"));
        let mb = json!("x".repeat(1 << 20));
        for _ in 0..8 {
            p.write_line(&mb).unwrap();
        }
        let refused = (0..40).find_map(|_| p.write_line(&mb).err()).expect("the queue must be bounded");
        assert!(refused.contains("not reading"), "{refused}");
        let start = Instant::now();
        p.kill();
        assert!(start.elapsed() < Duration::from_millis(500), "stopping blocked");
        assert!(p.write_line(&mb).unwrap_err().contains("closed"));
        ev.wait("exit", is("exit"));
        assert_eq!(ev.count(is("error")), 0);
    }

    #[test]
    fn a_whole_prompt_arrives_in_order_and_ends_with_eof() {
        let (p, ev) = sh("read first; echo \"$first\"; wc -c");
        p.write_line(&json!("first")).unwrap();
        p.write_and_close("y".repeat(3 << 20)).unwrap();
        ev.wait("exit", is("exit"));
        let lines: Vec<Value> = ev.all().into_iter().filter(is("line")).map(|v| v["text"].clone()).collect();
        assert_eq!(lines, [json!("\"first\""), json!((3 << 20).to_string())]);
    }

    #[test]
    fn a_broken_input_is_reported_while_the_agent_lives() {
        let (p, ev) = sh("exec 0<&-; echo up; sleep 30");
        ev.wait("line", is("line"));
        p.write_line(&json!("lost")).unwrap();
        let e = ev.wait("error", is("error"));
        assert!(e["text"].as_str().unwrap().contains("write to agent failed"));
        assert!(p.write_line(&json!("again")).is_err());
        p.kill();
        ev.wait("exit", is("exit"));
    }

    #[test]
    fn exit_is_noticed_and_the_group_swept_when_a_tool_keeps_stdout_open() {
        let start = Instant::now();
        let (p, ev) = sh("echo hi; sh -c 'trap \"\" TERM; while :; do sleep 1; done' & exit 3");
        let e = ev.wait("exit", is("exit"));
        assert_eq!(e["code"], 3);
        assert_eq!(ev.all()[0]["text"], "hi");
        assert!(start.elapsed() < Duration::from_secs(5));
        // SIGKILL needs a moment to take effect.
        let end = Instant::now() + Duration::from_secs(5);
        while group_has_others(p.pid) {
            assert!(Instant::now() < end, "the left-over tool still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn exit_is_noticed_even_if_the_tool_left_the_group() {
        let start = Instant::now();
        let (_p, ev) = sh("setsid sleep 6 & echo hi; exit 0");
        ev.wait("exit", is("exit"));
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn stopping_together_shares_one_time_limit_and_kills_the_stubborn() {
        let stubborn = "trap '' TERM; echo up; while :; do sleep 1; done";
        let all = [sh(stubborn), sh(stubborn), sh("echo up; exec sleep 60")];
        for (_, ev) in &all {
            ev.wait("line", is("line"));
        }
        let groups: Vec<_> = all.iter().map(|(p, _)| p.group.clone()).collect();
        let start = Instant::now();
        stop_and_wait(&groups, Duration::from_millis(400));
        assert!(start.elapsed() < Duration::from_millis(1200));
        for (p, ev) in &all {
            ev.wait("exit", is("exit"));
            // Reaped: its pid may belong to anyone now, so it is out of reach.
            assert!(!*p.group.live.lock().unwrap());
            assert!(!GROUPS.lock().unwrap().iter().any(|g| g.pid == p.pid));
        }
    }

    /// One turn whose agent leaves a background process behind; returns that process's pid.
    fn turn(left: &Arc<Leftovers>, background: &str) -> (Arc<Proc>, u32) {
        let ev = Events::default();
        let (e1, e2) = (ev.emit(), ev.emit());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("{background} & echo $!; exit 3")]);
        let p = Proc::spawn_turn(
            cmd,
            ev.emit(),
            left,
            move |l| e1(json!({"kind": "line", "text": l})),
            move |code| e2(json!({"kind": "exit", "code": code})),
        )
        .unwrap();
        assert_eq!(ev.wait("exit", is("exit"))["code"], 3);
        let pid = ev.all().iter().find_map(|v| v["text"].as_str()?.parse().ok()).unwrap();
        (p, pid)
    }

    fn running(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| !s.rsplit(')').next().unwrap().trim_start().starts_with(['Z', 'X']))
    }

    fn eventually(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_background_process_survives_its_turn_and_ends_on_stop() {
        let left = Arc::new(Leftovers::default());
        let (p1, sleeper) = turn(&left, "sleep 60");
        // Writes to the turn's stdout all the time, as a server does with its log.
        let (_, logger) = turn(&left, "while :; do echo log; sleep 0.05; done");
        let (p3, brief) = turn(&left, "sleep 1");
        std::thread::sleep(Duration::from_millis(400));
        assert!(running(sleeper) && running(logger));
        assert!(*p1.group.live.lock().unwrap(), "the group id must stay reserved");

        // Empty groups are dropped at the next turn, and only then is the id given up.
        eventually("sleep 1 did not end", || !running(brief));
        let (_, last) = turn(&left, "sleep 60");
        assert_eq!(left.list.lock().unwrap().len(), 3);
        assert!(!*p3.group.live.lock().unwrap());

        left.stop();
        for pid in [sleeper, logger, last] {
            eventually("still running after stop", || !running(pid));
        }
        eventually("group not reaped", || !*p1.group.live.lock().unwrap());
        // A turn that ends after the stop leaves nothing either.
        let (_, late) = turn(&left, "sleep 60");
        eventually("left by a turn that ended after stop", || !running(late));
    }

    #[test]
    fn remembered_groups_are_limited() {
        let left = Arc::new(Leftovers::default());
        let pids: Vec<u32> = (0..MAX_LEFTOVERS + 1).map(|_| turn(&left, "sleep 60 >/dev/null 2>&1").1).collect();
        eventually("the oldest was not stopped", || !running(pids[0]));
        assert!(pids[1..].iter().all(|p| running(*p)));
        drop(left);
        eventually("dropping did not stop them", || !pids.iter().any(|p| running(*p)));
    }
}
