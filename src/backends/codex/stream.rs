//! One stdio app-server per turn. Only the stdout reader advances the handshake.
use super::{items::Items, *};
use crate::platform::RealPath;
use std::{path::Path, sync::mpsc, time::Duration};

pub(super) fn initialize() -> Value {
    json!({"id":1,"method":"initialize","params":{"clientInfo":{
        "name":"feather_code","title":"Feather Code","version":env!("CARGO_PKG_VERSION")}}})
}

#[derive(Default)]
pub(super) struct Outcome {
    pub submitted: AtomicBool,
    pub finished: AtomicBool,
    pub success: AtomicBool,
}

impl Outcome {
    pub(super) fn exit(&self, cancelled: bool, emit: &dyn Fn(Value)) {
        let failed = !self.success.load(Ordering::Acquire);
        let unsent = !cancelled && !self.submitted.load(Ordering::Acquire);
        if !self.finished.load(Ordering::Acquire) {
            if cancelled {
                emit(json!({"kind":"note","text":"Codex turn interrupted."}));
            } else {
                let message = if unsent {
                    "Codex app-server could not start the turn. Check that your Codex CLI supports app-server."
                } else {
                    "Codex app-server disconnected. Check the conversation before retrying."
                };
                emit(json!({"kind":"error","text":message}));
            }
            emit(json!({"kind":"result","is_error":true,"interrupted":cancelled}));
        }
        // A failed handshake says nothing about the validity of a saved thread.
        emit(json!({"kind":"state","state":"idle","failed":failed,"unsent":unsent}));
    }
}

pub(super) struct Rpc {
    ready: Option<mpsc::Sender<()>>,
    pub outcome: Arc<Outcome>,
    interrupt_request: Arc<Mutex<Option<Value>>>,
    pending: u64,
    options: Value,
    input: Value,
    thread: String,
    turn: String,
    sequence: u64,
    items: Items,
    usage: Value,
}

impl Rpc {
    pub(super) fn new(
        o: &StartOpts,
        thread: &str,
        prompt: &str,
        images: &[&Attachment],
        sequence: u64,
        interrupt_request: Arc<Mutex<Option<Value>>>,
    ) -> Result<Self, String> {
        if !matches!(
            o.sandbox.as_str(),
            "read-only" | "workspace-write" | "danger-full-access"
        ) {
            return Err("Unsupported Codex sandbox".into());
        }
        let mut options = json!({"cwd":o.cwd,"sandbox":o.sandbox,"approvalPolicy":"never"});
        if !o.model.is_empty() {
            options["model"] = json!(o.model);
        }
        if !thread.is_empty() {
            options["threadId"] = json!(thread);
        }
        let mut input = vec![json!({"type":"text","text":prompt})];
        input.extend(
            images
                .iter()
                .map(|a| json!({"type":"localImage","path":a.path})),
        );
        Ok(Self {
            ready: None,
            outcome: Default::default(),
            interrupt_request,
            pending: 1,
            options,
            input: Value::Array(input),
            thread: thread.into(),
            turn: String::new(),
            sequence,
            items: Items::default(),
            usage: Value::Null,
        })
    }

    pub(super) fn handshake(&mut self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.ready = Some(tx);
        rx
    }

    pub(super) fn line(
        &mut self,
        line: &str,
        proc: &Arc<Proc>,
        emit: &dyn Fn(Value),
        thread: &Mutex<String>,
    ) {
        if self.outcome.finished.load(Ordering::Acquire) {
            return;
        }
        let result = serde_json::from_str(line)
            .map_err(|_| "Invalid Codex app-server message".to_string())
            .and_then(|v| self.receive(v, proc, emit, thread));
        let error = match result {
            Ok(false) => return,
            Ok(true) => None,
            Err(e) => Some(e),
        };
        if let Some(message) = &error {
            emit(json!({"kind":"error","text":message}));
        }
        emit(json!({"kind":"result","is_error":error.is_some(),"usage":self.usage}));
        self.outcome
            .success
            .store(error.is_none(), Ordering::Release);
        self.outcome.finished.store(true, Ordering::Release);
        close(proc);
    }

