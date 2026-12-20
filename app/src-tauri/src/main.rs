// feather-code: a dense, low-memory desktop front end for coding-agent CLIs (Claude Code, Codex, OpenClaw/ACP).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agents;
mod backends;
mod history;
mod mcp;
mod sys;

use backends::{Attachment, Backend, Emit, StartOpts};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, State};

#[derive(Default)]
struct App {
    sessions: Mutex<HashMap<String, Arc<dyn Backend>>>,
    next: AtomicU64,
}

fn config_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(Into::into).unwrap_or_else(|| backends::home().join(".config")).join("feather-code")
}

#[tauri::command]
fn start_session(app: tauri::AppHandle, st: State<App>, opts: StartOpts) -> Result<String, String> {
    let id = format!("s{}", st.next.fetch_add(1, Ordering::Relaxed) + 1);
    let mut opts = opts;
    if opts.cwd.is_empty() {
        opts.cwd = backends::home().to_string_lossy().into();
    }
    opts.cwd = expand(&opts.cwd);
    if !std::path::Path::new(&opts.cwd).is_dir() {
        return Err(format!("no such folder: {}", opts.cwd));
    }
    let sid = id.clone();
    let h = app.clone();
    let emit: Emit = Arc::new(move |mut ev: Value| {
        ev["sid"] = json!(sid);
        let _ = h.emit("agent", ev);
    });
    let b: Arc<dyn Backend> = match opts.backend.as_str() {
        "claude" => Arc::new(backends::claude::Claude::start(&opts, emit)?),
        "codex" => Arc::new(backends::codex::Codex::start(&opts, emit)?),
        "acp" | "openclaw" => Arc::new(backends::acp::Acp::start(&opts, emit)?),
        other => return Err(format!("unknown back end {other}")),
    };
    st.sessions.lock().unwrap().insert(id.clone(), b);
    Ok(id)
}

fn get(st: &State<App>, id: &str) -> Result<Arc<dyn Backend>, String> {
    st.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| format!("no session {id}"))
}

#[tauri::command]
fn send_message(st: State<App>, id: String, text: String, attachments: Option<Vec<Attachment>>) -> Result<(), String> {
    get(&st, &id)?.send(&text, &attachments.unwrap_or_default())
}

/// Background work of a session: action "stop" (task_id = a task id) or "background" (task_id = a tool use id,
/// or empty for everything running).
#[tauri::command]
fn task_action(st: State<App>, id: String, action: String, task_id: String) -> Result<(), String> {
    get(&st, &id)?.task(&action, &task_id)
}

/// Agent definitions on disk for a folder: [{name, description, model, source:"user"|"project", path}].
#[tauri::command]
fn list_agents(cwd: String) -> Vec<Value> {
    agents::scan(&expand(&cwd))
}

#[tauri::command]
fn respond_permission(st: State<App>, id: String, request_id: String, decision: String) -> Result<(), String> {
    get(&st, &id)?.respond(&request_id, &decision)
}

#[tauri::command]
fn interrupt(st: State<App>, id: String) -> Result<(), String> {
    get(&st, &id)?.interrupt()
}

#[tauri::command]
fn set_option(st: State<App>, id: String, key: String, value: String) -> Result<(), String> {
    get(&st, &id)?.set_option(&key, &value)
}

#[tauri::command]
fn stop_session(st: State<App>, id: String) {
    if let Some(b) = st.sessions.lock().unwrap().remove(&id) {
        b.stop();
    }
}

