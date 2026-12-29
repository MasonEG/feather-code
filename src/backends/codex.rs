//! One Codex process per turn, using app-server for chats and exec for workers or custom arguments.
//! `codex exec` never stops to ask for approval; what it may touch is set by --sandbox instead.

mod items;
mod stream;
#[cfg(all(test, unix))]
mod stream_tests;

use super::{extract_images, home, Attachment, Backend, Emit, Leftovers, Proc, StartOpts};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub fn locate(explicit: &str) -> Option<String> {
    let h = home();
    if let Some(path) = explicit.strip_prefix("~/") {
        return Some(h.join(path).to_string_lossy().into_owned());
    }
    // The default executable name should still use discovery for desktop launches with a shorter PATH.
    let explicit = match explicit.trim() {
        "codex" => "",
        _ => explicit,
    };
    super::find_program(
        explicit,
        "codex",
        &[
            h.join(".local/bin/codex").to_string_lossy().into(),
            h.join(".npm-global/bin/codex").to_string_lossy().into(),
        ],
    )
}

/// Use only public picker entries from the CLI's local catalog.
fn catalog() -> Vec<Value> {
    let dir = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"));
    let Some(cache) = std::fs::read(dir.join("models_cache.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return Vec::new();
    };
    cache["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"] == "list")
        .cloned()
        .collect()
}

pub fn models() -> Vec<String> {
    catalog()
        .iter()
        .filter_map(|m| m["slug"].as_str().map(String::from))
        .collect()
}

pub fn model_efforts() -> std::collections::BTreeMap<String, Vec<String>> {
    catalog()
        .iter()
        .filter_map(|m| {
            let slug = m["slug"].as_str()?;
            let levels = m["supported_reasoning_levels"]
                .as_array()?
                .iter()
                .filter_map(|level| level["effort"].as_str().map(String::from))
                .collect();
            Some((slug.into(), levels))
        })
        .collect()
}

pub struct Codex {
    stream: bool,
    opts: Mutex<StartOpts>,
    prog: String,
    thread: Arc<Mutex<String>>,
    cur: Arc<Mutex<Option<Arc<Proc>>>>,
    interrupt_request: Arc<Mutex<Option<Value>>>,
    /// Servers and the like that earlier turns left running.
    leftovers: Arc<Leftovers>,
    /// The person ended this turn, so its exit is no failure.
    ended: Arc<AtomicBool>,
    turn: std::sync::atomic::AtomicU64,
    emit: Emit,
}

impl Codex {
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Codex, String> {
        Self::start_with(o, emit, true)
    }

    /// Worker logs are append-only and cannot apply a corrected final snapshot.
    pub fn start_worker(o: &StartOpts, emit: Emit) -> Result<Codex, String> {
        Self::start_with(o, emit, false)
    }