    fn receive(
        &mut self,
        v: Value,
        proc: &Proc,
        emit: &dyn Fn(Value),
        thread: &Mutex<String>,
    ) -> Result<bool, String> {
        let method = v["method"].as_str().unwrap_or("");
        if !v["id"].is_null() {
            if !method.is_empty() {
                // No interactive approvals in this transport. Never grant a server request.
                proc.write_line(
                    &json!({"id":v["id"],"error":{"code":-32601,"message":"Unsupported request"}}),
                )?;
                return Ok(false);
            }
            if self.pending == 0 {
                return Ok(false);
            }
            if v["id"] != self.pending {
                return Err("Unexpected Codex response ID".into());
            }
            if !v["error"].is_null() {
                return Err(v["error"]["message"]
                    .as_str()
                    .unwrap_or("Codex request failed")
                    .into());
            }
            let result = &v["result"];
            match self.pending {
                1 => {
                    proc.write_line(&json!({"method":"initialized"}))?;
                    let method = if self.thread.is_empty() {
                        "thread/start"
                    } else {
                        "thread/resume"
                    };
                    proc.write_line(&json!({"id":2,"method":method,"params":self.options}))?;
                }
                2 => {
                    let id = required_id(&result["thread"]["id"])?;
                    if !self.thread.is_empty() && self.thread != id {
                        return Err("Codex resumed a different thread".into());
                    }
                    let expected = match self.options["sandbox"].as_str() {
                        Some("read-only") => "readOnly",
                        Some("workspace-write") => "workspaceWrite",
                        _ => "dangerFullAccess",
                    };
                    if result["sandbox"]["type"] != expected || result["approvalPolicy"] != "never"
                    {
                        return Err("Codex did not honor the requested permissions".into());
                    }
                    validate_workspace(&self.options, result)?;
                    self.thread = id.into();
                    *thread.lock().unwrap() = self.thread.clone();
                    emit(
                        json!({"kind":"init","native_id":id,"model":result["model"].as_str().or(self.options["model"].as_str()).unwrap_or_default(),"cwd":self.options["cwd"]}),
                    );
                    proc.write_line(&json!({"id":3,"method":"turn/start","params":{"threadId":id,"input":self.input.take()}}))?;
                    self.outcome.submitted.store(true, Ordering::Release);
                }
                _ => {
                    self.ready.take();
                    self.turn = required_id(&result["turn"]["id"])?.into();
                    *self.interrupt_request.lock().unwrap() = Some(
                        json!({"id":4,"method":"turn/interrupt","params":{"threadId":self.thread,"turnId":self.turn}}),
                    );
                }
            }
            self.pending = if self.pending == 3 {
                0
            } else {
                self.pending + 1
            };
            return Ok(false);
        }
        let p = &v["params"];
        if self.turn.is_empty() || p["threadId"] != self.thread {
            return Ok(false);
        }
        if method == "turn/completed" && p["turn"]["id"] == self.turn {
            return match p["turn"]["status"].as_str() {
                Some("completed") => Ok(true),
                Some("interrupted") => Err("Codex turn interrupted".into()),
                _ => Err(p["turn"]["error"]["message"]
                    .as_str()
                    .unwrap_or("Codex turn failed")
                    .into()),
            };
        }
        if p["turnId"] != self.turn {
            return Ok(false);
        }
        if method == "thread/tokenUsage/updated" {
            let usage = &p["tokenUsage"];
            let last = &usage["last"];
            self.usage = json!({"input_tokens":last["inputTokens"],"cached_input_tokens":last["cachedInputTokens"],"output_tokens":last["outputTokens"]});
            if let (Some(used), Some(window)) = (
                last["totalTokens"].as_u64(),
                usage["modelContextWindow"].as_u64(),
            ) {
                emit(json!({"kind":"context","used":used,"window":window}));
            }
        } else {
            self.items.notify(method, p, self.sequence, emit);
        }
        Ok(false)
    }
}

fn required_id(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Missing Codex thread or turn ID".into())
}

pub(super) fn close(proc: &Arc<Proc>) {
    // EOF lets Codex persist the session. Bound shutdown if the server ignores it.
    let _ = proc.write_and_close(String::new());
    let proc = proc.clone();
    std::thread::spawn(move || {
        if !proc.group.wait_gone(std::time::Duration::from_secs(2)) {
            proc.kill();
        }
    });
}

// Dropping the sender on the turn/start response or reader exit releases this
// watchdog immediately. Generation itself has no time limit.
pub(super) fn watch_handshake(proc: Arc<Proc>, ready: mpsc::Receiver<()>) {
    std::thread::spawn(move || {
        if matches!(
            ready.recv_timeout(Duration::from_secs(45)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            proc.kill();
        }
    });
}

fn validate_workspace(options: &Value, result: &Value) -> Result<(), String> {
    let resolve = |v: &Value| {
        v.as_str()
            .map(Path::new)
            .filter(|p| p.is_absolute())
            .and_then(|p| p.real_path().ok())
    };
    let cwd = resolve(&options["cwd"]).ok_or("Missing Codex workspace")?;
    if resolve(&result["cwd"]).as_ref() != Some(&cwd) {
        return Err("Codex opened a different workspace".into());
    }
    let roots = &result["sandbox"]["writableRoots"];
    if !roots.is_null()
        && !roots.as_array().is_some_and(|list| {
            list.iter()
                .all(|v| resolve(v).is_some_and(|p| p.starts_with(&cwd)))
        })
    {
        return Err("Codex requested writable paths outside the workspace".into());
    }
    Ok(())
}
