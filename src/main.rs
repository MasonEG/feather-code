//! Native desktop frontend.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent_catalog;
mod agent_files;
mod agents;
mod agents_ui;
mod backends;
mod chat_layout;
mod chat_view;
mod checkpoint;
mod composer;
mod connections;
mod desktop;
mod doc;
mod emoji;
mod file_dialog;
mod file_icons;
mod files;
mod form_layout;
mod git_ops;
mod git_push;
mod handoff;
mod highlight;
mod history;
mod hooks;
mod icons;
mod inspector;
mod interview_ui;
mod markdown;
mod mcp;
mod modal;
mod model_menu;
mod model_picker;
mod navigation;
mod orch_mcp;
mod orchestrator;
mod orchestrator_schema;
mod orchestrator_ui;
mod paint;
mod palette;
mod platform;
mod plugin_bridge;
mod plugins;
mod plugins_ui;
mod preview;
mod prompt;
mod session;
mod signals;
mod store;
mod sys;
mod theme;
mod thumbs;
mod tool_policy;
mod transcript;
mod trust;
mod ui;
mod util;
mod worktrees;

use backends::Attachment;
#[cfg(test)]
use backends::Emit;
use fltk::{app, enums::Key, prelude::*};
use inspector::InspectorCommand;
use orchestrator::InterviewResponse;
use session::Session;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{atomic::AtomicUsize, Arc},
    time::{Duration, Instant},
};
use theme::Theme;
use ui::Ui;

use desktop::{max_compare_group_seq, scan};
pub(crate) use desktop::{Action, Desktop, Sender, Tab};

fn config_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("feather-config-default-{}", std::process::id()));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(Into::into)
        .unwrap_or_else(|| backends::home().join(".config"))
        .join("feather-code")
}