/// Memory of this app and of each session's process tree, from /proc.
#[tauri::command]
fn mem_stats(st: State<App>) -> Value {
    let table = sys::ProcTable::read();
    let me = std::process::id();
    let sessions: HashMap<String, Vec<u32>> =
        st.sessions.lock().unwrap().iter().map(|(k, b)| (k.clone(), b.pids())).collect();
    let mut agent_pids = Vec::new();
    let mut per = serde_json::Map::new();
    for (k, pids) in &sessions {
        let kb: u64 = pids.iter().map(|p| table.tree_rss_kb(*p)).sum();
        per.insert(k.clone(), json!(kb));
        agent_pids.extend(pids.iter().copied());
    }
    let total = table.tree_rss_kb(me);
    let agents: u64 = agent_pids.iter().map(|p| table.tree_rss_kb(*p)).sum();
    // Shared MCP daemons run on their own (detached), so count them separately.
    let shared: u64 = table.matching("mcp-share", "--daemon").iter().map(|p| table.tree_rss_kb(*p)).sum();
    json!({"total_kb": total, "app_kb": total.saturating_sub(agents), "sessions": per, "shared_mcp_kb": shared})
}

#[tauri::command]
fn detect() -> Value {
    json!({
        "claude": backends::claude::locate(""),
        "codex": backends::codex::locate(""),
        "codex_models": backends::codex::models(),
        "codex_efforts": backends::codex::model_efforts(),
        "openclaw": backends::acp::locate_openclaw(""),
        "home": backends::home(),
        "config_dir": config_dir(),
        "mcp_share": mcp::mcp_share_path(),
    })
}

#[tauri::command]
fn list_history(limit: Option<usize>) -> Vec<Value> {
    history::list(limit.unwrap_or(300))
}

#[tauri::command]
fn load_history(app: tauri::AppHandle, path: String, sid: String) -> Result<usize, String> {
    let h = app.clone();
    history::replay(&path, &move |mut ev: Value| {
        ev["sid"] = json!(sid);
        ev["replay"] = json!(true);
        let _ = h.emit("agent", ev);
    })
}

/// Replays a saved session's subagent transcripts (all, or only the one started by `tool_use_id`) as events
/// with `parent` set to the Agent call, for a lane opened in a replayed tab. Returns the number of lines read.
#[tauri::command]
fn load_subagents(app: tauri::AppHandle, path: String, sid: String, tool_use_id: Option<String>) -> Result<usize, String> {
    let h = app.clone();
    history::replay_subagents(&path, tool_use_id.as_deref().filter(|s| !s.is_empty()), &move |mut ev: Value| {
        ev["sid"] = json!(sid);
        ev["replay"] = json!(true);
        let _ = h.emit("agent", ev);
    })
}

#[tauri::command]
fn read_config() -> String {
    std::fs::read_to_string(config_dir().join("config.json")).unwrap_or_else(|_| "{}".into())
}

#[tauri::command]
fn write_config(text: String) -> Result<(), String> {
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?;
    sys::write_atomic(&config_dir().join("config.json"), text.as_bytes())
}

/// Open tabs and the closed-tab stack, kept apart from config.json so the person's own file stays quiet.
#[tauri::command]
fn read_state() -> String {
    std::fs::read_to_string(config_dir().join("state.json")).unwrap_or_default()
}

#[tauri::command]
fn write_state(text: String) -> Result<(), String> {
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?;
    sys::write_atomic(&config_dir().join("state.json"), text.as_bytes())
}

/// Writes an exported transcript to the downloads folder; returns where it went.
#[tauri::command]
fn save_text(name: String, text: String) -> Result<String, String> {
    sys::save_text(&name, &text).map(|p| p.to_string_lossy().into_owned())
}

/// User themes, in feather-fm's .theme format: ours first, then feather-fm's own folder, so themes are shared.
#[tauri::command]
fn user_themes() -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in [config_dir().join("themes"), config_dir().parent().unwrap().join("feather-fm/themes")] {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "theme")).collect();
        files.sort();
        for p in files {
            let id = p.file_stem().unwrap().to_string_lossy().to_string();
            if seen.insert(id.clone()) {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    out.push(json!({"id": id, "text": t, "path": p}));
                }
            }
        }
    }
    out
}

