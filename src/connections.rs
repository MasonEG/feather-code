//! Connection discovery, live connection testing, model auto-loading, and the Connection Manager UI.
use crate::util::{escape_label, expand};
use crate::{
    backends,
    modal::{self, EmitTo},
    paint,
    theme::Theme,
};
use fltk::{
    app,
    button::Button,
    dialog,
    enums::Color,
    frame::Frame,
    group::Scroll,
    input::{Input, SecretInput},
    menu::Choice,
    prelude::*,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub backend: String,
    pub ok: bool,
    pub status: String,
    pub warning: Option<String>,
    pub models: Vec<String>,
}

fn looks_like_agy(program: &str) -> bool {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    base == "agy" || base.starts_with("agy-")
}

/// Fast, non-blocking check (no subprocess) for status-bar warnings when selecting a backend.
pub fn quick_warning(backend: &str, cfg: &Value) -> Option<String> {
    match backend {
        "claude" => {
            let explicit = expand(cfg["claude_path"].as_str().unwrap_or("").trim());
            if backends::claude::locate(&explicit).is_none() {
                Some("Claude CLI not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "codex" => {
            let explicit = expand(cfg["codex_path"].as_str().unwrap_or("").trim());
            if backends::codex::locate(&explicit).is_none() {
                Some("Codex CLI not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "antigravity" => {
            let explicit = expand(cfg["agy_path"].as_str().unwrap_or("").trim());
            if explicit.is_empty() && backends::acp::locate_agy("").is_none() {
                Some("Antigravity CLI (agy) not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "gemini" => {
            let explicit = expand(cfg["gemini_path"].as_str().unwrap_or("").trim());
            if !explicit.is_empty() && looks_like_agy(&explicit) {
                return Some(
                    "Gemini path points to 'agy' — switch this tab to Antigravity instead".into(),
                );
            }
            if backends::gemini::locate(&explicit).is_none() {
                Some("Gemini CLI not found — install @google/gemini-cli or use Antigravity".into())
            } else {
                None
            }
        }
        "acp" => {
            let cmd = cfg["acp_command"].as_str().unwrap_or("").trim();
            if cmd.is_empty() && backends::acp::locate_openclaw("").is_none() {
                Some("No ACP agent configured — set command in Agent → Connections…".into())
            } else {
                None
            }
        }
        b if backends::api::is_api_backend(b) => {
            if backends::api::locate_curl().is_none() {
                return Some("curl not found in PATH — required for API connections".into());
            }
            let base_url = backends::api::resolve_base_url(b, cfg);
            if base_url.is_empty() {
                return Some("No API base URL configured — set URL in Agent → Connections…".into());
            }
            if backends::api::requires_api_key_url(&base_url)
                && backends::api::resolve_api_key_for_cfg(&crate::config_dir(), b, cfg, None)
                    .is_empty()
            {
                let ep_env = backends::api::find_endpoint(cfg, b)
                    .map(|e| e.env_var)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| backends::api::env_hint(b).to_string());
                return Some(format!(
                    "No API key set — configure in Agent → Connections… or export {ep_env}"
                ));
            }
            None
        }
        _ => None,
    }
}

/// Runs a short command with a timeout and returns `(success, stdout, stderr)`.
fn run_timeout(
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    let mut child = crate::platform::command(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run {prog}: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().map_err(|e| e.to_string())?;
                return Ok((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                ));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Performs a live ACP `initialize` + `session/new` handshake with timeout to test connectivity
/// and auto-discover available models.
fn probe_acp(backend: &str, argv: &[String], cwd: &str) -> ProbeResult {
    let mut cmd = crate::platform::command(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(if Path::new(cwd).is_dir() { cwd } else { "." })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                backend: backend.into(),
                ok: false,
                status: format!("Failed to start: {e}"),
                warning: Some(format!("Could not launch '{}': {e}", argv[0])),
                models: vec![],
            };
        }
    };

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let (err_tx, err_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines.len() < 40 {
                lines.push(line);
            }
        }
        let _ = err_tx.send(lines.join("\n"));
    });

    let send_rpc = |stdin: &mut std::process::ChildStdin, msg: &Value| -> Result<(), String> {
        let mut s = msg.to_string();
        s.push('\n');
        stdin.write_all(s.as_bytes()).map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    };

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "feather-code", "version": env!("CARGO_PKG_VERSION")}
        }
    });
    if let Err(e) = send_rpc(&mut stdin, &init_req) {
        let _ = child.kill();
        let _ = child.wait();
        return ProbeResult {
            backend: backend.into(),
            ok: false,
            status: format!("Write failed: {e}"),
            warning: Some(e),
            models: vec![],
        };
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut version = String::new();
    let mut models = Vec::new();
    let mut rpc_error: Option<String> = None;
    let mut session_ok = false;

    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(v) => {
                if v["id"] == 1 {
                    if let Some(err) = v.get("error") {
                        rpc_error = Some(
                            err["message"]
                                .as_str()
                                .unwrap_or(&err.to_string())
                                .to_owned(),
                        );
                        break;
                    }
                    let info = &v["result"]["agentInfo"];
                    let name = info["name"].as_str().unwrap_or("");
                    let ver = info["version"].as_str().unwrap_or("");
                    if !name.is_empty() || !ver.is_empty() {
                        version = format!("{name} {ver}").trim().to_owned();
                    }
                    let new_req = json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/new",
                        "params": {"cwd": cwd, "mcpServers": []}
                    });
                    if send_rpc(&mut stdin, &new_req).is_err() {
                        break;
                    }
                } else if v["id"] == 2 {
                    if let Some(err) = v.get("error") {
                        rpc_error = Some(
                            err["message"]
                                .as_str()
                                .unwrap_or(&err.to_string())
                                .to_owned(),
                        );
                        break;
                    }
                    session_ok = true;
                    let r = &v["result"];
                    if let Some(opt) = r["configOptions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|o| o["category"] == "model" && o["type"] == "select")
                    {
                        for item in opt["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .flat_map(|o| {
                                o["options"]
                                    .as_array()
                                    .map(Vec::as_slice)
                                    .unwrap_or_else(|| std::slice::from_ref(o))
                            })
                        {
                            if let Some(val) = item["value"].as_str() {
                                models.push(val.to_owned());
                            }
                        }
                    } else if let Some(avail) = r["models"]["availableModels"].as_array() {
                        for m in avail {
                            if let Some(id) = m["modelId"]
                                .as_str()
                                .or(m["id"].as_str())
                                .or(m["value"].as_str())
                            {
                                models.push(id.to_owned());
                            }
                        }
                    }
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let stderr_text = err_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();

    let not_logged_in = stderr_text.to_lowercase().contains("not logged in")
        || rpc_error.as_deref().is_some_and(|e| {
            e.to_lowercase().contains("login") || e.to_lowercase().contains("auth")
        });

    if session_ok {
        let model_note = if models.is_empty() {
            String::new()
        } else {
            format!(" · {} models", models.len())
        };
        let status = if version.is_empty() {
            format!("Connected{model_note}")
        } else {
            format!("Connected · {version}{model_note}")
        };
        ProbeResult {
            backend: backend.into(),
            ok: true,
            status,
            warning: None,
            models,
        }
    } else if not_logged_in {
        ProbeResult {
            backend: backend.into(),
            ok: false,
            status: "Not signed in".into(),
            warning: Some(if backend == "antigravity" {
                "Run 'agy login' in a terminal to sign into Antigravity.".into()
            } else {
                "Agent requires authentication before connecting.".into()
            }),
            models: vec![],
        }
    } else {
        let detail = rpc_error.unwrap_or_else(|| {
            stderr_text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("ACP handshake timed out")
                .chars()
                .take(120)
                .collect()
        });
        ProbeResult {
            backend: backend.into(),
            ok: false,
            status: "Connection failed".into(),
            warning: Some(detail),
            models: vec![],
        }
    }
}

