// feather-code: a dense, low-memory desktop front end for coding-agent CLIs (Claude Code, Codex, OpenClaw/ACP).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backends;
mod history;
mod mcp;
mod sys;

use backends::{Backend, Emit, StartOpts};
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
fn send_message(st: State<App>, id: String, text: String) -> Result<(), String> {
    get(&st, &id)?.send(&text)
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

#[tauri::command]
fn read_config() -> String {
    std::fs::read_to_string(config_dir().join("config.json")).unwrap_or_else(|_| "{}".into())
}

#[tauri::command]
fn write_config(text: String) -> Result<(), String> {
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?;
    let d = config_dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let tmp = d.join("config.json.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(tmp, d.join("config.json")).map_err(|e| e.to_string())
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

/// Opens a web link in the browser, or a file the agent mentioned with the desktop's default app.
#[tauri::command]
fn open_external(target: String) -> Result<(), String> {
    let ok = target.starts_with("https://") || target.starts_with("http://") || target.starts_with("mailto:")
        || (target.starts_with('/') && std::path::Path::new(target.split(':').next().unwrap_or("")).exists());
    if !ok {
        return Err(format!("not opening {target}"));
    }
    let t = if target.starts_with('/') { target.split(':').next().unwrap().to_string() } else { target };
    std::process::Command::new("xdg-open").arg(t).spawn().map(|_| ()).map_err(|e| e.to_string())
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
        sandbox: "read-only".into(), ..Default::default()
    };
    let b: Arc<dyn Backend> = match backend.as_str() {
        "claude" => Arc::new(backends::claude::Claude::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
        "codex" => Arc::new(backends::codex::Codex::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
        _ => Arc::new(backends::acp::Acp::start(&opts, emit).unwrap_or_else(|e| panic!("{e}"))),
    };
    b.send(&text).unwrap();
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
            // The window starts hidden so it never shows the wrong frame: with "own_titlebar" on (the default) the
            // page draws the title bar, so the system one is turned off before the window first appears.
            if let Some(w) = app.get_webview_window("main") {
                let own = serde_json::from_str::<Value>(&read_config())
                    .ok()
                    .and_then(|c| c.get("own_titlebar").and_then(Value::as_bool))
                    .unwrap_or(true);
                let _ = w.set_decorations(!own);
                let _ = w.show();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_session, send_message, respond_permission, interrupt, set_option, stop_session, mem_stats, detect,
            list_history, load_history, open_external, read_config, write_config, user_themes, complete_dir, mcp_scan, mcp_write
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