fn expand(p: &str) -> String {
    if p == "~" {
        return backends::home().to_string_lossy().into();
    }
    if let Some(r) = p.strip_prefix("~/") {
        return backends::home().join(r).to_string_lossy().into();
    }
    p.to_string()
}

/// Folder completion for the path bar: folders under the typed path's parent whose names start with what follows.
#[tauri::command]
fn complete_dir(prefix: String) -> Vec<String> {
    let full = expand(&prefix);
    let (dir, stem) = match full.rfind('/') {
        Some(i) => (full[..=i].to_string(), full[i + 1..].to_string()),
        None => return vec![],
    };
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&stem) && (stem.starts_with('.') || !n.starts_with('.')))
        .map(|n| format!("{dir}{n}/"))
        .collect();
    v.sort();
    v.truncate(50);
    v
}

/// Opens a web link in the browser, or a file the agent mentioned with the desktop's default app. A path may end in
/// `:line` or `:line:col`; that suffix is dropped only when the path as given does not exist (names may contain ':').
#[tauri::command]
fn open_external(target: String) -> Result<(), String> {
    let web = target.starts_with("https://") || target.starts_with("http://") || target.starts_with("mailto:");
    let arg = if web {
        target
    } else {
        let full = expand(&target);
        if !full.starts_with('/') {
            return Err(format!("not opening {target}"));
        }
        let mut p = full.as_str();
        // Strip at most two trailing `:digits` parts until something exists.
        for _ in 0..3 {
            if std::path::Path::new(p).exists() {
                break;
            }
            match p.rsplit_once(':') {
                Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => p = head,
                _ => return Err(format!("not opening {target}: no such file")),
            }
        }
        if !std::path::Path::new(p).exists() {
            return Err(format!("not opening {target}: no such file"));
        }
        p.to_string()
    };
    let mut c = std::process::Command::new("xdg-open");
    c.arg(arg);
    sys::spawn_detached(c).map_err(|e| e.to_string())
}

/// What dropped or chosen paths are: [{path, is_dir, size, mime}]. Missing paths are left out.
#[tauri::command]
fn stat_paths(paths: Vec<String>) -> Vec<Value> {
    paths
        .into_iter()
        .filter_map(|p| {
            let full = expand(&p);
            let m = std::fs::metadata(&full).ok()?;
            let mime = if m.is_dir() { "" } else { sys::mime_of(std::path::Path::new(&full)) };
            Some(json!({"path": full, "is_dir": m.is_dir(), "size": m.len(), "mime": mime}))
        })
        .collect()
}

/// The transcript file of a Claude Code session id, if it still exists.
#[tauri::command]
fn find_transcript(native_id: String) -> Option<String> {
    history::find(&native_id).map(|p| p.to_string_lossy().into_owned())
}

/// Asks for the person's attention while the window is in the background: the window's urgency hint, then a
/// desktop notification. Errors only when no notification could be sent, so the page can try its own.
#[tauri::command]
fn attention(window: tauri::WebviewWindow, title: String, body: String) -> Result<(), String> {
    let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    sys::desktop_notify(&title, &body)
}

/// Raw bytes of an image file, for thumbnails and the viewer (an ArrayBuffer in JS). Refuses anything that is not
/// an image by extension (after following links) and files over `max` bytes (default 40 MB).
#[tauri::command]
fn read_image(path: String, max: Option<u64>) -> Result<tauri::ipc::Response, String> {
    let full = expand(&path);
    if !full.starts_with('/') {
        return Err(format!("not an absolute path: {path}"));
    }
    let real = std::fs::canonicalize(&full).map_err(|e| format!("{path}: {e}"))?;
    if !sys::mime_of(&real).starts_with("image/") {
        return Err(format!("not an image: {path}"));
    }
    let m = std::fs::metadata(&real).map_err(|e| format!("{path}: {e}"))?;
    let max = max.unwrap_or(40 << 20);
    if !m.is_file() || m.len() > max {
        return Err(format!("{path}: not a file, or larger than {} MB", max >> 20));
    }
    Ok(tauri::ipc::Response::new(std::fs::read(&real).map_err(|e| format!("{path}: {e}"))?))
}