/// Tests one backend connection and auto-discovers available models when possible.
pub fn probe(backend: &str, cfg: &Value) -> ProbeResult {
    let cwd = expand(
        cfg["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("~")
            .trim(),
    );
    match backend {
        "claude" => {
            let explicit = expand(cfg["claude_path"].as_str().unwrap_or("").trim());
            let Some(prog) = backends::claude::locate(&explicit) else {
                return ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    status: "Not found".into(),
                    warning: Some("Install Claude Code or set its binary path.".into()),
                    models: vec![],
                };
            };
            match run_timeout(&prog, &["--version"], Duration::from_secs(5)) {
                Ok((true, out, _)) => {
                    let ver = out.lines().next().unwrap_or("").trim().to_owned();
                    let models = ["opus", "sonnet", "haiku", "fable"]
                        .map(String::from)
                        .to_vec();
                    ProbeResult {
                        backend: "claude".into(),
                        ok: true,
                        status: format!("Connected · {ver}"),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(e),
                    models: vec![],
                },
            }
        }
        "codex" => {
            let explicit = expand(cfg["codex_path"].as_str().unwrap_or("").trim());
            let Some(prog) = backends::codex::locate(&explicit) else {
                return ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    status: "Not found".into(),
                    warning: Some(
                        "Install Codex CLI (npm i -g @openai/codex) or set its path.".into(),
                    ),
                    models: vec![],
                };
            };
            match run_timeout(&prog, &["--version"], Duration::from_secs(5)) {
                Ok((true, out, _)) => {
                    let ver = out.lines().next().unwrap_or("").trim().to_owned();
                    let models = backends::codex::models();
                    let note = if models.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} models", models.len())
                    };
                    ProbeResult {
                        backend: "codex".into(),
                        ok: true,
                        status: format!("Connected · {ver}{note}"),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(e),
                    models: vec![],
                },
            }
        }
        "antigravity" => {
            let explicit = expand(cfg["agy_path"].as_str().unwrap_or("").trim());
            let argv: Vec<String> = if explicit.is_empty() || explicit == "agy" {
                let Some(prog) = backends::acp::locate_agy("") else {
                    return ProbeResult {
                        backend: "antigravity".into(),
                        ok: false,
                        status: "Not found".into(),
                        warning: Some(
                            "Antigravity CLI (agy) not found in PATH or ~/.local/bin/agy.".into(),
                        ),
                        models: vec![],
                    };
                };
                vec![prog, "acp".into()]
            } else {
                let mut parts: Vec<String> =
                    explicit.split_whitespace().map(String::from).collect();
                if !parts.iter().any(|a| a == "acp") {
                    parts.push("acp".into());
                }
                parts
            };
            probe_acp("antigravity", &argv, &cwd)
        }
        "gemini" => {
            let explicit = expand(cfg["gemini_path"].as_str().unwrap_or("").trim());
            if !explicit.is_empty() && looks_like_agy(&explicit) {
                return ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    status: "Wrong CLI (this is agy)".into(),
                    warning: Some(
                        "This path is Antigravity (agy), which uses ACP — configure it under Antigravity instead."
                            .into(),
                    ),
                    models: vec![],
                };
            }
            let Some(prog) = backends::gemini::locate(&explicit) else {
                return ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    status: "Not found".into(),
                    warning: Some(
                        "Gemini CLI not found. Install @google/gemini-cli, or use the Antigravity connection for agy."
                            .into(),
                    ),
                    models: vec![],
                };
            };
            match run_timeout(&prog, &["--version"], Duration::from_secs(5)) {
                Ok((true, out, err)) => {
                    let combined = format!("{out}\n{err}");
                    if combined.contains("Usage of agy") {
                        return ProbeResult {
                            backend: "gemini".into(),
                            ok: false,
                            status: "Wrong CLI (this is agy)".into(),
                            warning: Some(
                                "This binary is Antigravity (agy) — use the Antigravity connection instead.".into(),
                            ),
                            models: vec![],
                        };
                    }
                    let ver = out.lines().next().unwrap_or("").trim().to_owned();
                    let models = backends::gemini::models();
                    ProbeResult {
                        backend: "gemini".into(),
                        ok: true,
                        status: format!("Connected · {ver} · {} models", models.len()),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    status: "Failed".into(),
                    warning: Some(e),
                    models: vec![],
                },
            }
        }
        "acp" => {
            let cmd = cfg["acp_command"].as_str().unwrap_or("").trim();
            let argv: Vec<String> = if cmd.is_empty() {
                let Some(prog) = backends::acp::locate_openclaw("") else {
                    return ProbeResult {
                        backend: "acp".into(),
                        ok: false,
                        status: "Not configured".into(),
                        warning: Some(
                            "Set an ACP command (e.g. 'openclaw acp') or install OpenClaw.".into(),
                        ),
                        models: vec![],
                    };
                };
                vec![prog, "acp".into()]
            } else {
                cmd.split_whitespace().map(String::from).collect()
            };
            probe_acp("acp", &argv, &cwd)
        }
        b if backends::api::is_api_backend(b) => {
            let base_url = backends::api::resolve_base_url(b, cfg);
            let probe_key_field = format!("__probe_key_{b}");
            let explicit_override = cfg.get(&probe_key_field).and_then(Value::as_str);
            let api_key = backends::api::resolve_api_key_for_cfg(
                &crate::config_dir(),
                b,
                cfg,
                explicit_override,
            );
            if backends::api::requires_api_key_url(&base_url) && api_key.is_empty() {
                let ep_env = backends::api::find_endpoint(cfg, b)
                    .map(|e| e.env_var)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| backends::api::env_hint(b).to_string());
                return ProbeResult {
                    backend: b.into(),
                    ok: false,
                    status: "No API key".into(),
                    warning: Some(format!("Enter an API key or export {ep_env}.")),
                    models: vec![],
                };
            }
            match backends::api::probe_models(b, &base_url, &api_key) {
                Ok(models) => {
                    let status = if models.is_empty() {
                        "Connected".into()
                    } else {
                        format!("Connected · {} models", models.len())
                    };
                    ProbeResult {
                        backend: b.into(),
                        ok: true,
                        status,
                        warning: None,
                        models,
                    }
                }
                Err(e) => {
                    let status = if e.contains("HTTP 401") || e.contains("HTTP 403") {
                        "Auth failed"
                    } else {
                        "Connection failed"
                    };
                    ProbeResult {
                        backend: b.into(),
                        ok: false,
                        status: status.into(),
                        warning: Some(e),
                        models: vec![],
                    }
                }
            }
        }
        other => ProbeResult {
            backend: other.into(),
            ok: false,
            status: format!("Unknown backend: {other}"),
            warning: None,
            models: vec![],
        },
    }
}

