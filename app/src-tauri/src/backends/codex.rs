//! OpenAI Codex CLI, through `codex exec --json`: one process per turn, continued with `codex exec ... resume <thread>`.
//! `codex exec` never stops to ask for approval; what it may touch is set by --sandbox instead.
//! Not yet tried against a real Codex install (none on the development machine): event names follow the
//! documented `exec --json` JSONL stream (thread.started, item.started/updated/completed, turn.completed, turn.failed).

use super::{home, Backend, Emit, Proc, StartOpts};
use serde_json::{json, Value};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub fn locate(explicit: &str) -> Option<String> {
    let h = home();
    super::find_program(explicit, "codex", &[h.join(".local/bin/codex").to_string_lossy().into(),
        h.join(".npm-global/bin/codex").to_string_lossy().into()])
}

pub struct Codex {
    opts: StartOpts,
    prog: String,
    thread: Arc<Mutex<String>>,
    cur: Arc<Mutex<Option<Arc<Proc>>>>,
    turn: std::sync::atomic::AtomicU64,
    emit: Emit,
}

impl Codex {
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Codex, String> {
        let prog = locate(&o.program).ok_or("Codex CLI not found: install it (npm i -g @openai/codex) or set its path in Settings")?;
        emit(json!({"kind": "state", "state": "idle", "program": prog}));
        if !o.resume.is_empty() {
            emit(json!({"kind": "init", "native_id": o.resume, "model": o.model, "cwd": o.cwd}));
        }
        Ok(Codex { opts: o.clone(), prog, thread: Arc::new(Mutex::new(o.resume.clone())), cur: Arc::new(Mutex::new(None)), turn: Default::default(), emit })
    }
}

fn map(v: &Value, emit: &dyn Fn(Value), thread: &Mutex<String>, model: &str, cwd: &str, turn: u64) {
    let item = &v["item"];
    // Codex numbers items from zero again every turn; the UI needs ids unique for the whole session.
    let id = json!(format!("{turn}:{}", item["id"].as_str().unwrap_or("")));
    match v["type"].as_str().unwrap_or("") {
        "thread.started" => {
            let t = v["thread_id"].as_str().unwrap_or("").to_string();
            *thread.lock().unwrap() = t.clone();
            emit(json!({"kind": "init", "native_id": t, "model": model, "cwd": cwd}));
        }
        "item.started" | "item.updated" | "item.completed" => {
            let done = v["type"] == "item.completed";
            match item["type"].as_str().unwrap_or("") {
                "agent_message" if done => emit(json!({"kind": "block", "key": id, "block": "text", "text": item["text"]})),
                "reasoning" if done => emit(json!({"kind": "block", "key": id, "block": "thinking", "text": item["text"]})),
                "command_execution" => {
                    if v["type"] == "item.started" {
                        emit(json!({"kind": "tool", "id": id, "name": "shell", "input": {"command": item["command"]}}));
                    } else if done {
                        let code = item["exit_code"].as_i64().unwrap_or(0);
                        emit(json!({"kind": "tool_result", "id": id, "content": item["aggregated_output"],
                                    "is_error": code != 0 || item["status"] == "failed"}));
                    }
                }
                "file_change" if done => {
                    emit(json!({"kind": "tool", "id": id, "name": "apply_patch", "input": {"changes": item["changes"]}}));
                    let files: Vec<String> = item["changes"].as_array().map(|a| a.iter()
                        .map(|c| format!("{} {}", c["kind"].as_str().unwrap_or("?"), c["path"].as_str().unwrap_or("")))
                        .collect()).unwrap_or_default();
                    emit(json!({"kind": "tool_result", "id": id, "content": files.join("\n"),
                                "is_error": item["status"] == "failed"}));
                }
                "mcp_tool_call" => {
                    if v["type"] == "item.started" {
                        emit(json!({"kind": "tool", "id": id,
                                    "name": format!("mcp:{}:{}", item["server"].as_str().unwrap_or(""), item["tool"].as_str().unwrap_or("")),
                                    "input": item["arguments"]}));
                    } else if done {
                        let err = !item["error"].is_null();
                        let content = if err { item["error"].clone() } else { item["result"].clone() };
                        emit(json!({"kind": "tool_result", "id": id, "content": super::flatten_text(&content), "is_error": err}));
                    }
                }
                "web_search" if done => {
                    emit(json!({"kind": "tool", "id": id, "name": "web_search", "input": {"query": item["query"]}}));
                    emit(json!({"kind": "tool_result", "id": id, "content": "", "is_error": false}));
                }
                "todo_list" => emit(json!({"kind": "plan", "entries": item["items"].as_array().map(|a| a.iter()
                    .map(|t| json!({"content": t["text"], "status": if t["completed"] == true {"completed"} else {"pending"}}))
                    .collect::<Vec<_>>()).unwrap_or_default()})),
                "error" => emit(json!({"kind": "error", "text": item["message"]})),
                _ => {}
            }
        }
        "turn.completed" => emit(json!({"kind": "result", "usage": v["usage"], "is_error": false})),
        "turn.failed" => {
            emit(json!({"kind": "error", "text": v["error"]["message"]}));
            emit(json!({"kind": "result", "is_error": true}));
        }
        "error" => emit(json!({"kind": "error", "text": v["message"]})),
        _ => {}
    }
}