/// Saves a pasted or dropped-in image (the raw request body; header `x-ext`: png, jpg, jpeg, gif or webp) into
/// the image cache and returns its path.
#[tauri::command]
fn save_image(request: tauri::ipc::Request) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("expected raw image bytes".into()) };
    let ext = request.headers().get("x-ext").and_then(|v| v.to_str().ok()).unwrap_or("png").to_ascii_lowercase();
    let ext = match ext.as_str() {
        "png" | "gif" | "webp" => ext,
        "jpg" | "jpeg" => "jpg".to_string(),
        _ => return Err(format!("unsupported image type {ext}")),
    };
    if bytes.is_empty() || bytes.len() > 40 << 20 {
        return Err("image is empty or larger than 40 MB".into());
    }
    let path = backends::img_cache_dir().join(format!("paste-{:016x}.{ext}", backends::fnv(bytes)));
    if !path.is_file() {
        sys::write_atomic(&path, bytes)?;
    }
    Ok(path.to_string_lossy().into_owned())
}

/// The desktop's file chooser (zenity, else kdialog), started in `cwd`. Empty when cancelled or neither exists.
#[tauri::command]
async fn pick_files(cwd: String) -> Result<Vec<String>, String> {
    let cwd = expand(&cwd);
    tauri::async_runtime::spawn_blocking(move || sys::pick_files(&cwd)).await.map_err(|e| e.to_string())
}

/// Shows a file selected in the file manager, or opens a folder.
#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(expand(&path));
    if !p.is_absolute() || !p.exists() {
        return Err(format!("no such file: {path}"));
    }
    sys::reveal(&p)
}

/// Moves a Claude Code transcript, and its sibling folder of subagent and tool files, to the Trash (`gio trash`).
/// Only a .jsonl directly inside a ~/.claude/projects/<project>/ folder is accepted; nothing is ever deleted.
#[tauri::command]
fn trash_session(path: String) -> Result<(), String> {
    let projects = std::fs::canonicalize(backends::home().join(".claude/projects")).map_err(|e| e.to_string())?;
    let p = std::fs::canonicalize(expand(&path)).map_err(|e| format!("{path}: {e}"))?;
    let ok = p.extension().is_some_and(|e| e == "jsonl")
        && p.is_file()
        && p.parent().and_then(|d| d.parent()) == Some(projects.as_path());
    if !ok {
        return Err(format!("not a session transcript: {path}"));
    }
    let mut items = vec![p.clone()];
    let side = p.with_extension("");
    if side.is_dir() {
        items.push(side);
    }
    sys::trash(&items)
}

#[tauri::command]
fn mcp_scan() -> Value {
    mcp::scan()
}

#[tauri::command]
fn mcp_write(servers: Value) -> Result<String, String> {
    mcp::write(&servers, &config_dir())
}