/// Returns cached models for a backend (from previous connection tests or live sessions).
pub fn cached_models(cfg: &Value, backend: &str) -> Vec<String> {
    cfg["cached_models"][backend]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

pub fn store_models(cfg: &mut Value, backend: &str, models: &[String]) {
    if models.is_empty() {
        return;
    }
    if !cfg["cached_models"].is_object() {
        cfg["cached_models"] = json!({});
    }
    cfg["cached_models"][backend] = json!(models);
}

struct CardSpec {
    id: &'static str,
    title: &'static str,
    path_key: &'static str,
    path_label: &'static str,
    args_key: Option<&'static str>,
    model_key: &'static str,
    mode_key: Option<&'static str>,
    modes: &'static [(&'static str, &'static str)],
    default_mode: &'static str,
}

const API_MODES: &[(&str, &str)] = &[
    ("default", "Ask first"),
    ("accept-edits", "Accept edits"),
    ("auto", "Auto"),
    ("plan", "Plan (read-only)"),
    ("chat", "Chat only"),
];

const CARDS: &[CardSpec] = &[
    CardSpec {
        id: "antigravity",
        title: "Antigravity (agy)",
        path_key: "agy_path",
        path_label: "Program (auto: agy)",
        args_key: Some("antigravity_args"),
        model_key: "antigravity_model",
        mode_key: Some("antigravity_mode"),
        modes: &[
            ("default", "Ask first"),
            ("accept-edits", "Accept edits"),
            ("auto", "Auto"),
            ("plan", "Plan"),
        ],
        default_mode: "default",
    },
    CardSpec {
        id: "claude",
        title: "Claude Code",
        path_key: "claude_path",
        path_label: "Program (auto: claude)",
        args_key: Some("claude_args"),
        model_key: "claude_model",
        mode_key: Some("permission_mode"),
        modes: &[
            ("default", "Ask first"),
            ("acceptEdits", "Accept edits"),
            ("auto", "Auto"),
            ("plan", "Plan"),
            ("bypassPermissions", "Bypass"),
        ],
        default_mode: "default",
    },
    CardSpec {
        id: "codex",
        title: "Codex",
        path_key: "codex_path",
        path_label: "Program (auto: codex)",
        args_key: Some("codex_args"),
        model_key: "codex_model",
        mode_key: Some("sandbox"),
        modes: &[
            ("read-only", "Read only"),
            ("workspace-write", "Workspace write"),
            ("danger-full-access", "Full access"),
        ],
        default_mode: "workspace-write",
    },
    CardSpec {
        id: "gemini",
        title: "Gemini CLI",
        path_key: "gemini_path",
        path_label: "Program (auto: gemini)",
        args_key: Some("gemini_args"),
        model_key: "gemini_model",
        mode_key: Some("gemini_mode"),
        modes: &[
            ("auto_edit", "Auto edit"),
            ("default", "Ask first"),
            ("yolo", "YOLO"),
            ("plan", "Plan"),
        ],
        default_mode: "auto_edit",
    },
    CardSpec {
        id: "acp",
        title: "Custom ACP (OpenClaw / other)",
        path_key: "acp_command",
        path_label: "Command (e.g. openclaw acp)",
        args_key: Some("acp_args"),
        model_key: "acp_model",
        mode_key: None,
        modes: &[],
        default_mode: "",
    },
];

struct CliCardWidgets {
    spec: &'static CardSpec,
    status: Frame,
    warning: Frame,
    path: Input,
    args: Option<Input>,
    model: crate::model_picker::ModelField,
    mode: Option<Choice>,
    discovered_models: Vec<String>,
}

struct ApiCardWidgets {
    id: String,
    status: Frame,
    warning: Frame,
    name: Input,
    base_url: Input,
    api_key: SecretInput,
    env_var: Input,
    model: crate::model_picker::ModelField,
    mode: Choice,
    prompt_btn: Button,
    system_prompt: String,
    include_workspace_rules: bool,
    discovered_models: Vec<String>,
}

/// Sets a one-line or wrapped message. The tooltip keeps what the frame cannot show.
fn say(f: &mut Frame, text: &str, color: Color) {
    let text = escape_label(text);
    f.set_label(&text);
    f.set_tooltip(&text);
    f.set_label_color(color);
}

/// The status and warning a connection card opens with.
fn initial_status(
    status: &mut Frame,
    warning: &mut Frame,
    warn: Option<String>,
    cached: usize,
    theme: &Theme,
) {
    if let Some(w) = warn {
        say(status, "▲ Not ready", theme.color("bad"));
        say(warning, &w, theme.color("bad"));
    } else if cached == 0 {
        say(status, "○ Untested", theme.color("dim"));
    } else {
        say(
            status,
            &format!("○ {cached} cached models"),
            theme.color("dim"),
        );
    }
}

/// The rounded surface behind one connection, as the inspector draws its cards.
fn card(x: i32, y: i32, w: i32, h: i32, theme: &Theme) {
    let (bg, line, r) = (theme.color("bg"), theme.color("outline"), theme.radius);
    Frame::new(x, y, w, h, None)
        .draw(move |f| paint::surface(f.x(), f.y(), f.w(), f.h(), bg, line, r));
}

fn button(x: i32, y: i32, w: i32, label: &str, primary: bool, theme: &Theme) -> Button {
    let mut b = Button::new(x, y, w, paint::row_height(theme), None);
    b.set_label(label);
    paint::button(&mut b, theme, primary);
    b
}

/// Width of a column of outside-left labels.
fn column(labels: &[&str], theme: &Theme) -> i32 {
    labels
        .iter()
        .map(|l| paint::label_width(l, paint::control_size(theme)) + 10)
        .max()
        .unwrap_or(0)
}

fn model_field(
    x: i32,
    y: i32,
    w: i32,
    models: &[String],
    value: &str,
    theme: &Theme,
) -> crate::model_picker::ModelField {
    let mut model = crate::model_picker::ModelField::new(
        x,
        y,
        w,
        paint::row_height(theme),
        Some("Default model  "),
    );
    model.apply_dialog_theme(theme);
    model.set_tooltip("Default model (click ▾ or press ↓ to search)");
    model.set_models(models.to_vec());
    model.set_value(value);
    model
}

fn text_field(x: i32, y: i32, w: i32, label: &str, value: &str, theme: &Theme) -> Input {
    let mut i = Input::new(x, y, w, paint::row_height(theme), None);
    i.set_label(label);
    paint::input(&mut i, theme);
    i.set_value(value);
    i
}

fn mode_field<'a>(
    x: i32,
    y: i32,
    w: i32,
    labels: impl Iterator<Item = &'a str>,
    picked: usize,
    theme: &Theme,
) -> Choice {
    let mut c = Choice::new(x, y, w, paint::row_height(theme), "Approval / Mode");
    for label in labels {
        c.add_choice(label);
    }
    c.set_value(picked as i32);
    paint::choice(&mut c, theme);
    c
}

