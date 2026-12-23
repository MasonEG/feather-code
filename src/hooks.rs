//! Synchronous and asynchronous execution of plugin lifecycle hooks.

use crate::plugins::{HookEntry, PluginScope};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Aggregate outcome of running all matching hooks for an event.
#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    pub blocked: bool,
    pub reason: Option<String>,
    pub additional_context: Vec<String>,
    pub warnings: Vec<String>,
    /// A project hook was skipped because the project's content changed since the user trusted it.
    pub lapsed: bool,
}

/// Tells the user, once per change, that background hooks no longer run.
#[derive(Clone)]
pub struct LapseNote {
    pub emit: crate::backends::Emit,
    /// The accepted content that the last note was about.
    pub said: Arc<Mutex<String>>,
}

impl LapseNote {
    fn show(&self, entries: &[HookEntry]) {
        let hash = entries
            .iter()
            .find_map(|e| e.checked.as_ref())
            .map(|c| c.hash.clone())
            .unwrap_or_default();
        let mut said = self.said.lock().unwrap();
        if *said != hash {
            *said = hash;
            drop(said);
            // Marked, or a Notification hook that lapsed would answer its own note.
            (self.emit)(
                serde_json::json!({"kind": "note", "text": crate::trust::LAPSED, "from_hooks": true}),
            );
        }
    }
}

/// Where a plugin may keep files: its own folder is checked, so writing there would end a project's trust.
pub fn plugin_data_dir(scope: PluginScope, id: &str, root: &Path) -> PathBuf {
    let base = if cfg!(test) {
        std::env::temp_dir().join(format!("feather-plugin-data-{}", std::process::id()))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::backends::home().join(".local/share"))
            .join("feather-code/plugin-data")
    };
    match scope {
        PluginScope::User | PluginScope::Builtin => base.join(id),
        _ => base.join(format!("{id}-{}", crate::trust::path_key(root))),
    }
}

/// Environment for what a plugin runs.
pub fn plugin_env(scope: PluginScope, id: &str, root: &Path) -> Vec<(&'static str, String)> {
    let data = plugin_data_dir(scope, id, root)
        .to_string_lossy()
        .into_owned();
    let mut env = vec![
        ("FEATHER_PLUGIN_DATA", data.clone()),
        ("CLAUDE_PLUGIN_DATA", data),
    ];
    if scope == PluginScope::Project {
        // Python would write its cache next to the scripts.
        env.push(("PYTHONDONTWRITEBYTECODE", "1".into()));
    }
    env
}

/// Events that this app fires. Others are parsed and listed, but nothing ever runs for them.
const EVENTS: &[&str] = &[
    "UserPromptSubmit",
    "SessionStart",
    "SessionEnd",
    "PostToolUse",
    "PostToolUseFailure",
    "Stop",
    "Notification",
    "SubagentStart",
    "SubagentStop",
];

/// All hooks of one event together may take this long; those that would start later are skipped with a warning.
const EVENT_BUDGET: Duration = Duration::from_secs(120);
/// Output kept per stream. More is read, so the hook is not blocked, but dropped.
const MAX_OUTPUT: usize = 1 << 20;
/// How long to wait for the pipes after a hook ended; a background process it left behind may hold them forever.
const PIPE_GRACE: Duration = Duration::from_millis(500);

/// Whether a hook of this event and type ever runs.
pub fn is_supported(event: &str, kind: &str) -> bool {
    EVENTS.contains(&event) && (kind.is_empty() || kind == "command")
}

/// Match a hook `matcher` pattern against `target`.
///
/// - An empty pattern or `*` matches everything.
/// - `|` separates alternatives, also inside parentheses: `Bash|Edit`, `mcp__(github|jira)__.*`.
/// - `*` and `.*` match any characters, `.+` at least one, `.` exactly one.
pub fn matcher_matches(matcher: &str, target: &str) -> bool {
    let trimmed = matcher.trim();
    trimmed.is_empty()
        || alternatives(trimmed)
            .iter()
            .any(|p| glob_match(&to_glob(p), target))
}