    fn start_with(o: &StartOpts, emit: Emit, allow_stream: bool) -> Result<Codex, String> {
        let prog = locate(&o.program).ok_or(
            "Codex CLI not found: install it (npm i -g @openai/codex) or set its path in Settings",
        )?;
        emit(json!({"kind": "state", "state": "idle", "program": prog}));
        if !o.resume.is_empty() {
            emit(json!({"kind": "init", "native_id": o.resume, "model": o.model, "cwd": o.cwd}));
        }
        let mut opts = o.clone();
        // Older settings could include this Feather-only switch alongside exec options.
        opts.extra_args.retain(|a| a != "--feather-stream");
        Ok(Codex {
            stream: allow_stream && opts.extra_args.is_empty(),
            opts: Mutex::new(opts),
            prog,
            thread: Arc::new(Mutex::new(o.resume.clone())),
            interrupt_request: Default::default(),
            cur: Arc::new(Mutex::new(None)),
            leftovers: Default::default(),
            ended: Default::default(),
            turn: Default::default(),
            emit,
        })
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
                "agent_message" if done => {
                    emit(json!({"kind": "block", "key": id, "block": "text", "text": item["text"]}))
                }
                "reasoning" if done => emit(
                    json!({"kind": "block", "key": id, "block": "thinking", "text": item["text"]}),
                ),
                "command_execution" => {
                    if v["type"] == "item.started" {
                        emit(
                            json!({"kind": "tool", "id": id, "name": "shell", "input": {"command": item["command"]}}),
                        );
                    } else if done {
                        let code = item["exit_code"].as_i64().unwrap_or(0);
                        emit(
                            json!({"kind": "tool_result", "id": id, "content": item["aggregated_output"],
                                    "is_error": code != 0 || item["status"] == "failed"}),
                        );
                    }
                }
                "file_change" if done => {
                    emit(
                        json!({"kind": "tool", "id": id, "name": "apply_patch", "input": {"changes": item["changes"]}}),
                    );
                    let files: Vec<String> = item["changes"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|c| {
                                    format!(
                                        "{} {}",
                                        c["kind"].as_str().unwrap_or("?"),
                                        c["path"].as_str().unwrap_or("")
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    emit(
                        json!({"kind": "tool_result", "id": id, "content": files.join("\n"),
                                "is_error": item["status"] == "failed"}),
                    );
                }
                "mcp_tool_call" => {
                    if v["type"] == "item.started" {
                        emit(json!({"kind": "tool", "id": id,
                                    "name": format!("mcp:{}:{}", item["server"].as_str().unwrap_or(""), item["tool"].as_str().unwrap_or("")),
                                    "input": item["arguments"]}));
                    } else if done {
                        let err = !item["error"].is_null();
                        let content = if err {
                            item["error"].clone()
                        } else {
                            item["result"].clone()
                        };
                        let mut ev = json!({"kind": "tool_result", "id": id, "content": super::flatten_text(&content), "is_error": err});
                        let imgs = extract_images(&item["result"]["content"]);
                        if !imgs.is_empty() {
                            ev["images"] = json!(imgs);
                        }
                        emit(ev);
                    }
                }
                "web_search" if done => {
                    emit(
                        json!({"kind": "tool", "id": id, "name": "web_search", "input": {"query": item["query"]}}),
                    );
                    emit(
                        json!({"kind": "tool_result", "id": id, "content": "", "is_error": false}),
                    );
                }
                "todo_list" => emit(
                    json!({"kind": "plan", "entries": item["items"].as_array().map(|a| a.iter()
                    .map(|t| json!({"content": t["text"], "status": if t["completed"] == true {"completed"} else {"pending"}}))
                    .collect::<Vec<_>>()).unwrap_or_default()}),
                ),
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
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
        let mut current = self.cur.lock().unwrap();
        if current.is_some() {
            return Err("Codex is still working on the last message".into());
        }
        let mut o = self.opts.lock().unwrap().clone();
        let stream = self.stream;
        if o.sandbox.is_empty() {
            o.sandbox = "workspace-write".into();
        }
        // Images go as `--image=a,b` (one argument: the option takes several values split on commas, and
        // separate arguments would swallow `resume <id>` and `-`). Not yet checked against a real codex.
        // Other files, and images whose path has a comma, are listed in the prompt.
        let (images, files): (Vec<&Attachment>, Vec<&Attachment>) = atts
            .iter()
            .partition(|a| a.is_api_image() && !a.path.contains(','));
        let prompt = if files.is_empty() {
            text.to_string()
        } else {
            let list: Vec<&str> = files.iter().map(|a| a.path.as_str()).collect();
            format!("Attached files:\n{}\n\n{text}", list.join("\n"))
        };
        let mut cmd = crate::platform::command(&self.prog);
        let thread = self.thread.lock().unwrap().clone();
        cmd.current_dir(&o.cwd);
        if stream {
            cmd.arg("app-server");
        } else {
            cmd.arg("exec")
                .args(["--json", "--skip-git-repo-check", "-C", &o.cwd]);
            if !o.model.is_empty() {
                cmd.args(["-m", &o.model]);
            }
            cmd.args(["--sandbox", &o.sandbox]);
            if !images.is_empty() {
                let list: Vec<&str> = images.iter().map(|a| a.path.as_str()).collect();
                cmd.arg(format!("--image={}", list.join(",")));
            }
            cmd.args(&o.extra_args);
        }
        if !o.effort.is_empty()
            && model_efforts()
                .get(&o.model)
                .is_none_or(|levels| levels.contains(&o.effort))
        {
            cmd.args(["-c", &format!("model_reasoning_effort={}", o.effort)]);
        }
        for c_arg in mcp_config_overrides(&o.mcp_servers, &mut cmd)? {
            cmd.args(["-c", &c_arg]);
        }
        for (k, v) in &o.env {
            cmd.env(k, v);
        }
        if !stream {
            if !thread.is_empty() {
                cmd.args(["resume", &thread]);
            }
            cmd.arg("-"); // prompt on stdin
        }

        let (watched, opening) = super::watch_opening(&self.emit);
        let (e2, e3) = (watched.clone(), self.emit.clone());
        let resuming = !thread.is_empty();
        self.ended.store(false, Ordering::Release);
        let ended = self.ended.clone();
        let th = self.thread.clone();
        let (model, cwd) = (o.model.clone(), o.cwd.clone());
        let cur = self.cur.clone();
        let th2 = self.thread.clone();
        let home = o
            .env
            .iter()
            .find(|(k, _)| *k == "CODEX_HOME")
            .map(|(_, v)| std::path::PathBuf::from(v))
            .or_else(|| crate::history::HistoryDirs::real().codex_home);
        let turn = self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let mut rpc = if stream {
            *self.interrupt_request.lock().unwrap() = None;
            Some(stream::Rpc::new(
                &o,
                &thread,
                &prompt,
                &images,
                turn,
                self.interrupt_request.clone(),
            )?)
        } else {
            None
        };
        (self.emit)(json!({"kind": "state", "state": "running"}));
        let handshake = rpc.as_mut().map(stream::Rpc::handshake);
        let outcome = rpc.as_ref().map(|r| r.outcome.clone());
        let active = self.cur.clone();
        let stopped = self.ended.clone();
        let proc = Proc::spawn_turn(
            cmd,
            watched,
            &self.leftovers,
            move |line| {
                if let Some(rpc) = &mut rpc {
                    let proc = active.lock().unwrap().clone();
                    if let Some(proc) = proc.filter(|_| !stopped.load(Ordering::Acquire)) {
                        rpc.line(line, &proc, &*e2, &th);
                    }
                    return;
                }
                match serde_json::from_str::<Value>(line) {
                    Ok(v) => map(&v, &*e2, &th, &model, &cwd, turn),
                    Err(_) => e2(json!({"kind": "stderr", "text": line})),
                }
            },
            move |code| {
                let cancelled = ended.load(Ordering::Acquire);
                cur.lock().unwrap().take();
                if let Some(outcome) = outcome {
                    outcome.exit(cancelled, &*e3);
                    return;
                }
                if !cancelled
                    && opening
                        .lock()
                        .unwrap()
                        .report_unopened(&e3, "Codex", resuming, true, code)
                {
                    return;
                }
                if code.unwrap_or(0) != 0 {
                    e3(
                        json!({"kind": "error", "text": format!("codex exited with status {}", code.unwrap_or(-1))}),
                    );
                }
                // `codex exec` prints what a turn used, not how full the context is; its session file has that.
                let thread = th2.lock().unwrap().clone();
                if let Some((used, window)) = home
                    .as_deref()
                    .and_then(|h| crate::history::codex_context(h, &thread))
                {
                    e3(json!({"kind": "context", "used": used, "window": window}));
                }
                e3(json!({"kind": "state", "state": "idle", "failed": code != Some(0)}));
            },
        )?;
        // A startup failure can exit before reading stdin. Register the process under the same lock
        // its exit callback uses, so even a fast exit clears the correct turn.
        *current = Some(proc.clone());
        drop(current);
        if let Some(handshake) = handshake {
            stream::watch_handshake(proc.clone(), handshake);
            if let Err(err) = proc.write_line(&stream::initialize()) {
                proc.kill();
                return Err(err);
            }
            return Ok(());
        }
        proc.write_and_close(prompt)
            .map_err(|e| format!("cannot send prompt to Codex: {e}"))
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        let mut opts = self.opts.lock().unwrap();
        match key {
            "model" => opts.model = value.into(),
            "effort" => opts.effort = value.into(),
            "permission_mode" => opts.sandbox = value.into(),
            _ => return Err(format!("unknown Codex option: {key}")),
        }
        Ok(())
    }

    fn respond(&self, _: &str, _: &str) -> Result<(), String> {
        Err("Codex does not ask for approval; change the sandbox instead".into())
    }

    fn interrupt(&self) -> Result<(), String> {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            self.ended.store(true, Ordering::Release);
            if self.stream {
                let request = self.interrupt_request.lock().unwrap().take();
                if request.is_some_and(|v| p.write_line(&v).is_ok()) {
                    stream::close(p);
                } else {
                    p.kill();
                }
            } else {
                p.interrupt();
            }
        }
        self.leftovers.sweep();
        Ok(())
    }

    fn stop(&self) {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            self.ended.store(true, Ordering::Release);
            p.kill();
        }
        self.leftovers.stop();
    }

    fn pids(&self) -> Vec<u32> {
        self.cur
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| vec![p.pid])
            .unwrap_or_default()
    }

