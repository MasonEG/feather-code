//! The private Unix socket: its path, the per-connection NDJSON loop and RPC dispatch.

use super::*;

#[cfg(unix)]
extern "C" {
    fn geteuid() -> u32;
}

pub(super) fn effective_uid() -> u32 {
    #[cfg(unix)]
    unsafe {
        geteuid()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn socket_path_with_runtime_dir(tab_id: usize, runtime_dir: Option<&std::ffi::OsStr>) -> PathBuf {
    let pid = std::process::id();
    let dir = match runtime_dir {
        Some(v) if !v.is_empty() => PathBuf::from(v).join("feather-code"),
        _ => std::env::temp_dir().join(format!("feather-code-{}", effective_uid())),
    };
    dir.join(format!("orch-{pid}-{tab_id}.sock"))
}

/// Resolve the private Unix domain socket path for `tab_id`:
/// `$XDG_RUNTIME_DIR/feather-code/orch-<pid>-<tab_id>.sock` when set and non-empty,
/// otherwise `<temp_dir>/feather-code-<uid>/orch-<pid>-<tab_id>.sock`.
pub fn socket_path(tab_id: usize) -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    socket_path_with_runtime_dir(tab_id, runtime.as_deref())
}

pub(super) fn handle_connection(inner: Arc<OrchestratorInner>, stream: UnixStream) {
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut writer = writer_stream;
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut waited: Option<(Caller, Value)> = None;
                let resp = match serde_json::from_str::<Value>(trimmed) {
                    Ok(req) => {
                        let id = req.get("id").cloned().unwrap_or(Value::Null);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        let token = req.get("token").and_then(Value::as_str).unwrap_or("");
                        let result = inner.authenticate(token).and_then(|caller| {
                            let result = inner.dispatch_rpc(&caller, method, &params)?;
                            if method == "wait_subagents" {
                                waited = Some((caller, result.clone()));
                            }
                            Ok(result)
                        });
                        match result {
                            Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                            Err(err) => json!({ "id": id, "ok": false, "error": err }),
                        }
                    }
                    Err(e) => json!({
                        "id": Value::Null,
                        "ok": false,
                        "error": format!("Invalid JSON request: {e}"),
                    }),
                };
                let Ok(mut encoded) = serde_json::to_string(&resp) else {
                    break;
                };
                encoded.push('\n');
                if writer.write_all(encoded.as_bytes()).is_err() || writer.flush().is_err() {
                    if let Some((caller, result)) = waited {
                        inner.undeliver(&caller, &result);
                    }
                    break;
                }
            }
        }
    }
}

impl OrchestratorInner {
    pub(super) fn dispatch_rpc(
        self: &Arc<Self>,
        caller: &Caller,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(SHUTTING_DOWN.to_string());
        }
        match method {
            "list_subagent_profiles" => self.list_subagent_profiles(),
            "spawn_subagent" => self.spawn_subagent(caller, params),
            "wait_subagents" => self.wait_subagents(caller, params),
            "message_subagent" => self.message_subagent(caller, params),
            "list_subagents" => self.list_subagents(caller, params),
            "stop_subagent" => self.stop_subagent(caller, params),
            "ask_user_interview" => self.ask_user_interview(caller, params),
            other => Err(format!("Unknown orchestrator method: {other}")),
        }
    }
}