/// Why a matcher cannot work as written, if so.
pub fn matcher_problem(matcher: &str) -> Option<&'static str> {
    if matcher.contains(['[', ']', '{', '}', '\\', '?']) {
        return Some("only names, |, (), *, .* and .+ are supported");
    }
    let mut depth = 0i32;
    for c in matcher.chars() {
        depth += (c == '(') as i32 - (c == ')') as i32;
        if depth < 0 {
            break;
        }
    }
    (depth != 0).then_some("the parentheses do not match")
}

/// Expands `|` and `(a|b)` into plain patterns, at most 64.
fn alternatives(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![pattern.to_string()];
    while let Some(p) = todo.pop() {
        if out.len() + todo.len() > 64 {
            break;
        }
        let (parts, group) = split_top(&p);
        if parts.len() > 1 {
            todo.extend(parts);
        } else if let Some((a, b)) = group {
            todo.extend(
                split_top(&p[a + 1..b])
                    .0
                    .iter()
                    .map(|alt| format!("{}{alt}{}", &p[..a], &p[b + 1..])),
            );
        } else if !p.trim().is_empty() {
            out.push(
                p.trim()
                    .trim_start_matches('^')
                    .trim_end_matches('$')
                    .to_string(),
            );
        }
    }
    out
}

/// Splits at `|` outside parentheses, and finds the first parenthesized group.
fn split_top(p: &str) -> (Vec<String>, Option<(usize, usize)>) {
    let (mut parts, mut start, mut depth) = (Vec::new(), 0, 0usize);
    let (mut open, mut group) = (0, None);
    for (i, c) in p.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    open = i;
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 && group.is_none() {
                    group = Some((open, i));
                }
            }
            '|' if depth == 0 => {
                parts.push(p[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(p[start..].to_string());
    (parts, group)
}

/// `.*` to `*` and `.+` to `?*`, where `?` is any one character, as is a lone `.`.
fn to_glob(p: &str) -> String {
    p.replace(".*", "*").replace(".+", "?*").replace('.', "?")
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == t[ti] || p[pi] == '?') {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Kills the hook and everything it started, also what moved to a session of its own (`setsid`), as long as its parent
/// still runs. Only valid before the hook is waited for, while its id is still its own.
fn kill_group(child: &mut Child) {
    let strays = crate::sys::descendants(&[child.id()]);
    crate::platform::signal_group(child.id(), 9);
    for p in strays.into_iter().filter(|p| *p > 1) {
        crate::platform::signal_process(p, 9);
    }
    let _ = child.kill();
}

/// Reads one output stream on its own thread.
struct Capture {
    text: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
    abandon: Arc<AtomicBool>,
}

impl Capture {
    fn start(mut from: impl Read + Send + 'static) -> Self {
        let text = Arc::new(Mutex::new(Vec::new()));
        let abandon = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let (t, a) = (text.clone(), abandon.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = from.read(&mut buf) {
                if n == 0 || a.load(Ordering::Relaxed) {
                    break;
                }
                let mut t = t.lock().unwrap();
                let room = MAX_OUTPUT.saturating_sub(t.len());
                t.extend_from_slice(&buf[..n.min(room)]);
            }
            let _ = tx.send(());
        });
        Self {
            text,
            done,
            abandon,
        }
    }

    fn finish(self) -> String {
        let _ = self.done.recv_timeout(PIPE_GRACE);
        self.abandon.store(true, Ordering::Relaxed);
        let t = self.text.lock().unwrap();
        String::from_utf8_lossy(&t).into_owned()
    }
}

/// Runs one hook command. `Ok(None)` means it was killed at `deadline`.
fn run_command(
    mut cmd: Command,
    payload: Arc<Vec<u8>>,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    started: impl FnOnce(u32),
) -> std::io::Result<(Option<ExitStatus>, String, String)> {
    crate::platform::own_group(&mut cmd);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    crate::platform::adopt_group(&child);
    started(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        // On a thread: a hook that never reads its input would block this write.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        });
    }
    let out = child.stdout.take().map(Capture::start);
    let err = child.stderr.take().map(Capture::start);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline && !cancelled() => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                kill_group(&mut child);
                let _ = child.wait();
                break None;
            }
        }
    };
    crate::platform::release_group(child.id());
    let text = |c: Option<Capture>| c.map(Capture::finish).unwrap_or_default();
    Ok((status, text(out), text(err)))
}