    fn stop_groups(&self) -> Vec<u32> {
        let mut ids = self
            .cur
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| p.groups())
            .unwrap_or_default();
        ids.extend(self.leftovers.ids());
        ids
    }
}

fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn mcp_config_overrides(
    servers: &[Value],
    cmd: &mut std::process::Command,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut vars = std::collections::BTreeMap::new();
    let mut keys = std::collections::HashSet::new();
    for srv in servers {
        let Some(name) = srv
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        // Codex splits -c keys literally on dots and preserves quotes in names.
        let qname = crate::mcp::tool_component(name);
        if !keys.insert(qname.clone()) {
            return Err(format!("Duplicate MCP server key {qname}"));
        }
        if let Some(url) = srv["url"].as_str() {
            out.push(format!("mcp_servers.{qname}.url={}", toml_string(url)));
            let mut headers = Vec::new();
            for h in srv["headers"].as_array().into_iter().flatten() {
                let key = h["name"].as_str().ok_or("Invalid MCP header")?;
                let var = format!("FEATHER_MCP_HEADER_{}_{}", out.len(), headers.len());
                cmd.env(&var, h["value"].as_str().ok_or("Invalid MCP header value")?);
                headers.push(format!("{} = {}", toml_string(key), toml_string(&var)));
            }
            if !headers.is_empty() {
                out.push(format!(
                    "mcp_servers.{qname}.env_http_headers={{{}}}",
                    headers.join(", ")
                ));
            }
            continue;
        }
        let Some(command) = srv
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        out.push(format!(
            "mcp_servers.{qname}.command={}",
            toml_string(command)
        ));

        let args: Vec<String> = srv
            .get("args")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| match a {
                Value::String(s) => Some(toml_string(s)),
                Value::Number(_) | Value::Bool(_) => Some(toml_string(&a.to_string())),
                _ => None,
            })
            .collect();
        out.push(format!("mcp_servers.{qname}.args=[{}]", args.join(", ")));

        if name == "feather-orchestrator" {
            // Codex gives up on a tool after 60 s, but waiting for subagents or the user takes longer.
            out.push(format!("mcp_servers.{qname}.tool_timeout_sec=3600"));
            // `codex exec` cannot ask for approval interactively, so without this Codex cancels every
            // non-read-only orchestrator tool (spawn_subagent, message_subagent, ask_user_interview, ...).
            out.push(format!(
                "mcp_servers.{qname}.default_tools_approval_mode=\"approve\""
            ));
        }

        let mut forwarded = Vec::new();
        let mut paths = Vec::new();
        for e in srv["env"].as_array().into_iter().flatten() {
            let key = e["name"]
                .as_str()
                .filter(|k| !k.is_empty() && !k.contains(['=', '\0']))
                .ok_or("Invalid MCP environment key")?;
            let val = e["value"].as_str().ok_or("Invalid MCP environment value")?;
            // Project data paths differ per plugin and must stay scoped to its server.
            if matches!(key, "FEATHER_PLUGIN_DATA" | "CLAUDE_PLUGIN_DATA") {
                paths.push(format!("{} = {}", toml_string(key), toml_string(val)));
                continue;
            }
            if vars.insert(key, val).is_some_and(|old| old != val) {
                return Err(format!("Conflicting MCP environment variable {key}"));
            }
            forwarded.push(toml_string(key));
        }
        if !paths.is_empty() {
            out.push(format!("mcp_servers.{qname}.env={{{}}}", paths.join(", ")));
        }
        if !forwarded.is_empty() {
            out.push(format!(
                "mcp_servers.{qname}.env_vars=[{}]",
                forwarded.join(", ")
            ));
        }
    }
    cmd.envs(vars);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_config_overrides_escapes_keys_strings_and_env() {
        let servers = vec![
            json!({
                "name": "feather-orchestrator",
                "command": "/opt/feather \"dev\"\\bin",
                "args": ["--orch-mcp", "--sock", "/tmp/a\nb"],
                "env": [
                    {"name": "FEATHER_ORCH_SOCK", "value": "/run/user/1000/orch.sock"},
                    {"name": "FEATHER_ORCH_CALLER", "value": "secret"},
                    {"name": "FEATHER_ORCH_DEPTH", "value": "0"}
                ]
            }),
            json!({
                "name": "remote.http",
                "type": "http",
                "headers":[{"name":"Authorization","value":"secret header"}],
                "url": "https://example.com/mcp"
            }),
        ];
        let mut cmd = std::process::Command::new("codex");
        let overrides = mcp_config_overrides(&servers, &mut cmd).unwrap();
        assert_eq!(overrides.len(), 7);
        assert!(overrides[6].contains("env_http_headers"));
        assert!(cmd
            .get_envs()
            .any(|(_, v)| v == Some(std::ffi::OsStr::new("secret header"))));
        assert!(!overrides.iter().any(|o| o.contains("secret")));
        assert_eq!(
            overrides[4],
            r#"mcp_servers.feather-orchestrator.env_vars=["FEATHER_ORCH_SOCK", "FEATHER_ORCH_CALLER", "FEATHER_ORCH_DEPTH"]"#
        );
        assert_eq!(
            overrides[0],
            r#"mcp_servers.feather-orchestrator.command="/opt/feather \"dev\"\\bin""#
        );
        assert_eq!(
            overrides[1],
            r#"mcp_servers.feather-orchestrator.args=["--orch-mcp", "--sock", "/tmp/a\nb"]"#
        );
        assert_eq!(
            overrides[2],
            r#"mcp_servers.feather-orchestrator.tool_timeout_sec=3600"#
        );
        assert_eq!(
            overrides[3],
            r#"mcp_servers.feather-orchestrator.default_tools_approval_mode="approve""#
        );
        assert_eq!(
            overrides[5],
            r#"mcp_servers.remote_http.url="https://example.com/mcp""#
        );
    }

    #[test]
    fn a_server_started_in_one_turn_lives_until_codex_is_stopped() {
        use super::super::testing::{Events, TempDir};
        let dir = TempDir::new();
        let pid_file = dir.0.join("pid");
        let ev = Events::default();
        // `sh exec …` runs the file "exec" in the working folder, so no new file has to be executable.
        std::fs::write(
            dir.0.join("exec"),
            format!("sleep 60 &\necho $! > '{}'\n", pid_file.display()),
        )
        .unwrap();
        let opts = StartOpts {
            program: "/bin/sh".into(),
            cwd: dir.0.display().to_string(),
            ..Default::default()
        };
        let codex = Codex::start_worker(&opts, ev.emit()).unwrap();
        codex.send("hi", &[]).unwrap();
        ev.wait("end of turn", |v| {
            v["state"] == "idle" && v.get("program").is_none()
        });
        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .to_string();
        let running = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z"))
        };
        assert!(running());
        codex.stop();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while running() {
            assert!(std::time::Instant::now() < end, "still running after stop");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn a_thread_that_cannot_be_resumed_returns_the_message_and_is_given_up() {
        use super::super::testing::{Events, TempDir};
        let dir = TempDir::new();
        let start = |script: &str| {
            std::fs::write(dir.0.join("exec"), script).unwrap();
            let ev = Events::default();
            let opts = StartOpts {
                program: "/bin/sh".into(),
                cwd: dir.0.display().to_string(),
                resume: "gone".into(),
                ..Default::default()
            };
            let codex = Codex::start_worker(&opts, ev.emit()).unwrap();
            codex.send("hi", &[]).unwrap();
            let end = ev.wait("end of turn", |v| {
                v["state"] == "exited" || (v["state"] == "idle" && v.get("program").is_none())
            });
            (codex, ev, end)
        };
        let (_c, ev, end) = start("echo 'no rollout found for thread id gone' >&2; exit 1");
        assert_eq!(
            (&end["state"], &end["unsent"], &end["resume_lost"]),
            (&json!("exited"), &json!(true), &json!(true))
        );
        assert!(ev.wait("error", |v| v["kind"] == "error")["text"]
            .as_str()
            .unwrap()
            .contains("not sent"));
        // Not the thread's fault: the message comes back, the thread stays.
        let (_c, _, end) = start("echo 'not logged in' >&2; exit 1");
        assert_eq!(
            (&end["state"], &end["unsent"]),
            (&json!("idle"), &json!(true))
        );
        assert_ne!(end["resume_lost"], true);
        // It started, so the message arrived.
        let (_c, _, end) = start(r#"echo '{"type":"thread.started","thread_id":"gone"}'; exit 1"#);
        assert_eq!(
            (&end["state"], &end["failed"]),
            (&json!("idle"), &json!(true))
        );
        assert_ne!(end["unsent"], true);
    }

    #[test]
    fn a_stopped_turn_is_not_reported_as_unsent_and_leftovers_can_be_waited_for() {
        use super::super::testing::{Events, TempDir};
        let dir = TempDir::new();
        std::fs::write(
            dir.0.join("exec"),
            "[ -e second ] && exec sleep 60\ntouch second\nsleep 60 &\n",
        )
        .unwrap();
        let ev = Events::default();
        let opts = StartOpts {
            program: "/bin/sh".into(),
            cwd: dir.0.display().to_string(),
            resume: "t".into(),
            ..Default::default()
        };
        let codex = Codex::start_worker(&opts, ev.emit()).unwrap();
        codex.thread.lock().unwrap().clear();
        codex.send("one", &[]).unwrap();
        let first = codex.pids();
        ev.wait("end of turn", |v| {
            v["state"] == "idle" && v.get("program").is_none()
        });
        assert!(codex.pids().is_empty());
        assert_eq!(
            codex.stop_groups(),
            first,
            "the server's group must be waited for"
        );
        codex.thread.lock().unwrap().push('t');
        codex.send("two", &[]).unwrap();
        assert_eq!(codex.stop_groups().len(), 2);
        codex.stop();
        ev.wait("end of the stopped turn", |v| {
            v["state"] == "idle" && v["failed"] == true
        });
        assert_eq!(
            ev.count(|v| v["unsent"] == true || v["resume_lost"] == true),
            0
        );
    }
}