impl Backend for Codex {
    fn send(&self, text: &str) -> Result<(), String> {
        if self.cur.lock().unwrap().is_some() {
            return Err("Codex is still working on the last message".into());
        }
        let o = &self.opts;
        let mut cmd = Command::new(&self.prog);
        cmd.current_dir(&o.cwd).arg("exec").args(["--json", "--skip-git-repo-check", "-C", &o.cwd]);
        if !o.model.is_empty() {
            cmd.args(["-m", &o.model]);
        }
        cmd.args(["--sandbox", if o.sandbox.is_empty() { "workspace-write" } else { &o.sandbox }]);
        cmd.args(&o.extra_args);
        let thread = self.thread.lock().unwrap().clone();
        if !thread.is_empty() {
            cmd.args(["resume", &thread]);
        }
        cmd.arg("-"); // prompt on stdin

        (self.emit)(json!({"kind": "state", "state": "running"}));
        let e2 = self.emit.clone();
        let e3 = self.emit.clone();
        let th = self.thread.clone();
        let (model, cwd) = (o.model.clone(), o.cwd.clone());
        let cur = self.cur.clone();
        let turn = self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let proc = Proc::spawn(
            cmd,
            self.emit.clone(),
            move |line| match serde_json::from_str::<Value>(line) {
                Ok(v) => map(&v, &*e2, &th, &model, &cwd, turn),
                Err(_) => e2(json!({"kind": "stderr", "text": line})),
            },
            move |code| {
                cur.lock().unwrap().take();
                if code.unwrap_or(0) != 0 {
                    e3(json!({"kind": "error", "text": format!("codex exited with status {}", code.unwrap_or(-1))}));
                }
                e3(json!({"kind": "state", "state": "idle"}));
            },
        )?;
        // Record the turn before closing stdin: codex cannot finish before it has read the prompt.
        *self.cur.lock().unwrap() = Some(proc.clone());
        {
            let mut g = proc.stdin.lock().unwrap();
            if let Some(w) = g.as_mut() {
                use std::io::Write;
                w.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
            }
            g.take(); // EOF ends the prompt
        }
        Ok(())
    }

    fn respond(&self, _: &str, _: &str) -> Result<(), String> {
        Err("codex exec does not ask for approval; change the sandbox instead".into())
    }

    fn interrupt(&self) -> Result<(), String> {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            p.signal(2);
        }
        Ok(())
    }

    fn stop(&self) {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            p.kill();
        }
    }

    fn pids(&self) -> Vec<u32> {
        self.cur.lock().unwrap().as_ref().map(|p| vec![p.pid]).unwrap_or_default()
    }
}
