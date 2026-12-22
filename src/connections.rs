//! Connection discovery, live connection testing, model auto-loading, and the Connection Manager UI.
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
    input::Input,
    menu::Choice,
    misc::InputChoice,
    prelude::*,
    window::Window,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub backend: String,
    pub ok: bool,
    pub program: String,
    pub version: String,
    pub status: String,
    pub warning: Option<String>,
    pub models: Vec<String>,
}

fn expand(path: &str) -> String {
    let p = path.trim();
    if p == "~" {
        backends::home().to_string_lossy().into_owned()
    } else if let Some(rest) = p.strip_prefix("~/") {
        backends::home().join(rest).to_string_lossy().into_owned()
    } else {
        p.to_owned()
    }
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
            let explicit = expand(cfg["claude_path"].as_str().unwrap_or(""));
            if backends::claude::locate(&explicit).is_none() {
                Some("Claude CLI not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "codex" => {
            let explicit = expand(cfg["codex_path"].as_str().unwrap_or(""));
            if backends::codex::locate(&explicit).is_none() {
                Some("Codex CLI not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "antigravity" => {
            let explicit = expand(cfg["agy_path"].as_str().unwrap_or(""));
            if explicit.is_empty() && backends::acp::locate_agy("").is_none() {
                Some("Antigravity CLI (agy) not found — configure in Agent → Connections…".into())
            } else {
                None
            }
        }
        "gemini" => {
            let explicit = expand(cfg["gemini_path"].as_str().unwrap_or(""));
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
        _ => None,
    }
}

/// Runs a short command with a timeout and returns `(success, stdout, stderr)`.
fn run_timeout(prog: &str, args: &[&str], timeout: Duration) -> Result<(bool, String, String), String> {
    let mut child = Command::new(prog)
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
    let prog_display = argv.join(" ");
    let mut cmd = Command::new(&argv[0]);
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
                program: prog_display,
                version: String::new(),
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
            program: prog_display,
            version: String::new(),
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
    let stderr_text = err_rx.recv_timeout(Duration::from_millis(200)).unwrap_or_default();

    let not_logged_in = stderr_text.to_lowercase().contains("not logged in")
        || rpc_error
            .as_deref()
            .is_some_and(|e| e.to_lowercase().contains("login") || e.to_lowercase().contains("auth"));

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
            program: prog_display,
            version,
            status,
            warning: None,
            models,
        }
    } else if not_logged_in {
        ProbeResult {
            backend: backend.into(),
            ok: false,
            program: prog_display,
            version,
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
            program: prog_display,
            version,
            status: "Connection failed".into(),
            warning: Some(detail),
            models: vec![],
        }
    }
}

/// Tests one backend connection and auto-discovers available models when possible.
pub fn probe(backend: &str, cfg: &Value) -> ProbeResult {
    let cwd = expand(cfg["cwd"].as_str().filter(|s| !s.is_empty()).unwrap_or("~"));
    match backend {
        "claude" => {
            let explicit = expand(cfg["claude_path"].as_str().unwrap_or(""));
            let Some(prog) = backends::claude::locate(&explicit) else {
                return ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    program: explicit,
                    version: String::new(),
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
                        program: prog,
                        version: ver.clone(),
                        status: format!("Connected · {ver}"),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "claude".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
                    status: "Failed".into(),
                    warning: Some(e),
                    models: vec![],
                },
            }
        }
        "codex" => {
            let explicit = expand(cfg["codex_path"].as_str().unwrap_or(""));
            let Some(prog) = backends::codex::locate(&explicit) else {
                return ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    program: explicit,
                    version: String::new(),
                    status: "Not found".into(),
                    warning: Some("Install Codex CLI (npm i -g @openai/codex) or set its path.".into()),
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
                        program: prog,
                        version: ver.clone(),
                        status: format!("Connected · {ver}{note}"),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "codex".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
                    status: "Failed".into(),
                    warning: Some(e),
                    models: vec![],
                },
            }
        }
        "antigravity" => {
            let explicit = expand(cfg["agy_path"].as_str().unwrap_or(""));
            let argv: Vec<String> = if explicit.is_empty() || explicit == "agy" {
                let Some(prog) = backends::acp::locate_agy("") else {
                    return ProbeResult {
                        backend: "antigravity".into(),
                        ok: false,
                        program: explicit,
                        version: String::new(),
                        status: "Not found".into(),
                        warning: Some("Antigravity CLI (agy) not found in PATH or ~/.local/bin/agy.".into()),
                        models: vec![],
                    };
                };
                vec![prog, "acp".into()]
            } else {
                let mut parts: Vec<String> = explicit.split_whitespace().map(String::from).collect();
                if !parts.iter().any(|a| a == "acp") {
                    parts.push("acp".into());
                }
                parts
            };
            probe_acp("antigravity", &argv, &cwd)
        }
        "gemini" => {
            let explicit = expand(cfg["gemini_path"].as_str().unwrap_or(""));
            if !explicit.is_empty() && looks_like_agy(&explicit) {
                return ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    program: explicit,
                    version: String::new(),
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
                    program: explicit,
                    version: String::new(),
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
                            program: prog,
                            version: String::new(),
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
                        program: prog,
                        version: ver.clone(),
                        status: format!("Connected · {ver} · {} models", models.len()),
                        warning: None,
                        models,
                    }
                }
                Ok((false, _, err)) => ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
                    status: "Failed".into(),
                    warning: Some(err.lines().next().unwrap_or("Non-zero exit").into()),
                    models: vec![],
                },
                Err(e) => ProbeResult {
                    backend: "gemini".into(),
                    ok: false,
                    program: prog,
                    version: String::new(),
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
                        program: String::new(),
                        version: String::new(),
                        status: "Not configured".into(),
                        warning: Some("Set an ACP command (e.g. 'openclaw acp') or install OpenClaw.".into()),
                        models: vec![],
                    };
                };
                vec![prog, "acp".into()]
            } else {
                cmd.split_whitespace().map(String::from).collect()
            };
            probe_acp("acp", &argv, &cwd)
        }
        other => ProbeResult {
            backend: other.into(),
            ok: false,
            program: String::new(),
            version: String::new(),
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

struct CardWidgets {
    spec: &'static CardSpec,
    status: Frame,
    warning: Frame,
    path: Input,
    args: Option<Input>,
    model: InputChoice,
    mode: Option<Choice>,
    discovered_models: Vec<String>,
}

/// Interactive Connection Manager dialog: configure paths, default models/modes, and test connections live.
pub fn dialog(cfg: &mut Value) -> bool {
    let theme = Theme::from_config(cfg);
    let mut win = Window::new(0, 0, 780, 580, "Connections").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let mut header = Frame::new(
        14,
        10,
        752,
        22,
        "Configure agent CLIs, test connections, and auto-load available models.",
    );
    header.set_align(Align::Left | Align::Inside);
    header.set_label_size(13);
    header.set_label_color(theme.color("dim"));

    let mut scroll = Scroll::new(14, 38, 752, 482, None);
    scroll.set_frame(FrameType::ThinDownBox);
    scroll.set_color(theme.color("bg"));

    #[derive(Clone)]
    enum Msg {
        Test(usize),
        TestAll,
        Browse(usize),
        ImportPlugins(usize),
        Done(usize, ProbeResult),
    }
    let (tx, rx) = modal::channel::<Msg>();

    let mut cards: Vec<CardWidgets> = Vec::new();
    let mut y = 46;
    for (idx, spec) in CARDS.iter().enumerate() {
        let card_h = if spec.mode_key.is_some() { 134 } else { 104 };
        let mut bg = Frame::new(22, y, 718, card_h, None);
        bg.set_frame(FrameType::ThinUpBox);
        bg.set_color(theme.color("panel"));

        let mut title = Frame::new(32, y + 6, 216, 22, spec.title);
        title.set_align(Align::Left | Align::Inside);
        title.set_label_font(fltk::enums::Font::HelveticaBold);
        title.set_label_size(14);
        title.set_label_color(theme.color("heading"));

        let can_import = spec.id != "acp";
        let status_w = if can_import { 248 } else { 380 };
        let initial_warn = quick_warning(spec.id, cfg);
        let mut status = Frame::new(250, y + 6, status_w, 22, None);
        status.set_align(Align::Left | Align::Inside | Align::Clip);
        status.set_label_size(12);
        if initial_warn.is_some() {
            status.set_label("▲ Not ready");
            status.set_label_color(theme.color("bad"));
        } else {
            let cached = cached_models(cfg, spec.id);
            if cached.is_empty() {
                status.set_label("○ Untested");
            } else {
                status.set_label(&format!("○ {} cached models", cached.len()));
            }
            status.set_label_color(theme.color("dim"));
        }

        if can_import {
            let mut import_btn = Button::new(504, y + 5, 126, 24, "Import plugins…");
            paint::button(&mut import_btn, &theme, false);
            import_btn.emit_to(&tx, Msg::ImportPlugins(idx));
        }

        let mut test_btn = Button::new(636, y + 5, 94, 24, "Test");
        paint::button(&mut test_btn, &theme, false);
        test_btn.emit_to(&tx, Msg::Test(idx));

        let mut path = Input::new(184, y + 34, 466, 26, spec.path_label);
        path.set_label_size(12);
        path.set_label_color(theme.color("text"));
        path.set_text_size(12);
        path.set_color(theme.color("field"));
        path.set_text_color(theme.color("field_fg"));
        path.set_cursor_color(theme.color("cursor"));
        path.set_frame(FrameType::ThinDownBox);
        path.set_value(cfg[spec.path_key].as_str().unwrap_or(""));

        let mut browse = Button::new(656, y + 34, 74, 26, "Browse…");
        paint::button(&mut browse, &theme, false);
        browse.emit_to(&tx, Msg::Browse(idx));

        let mut model = InputChoice::new(184, y + 66, 210, 26, "Default model");
        model.set_label_size(12);
        model.set_label_color(theme.color("text"));
        model.input().set_text_size(12);
        model.input().set_color(theme.color("field"));
        model.input().set_text_color(theme.color("field_fg"));
        model.add("Default");
        let cached = cached_models(cfg, spec.id);
        for m in &cached {
            model.add(m);
        }
        let saved_model = cfg[spec.model_key].as_str().unwrap_or("");
        model.set_value(if saved_model.is_empty() {
            "Default"
        } else {
            saved_model
        });

        let args = spec.args_key.map(|k| {
            let mut a = Input::new(474, y + 66, 256, 26, "Extra args");
            a.set_label_size(12);
            a.set_label_color(theme.color("text"));
            a.set_text_size(12);
            a.set_color(theme.color("field"));
            a.set_text_color(theme.color("field_fg"));
            a.set_cursor_color(theme.color("cursor"));
            a.set_frame(FrameType::ThinDownBox);
            a.set_value(cfg[k].as_str().unwrap_or(""));
            a
        });

        let mode = spec.mode_key.map(|k| {
            let mut c = Choice::new(184, y + 98, 210, 26, "Approval / Mode");
            c.set_label_size(12);
            c.set_label_color(theme.color("text"));
            c.set_text_size(12);
            c.set_color(theme.color("button"));
            c.set_text_color(theme.color("text"));
            for (_, label) in spec.modes {
                c.add_choice(label);
            }
            let cur = cfg[k].as_str().unwrap_or(spec.default_mode);
            let pos = spec
                .modes
                .iter()
                .position(|(id, _)| *id == cur)
                .unwrap_or(0);
            c.set_value(pos as i32);
            c
        });

        let warn_x = if mode.is_some() { 404 } else { 32 };
        let warn_y = if mode.is_some() { y + 98 } else { y + 96 };
        let warn_w = if mode.is_some() { 326 } else { 696 };
        let mut warning = Frame::new(warn_x, warn_y, warn_w, 22, None);
        warning.set_align(Align::Left | Align::Inside | Align::Clip);
        warning.set_label_size(11);
        warning.set_label_color(theme.color("bad"));
        if let Some(w) = initial_warn {
            warning.set_label(&w.replace('@', "@@"));
        }

        cards.push(CardWidgets {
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
    scroll.end();

    let mut default_backend = Choice::new(118, 534, 178, 30, "New tabs use");
    default_backend.set_label_size(13);
    default_backend.set_label_color(theme.color("text"));
    default_backend.set_text_size(13);
    default_backend.set_color(theme.color("button"));
    default_backend.set_text_color(theme.color("text"));
    for spec in CARDS {
        default_backend.add_choice(spec.title);
    }
    let cur_backend = cfg["backend"].as_str().unwrap_or("claude");
    default_backend.set_value(
        CARDS
            .iter()
            .position(|s| s.id == cur_backend)
            .unwrap_or(0) as i32,
    );

    let mut test_all = Button::new(310, 534, 108, 30, "Test all");
    paint::button(&mut test_all, &theme, false);
    test_all.emit_to(&tx, Msg::TestAll);

    let mut cancel = Button::new(560, 534, 96, 30, "Cancel");
    let mut save = Button::new(666, 534, 96, 30, "Save");
    paint::button(&mut cancel, &theme, false);
    paint::button(&mut save, &theme, true);

    win.end();
    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    let confirm = accepted.clone();
    save.set_callback(move |b| {
        confirm.set(true);
        b.window().unwrap().hide();
    });
    cancel.set_callback(|b| b.window().unwrap().hide());
    win.set_callback(|w| w.hide());

    let snapshot_cfg = |base: &Value, cards: &[CardWidgets]| -> Value {
        let mut c = base.clone();
        for card in cards {
            c[card.spec.path_key] = json!(card.path.value().trim());
            if let (Some(k), Some(a)) = (card.spec.args_key, &card.args) {
                c[k] = json!(a.value().trim());
            }
        }
        c
    };

    let mut imported = false;
    win.show();
    while win.shown() {
        app::wait_for(0.05).ok();
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::Browse(idx) => {
                    let mut chooser =
                        dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseFile);
                    chooser.set_title(&format!("Select {} executable", cards[idx].spec.title));
                    chooser.show();
                    let p = chooser.filename();
                    if !p.as_os_str().is_empty() {
                        cards[idx].path.set_value(&p.to_string_lossy());
                    }
                }
                Msg::ImportPlugins(idx) => {
                    if let Some(card) = cards.get_mut(idx) {
                        if crate::plugins_ui::import_dialog(cfg, Some(card.spec.id)) {
                            imported = true;
                            card.status.set_label("● Plugins imported");
                            card.status.set_label_color(theme.color("good"));
                            win.redraw();
                        }
                    }
                }
                Msg::Test(idx) => {
                    let c = snapshot_cfg(cfg, &cards);
                    let id = cards[idx].spec.id;
                    cards[idx].status.set_label("… Testing connection");
                    cards[idx].status.set_label_color(theme.color("dim"));
                    cards[idx].warning.set_label("");
                    win.redraw();
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let res = probe(id, &c);
                        tx.send(Msg::Done(idx, res));
                    });
                }
                Msg::TestAll => {
                    let c = snapshot_cfg(cfg, &cards);
                    for (idx, card) in cards.iter_mut().enumerate() {
                        card.status.set_label("… Testing connection");
                        card.status.set_label_color(theme.color("dim"));
                        card.warning.set_label("");
                        let id = card.spec.id;
                        let c2 = c.clone();
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let res = probe(id, &c2);
                            tx.send(Msg::Done(idx, res));
                        });
                    }
                    win.redraw();
                }
                Msg::Done(idx, res) => {
                    if let Some(card) = cards.get_mut(idx) {
                        if res.ok {
                            card.status
                                .set_label(&format!("● {}", res.status).replace('@', "@@"));
                            card.status.set_label_color(theme.color("good"));
                            card.warning.set_label("");
                            if !res.models.is_empty() {
                                let cur = card.model.value().unwrap_or_default();
                                card.model.clear();
                                card.model.add("Default");
                                for m in &res.models {
                                    card.model.add(m);
                                }
                                card.model.set_value(if cur.is_empty() { "Default" } else { &cur });
                                card.discovered_models = res.models;
                            }
                        } else {
                            card.status
                                .set_label(&format!("✕ {}", res.status).replace('@', "@@"));
                            card.status.set_label_color(theme.color("bad"));
                            card.warning.set_label(
                                &res.warning
                                    .unwrap_or_default()
                                    .replace('@', "@@"),
                            );
                        }
                        win.redraw();
                    }
                }
            }
        }
    }

    if accepted.get() {
        if let Some(spec) = CARDS.get(default_backend.value() as usize) {
            cfg["backend"] = json!(spec.id);
        }
        for card in cards {
            cfg[card.spec.path_key] = json!(card.path.value().trim());
            if let (Some(k), Some(a)) = (card.spec.args_key, &card.args) {
                cfg[k] = json!(a.value().trim());
            }
            let mv = card.model.value().unwrap_or_default();
            let mv = if mv.trim() == "Default" { "" } else { mv.trim() };
            cfg[card.spec.model_key] = json!(mv);
            if let (Some(k), Some(m)) = (card.spec.mode_key, &card.mode) {
                if let Some((id, _)) = card.spec.modes.get(m.value() as usize) {
                    cfg[k] = json!(id);
                }
            }
            if !card.discovered_models.is_empty() {
                store_models(cfg, card.spec.id, &card.discovered_models);
            }
        }
    }
    app::delete_widget(win);
    accepted.get() || imported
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
}