/// Modal to add a new OpenAI-compatible API endpoint (with optional quick-fill presets).
fn add_endpoint_dialog(
    existing: &[backends::api::ApiEndpoint],
    theme: &Theme,
) -> Option<(backends::api::ApiEndpoint, String)> {
    let row = paint::row_height(theme);
    let add_col = column(
        &["Preset", "Name", "Base URL", "API key", "Env var fallback"],
        theme,
    );
    let err_h = 2 * (paint::hint_size(theme) + 4);
    let win_w = (theme.size * 34).max(560);
    let win_h = 18 + 5 * row + 4 * 8 + 8 + err_h + 14 + row + 18;
    let add_x = 18 + add_col;
    let add_fw = win_w - 18 - add_x;
    let row_y = |n: i32| 18 + n * (row + 8);
    let mut win = paint::dialog(win_w, win_h, "Add OpenAI-compatible endpoint", theme);

    #[derive(Clone)]
    enum AddMsg {
        PresetChanged,
        Confirm,
        Cancel,
    }
    let (tx, rx) = modal::channel::<AddMsg>();

    let mut preset = Choice::new(add_x, row_y(0), add_fw, row, "Preset");
    for p in backends::api::API_PRESETS {
        preset.add_choice(p.label);
    }
    preset.set_value(0);
    paint::choice(&mut preset, theme);
    preset.emit_to(&tx, AddMsg::PresetChanged);

    let mut name = text_field(add_x, row_y(1), add_fw, "Name", "", theme);
    name.set_tooltip("Display name shown in the backend picker (e.g. OpenRouter, Local Ollama)");

    let mut base_url = text_field(add_x, row_y(2), add_fw, "Base URL", "", theme);
    base_url.set_tooltip("OpenAI-compatible /v1 base URL (e.g. https://openrouter.ai/api/v1)");

    let mut api_key = SecretInput::new(add_x, row_y(3), add_fw, row, "API key");
    paint::input(&mut api_key, theme);
    api_key.set_tooltip(
        "Stored 0600 in secrets.json. Leave blank for local servers or to use the env var below.",
    );

    let mut env_var = text_field(
        add_x,
        row_y(4),
        add_fw,
        "Env var fallback",
        "OPENAI_API_KEY",
        theme,
    );
    env_var.set_tooltip("Optional environment variable read when API key is blank");

    let mut err_lbl = Frame::new(18, row_y(5), win_w - 36, err_h, None);
    paint::hint(&mut err_lbl, theme);
    err_lbl.set_label_color(theme.color("bad"));

    let add_w = paint::button_width("Add", theme, true, 96);
    let cancel_w = paint::button_width("Cancel", theme, false, 92);
    let foot_y = win_h - 18 - row;
    let add_left = win_w - 18 - add_w;
    let mut add = button(add_left, foot_y, add_w, "Add", true, theme);
    let mut cancel = button(
        add_left - 8 - cancel_w,
        foot_y,
        cancel_w,
        "Cancel",
        false,
        theme,
    );
    cancel.emit_to(&tx, AddMsg::Cancel);
    add.emit_to(&tx, AddMsg::Confirm);

    win.end();
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == fltk::enums::Event::KeyDown && app::event_key() == fltk::enums::Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    let mut result: Option<(backends::api::ApiEndpoint, String)> = None;
    win.show();
    while win.shown() {
        app::wait_for(0.05).ok();
        while let Some(msg) = rx.recv() {
            match msg {
                AddMsg::PresetChanged => {
                    if let Some(p) = backends::api::API_PRESETS.get(preset.value() as usize) {
                        if !p.name.is_empty() {
                            name.set_value(p.name);
                        }
                        if !p.base_url.is_empty() {
                            base_url.set_value(p.base_url);
                        }
                        env_var.set_value(p.env_var);
                        err_lbl.set_label("");
                        win.redraw();
                    }
                }
                AddMsg::Cancel => win.hide(),
                AddMsg::Confirm => {
                    let n = name.value().trim().to_string();
                    let u = base_url.value().trim().to_string();
                    if n.is_empty() {
                        err_lbl.set_label("Enter a name for this endpoint.");
                        win.redraw();
                        continue;
                    }
                    match backends::api::validate_url(&u) {
                        Ok(clean_url) => {
                            let id = backends::api::make_endpoint_id(&n, existing);
                            let ep = backends::api::ApiEndpoint {
                                id,
                                name: n,
                                base_url: clean_url,
                                env_var: env_var.value().trim().trim_start_matches('$').to_string(),
                                model: String::new(),
                                mode: "default".into(),
                                system_prompt: String::new(),
                                include_workspace_rules: true,
                            };
                            result = Some((ep, api_key.value().trim().to_string()));
                            win.hide();
                        }
                        Err(e) => {
                            err_lbl.set_label(&escape_label(&e));
                            win.redraw();
                        }
                    }
                }
            }
        }
    }
    app::delete_widget(win);
    result
}