/// Runs `command` in `cwd` with the platform's shell and returns its status and all it printed. No status means that it
/// was killed, by `cancelled` or after `timeout`.
pub fn run_shell(
    command: &str,
    cwd: &str,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    started: impl FnOnce(u32),
) -> std::io::Result<(Option<ExitStatus>, String)> {
    let mut cmd = crate::platform::shell();
    cmd.arg("-c").arg(command).current_dir(cwd);
    let deadline = Instant::now() + timeout;
    let (status, mut out, err) =
        run_command(cmd, Default::default(), deadline, cancelled, started)?;
    if !out.is_empty() && !err.is_empty() {
        out.push('\n');
    }
    Ok((status, out + &err))
}

/// Execute all matching hooks synchronously, collecting blocking decisions,
/// additional context snippets, and non-fatal warnings.
pub fn run_hooks_sync(
    entries: &[HookEntry],
    event: &str,
    target: &str,
    payload: &Value,
    cwd: &str,
    trusted_project: bool,
) -> HookOutcome {
    let mut outcome = HookOutcome::default();
    let mut warned_untrusted: HashSet<String> = HashSet::new();
    let payload = Arc::new(payload.to_string().into_bytes());
    let started = Instant::now();

    for entry in entries {
        if entry.event != event || !matcher_matches(&entry.matcher, target) {
            continue;
        }
        if entry.scope == PluginScope::Project && !trusted_project {
            if warned_untrusted.insert(entry.plugin_id.clone()) {
                outcome.warnings.push(format!(
                    "Skipped untrusted project hook from plugin '{}'",
                    entry.plugin_id
                ));
            }
            continue;
        }

        for hc in &entry.hooks {
            if !hc.kind.is_empty() && hc.kind != "command" {
                continue;
            }
            if hc.command.trim().is_empty() {
                continue;
            }

            // Right before each command, since the agent or an earlier hook may have changed the script.
            if entry.scope == PluginScope::Project
                && !entry
                    .checked
                    .as_ref()
                    .is_some_and(|c| crate::trust::fingerprint(&c.cwd).is_ok_and(|h| h == c.hash))
            {
                if !outcome.lapsed {
                    outcome.lapsed = true;
                    outcome.warnings.push(crate::trust::LAPSED.into());
                    if matches!(event, "UserPromptSubmit" | "SubagentStart") {
                        // It might have said no.
                        outcome.blocked = true;
                        outcome.reason = Some(crate::trust::LAPSED.into());
                    }
                }
                continue;
            }

            let mut cmd = crate::platform::shell();
            cmd.arg("-c").arg(&hc.command);
            if !cwd.is_empty() && Path::new(cwd).is_dir() {
                cmd.current_dir(cwd);
            }
            cmd.env("FEATHER_PLUGIN_ROOT", &entry.plugin_root)
                .env("CLAUDE_PLUGIN_ROOT", &entry.plugin_root)
                .env("FEATHER_HOOK_EVENT", event)
                .envs(plugin_env(
                    entry.scope,
                    &entry.plugin_id,
                    &entry.plugin_root,
                ));
            let _ = std::fs::create_dir_all(plugin_data_dir(
                entry.scope,
                &entry.plugin_id,
                &entry.plugin_root,
            ));
            let left = EVENT_BUDGET.saturating_sub(started.elapsed());
            if left.is_zero() {
                outcome.warnings.push(format!(
                    "Hook '{}' ({}) skipped: the hooks before it took too long",
                    event, entry.plugin_id
                ));
                continue;
            }
            let timeout = Duration::from_secs(hc.timeout_secs.clamp(1, 120)).min(left);

            let (status, stdout, stderr) = match run_command(
                cmd,
                payload.clone(),
                Instant::now() + timeout,
                || false,
                |_| (),
            ) {
                Ok(r) => r,
                Err(e) => {
                    outcome.warnings.push(format!(
                        "Hook '{}' ({}) failed to start: {e}",
                        event, entry.plugin_id
                    ));
                    continue;
                }
            };
            let Some(status) = status else {
                outcome.warnings.push(format!(
                    "Hook '{}' ({}) timed out after {}s",
                    event,
                    entry.plugin_id,
                    timeout.as_secs()
                ));
                continue;
            };

            match status.code() {
                Some(2) => {
                    outcome.blocked = true;
                    let msg = if !stderr.trim().is_empty() {
                        stderr.trim().to_string()
                    } else if !stdout.trim().is_empty() {
                        stdout.trim().to_string()
                    } else {
                        "Blocked by plugin hook".to_string()
                    };
                    outcome.reason = Some(msg);
                }
                Some(0) => {
                    let trimmed = stdout.trim();
                    if !trimmed.is_empty() {
                        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                            if val.is_object() {
                                let is_block = val.get("decision").and_then(Value::as_str)
                                    == Some("block")
                                    || val.get("continue").and_then(Value::as_bool) == Some(false);
                                if is_block {
                                    outcome.blocked = true;
                                    let reason = val
                                        .get("reason")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.trim().is_empty())
                                        .or_else(|| {
                                            val.get("stopReason")
                                                .and_then(Value::as_str)
                                                .filter(|s| !s.trim().is_empty())
                                        })
                                        .unwrap_or("Blocked by plugin hook");
                                    outcome.reason = Some(reason.to_string());
                                }
                                if let Some(ctx) = val
                                    .get("additionalContext")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    outcome.additional_context.push(ctx.to_string());
                                }
                                if let Some(ctx) = val
                                    .get("hookSpecificOutput")
                                    .and_then(|h| h.get("additionalContext"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    outcome.additional_context.push(ctx.to_string());
                                }
                            }
                        }
                    }
                }
                other => {
                    let detail = stderr.trim();
                    if detail.is_empty() {
                        outcome.warnings.push(format!(
                            "Hook '{}' ({}) exited with status {:?}",
                            event, entry.plugin_id, other
                        ));
                    } else {
                        outcome.warnings.push(format!(
                            "Hook '{}' ({}) exited with status {:?}: {detail}",
                            event, entry.plugin_id, other
                        ));
                    }
                }
            }
        }
    }

    outcome
}

