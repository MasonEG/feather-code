//! Connection discovery, live connection testing, model auto-loading, and the Connection Manager UI.
use crate::util::expand;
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
    enums::{Align, FrameType},
    frame::Frame,
    group::Scroll,
    input::{Input, SecretInput},
    menu::Choice,
    prelude::*,
    window::Window,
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

fn style_input_field(inp: &mut Input, theme: &Theme) {
    inp.set_label_size(12);
    inp.set_label_color(theme.color("text"));
    inp.set_text_size(12);
    inp.set_color(theme.color("field"));
    inp.set_text_color(theme.color("field_fg"));
    inp.set_cursor_color(theme.color("cursor"));
    inp.set_frame(FrameType::ThinDownBox);
}

fn style_secret_field(inp: &mut SecretInput, theme: &Theme) {
    inp.set_label_size(12);
    inp.set_label_color(theme.color("text"));
    inp.set_text_size(12);
    inp.set_color(theme.color("field"));
    inp.set_text_color(theme.color("field_fg"));
    inp.set_cursor_color(theme.color("cursor"));
    inp.set_frame(FrameType::ThinDownBox);
}

/// Modal to add a new OpenAI-compatible API endpoint (with optional quick-fill presets).
fn add_endpoint_dialog(
    existing: &[backends::api::ApiEndpoint],
    theme: &Theme,
) -> Option<(backends::api::ApiEndpoint, String)> {
    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let mut win = Window::new(0, 0, 560, 274, "Add OpenAI-compatible endpoint").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    #[derive(Clone)]
    enum AddMsg {
        PresetChanged,
        Confirm,
        Cancel,
    }
    let (tx, rx) = modal::channel::<AddMsg>();

    let lbl_sz = (theme.size - 1).max(11);
    let add_col = ["Preset", "Name", "Base URL", "API key", "Env var fallback"]
        .iter()
        .map(|l| paint::label_width(l, lbl_sz))
        .max()
        .unwrap_or(130)
        + 18;
    let add_fw = 560 - add_col - 20;

    let mut preset = Choice::new(add_col, 16, add_fw, 28, "Preset");
    for p in backends::api::API_PRESETS {
        preset.add_choice(p.label);
    }
    preset.set_value(0);
    paint::choice(&mut preset, theme);
    preset.emit_to(&tx, AddMsg::PresetChanged);

    let mut name = Input::new(add_col, 54, add_fw, 28, "Name");
    style_input_field(&mut name, theme);
    name.set_tooltip("Display name shown in the backend picker (e.g. OpenRouter, Local Ollama)");

    let mut base_url = Input::new(add_col, 92, add_fw, 28, "Base URL");
    style_input_field(&mut base_url, theme);
    base_url.set_tooltip("OpenAI-compatible /v1 base URL (e.g. https://openrouter.ai/api/v1)");

    let mut api_key = SecretInput::new(add_col, 130, add_fw, 28, "API key");
    style_secret_field(&mut api_key, theme);
    api_key.set_tooltip(
        "Stored 0600 in secrets.json. Leave blank for local servers or to use the env var below.",
    );

    let mut env_var = Input::new(add_col, 168, add_fw, 28, "Env var fallback");
    style_input_field(&mut env_var, theme);
    env_var.set_value("OPENAI_API_KEY");
    env_var.set_tooltip("Optional environment variable read when API key is blank");

    let mut err_lbl = Frame::new(16, 204, 528, 20, None);
    err_lbl.set_align(Align::Left | Align::Inside | Align::Clip);
    err_lbl.set_label_size((theme.size - 2).max(10));
    err_lbl.set_label_color(theme.color("bad"));

    let add_w = paint::button_width("Add", theme, true, 96);
    let cancel_w = paint::button_width("Cancel", theme, false, 92);
    let mut add = Button::new(540 - add_w, 232, add_w, 28, "Add");
    let mut cancel = Button::new(540 - add_w - 8 - cancel_w, 232, cancel_w, 28, "Cancel");
    paint::button(&mut cancel, theme, false);
    paint::button(&mut add, theme, true);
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
                            err_lbl.set_label(&e.replace('@', "@@"));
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
        let win_w = 860;
        let win_h = 600;
        let sb_w = paint::scrollbar_size(&theme);
        let card_x = 22;
        let card_w = win_w - 28 - sb_w - 18;
        let card_right = card_x + card_w;
        let lbl_sz = (theme.size - 1).max(11);
        let cli_lbl_w = CARDS
            .iter()
            .map(|sp| paint::label_width(sp.path_label, lbl_sz))
            .chain([
                paint::label_width("Default model", lbl_sz),
                paint::label_width("Approval / Mode", lbl_sz),
            ])
            .max()
            .unwrap_or(180);
        let cli_fx = card_x + 12 + cli_lbl_w;
        let cli_fw = card_right - 12 - cli_fx;

        fltk::group::Group::set_current(None::<&fltk::group::Group>);
        let mut win = Window::new(0, 0, win_w, win_h, "Connections").center_screen();
        win.make_modal(true);
        win.set_color(theme.color("panel"));

        let mut header = Frame::new(
            14,
            10,
            win_w - 28,
            22,
            "Configure agent CLIs and OpenAI-compatible API endpoints, test connections, and load models.",
        );
        header.set_align(Align::Left | Align::Inside | Align::Clip);
        header.set_label_size((theme.size - 1).max(11));
        header.set_label_color(theme.color("dim"));

        let mut scroll = Scroll::new(14, 38, win_w - 28, win_h - 98, None);
        scroll.set_frame(FrameType::ThinDownBox);
        scroll.set_color(theme.color("bg"));
        scroll.set_scrollbar_size(sb_w);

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
        let mut y = 46;

        // --- CLI Agent Cards ---
        for (idx, spec) in CARDS.iter().enumerate() {
            let card_h = if spec.mode_key.is_some() { 134 } else { 104 };
            let mut bg = Frame::new(card_x, y, card_w, card_h, None);
            bg.set_frame(FrameType::ThinUpBox);
            bg.set_color(theme.color("panel"));

            let title_w =
                paint::measure_text(spec.title, fltk::enums::Font::HelveticaBold, 14) + 12;
            let mut title = Frame::new(card_x + 10, y + 6, title_w.min(card_w / 2), 22, spec.title);
            title.set_align(Align::Left | Align::Inside | Align::Clip);
            title.set_label_font(fltk::enums::Font::HelveticaBold);
            title.set_label_size(14);
            title.set_label_color(theme.color("heading"));

            let can_import = spec.id != "acp";
            let test_w = paint::button_width("Test", &theme, false, 78);
            let test_x = card_right - 10 - test_w;
            let imp_w = if can_import {
                paint::button_width("Import plugins…", &theme, false, 126)
            } else {
                0
            };
            let imp_x = if can_import {
                test_x - 6 - imp_w
            } else {
                test_x
            };
            let status_x = card_x + 10 + title_w.min(card_w / 2) + 6;
            let status_w = (imp_x - status_x - 6).max(60);
            let initial_warn = quick_warning(spec.id, &work_cfg);
            let mut status = Frame::new(status_x, y + 6, status_w, 22, None);
            status.set_align(Align::Left | Align::Inside | Align::Clip);
            status.set_label_size((theme.size - 1).max(11));
            if initial_warn.is_some() {
                status.set_label("▲ Not ready");
                status.set_label_color(theme.color("bad"));
            } else {
                let cached = cached_models(&work_cfg, spec.id);
                if cached.is_empty() {
                    status.set_label("○ Untested");
                } else {
                    status.set_label(&format!("○ {} cached models", cached.len()));
                }
                status.set_label_color(theme.color("dim"));
            }

            if can_import {
                let mut import_btn = Button::new(imp_x, y + 5, imp_w, 24, "Import plugins…");
                paint::button(&mut import_btn, &theme, false);
                import_btn.emit_to(&tx, Msg::ImportPlugins(idx));
            }

            let mut test_btn = Button::new(test_x, y + 5, test_w, 24, "Test");
            paint::button(&mut test_btn, &theme, false);
            test_btn.emit_to(&tx, Msg::TestCli(idx));

            let browse_w = paint::button_width("Browse…", &theme, false, 78);
            let mut path = Input::new(
                cli_fx,
                y + 34,
                (cli_fw - browse_w - 6).max(160),
                26,
                spec.path_label,
            );
            style_input_field(&mut path, &theme);
            path.set_value(work_cfg[spec.path_key].as_str().unwrap_or(""));

            let mut browse =
                Button::new(card_right - 12 - browse_w, y + 34, browse_w, 26, "Browse…");
            paint::button(&mut browse, &theme, false);
            browse.emit_to(&tx, Msg::Browse(idx));

            let args_lbl_w = paint::label_width("Extra args", lbl_sz);
            let half_cli_w = ((cli_fw - args_lbl_w - 16) / 2).max(150);
            let mut model = crate::model_picker::ModelField::new(
                cli_fx,
                y + 66,
                half_cli_w,
                26,
                Some("Default model"),
            );
            model.apply_dialog_theme(&theme);
            model.set_tooltip("Default model (click ▾ or press ↓ to search)");
            let cached = cached_models(&work_cfg, spec.id);
            model.set_models(cached.clone());
            let saved_model = work_cfg[spec.model_key].as_str().unwrap_or("");
            model.set_value(saved_model);

            let args = spec.args_key.map(|k| {
                let ax = cli_fx + half_cli_w + 10 + args_lbl_w;
                let mut a = Input::new(
                    ax,
                    y + 66,
                    (card_right - 12 - ax).max(120),
                    26,
                    "Extra args",
                );
                style_input_field(&mut a, &theme);
                a.set_value(work_cfg[k].as_str().unwrap_or(""));
                a
            });

            let mode = spec.mode_key.map(|k| {
                let mut c = Choice::new(cli_fx, y + 98, half_cli_w, 26, "Approval / Mode");
                for (_, label) in spec.modes {
                    c.add_choice(label);
                }
                let cur = work_cfg[k].as_str().unwrap_or(spec.default_mode);
                let pos = spec
                    .modes
                    .iter()
                    .position(|(id, _)| *id == cur)
                    .unwrap_or(0);
                c.set_value(pos as i32);
                paint::choice(&mut c, &theme);
                c
            });

            let warn_x = if mode.is_some() {
                cli_fx + half_cli_w + 12
            } else {
                card_x + 12
            };
            let warn_y = if mode.is_some() { y + 98 } else { y + 96 };
            let warn_w = (card_right - 12 - warn_x).max(120);
            let mut warning = Frame::new(warn_x, warn_y, warn_w, 22, None);
            warning.set_align(Align::Left | Align::Inside | Align::Clip);
            warning.set_label_size((theme.size - 2).max(10));
            warning.set_label_color(theme.color("bad"));
            if let Some(w) = initial_warn {
                warning.set_label(&w.replace('@', "@@"));
            }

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
            y += card_h + 10;
        }

        // --- OpenAI-Compatible Endpoints Section ---
        y += 4;
        let add_ep_w = paint::button_width("+ Add endpoint…", &theme, true, 160);
        let mut api_hdr = Frame::new(
            card_x,
            y,
            card_w - add_ep_w - 12,
            26,
            "OpenAI-compatible endpoints",
        );
        api_hdr.set_align(Align::Left | Align::Inside);
        api_hdr.set_label_font(fltk::enums::Font::HelveticaBold);
        api_hdr.set_label_size(14);
        api_hdr.set_label_color(theme.color("heading"));

        let mut add_ep_btn = Button::new(card_right - add_ep_w, y, add_ep_w, 26, "+ Add endpoint…");
        paint::button(&mut add_ep_btn, &theme, true);
        add_ep_btn.emit_to(&tx, Msg::AddEndpoint);
        y += 34;

        if work_endpoints.is_empty() {
            let mut empty_bg = Frame::new(card_x, y, card_w, 48, None);
            empty_bg.set_frame(FrameType::ThinUpBox);
            empty_bg.set_color(theme.color("panel"));
            let mut empty_lbl = Frame::new(
                card_x + 12,
                y + 6,
                card_w - 24,
                36,
                "No OpenAI-compatible endpoints configured yet. Click \"+ Add endpoint…\" to connect OpenRouter, Hugging Face, OpenAI, Ollama, vLLM, or any OpenAI-compatible API.",
            );
            empty_lbl.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);
            empty_lbl.set_label_size((theme.size - 1).max(11));
            empty_lbl.set_label_color(theme.color("dim"));
            y += 58;
        } else {
            let mut tmp_cfg_for_warn = work_cfg.clone();
            backends::api::save_endpoints_to_cfg(&mut tmp_cfg_for_warn, &work_endpoints);

            let api_left_lbl_w = ["Name", "Default model", "Approval / Mode"]
                .iter()
                .map(|l| paint::label_width(l, lbl_sz))
                .max()
                .unwrap_or(120);
            let api_right_lbl_w = ["Base URL", "API key", "Env var"]
                .iter()
                .map(|l| paint::label_width(l, lbl_sz))
                .max()
                .unwrap_or(82);
            let api_fx = card_x + 12 + api_left_lbl_w;
            let api_left_fw = ((card_right - 12 - api_fx - api_right_lbl_w - 14) / 2).max(180);
            let api_rx = api_fx + api_left_fw + 14 + api_right_lbl_w;
            let api_right_fw = (card_right - 12 - api_rx).max(180);

            for (idx, ep) in work_endpoints.iter().enumerate() {
                let card_h = 154;
                let mut bg = Frame::new(card_x, y, card_w, card_h, None);
                bg.set_frame(FrameType::ThinUpBox);
                bg.set_color(theme.color("panel"));

                let mut title = Frame::new(card_x + 10, y + 6, 224, 22, None);
                title.set_label(&ep.name.replace('@', "@@"));
                title.set_align(Align::Left | Align::Inside | Align::Clip);
                title.set_label_font(fltk::enums::Font::HelveticaBold);
                title.set_label_size(14);
                title.set_label_color(theme.color("heading"));

                let rem_w = paint::button_width("Remove", &theme, false, 86);
                let test_w = paint::button_width("Test", &theme, false, 78);
                let prompt_lbl = if ep.system_prompt.trim().is_empty() {
                    "Prompt…"
                } else {
                    "Prompt ●"
                };
                let prompt_w = paint::button_width(prompt_lbl, &theme, false, 84);
                let rem_x = card_right - 10 - rem_w;
                let test_x = rem_x - 6 - test_w;
                let prompt_x = test_x - 6 - prompt_w;

                let initial_warn = quick_warning(&ep.id, &tmp_cfg_for_warn);
                let mut status = Frame::new(
                    card_x + 240,
                    y + 6,
                    (prompt_x - (card_x + 246)).max(60),
                    22,
                    None,
                );
                status.set_align(Align::Left | Align::Inside | Align::Clip);
                status.set_label_size((theme.size - 1).max(11));
                if initial_warn.is_some() {
                    status.set_label("▲ Not ready");
                    status.set_label_color(theme.color("bad"));
                } else {
                    let cached = cached_models(&work_cfg, &ep.id);
                    if cached.is_empty() {
                        status.set_label("○ Untested");
                    } else {
                        status.set_label(&format!("○ {} cached models", cached.len()));
                    }
                    status.set_label_color(theme.color("dim"));
                }

                let mut prompt_btn = Button::new(prompt_x, y + 5, prompt_w, 24, prompt_lbl);
                paint::button(&mut prompt_btn, &theme, false);
                prompt_btn
                    .set_tooltip("Edit default system prompt & workspace rules for this endpoint");
                prompt_btn.emit_to(&tx, Msg::EditApiPrompt(idx));

                let mut test_btn = Button::new(test_x, y + 5, test_w, 24, "Test");
                paint::button(&mut test_btn, &theme, false);
                test_btn.emit_to(&tx, Msg::TestApi(idx));

                let mut remove_btn = Button::new(rem_x, y + 5, rem_w, 24, "Remove");
                paint::button(&mut remove_btn, &theme, false);
                remove_btn.emit_to(&tx, Msg::RemoveEndpoint(idx));

                let mut name_inp = Input::new(api_fx, y + 34, api_left_fw, 26, "Name");
                style_input_field(&mut name_inp, &theme);
                name_inp.set_value(&ep.name);

                let mut url_inp = Input::new(api_rx, y + 34, api_right_fw, 26, "Base URL");
                style_input_field(&mut url_inp, &theme);
                url_inp.set_value(&ep.base_url);

                let mut model = crate::model_picker::ModelField::new(
                    api_fx,
                    y + 66,
                    api_left_fw,
                    26,
                    Some("Default model"),
                );
                model.apply_dialog_theme(&theme);
                model.set_tooltip("Default model (click ▾ or press ↓ to search)");
                let cached = cached_models(&work_cfg, &ep.id);
                model.set_models(cached.clone());
                model.set_value(&ep.model);

                let mut api_key = SecretInput::new(api_rx, y + 66, api_right_fw, 26, "API key");
                style_secret_field(&mut api_key, &theme);
                api_key.set_tooltip(
                    "Stored 0600 in secrets.json. Leave blank for local servers or to use Env var.",
                );
                api_key.set_value(work_keys.get(&ep.id).map(String::as_str).unwrap_or(""));

                let mut mode = Choice::new(api_fx, y + 98, api_left_fw, 26, "Approval / Mode");
                for (_, label) in API_MODES {
                    mode.add_choice(label);
                }
                let pos = API_MODES
                    .iter()
                    .position(|(id, _)| *id == ep.mode.as_str())
                    .unwrap_or(0);
                mode.set_value(pos as i32);
                paint::choice(&mut mode, &theme);

                let mut env_var = Input::new(api_rx, y + 98, api_right_fw, 26, "Env var");
                style_input_field(&mut env_var, &theme);
                env_var.set_tooltip(
                    "Optional environment variable fallback (e.g. OPENROUTER_API_KEY)",
                );
                env_var.set_value(&ep.env_var);

                let mut warning = Frame::new(card_x + 10, y + 128, card_w - 20, 20, None);
                warning.set_align(Align::Left | Align::Inside | Align::Clip);
                warning.set_label_size((theme.size - 2).max(10));
                warning.set_label_color(theme.color("bad"));
                if let Some(w) = initial_warn {
                    warning.set_label(&w.replace('@', "@@"));
                }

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
                y += card_h + 10;
            }
        }
        // Small bottom spacer inside scroll area.
        let _spacer = Frame::new(card_x, y, 10, 8, None);
        scroll.end();
        if scroll_y_restore > 0 {
            scroll.scroll_to(0, scroll_y_restore);
        }

        // --- Bottom Bar ---
        let foot_y = win_h - 46;
        let db_lbl_w = paint::label_width("New tabs use", lbl_sz);
        let mut backend_ids: Vec<String> = Vec::new();
        let mut default_backend = Choice::new(14 + db_lbl_w, foot_y, 230, 30, "New tabs use");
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
        let mut test_all = Button::new(14 + db_lbl_w + 242, foot_y, test_all_w, 30, "Test all");
        paint::button(&mut test_all, &theme, false);
        test_all.emit_to(&tx, Msg::TestAll);

        let save_w = paint::button_width("Save", &theme, true, 96);
        let cancel_w = paint::button_width("Cancel", &theme, false, 92);
        let mut save = Button::new(win_w - 14 - save_w, foot_y, save_w, 30, "Save");
        let mut cancel = Button::new(
            win_w - 14 - save_w - 8 - cancel_w,
            foot_y,
            cancel_w,
            30,
            "Cancel",
        );
        paint::button(&mut cancel, &theme, false);
        paint::button(&mut save, &theme, true);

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
                                card.status.set_label("● Plugins imported");
                                card.status.set_label_color(theme.color("good"));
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
                        cli_cards[idx].status.set_label("… Testing connection");
                        cli_cards[idx].status.set_label_color(theme.color("dim"));
                        cli_cards[idx].warning.set_label("");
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
                        api_cards[idx].status.set_label("… Testing connection");
                        api_cards[idx].status.set_label_color(theme.color("dim"));
                        api_cards[idx].warning.set_label("");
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
                            card.status.set_label("… Testing connection");
                            card.status.set_label_color(theme.color("dim"));
                            card.warning.set_label("");
                            let id = card.spec.id;
                            let c2 = c.clone();
                            let tx = tx.clone();
                            std::thread::spawn(move || {
                                let res = probe(id, &c2);
                                tx.send(Msg::DoneCli(idx, res));
                            });
                        }
                        for (idx, card) in api_cards.iter_mut().enumerate() {
                            card.status.set_label("… Testing connection");
                            card.status.set_label_color(theme.color("dim"));
                            card.warning.set_label("");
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
        status.set_label(&format!("● {}", res.status).replace('@', "@@"));
        status.set_label_color(theme.color("good"));
        warning.set_label("");
        if !res.models.is_empty() {
            model.set_models(res.models.clone());
            *discovered = res.models;
        }
    } else {
        status.set_label(&format!("✕ {}", res.status).replace('@', "@@"));
        status.set_label_color(theme.color("bad"));
        warning.set_label(&res.warning.unwrap_or_default().replace('@', "@@"));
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
