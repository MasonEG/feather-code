//! Synchronous and asynchronous execution of plugin lifecycle hooks.

use crate::plugins::{HookEntry, PluginScope};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Aggregate outcome of running all matching hooks for an event.
#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    pub blocked: bool,
    pub reason: Option<String>,
    pub additional_context: Vec<String>,
    pub warnings: Vec<String>,
}

/// Match a hook `matcher` pattern against `target`.
///
/// - Empty string or `"*"` matches everything.
/// - Pipe-separated alternatives (`"Bash|Edit|Write"`) match if any alternative matches.
/// - Simple `*` wildcards inside an alternative (e.g. `"mcp__*"`, `"*Edit*"`) match
///   any sequence of zero or more characters.
pub fn matcher_matches(matcher: &str, target: &str) -> bool {
    let trimmed = matcher.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    for alt in trimmed.split('|') {
        let pat = alt.trim();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" || glob_match(pat, target) {
            return true;
        }
    }
    false
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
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
    let payload_str = payload.to_string();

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

            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(&hc.command);
            if !cwd.is_empty() && Path::new(cwd).is_dir() {
                cmd.current_dir(cwd);
            }
            cmd.env("FEATHER_PLUGIN_ROOT", &entry.plugin_root)
                .env("CLAUDE_PLUGIN_ROOT", &entry.plugin_root)
                .env("FEATHER_HOOK_EVENT", event)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    outcome.warnings.push(format!(
                        "Hook '{}' ({}) failed to start: {e}",
                        event, entry.plugin_id
                    ));
                    continue;
                }
            };

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload_str.as_bytes());
            }

            let stdout_handle = child.stdout.take().map(|mut r| {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let _ = r.read_to_end(&mut buf);
                    String::from_utf8_lossy(&buf).into_owned()
                })
            });
            let stderr_handle = child.stderr.take().map(|mut r| {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let _ = r.read_to_end(&mut buf);
                    String::from_utf8_lossy(&buf).into_owned()
                })
            });

            let timeout = Duration::from_secs(hc.timeout_secs.clamp(1, 120));
            let deadline = Instant::now() + timeout;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            outcome.warnings.push(format!(
                                "Hook '{}' ({}) timed out after {}s",
                                event,
                                entry.plugin_id,
                                timeout.as_secs()
                            ));
                            break None;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => {
                        outcome.warnings.push(format!(
                            "Hook '{}' ({}) wait error: {e}",
                            event, entry.plugin_id
                        ));
                        break None;
                    }
                }
            };

            let stdout = stdout_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default();
            let stderr = stderr_handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default();

            let Some(status) = status else {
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

/// Fire-and-forget execution of matching hooks on a detached background thread.
/// Returns immediately without spawning a thread if no eligible hooks match.
pub fn run_hooks_async(
    entries: Vec<HookEntry>,
    event: String,
    target: String,
    payload: Value,
    cwd: String,
    trusted_project: bool,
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
    std::thread::spawn(move || {
        let _ = run_hooks_sync(&entries, &event, &target, &payload, &cwd, trusted_project);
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
        let marker = std::env::temp_dir().join(format!(
            "feather-hook-untrusted-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let cmd = format!("touch '{}' && echo blocked >&2 && exit 2", marker.display());
        let entry = make_entry("UserPromptSubmit", "", PluginScope::Project, &cmd, 5);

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
        assert!(elapsed < Duration::from_secs(5), "took too long: {elapsed:?}");
        assert!(!outcome.blocked);
        assert!(
            outcome.warnings.iter().any(|w| w.contains("timed out")),
            "expected timeout warning, got {:?}",
            outcome.warnings
        );
    }
}