/// Interactive Connection Manager dialog: configure CLI paths, multiple OpenAI-compatible endpoints,
/// default models/modes, and test connections live.
pub fn dialog(cfg: &mut Value) -> bool {
    let theme = Theme::from_config(cfg);
    let mut work_cfg = cfg.clone();
    let mut work_endpoints = backends::api::endpoints_from_cfg(&work_cfg);
    let mut work_keys: std::collections::HashMap<String, String> = work_endpoints
        .iter()
        .map(|ep| {
            (
                ep.id.clone(),
                backends::api::load_stored_api_key(&crate::config_dir(), &ep.id),
            )
        })
        .collect();
    let initial_endpoint_ids: Vec<String> = work_endpoints.iter().map(|e| e.id.clone()).collect();
    let mut imported = false;
    let mut scroll_y_restore: i32 = 0;

    enum Outcome {
        Save,
        Cancel,
        Rebuild(i32),
    }

    loop {
        let (screen_w, screen_h) = app::screen_size();
        let win_w = (theme.size * 52).max(860).min(screen_w as i32 - 40);
        let win_h = (theme.size * 44).max(600).min(screen_h as i32 - 80);
        let row = paint::row_height(&theme);
        let warn_h = (2 * (paint::hint_size(&theme) + 4)).max(row);
        let head_h = paint::control_size(&theme) + 10;
        let foot_y = win_h - 18 - row;
        let scroll_y = 18 + head_h + 8;
        let sb_w = paint::scrollbar_size(&theme);
        // Eight pixels between a card and the frame on the left, or the scrollbar on the right.
        let card_x = 18 + 5 + 8;
        let card_w = win_w - 36 - 10 - sb_w - 16;
        let card_right = card_x + card_w;
        let (cx0, cx1) = (card_x + 10, card_right - 10);
        let cli_labels: Vec<&str> = CARDS
            .iter()
            .map(|sp| sp.path_label)
            .chain(["Default model", "Approval / Mode"])
            .collect();
        let cli_fx = cx0 + column(&cli_labels, &theme);
        let cli_fw = cx1 - cli_fx;
        let title_font = fltk::enums::Font::HelveticaBold;
        let title_width =
            |t: &str| (paint::measure_text(t, title_font, theme.size.max(13)) + 8).min(card_w / 3);

        let mut win = paint::dialog(win_w, win_h, "Connections", &theme);

        let mut header = Frame::new(
            18,
            18,
            win_w - 36,
            head_h,
            "Configure agent CLIs and OpenAI-compatible API endpoints, test connections, and load models.",
        );
        paint::hint(&mut header, &theme);

        let mut scroll = Scroll::new(18, scroll_y, win_w - 36, foot_y - 14 - scroll_y, None);
        paint::scroll(&mut scroll, &theme, true);

        #[derive(Clone)]
        enum Msg {
            TestCli(usize),
            TestApi(usize),
            TestAll,
            Browse(usize),
            ImportPlugins(usize),
            AddEndpoint,
            RemoveEndpoint(usize),
            EditApiPrompt(usize),
            DoneCli(usize, ProbeResult),
            DoneApi(usize, ProbeResult),
        }
        let (tx, rx) = modal::channel::<Msg>();

        let mut cli_cards: Vec<CliCardWidgets> = Vec::new();
        let mut api_cards: Vec<ApiCardWidgets> = Vec::new();
        let mut y = scroll_y + 5 + 8;

        // --- CLI Agent Cards ---
        for (idx, spec) in CARDS.iter().enumerate() {
            let card_h = 20 + 3 * (row + 8) + warn_h;
            card(card_x, y, card_w, card_h, &theme);
            let row_y = |n: i32| y + 10 + n * (row + 8);

            let title_w = title_width(spec.title);
            let mut title = Frame::new(cx0, row_y(0), title_w, row, spec.title);
            paint::heading(&mut title, &theme);

            let can_import = spec.id != "acp";
            let test_w = paint::button_width("Test", &theme, false, 78);
            let test_x = cx1 - test_w;
            let imp_w = paint::button_width("Import plugins…", &theme, false, 126);
            let imp_x = if can_import {
                test_x - 8 - imp_w
            } else {
                test_x
            };
            let status_x = cx0 + title_w + 8;
            let mut status = Frame::new(
                status_x,
                row_y(0),
                (imp_x - status_x - 8).max(60),
                row,
                None,
            );
            paint::caption(&mut status, &theme);

            if can_import {
                button(imp_x, row_y(0), imp_w, "Import plugins…", false, &theme)
                    .emit_to(&tx, Msg::ImportPlugins(idx));
            }
            button(test_x, row_y(0), test_w, "Test", false, &theme).emit_to(&tx, Msg::TestCli(idx));

            let browse_w = paint::button_width("Browse…", &theme, false, 78);
            let path = text_field(
                cli_fx,
                row_y(1),
                cli_fw - browse_w - 8,
                spec.path_label,
                work_cfg[spec.path_key].as_str().unwrap_or(""),
                &theme,
            );
            button(cx1 - browse_w, row_y(1), browse_w, "Browse…", false, &theme)
                .emit_to(&tx, Msg::Browse(idx));

            let args_lbl_w = column(&["Extra args"], &theme);
            let half_cli_w = (cli_fw - args_lbl_w - 8) / 2;
            let cached = cached_models(&work_cfg, spec.id);
            let saved_model = work_cfg[spec.model_key].as_str().unwrap_or("");
            let model = model_field(cli_fx, row_y(2), half_cli_w, &cached, saved_model, &theme);

            let args = spec.args_key.map(|k| {
                let ax = cli_fx + half_cli_w + 8 + args_lbl_w;
                let value = work_cfg[k].as_str().unwrap_or("");
                text_field(ax, row_y(2), cx1 - ax, "Extra args", value, &theme)
            });

            let mode = spec.mode_key.map(|k| {
                let cur = work_cfg[k].as_str().unwrap_or(spec.default_mode);
                let pos = spec.modes.iter().position(|(id, _)| *id == cur);
                mode_field(
                    cli_fx,
                    row_y(3) + (warn_h - row) / 2,
                    half_cli_w,
                    spec.modes.iter().map(|(_, label)| *label),
                    pos.unwrap_or(0),
                    &theme,
                )
            });

            let warn_x = if mode.is_some() {
                cli_fx + half_cli_w + 8
            } else {
                cx0
            };
            let mut warning = Frame::new(warn_x, row_y(3), cx1 - warn_x, warn_h, None);
            paint::hint(&mut warning, &theme);
            initial_status(
                &mut status,
                &mut warning,
                quick_warning(spec.id, &work_cfg),
                cached.len(),
                &theme,
            );

            cli_cards.push(CliCardWidgets {
                spec,
                status,
                warning,
                path,
                args,
                model,
                mode,
                discovered_models: cached,
            });
            y += card_h + 8;
        }

        // --- OpenAI-Compatible Endpoints Section ---
        y += 8;
        let add_ep_w = paint::button_width("+ Add endpoint…", &theme, false, 160);
        let mut api_hdr = Frame::new(
            cx0,
            y,
            card_w - add_ep_w - 28,
            row,
            "OpenAI-compatible endpoints",
        );
        paint::heading(&mut api_hdr, &theme);

        button(
            cx1 - add_ep_w,
            y,
            add_ep_w,
            "+ Add endpoint…",
            false,
            &theme,
        )
        .emit_to(&tx, Msg::AddEndpoint);
        y += row + 8;

        if work_endpoints.is_empty() {
            let text_h = 3 * (paint::hint_size(&theme) + 4);
            card(card_x, y, card_w, text_h + 20, &theme);
            let mut empty_lbl = Frame::new(
                cx0,
                y + 10,
                cx1 - cx0,
                text_h,
                "No OpenAI-compatible endpoints configured yet. Click \"+ Add endpoint…\" to connect OpenRouter, Hugging Face, OpenAI, Ollama, vLLM, or any OpenAI-compatible API.",
            );
            paint::hint(&mut empty_lbl, &theme);
            y += text_h + 28;
        } else {
            let mut tmp_cfg_for_warn = work_cfg.clone();
            backends::api::save_endpoints_to_cfg(&mut tmp_cfg_for_warn, &work_endpoints);

            let api_left_lbl_w = column(&["Name", "Default model", "Approval / Mode"], &theme);
            let api_right_lbl_w = column(&["Base URL", "API key", "Env var"], &theme);
            let api_fx = cx0 + api_left_lbl_w;
            let api_left_fw = (cx1 - api_fx - api_right_lbl_w - 8) / 2;
            let api_rx = api_fx + api_left_fw + 8 + api_right_lbl_w;
            let api_right_fw = cx1 - api_rx;

            for (idx, ep) in work_endpoints.iter().enumerate() {
                let card_h = 20 + 4 * (row + 8) + warn_h;
                card(card_x, y, card_w, card_h, &theme);
                let row_y = |n: i32| y + 10 + n * (row + 8);

                let title_w = title_width(&ep.name);
                let mut title = Frame::new(cx0, row_y(0), title_w, row, None);
                title.set_label(&escape_label(&ep.name));
                paint::heading(&mut title, &theme);

                let rem_w = paint::button_width("Remove", &theme, false, 86);
                let test_w = paint::button_width("Test", &theme, false, 78);
                let prompt_lbl = if ep.system_prompt.trim().is_empty() {
                    "Prompt…"
                } else {
                    "Prompt ●"
                };
                let prompt_w = paint::button_width("Prompt…", &theme, false, 84)
                    .max(paint::button_width("Prompt ●", &theme, false, 84));
                let rem_x = cx1 - rem_w;
                let test_x = rem_x - 8 - test_w;
                let prompt_x = test_x - 8 - prompt_w;

                let status_x = cx0 + title_w + 8;
                let mut status = Frame::new(
                    status_x,
                    row_y(0),
                    (prompt_x - status_x - 8).max(60),
                    row,
                    None,
                );
                paint::caption(&mut status, &theme);

                let mut prompt_btn =
                    button(prompt_x, row_y(0), prompt_w, prompt_lbl, false, &theme);
                prompt_btn
                    .set_tooltip("Edit default system prompt & workspace rules for this endpoint");
                prompt_btn.emit_to(&tx, Msg::EditApiPrompt(idx));
                button(test_x, row_y(0), test_w, "Test", false, &theme)
                    .emit_to(&tx, Msg::TestApi(idx));
                button(rem_x, row_y(0), rem_w, "Remove", false, &theme)
                    .emit_to(&tx, Msg::RemoveEndpoint(idx));

                let name_inp = text_field(api_fx, row_y(1), api_left_fw, "Name", &ep.name, &theme);
                let url_inp = text_field(
                    api_rx,
                    row_y(1),
                    api_right_fw,
                    "Base URL",
                    &ep.base_url,
                    &theme,
                );

                let cached = cached_models(&work_cfg, &ep.id);
                let model = model_field(api_fx, row_y(2), api_left_fw, &cached, &ep.model, &theme);

                let mut api_key = SecretInput::new(api_rx, row_y(2), api_right_fw, row, "API key");
                paint::input(&mut api_key, &theme);
                api_key.set_tooltip(
                    "Stored 0600 in secrets.json. Leave blank for local servers or to use Env var.",
                );
                api_key.set_value(work_keys.get(&ep.id).map(String::as_str).unwrap_or(""));

                let pos = API_MODES.iter().position(|(id, _)| *id == ep.mode.as_str());
                let mode = mode_field(
                    api_fx,
                    row_y(3),
                    api_left_fw,
                    API_MODES.iter().map(|(_, label)| *label),
                    pos.unwrap_or(0),
                    &theme,
                );

                let mut env_var = text_field(
                    api_rx,
                    row_y(3),
                    api_right_fw,
                    "Env var",
                    &ep.env_var,
                    &theme,
                );
                env_var.set_tooltip(
                    "Optional environment variable fallback (e.g. OPENROUTER_API_KEY)",
                );

                let mut warning = Frame::new(cx0, row_y(4), cx1 - cx0, warn_h, None);
                paint::hint(&mut warning, &theme);
                initial_status(
                    &mut status,
                    &mut warning,
                    quick_warning(&ep.id, &tmp_cfg_for_warn),
                    cached.len(),
                    &theme,
                );

                api_cards.push(ApiCardWidgets {
                    id: ep.id.clone(),
                    status,
                    warning,
                    name: name_inp,
                    base_url: url_inp,
                    api_key,
                    env_var,
                    model,
                    mode,
                    prompt_btn,
                    system_prompt: ep.system_prompt.clone(),
                    include_workspace_rules: ep.include_workspace_rules,
                    discovered_models: cached,
                });
                y += card_h + 8;
            }
        }
        // Small bottom spacer inside scroll area.
        let _spacer = Frame::new(card_x, y - 8, 10, 8, None);
        scroll.end();
        if scroll_y_restore > 0 {
            scroll.scroll_to(0, scroll_y_restore);
        }

        // --- Bottom Bar ---
        let db_lbl_w = column(&["New tabs use"], &theme);
        let db_w = (theme.size * 14).max(230);
        let mut backend_ids: Vec<String> = Vec::new();
        let mut default_backend = Choice::new(18 + db_lbl_w, foot_y, db_w, row, "New tabs use");
        for spec in CARDS {
            default_backend.add_choice(&crate::util::escape_menu_label(spec.title));
            backend_ids.push(spec.id.to_string());
        }
        for ep in &work_endpoints {
            default_backend.add_choice(&crate::util::escape_menu_label(&format!(
                "{} (API)",
                ep.name
            )));
            backend_ids.push(ep.id.clone());
        }
        let cur_backend = work_cfg["backend"].as_str().unwrap_or("claude");
        default_backend.set_value(
            backend_ids
                .iter()
                .position(|id| id == cur_backend)
                .unwrap_or(0) as i32,
        );
        paint::choice(&mut default_backend, &theme);

        let test_all_w = paint::button_width("Test all", &theme, false, 104);
        let test_all_x = 18 + db_lbl_w + db_w + 8;
        button(test_all_x, foot_y, test_all_w, "Test all", false, &theme)
            .emit_to(&tx, Msg::TestAll);

        let save_w = paint::button_width("Save", &theme, true, 96);
        let cancel_w = paint::button_width("Cancel", &theme, false, 92);
        let save_x = win_w - 18 - save_w;
        let mut save = button(save_x, foot_y, save_w, "Save", true, &theme);
        let mut cancel = button(
            save_x - 8 - cancel_w,
            foot_y,
            cancel_w,
            "Cancel",
            false,
            &theme,
        );

        win.end();
        win.handle(|w, ev| {
            if ev == fltk::enums::Event::KeyDown && app::event_key() == fltk::enums::Key::Escape {
                w.hide();
                return true;
            }
            false
        });

        let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
        let confirm = accepted.clone();
        save.set_callback(move |b| {
            confirm.set(true);
            b.window().unwrap().hide();
        });
        cancel.set_callback(|b| b.window().unwrap().hide());
        win.set_callback(|w| w.hide());

        // Helper to flush widget values into working state (for Test, Add/Remove rebuild, or Save).
        let flush_into = |target_cfg: &mut Value,
                          target_eps: &mut Vec<backends::api::ApiEndpoint>,
                          target_keys: &mut std::collections::HashMap<String, String>,
                          cli_cards: &[CliCardWidgets],
                          api_cards: &[ApiCardWidgets],
                          default_backend: &Choice,
                          backend_ids: &[String]| {
            if let Some(id) = backend_ids.get(default_backend.value() as usize) {
                target_cfg["backend"] = json!(id);
            }
            for card in cli_cards {
                target_cfg[card.spec.path_key] = json!(card.path.value().trim());
                if let (Some(k), Some(a)) = (card.spec.args_key, &card.args) {
                    target_cfg[k] = json!(a.value().trim());
                }
                let mv = card.model.normalized_value();
                target_cfg[card.spec.model_key] = json!(mv);
                if let (Some(k), Some(m)) = (card.spec.mode_key, &card.mode) {
                    if let Some((id, _)) = card.spec.modes.get(m.value() as usize) {
                        target_cfg[k] = json!(id);
                    }
                }
                if !card.discovered_models.is_empty() {
                    store_models(target_cfg, card.spec.id, &card.discovered_models);
                }
            }
            let mut next_eps = Vec::with_capacity(api_cards.len());
            for card in api_cards {
                let mv = card.model.normalized_value();
                let mode_id = API_MODES
                    .get(card.mode.value() as usize)
                    .map(|(id, _)| (*id).to_string())
                    .unwrap_or_else(|| "default".into());
                let name = card.name.value().trim().to_string();
                next_eps.push(backends::api::ApiEndpoint {
                    id: card.id.clone(),
                    name: if name.is_empty() {
                        card.id.clone()
                    } else {
                        name
                    },
                    base_url: card
                        .base_url
                        .value()
                        .trim()
                        .trim_end_matches('/')
                        .to_string(),
                    env_var: card
                        .env_var
                        .value()
                        .trim()
                        .trim_start_matches('$')
                        .to_string(),
                    model: mv,
                    mode: mode_id,
                    system_prompt: card.system_prompt.clone(),
                    include_workspace_rules: card.include_workspace_rules,
                });
                target_keys.insert(card.id.clone(), card.api_key.value().trim().to_string());
                if !card.discovered_models.is_empty() {
                    store_models(target_cfg, &card.id, &card.discovered_models);
                }
            }
            *target_eps = next_eps;
            backends::api::save_endpoints_to_cfg(target_cfg, target_eps);
        };

        let snapshot_for_probe =
            |base: &Value, cli_cards: &[CliCardWidgets], api_cards: &[ApiCardWidgets]| -> Value {
                let mut c = base.clone();
                let mut eps = Vec::new();
                let mut keys = std::collections::HashMap::new();
                flush_into(
                    &mut c,
                    &mut eps,
                    &mut keys,
                    cli_cards,
                    api_cards,
                    &default_backend,
                    &backend_ids,
                );
                for (id, k) in keys {
                    c[format!("__probe_key_{id}")] = json!(k);
                }
                c
            };

        let mut outcome: Option<Outcome> = None;
        win.show();
        while win.shown() {
            app::wait_for(0.05).ok();
            while let Some(msg) = rx.recv() {
                match msg {
                    Msg::Browse(idx) => {
                        let mut chooser =
                            dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseFile);
                        chooser
                            .set_title(&format!("Select {} executable", cli_cards[idx].spec.title));
                        chooser.show();
                        let p = chooser.filename();
                        if !p.as_os_str().is_empty() {
                            cli_cards[idx].path.set_value(&p.to_string_lossy());
                        }
                    }
                    Msg::ImportPlugins(idx) => {
                        if let Some(card) = cli_cards.get_mut(idx) {
                            if crate::plugins_ui::import_dialog(cfg, Some(card.spec.id)) {
                                imported = true;
                                say(&mut card.status, "● Plugins imported", theme.color("good"));
                                win.redraw();
                            }
                        }
                    }
                    Msg::AddEndpoint => {
                        flush_into(
                            &mut work_cfg,
                            &mut work_endpoints,
                            &mut work_keys,
                            &cli_cards,
                            &api_cards,
                            &default_backend,
                            &backend_ids,
                        );
                        if let Some((ep, key)) = add_endpoint_dialog(&work_endpoints, &theme) {
                            work_keys.insert(ep.id.clone(), key);
                            work_endpoints.push(ep);
                            backends::api::save_endpoints_to_cfg(&mut work_cfg, &work_endpoints);
                            outcome = Some(Outcome::Rebuild(scroll.yposition().max(0) + 180));
                            win.hide();
                        }
                    }
                    Msg::RemoveEndpoint(idx) => {
                        flush_into(
                            &mut work_cfg,
                            &mut work_endpoints,
                            &mut work_keys,
                            &cli_cards,
                            &api_cards,
                            &default_backend,
                            &backend_ids,
                        );
                        if idx < work_endpoints.len() {
                            let removed = work_endpoints.remove(idx);
                            work_keys.remove(&removed.id);
                            backends::api::save_endpoints_to_cfg(&mut work_cfg, &work_endpoints);
                            outcome = Some(Outcome::Rebuild(scroll.yposition().max(0)));
                            win.hide();
                        }
                    }
                    Msg::EditApiPrompt(idx) => {
                        if let Some(card) = api_cards.get_mut(idx) {
                            let ep_name = card.name.value().trim().to_string();
                            let title = format!(
                                "Default System Prompt — {}",
                                if ep_name.is_empty() {
                                    card.id.as_str()
                                } else {
                                    ep_name.as_str()
                                }
                            );
                            let cwd_preview = expand(
                                work_cfg["cwd"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("~"),
                            );
                            let tools_enabled = API_MODES
                                .get(card.mode.value() as usize)
                                .map(|(id, _)| *id != "chat")
                                .unwrap_or(true);
                            let trusted =
                                crate::plugins::is_project_trusted(&work_cfg, &cwd_preview);
                            let res = crate::inspector::system_prompt_dialog(
                                &title,
                                "Applied automatically to sessions using this OpenAI-compatible endpoint.",
                                &card.system_prompt,
                                true,
                                card.include_workspace_rules,
                                None,
                                move |prompt, inc_rules| {
                                    let mut parts: Vec<String> = Vec::new();
                                    if inc_rules {
                                        let rules = backends::api::load_workspace_rules(
                                            &cwd_preview,
                                            trusted,
                                        );
                                        if !rules.trim().is_empty() {
                                            parts.push(rules);
                                        }
                                    }
                                    if !prompt.trim().is_empty() {
                                        parts.push(prompt.trim().to_string());
                                    }
                                    backends::api::compose_api_system_prompt(
                                        &cwd_preview,
                                        &parts.join("\n\n"),
                                        tools_enabled,
                                    )
                                },
                                &theme,
                            );
                            if let Some(r) = res {
                                card.system_prompt = r.prompt;
                                card.include_workspace_rules = r.include_workspace_rules;
                                card.prompt_btn.set_label(
                                    if card.system_prompt.trim().is_empty() {
                                        "Prompt…"
                                    } else {
                                        "Prompt ●"
                                    },
                                );
                                win.redraw();
                            }
                        }
                    }
                    Msg::TestCli(idx) => {
                        let c = snapshot_for_probe(&work_cfg, &cli_cards, &api_cards);
                        let id = cli_cards[idx].spec.id;
                        say(
                            &mut cli_cards[idx].status,
                            "… Testing connection",
                            theme.color("dim"),
                        );
                        say(&mut cli_cards[idx].warning, "", theme.color("bad"));
                        win.redraw();
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let res = probe(id, &c);
                            tx.send(Msg::DoneCli(idx, res));
                        });
                    }
                    Msg::TestApi(idx) => {
                        let c = snapshot_for_probe(&work_cfg, &cli_cards, &api_cards);
                        let id = api_cards[idx].id.clone();
                        say(
                            &mut api_cards[idx].status,
                            "… Testing connection",
                            theme.color("dim"),
                        );
                        say(&mut api_cards[idx].warning, "", theme.color("bad"));
                        win.redraw();
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let res = probe(&id, &c);
                            tx.send(Msg::DoneApi(idx, res));
                        });
                    }
                    Msg::TestAll => {
                        let c = snapshot_for_probe(&work_cfg, &cli_cards, &api_cards);
                        for (idx, card) in cli_cards.iter_mut().enumerate() {
                            say(&mut card.status, "… Testing connection", theme.color("dim"));
                            say(&mut card.warning, "", theme.color("bad"));
                            let id = card.spec.id;
                            let c2 = c.clone();
                            let tx = tx.clone();
                            std::thread::spawn(move || {
                                let res = probe(id, &c2);
                                tx.send(Msg::DoneCli(idx, res));
                            });
                        }
                        for (idx, card) in api_cards.iter_mut().enumerate() {
                            say(&mut card.status, "… Testing connection", theme.color("dim"));
                            say(&mut card.warning, "", theme.color("bad"));
                            let id = card.id.clone();
                            let c2 = c.clone();
                            let tx = tx.clone();
                            std::thread::spawn(move || {
                                let res = probe(&id, &c2);
                                tx.send(Msg::DoneApi(idx, res));
                            });
                        }
                        win.redraw();
                    }
                    Msg::DoneCli(idx, res) => {
                        if let Some(card) = cli_cards.get_mut(idx) {
                            apply_probe_to_widgets(
                                &mut card.status,
                                &mut card.warning,
                                &mut card.model,
                                &mut card.discovered_models,
                                res,
                                &theme,
                            );
                            win.redraw();
                        }
                    }
                    Msg::DoneApi(idx, res) => {
                        if let Some(card) = api_cards.get_mut(idx) {
                            apply_probe_to_widgets(
                                &mut card.status,
                                &mut card.warning,
                                &mut card.model,
                                &mut card.discovered_models,
                                res,
                                &theme,
                            );
                            win.redraw();
                        }
                    }
                }
            }
        }

        let final_outcome = outcome.unwrap_or_else(|| {
            if accepted.get() {
                flush_into(
                    &mut work_cfg,
                    &mut work_endpoints,
                    &mut work_keys,
                    &cli_cards,
                    &api_cards,
                    &default_backend,
                    &backend_ids,
                );
                Outcome::Save
            } else {
                Outcome::Cancel
            }
        });
        app::delete_widget(win);

        match final_outcome {
            Outcome::Rebuild(sy) => {
                scroll_y_restore = sy;
                continue;
            }
            Outcome::Save => {
                *cfg = work_cfg;
                let config_dir = crate::config_dir();
                // Save current endpoint keys (0600 secrets.json) and clear removed endpoints.
                for ep in &work_endpoints {
                    let key = work_keys.get(&ep.id).map(String::as_str).unwrap_or("");
                    let _ = backends::api::save_api_key(&config_dir, &ep.id, key);
                }
                for old_id in &initial_endpoint_ids {
                    if !work_endpoints.iter().any(|e| &e.id == old_id) {
                        let _ = backends::api::save_api_key(&config_dir, old_id, "");
                        if let Some(cm) = cfg["cached_models"].as_object_mut() {
                            cm.remove(old_id);
                        }
                    }
                }
                return true;
            }
            Outcome::Cancel => return imported,
        }
    }
}