/// `feather-code --probe BACKEND [PROMPT] [CWD]`: drives one back end without a window and prints every UI event,
/// allowing each permission request. For checking an adapter against a real CLI.
fn probe(args: &[String]) -> ! {
    let backend = args.first().cloned().unwrap_or_else(|| "claude".into());
    let text = args.get(1).cloned().unwrap_or_else(|| "Reply with the single word: ready".into());
    let cwd = args.get(2).cloned().unwrap_or_else(|| std::env::current_dir().unwrap().to_string_lossy().into());
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let emit: Emit = Arc::new(move |ev| {
        let _ = tx.send(ev);
    });
    let opts = StartOpts {
        backend: backend.clone(), cwd, model: std::env::var("PROBE_MODEL").unwrap_or_default(),
        permission_mode: std::env::var("PROBE_MODE").unwrap_or_default(), program: std::env::var("PROBE_PROGRAM").unwrap_or_default(),
        sandbox: "read-only".into(), agent: std::env::var("PROBE_AGENT").unwrap_or_default(), ..Default::default()
    };
    // PROBE_ATTACH=/a.png,/b.txt attaches files to the prompt.
    let atts: Vec<Attachment> = std::env::var("PROBE_ATTACH")
        .unwrap_or_default()
        .split(',')
        .filter(|p| !p.is_empty())
        .map(|p| Attachment { path: p.into(), mime: sys::mime_of(std::path::Path::new(p)).into(), name: String::new() })
        .collect();
    let b: Arc<dyn Backend> = match backend.as_str() {
        "claude" => Arc::new(backends::claude::Claude::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
        "codex" => Arc::new(backends::codex::Codex::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
        _ => Arc::new(backends::acp::Acp::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
    };
    b.send(&text, &atts).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let mut deltas = 0;
    while let Ok(ev) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
        if ev["kind"] == "delta" {
            deltas += 1;
            print!("{}", ev["text"].as_str().unwrap_or(""));
            continue;
        }
        if deltas > 0 {
            println!("\n[{deltas} deltas]");
            deltas = 0;
        }
        let mut s = ev.to_string();
        if s.len() > 400 {
            s.truncate(400);
            s.push('…');
        }
        println!("{s}");
        if ev["kind"] == "permission" {
            b.respond(ev["request_id"].as_str().unwrap(), "allow").unwrap();
        }
        if ev["kind"] == "result" || ev["kind"] == "state" && ev["state"] == "exited" {
            break;
        }
    }
    b.stop();
    std::thread::sleep(std::time::Duration::from_millis(300));
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--probe") {
        probe(&args[1..]);
    }
    // WebKitGTK's GPU compositing costs a lot of memory for a text UI; software rendering is plenty here.
    // Either can be set in the environment to override.
    for (k, v) in [("WEBKIT_DISABLE_COMPOSITING_MODE", "1"), ("WEBKIT_DISABLE_DMABUF_RENDERER", "1")] {
        if std::env::var_os(k).is_none() {
            std::env::set_var(k, v);
        }
    }
    tauri::Builder::default()
        // Our own menu bar is in the page; no GTK one on top of it.
        .menu(|h| tauri::menu::Menu::new(h))
        .manage(App::default())
        .setup(|app| {
            // The window is made here, not from the config, so its frame is chosen before it exists: with
            // "own_titlebar" on (the default) the page draws the title bar. Turning GTK's off later does not
            // work on Wayland, where it is drawn by the client.
            let own = serde_json::from_str::<Value>(&read_config())
                .ok()
                .and_then(|c| c.get("own_titlebar").and_then(Value::as_bool))
                .unwrap_or(true);
            let mut wc = app.config().app.windows.iter().find(|w| w.label == "main").cloned().expect("main window config");
            wc.decorations = !own;
            tauri::WebviewWindowBuilder::from_config(app.handle(), &wc)?.build()?;
            // Pasted and transcript images are cached by content; drop the ones not touched for two weeks.
            std::thread::spawn(|| sys::prune_old(&backends::img_cache_dir(), 14));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_session, send_message, respond_permission, interrupt, set_option, stop_session, mem_stats, detect,
            list_history, load_history, open_external, read_config, write_config, user_themes, complete_dir, mcp_scan, mcp_write,
            stat_paths, find_transcript, attention, read_image, save_image, pick_files, reveal_path, trash_session,
            task_action, list_agents, load_subagents, read_state, write_state, save_text
        ])
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::Destroyed = e {
                // Take every agent down with the window, process groups and all.
                let st = w.app_handle().state::<App>();
                for (_, b) in st.sessions.lock().unwrap().drain() {
                    b.stop();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("feather-code failed to start");
}
