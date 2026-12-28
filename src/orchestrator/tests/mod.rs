//! Orchestrator tests, split by topic. This file holds the shared mock backend and helpers.

mod activity;
mod chat;
mod control;
mod events;
mod identity;
mod interview;
mod messaging;
mod spawn;
mod worktree;

use super::*;
use crate::agent_catalog::AgentSource;
use crate::backends::Attachment;
use crate::util::temp_dir;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::atomic::AtomicU64;
static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
enum MockBehavior {
    /// Emits startup idle, stays running on send until stopped or manually completed.
    HoldRunning,
    /// Completes immediately on send() with a delta/block + result event.
    ImmediateResult { is_error: bool },
    /// Simulates Codex turn completion via `state: idle` with `failed`.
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

/// The spawner, the options of each start, and every message sent.
type MockSpawner = (
    BackendSpawner,
    Arc<Mutex<Vec<StartOpts>>>,
    Arc<Mutex<Vec<String>>>,
);

fn make_mock_spawner(behavior: MockBehavior) -> MockSpawner {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&starts);
    let p2 = Arc::clone(&prompts);
    let spawner: BackendSpawner = Arc::new(move |opts, emit| {
        s2.lock().unwrap().push(opts.clone());
        // Mirror Codex::start / Claude::start initial idle announcement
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
    team: TeamPlan,
    parent_ctx: ParentContext,
    spawner: BackendSpawner,
) -> (Orchestrator, Arc<Mutex<Vec<Value>>>) {
    let (emit, events) = noop_emit();
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let sock = dir.join(format!("orch-{n}.sock"));
    let wt_base = dir.join("worktrees");
    let orch = Orchestrator::start_with_options(OrchestratorOptions {
        tab_id: n as usize,
        team_slug: "test-team".to_string(),
        team,
        parent_ctx,
        parent_emit: emit,
        spawner: Some(spawner),
        sock_path_override: Some(sock),
        worktree_base_override: Some(wt_base),
        interview_handler: None,
    })
    .unwrap();
    (orch, events)
}

/// A project agent definition with these lines in its header.
fn write_agent(project: &Path, name: &str, header: &str) {
    let dir = project.join(".feather-code/agents");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!("---\nname: {name}\ndescription: Test\n{header}\n---\nWork.");
    std::fs::write(dir.join(format!("{name}.md")), text).unwrap();
}

fn child_token(starts: &Mutex<Vec<StartOpts>>, n: usize) -> String {
    let starts = starts.lock().unwrap();
    let (_, token) = starts[n]
        .env
        .iter()
        .find(|(k, _)| k == "FEATHER_ORCH_CALLER")
        .unwrap();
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
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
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

/// An API connection named "openrouter".
fn add_endpoint(ctx: &mut ParentContext) {
    ctx.cfg["api_endpoints"] = json!([
        {"id": "openrouter", "name": "OpenRouter", "base_url": "http://localhost/v1", "model": "m"}
    ]);
}

fn spawn(orch: &Orchestrator, prompt: &str) -> String {
    let r = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": prompt}))
        .unwrap();
    r["id"].as_str().unwrap().to_string()
}

fn status_of(orch: &Orchestrator, id: &str) -> String {
    orch.subagent_snapshots()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap()
        .status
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

/// Polls for something a background thread does.
fn eventually<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