/// How many [`run_hooks_async`] threads are running.
static RUNNING: Mutex<usize> = Mutex::new(0);
static ENDED: Condvar = Condvar::new();

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        ENDED.notify_all();
    }
}

/// Waits until no background hook runs, at most `limit`, so that hooks fired while quitting are not cut off.
/// Returns whether all have ended.
pub fn wait_idle(limit: Duration) -> bool {
    let n = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let (n, _) = ENDED
        .wait_timeout_while(n, limit, |n| *n > 0)
        .unwrap_or_else(|e| e.into_inner());
    *n == 0
}

/// Fire-and-forget execution of matching hooks on a detached background thread.
/// Returns immediately without spawning a thread if no eligible hooks match.
pub fn run_hooks_async(
    entries: Vec<HookEntry>,
    event: String,
    target: String,
    payload: Value,
    cwd: String,
    trusted_project: bool,
    note: Option<LapseNote>,
) {
    let has_eligible = entries.iter().any(|entry| {
        entry.event == event
            && matcher_matches(&entry.matcher, &target)
            && !(entry.scope == PluginScope::Project && !trusted_project)
            && entry
                .hooks
                .iter()
                .any(|h| (h.kind.is_empty() || h.kind == "command") && !h.command.trim().is_empty())
    });
    if !has_eligible {
        return;
    }
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let running = Running;
    std::thread::spawn(move || {
        let _running = running;
        let out = run_hooks_sync(&entries, &event, &target, &payload, &cwd, trusted_project);
        if let Some(note) = note.filter(|_| out.lapsed) {
            note.show(&entries);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::HookCommand;
    use serde_json::json;
    use std::path::PathBuf;

    fn make_entry(
        event: &str,
        matcher: &str,
        scope: PluginScope,
        command: &str,
        timeout_secs: u64,
    ) -> HookEntry {
        HookEntry {
            plugin_id: "test-plugin".to_string(),
            plugin_root: PathBuf::from("/tmp"),
            scope,
            event: event.to_string(),
            matcher: matcher.to_string(),
            hooks: vec![HookCommand {
                kind: "command".to_string(),
                command: command.to_string(),
                timeout_secs,
            }],
            checked: None,
        }
    }

    #[test]
    fn matcher_patterns() {
        assert!(matcher_matches("", "Bash"));
        assert!(matcher_matches("*", "anything"));
        assert!(matcher_matches("Bash|Edit|Write", "Edit"));
        assert!(!matcher_matches("Bash|Edit|Write", "Read"));
        assert!(matcher_matches("mcp__*", "mcp__github__list"));
        assert!(!matcher_matches("mcp__*", "Bash"));
        assert!(matcher_matches("*Edit*", "MultiEditTool"));
        assert!(matcher_matches("Read|mcp__*", "mcp__fs__read"));
        assert!(!matcher_matches("Read|mcp__*", "Write"));
    }

    #[test]
    fn regex_style_matchers() {
        assert!(matcher_matches("mcp__.*", "mcp__github__list"));
        assert!(!matcher_matches("mcp__.*", "Bash"));
        assert!(matcher_matches("^(Edit|Write)$", "Write"));
        assert!(!matcher_matches("Edit|Write", "MultiEdit"));
        assert!(matcher_matches("mcp__(github|jira)__.*", "mcp__jira__get"));
        assert!(!matcher_matches(
            "mcp__(github|jira)__.*",
            "mcp__slack__get"
        ));
        assert!(matcher_matches(".*", ""));
        assert!(!matcher_matches("a.+", "a"));
        assert!(matcher_problem("Bash|mcp__.*").is_none());
        for bad in ["[A-Z]+", "(Bash", "Bash)(", "a\\.b"] {
            assert!(matcher_problem(bad).is_some(), "{bad}");
        }
        // Neither unbalanced nor explosive patterns may hang or panic.
        matcher_matches("(((|", "x");
        matcher_matches(&"(a|b)".repeat(40), "x");
    }

    fn timed(command: &str, timeout: u64, payload: &Value) -> (HookOutcome, Duration) {
        let entry = make_entry("UserPromptSubmit", "", PluginScope::User, command, timeout);
        let start = Instant::now();
        let out = run_hooks_sync(&[entry], "UserPromptSubmit", "", payload, "/tmp", false);
        (out, start.elapsed())
    }

    #[test]
    fn a_large_payload_to_a_hook_that_does_not_read_is_no_hang() {
        let big = json!({"prompt": "x".repeat(1 << 20)});
        let (out, took) = timed("sleep 10", 1, &big);
        assert!(took < Duration::from_secs(4), "{took:?}");
        assert!(out.warnings[0].contains("timed out"));
        let (out, _) = timed("wc -c >/dev/null; echo no >&2; exit 2", 5, &big);
        assert_eq!(out.reason.as_deref(), Some("no"));
    }

    #[test]
    fn a_timeout_kills_the_whole_process_group() {
        let mark = std::env::temp_dir().join(format!("feather-hook-group-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let (_, took) = timed(
            &format!("(sleep 2; touch '{}') & wait", mark.display()),
            1,
            &json!({}),
        );
        assert!(took < Duration::from_secs(2), "{took:?}");
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!mark.exists(), "a grandchild outlived the timeout");
    }

    #[test]
    fn a_background_process_holding_the_pipes_does_not_delay_the_result() {
        let (out, took) = timed("sleep 5 & echo no >&2; exit 2", 10, &json!({}));
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert_eq!(out.reason.as_deref(), Some("no"));
    }

    /// A trusted project with one plugin whose hooks run `run.sh`, and its registry.
    fn project(label: &str, script: &str) -> (PathBuf, crate::plugins::PluginRegistry) {
        let d = std::env::temp_dir().join(format!("feather-hook-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join(".feather-code/plugins/p");
        for sub in [".feather-code", "hooks"] {
            std::fs::create_dir_all(p.join(sub)).unwrap();
        }
        std::fs::write(p.join(".feather-code/plugin.json"), r#"{"name":"p"}"#).unwrap();
        let hook = json!([{"hooks": [{"command": "sh \"$CLAUDE_PLUGIN_ROOT/run.sh\""}]}]);
        let hooks =
            json!({"hooks": {"UserPromptSubmit": hook, "Stop": hook, "SubagentStart": hook}});
        std::fs::write(p.join("hooks/hooks.json"), hooks.to_string()).unwrap();
        std::fs::write(p.join("run.sh"), script).unwrap();
        let reg = crate::plugins::PluginRegistry::discover(
            d.to_str().unwrap(),
            &crate::trust::trusting(&d),
        );
        (d, reg)
    }

    #[test]
    fn a_script_changed_after_the_last_send_does_not_run() {
        let (d, reg) = project("changed", "echo ok > ran");
        let cwd = d.to_str().unwrap();
        let run =
            |event: &str| run_hooks_sync(&reg.hooks_for(event), event, "", &json!({}), cwd, true);
        assert!(!run("Stop").lapsed);
        assert_eq!(std::fs::read_to_string(d.join("ran")).unwrap(), "ok\n");
        std::fs::write(d.join(".feather-code/plugins/p/run.sh"), "echo no > ran").unwrap();
        for (event, blocks) in [
            ("Stop", false),
            ("UserPromptSubmit", true),
            ("SubagentStart", true),
        ] {
            let out = run(event);
            assert_eq!((out.lapsed, out.blocked), (true, blocks), "{event}");
        }
        assert_eq!(std::fs::read_to_string(d.join("ran")).unwrap(), "ok\n");

        // In the background the user hears about it, once.
        let notes = Arc::new(Mutex::new(Vec::new()));
        let n = notes.clone();
        let note = LapseNote {
            emit: Arc::new(move |v| n.lock().unwrap().push(v)),
            said: Default::default(),
        };
        for _ in 0..3 {
            let entries = reg.hooks_for("Stop");
            run_hooks_async(
                entries,
                "Stop".into(),
                String::new(),
                json!({}),
                cwd.into(),
                true,
                Some(note.clone()),
            );
        }
        assert!(wait_idle(Duration::from_secs(10)));
        assert_eq!(notes.lock().unwrap().len(), 1);
        assert_eq!(notes.lock().unwrap()[0]["text"], crate::trust::LAPSED);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_plugin_can_keep_files_without_losing_its_trust() {
        let (d, reg) = project(
            "data",
            "echo \"$PYTHONDONTWRITEBYTECODE\" > \"$CLAUDE_PLUGIN_DATA/state\"",
        );
        let run = || {
            run_hooks_sync(
                &reg.hooks_for("Stop"),
                "Stop",
                "",
                &json!({}),
                d.to_str().unwrap(),
                true,
            )
        };
        assert!(run().warnings.is_empty());
        assert!(!run().lapsed);
        let p = reg.plugins.iter().find(|p| p.id == "p").unwrap();
        let data = plugin_data_dir(PluginScope::Project, "p", &p.root);
        assert_eq!(std::fs::read_to_string(data.join("state")).unwrap(), "1\n");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_timeout_also_kills_what_left_the_process_group() {
        let mark = std::env::temp_dir().join(format!("feather-hook-setsid-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        timed(
            &format!("setsid sh -c 'sleep 2; touch {}' & wait", mark.display()),
            1,
            &json!({}),
        );
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!mark.exists());
    }

    #[test]
    fn wait_idle_waits_for_background_hooks() {
        let mark = std::env::temp_dir().join(format!("feather-hook-idle-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let command = format!("sleep 0.4; touch '{}'", mark.display());
        let entry = make_entry("SessionEnd", "", PluginScope::User, &command, 5);
        run_hooks_async(
            vec![entry],
            "SessionEnd".into(),
            String::new(),
            json!({}),
            "/tmp".into(),
            false,
            None,
        );
        assert!(!wait_idle(Duration::from_millis(20)));
        assert!(wait_idle(Duration::from_secs(10)));
        assert!(mark.exists());
        let _ = std::fs::remove_file(&mark);
    }

    #[test]
    fn output_is_capped() {
        let (out, _) = timed(
            "head -c 5000000 /dev/zero | tr '\\0' x >&2; exit 2",
            10,
            &json!({}),
        );
        assert_eq!(out.reason.unwrap().len(), MAX_OUTPUT);
    }

    #[test]
    fn blocking_exit_code_2() {
        let entry = make_entry(
            "UserPromptSubmit",
            "",
            PluginScope::User,
            "echo 'disallowed prompt' >&2; exit 2",
            5,
        );
        let outcome = run_hooks_sync(
            &[entry],
            "UserPromptSubmit",
            "",
            &json!({"prompt": "hi"}),
            "/tmp",
            false,
        );
        assert!(outcome.blocked);
        assert_eq!(outcome.reason.as_deref(), Some("disallowed prompt"));
    }

    #[test]
    fn json_additional_context_and_block() {
        let ctx_entry = make_entry(
            "UserPromptSubmit",
            "*",
            PluginScope::User,
            r#"printf '%s' '{"additionalContext":"top ctx","hookSpecificOutput":{"additionalContext":"nested ctx"}}'"#,
            5,
        );
        let outcome = run_hooks_sync(
            &[ctx_entry],
            "UserPromptSubmit",
            "",
            &json!({"prompt": "hello"}),
            "/tmp",
            false,
        );
        assert!(!outcome.blocked);
        assert_eq!(outcome.additional_context, vec!["top ctx", "nested ctx"]);

        let block_entry = make_entry(
            "UserPromptSubmit",
            "",
            PluginScope::User,
            r#"printf '%s' '{"decision":"block","reason":"policy violation"}'"#,
            5,
        );
        let blocked = run_hooks_sync(
            &[block_entry],
            "UserPromptSubmit",
            "",
            &json!({}),
            "/tmp",
            false,
        );
        assert!(blocked.blocked);
        assert_eq!(blocked.reason.as_deref(), Some("policy violation"));
    }

    #[test]
    fn untrusted_project_hook_is_skipped() {
        let marker =
            std::env::temp_dir().join(format!("feather-hook-untrusted-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let cmd = format!("touch '{}' && echo blocked >&2 && exit 2", marker.display());
        let mut entry = make_entry("UserPromptSubmit", "", PluginScope::Project, &cmd, 5);

        let untrusted = run_hooks_sync(
            std::slice::from_ref(&entry),
            "UserPromptSubmit",
            "",
            &json!({}),
            "/tmp",
            false,
        );
        assert!(!untrusted.blocked);
        assert!(!marker.exists());
        assert_eq!(untrusted.warnings.len(), 1);

        // The flag alone is not enough: it may be from before a change.
        let stale = run_hooks_sync(
            std::slice::from_ref(&entry),
            "UserPromptSubmit",
            "",
            &json!({}),
            "/tmp",
            true,
        );
        assert!(stale.lapsed);
        assert!(!marker.exists());
        let project = marker.with_extension("project");
        std::fs::create_dir_all(&project).unwrap();
        entry.checked = crate::trust::snapshot(project.to_str().unwrap())
            .ok()
            .map(Arc::new);
        let trusted = run_hooks_sync(&[entry], "UserPromptSubmit", "", &json!({}), "/tmp", true);
        assert!(trusted.blocked);
        assert!(marker.exists());
        let _ = std::fs::remove_file(&marker);
    }

    #[test]
    fn timeout_kills_slow_hook() {
        let entry = make_entry("UserPromptSubmit", "", PluginScope::User, "sleep 10", 1);
        let start = Instant::now();
        let outcome = run_hooks_sync(&[entry], "UserPromptSubmit", "", &json!({}), "/tmp", true);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "took too long: {elapsed:?}"
        );
        assert!(!outcome.blocked);
        assert!(
            outcome.warnings.iter().any(|w| w.contains("timed out")),
            "expected timeout warning, got {:?}",
            outcome.warnings
        );
    }
}