fn apply_probe_to_widgets(
    status: &mut Frame,
    warning: &mut Frame,
    model: &mut crate::model_picker::ModelField,
    discovered: &mut Vec<String>,
    res: ProbeResult,
    theme: &Theme,
) {
    if res.ok {
        say(status, &format!("● {}", res.status), theme.color("good"));
        say(warning, "", theme.color("bad"));
        if !res.models.is_empty() {
            model.set_models(res.models.clone());
            *discovered = res.models;
        }
    } else {
        say(status, &format!("✕ {}", res.status), theme.color("bad"));
        say(
            warning,
            &res.warning.unwrap_or_default(),
            theme.color("bad"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_warns_when_pointed_at_agy() {
        let cfg = json!({"gemini_path": "/home/user/.local/bin/agy"});
        let warn = quick_warning("gemini", &cfg).unwrap();
        assert!(warn.contains("Antigravity"));
        let res = probe("gemini", &cfg);
        assert!(!res.ok);
        assert!(res.status.contains("agy"));
    }

    #[test]
    fn api_backends_warn_when_unconfigured() {
        let cfg = json!({});
        let warn = quick_warning("api", &cfg).unwrap();
        assert!(warn.contains("base URL"));

        let res = probe("openrouter", &json!({"__probe_key_openrouter": ""}));
        // Only fails when OPENROUTER_API_KEY is not set in the test environment.
        if std::env::var("OPENROUTER_API_KEY")
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            assert!(!res.ok);
            assert_eq!(res.status, "No API key");
        }
    }
}