fn main() {
    #[cfg(target_os = "macos")]
    platform::desktop::extend_path();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--orch-mcp") {
        let mut sock_path: Option<PathBuf> = None;
        let mut i = 2usize;
        while i < args.len() {
            if args[i] == "--sock" {
                if let Some(p) = args.get(i + 1) {
                    sock_path = Some(PathBuf::from(p));
                    i += 2;
                    continue;
                } else {
                    eprintln!("Missing value for --sock");
                    std::process::exit(1);
                }
            } else if let Some(p) = args[i].strip_prefix("--sock=") {
                sock_path = Some(PathBuf::from(p));
            } else {
                eprintln!("Unknown argument for --orch-mcp: {}", args[i]);
                std::process::exit(1);
            }
            i += 1;
        }
        if let Err(e) = orch_mcp::run_mcp_stdio(sock_path.as_deref()) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
    if args.get(1).map(String::as_str) == Some("--orch-ctl") {
        let code = orch_mcp::run_ctl(&args[1..]);
        std::process::exit(code);
    }

    // Before any window: the desktop matches it with the launcher entry, for the icon and grouping.
    fltk::window::Window::set_default_xclass("feather-code");
    let _app = app::App::default().with_scheme(app::Scheme::Base);
    // Disable FLTK's transient toolkit-level Ctrl+/-/0 window zooming so our
    // persistent UI scaling (font_size + scaled layout metrics) owns those keys.
    app::keyboard_screen_scaling(false);
    let (tx, rx) = app::channel::<Action>();
    let mut store = store::Store::open(config_dir());
    let cfg = store.load_config();
    let theme = Theme::from_config(&cfg);
    theme.apply();
    let state = store.load_state();
    let mut ui = Ui::new(tx);
    ui.sidebar_width = cfg["side_width"].as_i64().map(|v| v.clamp(150, 520) as i32);
    ui.composer_max_width_pct = theme::composer_max_width_pct_from_config(&cfg);
    ui.set_ctrl_enter(theme::ctrl_enter_sends_from_config(&cfg));
    ui.inspector_width = cfg["inspector_width"]
        .as_i64()
        .unwrap_or(inspector::DEFAULT_INSPECTOR_WIDTH as i64)
        .clamp(
            inspector::MIN_INSPECTOR_WIDTH as i64,
            inspector::MAX_INSPECTOR_WIDTH as i64,
        ) as i32;
    ui.inspector_open = state["inspector"]
        .as_bool()
        .unwrap_or(ui.window.w() >= 1050);
    if let Some(folds) = cfg["inspector_folds"].as_object() {
        let set: std::collections::HashSet<String> = folds
            .iter()
            .filter(|(_, v)| *v == true)
            .map(|(k, _)| k.clone())
            .collect();
        ui.inspector.set_folded_sections(set);
    }
    ui.style(&theme);
    let mut desktop = Desktop {
        ui,
        tx,
        cfg,
        theme,
        tabs: Vec::new(),
        active: 0,
        next: 0,
        closed: state["closed"].as_array().cloned().unwrap_or_default(),
        history: vec![],
        peer: None,
        side: state["sidebar"].as_bool().unwrap_or(true),
        memory: String::new(),
        query: String::new(),
        declined_hook_projects: std::collections::HashSet::new(),
        global_active: Arc::new(AtomicUsize::new(0)),
        interview_queue: VecDeque::new(),
        interview_active: false,
        compare_seq: 0,
        store,
        draft_box: Default::default(),
        inspector_scan: None,
    };
    let mut active = 0;
    let mut peer = state["peer"].as_u64().map(|v| v as usize);
    let focus = state["focus"].as_u64().unwrap_or(0) as usize;
    let mut right_active = state["rightActive"] == true;
    if desktop.cfg["restore_tabs"] != "no" && desktop.cfg["restore_tabs"] != false {
        for (index, pane) in state["panes"].as_array().into_iter().flatten().enumerate() {
            let Some(tabs) = pane["tabs"].as_array().filter(|tabs| !tabs.is_empty()) else {
                continue;
            };
            let selected = desktop.tabs.len()
                + (pane["active"].as_u64().unwrap_or(0) as usize).min(tabs.len() - 1);
            if index == focus {
                active = selected;
            } else if index < 2 {
                // First import from Tauri has one active tab per pane.
                peer = Some(selected);
                right_active = focus == 1;
            }
            for snap in tabs {
                desktop.open(Session::restore(snap, &desktop.cfg));
            }
        }
    }
    if desktop.tabs.is_empty() {
        desktop.open(Session::new(&desktop.cfg));
    }
    desktop.compare_seq = max_compare_group_seq(
        desktop
            .tabs
            .iter()
            .filter_map(|t| t.session.compare_group.as_deref()),
    );
    desktop.ui.window.show();
    signals::quit_cleanly();
    let active = active.min(desktop.tabs.len() - 1);
    if let Some(other) = peer.filter(|i| *i < desktop.tabs.len() && *i != active) {
        desktop.select(other);
        desktop.select(active);
        desktop.peer = Some(desktop.tabs[other].id);
        desktop.ui.right = Some(desktop.tabs[if right_active { active } else { other }].id);
        desktop.refresh();
    } else {
        desktop.select(active);
    }
    scan(tx);
    std::thread::spawn(|| {
        // Saved drafts may still have old pastes attached, also in a state file that was set aside as damaged. If one
        // cannot be read, delete nothing this time.
        let Ok(files) = std::fs::read_dir(config_dir()) else {
            return;
        };
        let mut in_use = String::new();
        for f in files.flatten().filter(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with("native-state.json")
        }) {
            let Ok(text) = std::fs::read(f.path()) else {
                return;
            };
            in_use.push_str(&String::from_utf8_lossy(&text));
        }
        sys::prune_old(&backends::img_cache_dir(), 14, &in_use);
    });
    let mut last = Instant::now() - Duration::from_secs(3);
    let mut dirty = true;
    let mut save_failed = false;
    for text in std::mem::take(&mut desktop.store.warnings) {
        crate::prompt::alert(&text);
    }
    while desktop.ui.window.shown() {
        let has_pending_changes = desktop.tabs.iter().any(|t| t.changes_due.is_some());
        app::wait_for(if has_pending_changes { 0.05 } else { 0.2 }).ok();
        desktop.drain_changes_due();
        desktop.replay_pending();
        // Leave time for painting and input while replaying a long conversation.
        for index in 0..128 {
            // Closed by a signal: a queued event must not open a dialog now.
            if !desktop.ui.window.shown() {
                break;
            }
            let Some(a) = rx.recv() else { break };
            if index == 127 {
                app::awake();
            }
            if matches!(a, Action::Quit) {
                if !desktop.confirm_stop(|_| true, true) {
                    continue;
                }
                if let Err(e) = desktop.save_state() {
                    let text = format!("Your open tabs could not be saved.\n{e}");
                    if !crate::prompt::confirm(&text, "Keep open", "Quit anyway") {
                        continue;
                    }
                }
                desktop.ui.window.hide();
                break;
            }
            if !matches!(
                a,
                Action::Event(_, _)
                    | Action::Resize
                    | Action::Filter
                    | Action::WindowFocus(_)
                    | Action::ComposeResize(_, _)
                    | Action::ComposeReset
                    | Action::ToggleEditMode
                    | Action::ChatMenu
                    | Action::MainMenu
                    | Action::ChangesLoaded(_, _, _)
                    | Action::InspectorCmd(
                        InspectorCommand::WidthPreview(_)
                            | InspectorCommand::TabChanged(_)
                            | InspectorCommand::RefreshChanges
                    )
            ) {
                dirty = true;
            }
            if let Action::Event(_, ref ev) = a {
                if ev["kind"] == "init" || ev["kind"] == "result" {
                    dirty = true;
                }
            }
            if let Err(e) = desktop.handle(a) {
                crate::prompt::alert(&e);
            }
        }
        desktop.drain_changes_due();
        for tab in &mut desktop.tabs {
            if let Some(log) = &mut tab.log {
                log.view.set_live(tab.session.running);
                log.flush();
            }
        }
        if last.elapsed() >= Duration::from_secs(3) {
            if dirty || desktop.ui.message.changed() {
                let result = desktop.save_state();
                desktop.ui.message.clear_changed();
                // A failed save stays due, and is reported once until one works again.
                dirty = result.is_err();
                if let Err(e) = result {
                    if !std::mem::replace(&mut save_failed, true) {
                        crate::prompt::alert(&format!(
                            "Your open tabs could not be saved. feather-code will keep trying.\n{e}"
                        ));
                    }
                } else {
                    save_failed = false;
                }
            }
            let table = sys::ProcTable::read();
            let total = table.tree_rss_kb(std::process::id());
            let mut agents: u64 = 0;
            for tab in &mut desktop.tabs {
                let rss: u64 = tab
                    .session
                    .live
                    .as_ref()
                    .into_iter()
                    .flat_map(|b| b.pids())
                    .map(|pid| table.tree_rss_kb(pid))
                    .sum();
                tab.rss_kb = if tab.session.live.is_some() {
                    Some(rss)
                } else {
                    None
                };
                agents += rss;
            }
            desktop.memory = format!(
                "App {} MiB   Agents {} MiB",
                total.saturating_sub(agents) / 1024,
                agents / 1024
            );
            desktop
                .ui
                .status(&desktop.tabs[desktop.active], &desktop.memory, &desktop.cfg);
            desktop.sync_inspector_status();
            desktop.remind_of_approvals();
            last = Instant::now();
        }
    }
    desktop.capture().ok();
    if let Err(e) = desktop.save_state() {
        eprintln!("Saving tabs: {e}");
    }
    while let Some(item) = desktop.interview_queue.pop_front() {
        let (lock, cvar) = &*item.reply_slot;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(InterviewResponse {
                cancelled: true,
                ..Default::default()
            });
        }
        cvar.notify_all();
    }
    let mut kept = Vec::new();
    for tab in &mut desktop.tabs {
        tab.session.stop();
        kept.extend(tab.session.shutdown_orchestrator());
    }
    // Everything above only signals; after this process ends nobody could kill an agent that ignored it.
    backends::stop_all_and_wait(Duration::from_millis(1500));
    // SessionEnd hooks started above would end with the process.
    hooks::wait_idle(Duration::from_millis(if signals::received() {
        200
    } else {
        1000
    }));
    // Logging out: nobody is there to close a dialog. The worktrees stay listed under Kept worktrees.
    if !signals::received() {
        worktrees::announce(&kept);
    }
}
