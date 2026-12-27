//! Keys, filtering and reopening of saved conversations.
use crate::Session;
use serde_json::Value;

pub fn backend_tag(backend: &str) -> &str {
    match backend {
        "antigravity" => "agy",
        "openrouter" => "or",
        "huggingface" => "hf",
        "" => "claude",
        other => other.strip_prefix("api-").unwrap_or(other),
    }
}

pub fn encode_saved_key(backend: &str, native_id: &str) -> String {
    let b = if backend.trim().is_empty() {
        "claude"
    } else {
        backend.trim()
    };
    format!("{b}:{native_id}")
}

pub fn parse_saved_key(key: &str) -> (Option<&str>, &str) {
    if let Some((prefix, rest)) = key.split_once(':') {
        // Any name will do: the archive may hold chats of an agent this version no longer runs.
        let is_name = !prefix.is_empty()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        if is_name && !rest.is_empty() {
            return (Some(prefix), rest);
        }
    }
    (None, key)
}

pub fn saved_matches_filter(
    title: &str,
    raw_title: &str,
    cwd: &str,
    backend: &str,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let q = query.to_lowercase();
    title.to_lowercase().contains(&q)
        || raw_title.to_lowercase().contains(&q)
        || cwd.to_lowercase().contains(&q)
        || backend.to_lowercase().contains(&q)
        || backend_tag(backend).to_lowercase().contains(&q)
}

pub fn prepare_saved_session(
    item: &Value,
    title: String,
    fork: bool,
    cfg: &Value,
    summarize_fork: &dyn Fn(&str, &str) -> String,
) -> Session {
    let item_backend = item["backend"].as_str().unwrap_or("claude");
    let mut session = Session::restore(item, cfg);
    session.title = title;
    if fork {
        session.fork = true;
        session.reset_archive_key_for_fork();
        session.title = format!("Fork · {}", session.title);
        if item_backend != "claude" {
            session.resume.clear();
            let path = item["path"].as_str().unwrap_or("");
            session.fork_context = summarize_fork(item_backend, path);
        }
    }
    session
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_key_encoding_parsing_and_filter_work_across_backends() {
        assert_eq!(backend_tag("claude"), "claude");
        assert_eq!(backend_tag("codex"), "codex");
        assert_eq!(backend_tag("antigravity"), "agy");
        assert_eq!(backend_tag("acp"), "acp");

        let k_codex = encode_saved_key("codex", "cx-42");
        assert_eq!(k_codex, "codex:cx-42");
        assert_eq!(parse_saved_key(&k_codex), (Some("codex"), "cx-42"));
        assert_eq!(parse_saved_key("plain-uuid-123"), (None, "plain-uuid-123"));
        assert_eq!(
            parse_saved_key("antigravity:agy-9"),
            (Some("antigravity"), "agy-9")
        );
        assert_eq!(parse_saved_key("retired:r-1"), (Some("retired"), "r-1"));

        assert!(saved_matches_filter(
            "Fix bug",
            "Fix bug",
            "/work/app",
            "codex",
            "codex"
        ));
        assert!(saved_matches_filter(
            "Design UI",
            "Design UI",
            "/work/app",
            "antigravity",
            "agy"
        ));
        assert!(saved_matches_filter(
            "Design UI",
            "Design UI",
            "/work/app",
            "antigravity",
            "app"
        ));
        assert!(!saved_matches_filter(
            "Design UI",
            "Design UI",
            "/work/app",
            "antigravity",
            "codex"
        ));
    }

    #[test]
    fn prepare_saved_session_forks_claude_with_resume_and_non_claude_with_context() {
        let cfg = json!({});
        let claude_item = json!({
            "backend": "claude",
            "native_id": "cl-1",
            "cwd": "/tmp",
            "path": "/tmp/.claude/projects/p/cl-1.jsonl",
            "title": "Claude chat"
        });
        let cl_fork =
            prepare_saved_session(&claude_item, "Claude chat".into(), true, &cfg, &|_, _| {
                panic!("claude fork should use native --fork-session")
            });
        assert!(cl_fork.fork);
        assert_eq!(cl_fork.resume, "cl-1");
        assert!(cl_fork.fork_context.is_empty());
        assert_eq!(cl_fork.title, "Fork · Claude chat");

        let codex_item = json!({
            "backend": "codex",
            "native_id": "cx-1",
            "cwd": "/tmp",
            "path": "/tmp/codex/rollout-1.jsonl",
            "title": "Codex chat"
        });
        let cx_fork =
            prepare_saved_session(&codex_item, "Codex chat".into(), true, &cfg, &|b, p| {
                format!("Summary from {b}:{p}")
            });
        assert!(cx_fork.fork);
        assert!(cx_fork.resume.is_empty());
        assert_eq!(
            cx_fork.fork_context,
            "Summary from codex:/tmp/codex/rollout-1.jsonl"
        );
        assert_eq!(cx_fork.title, "Fork · Codex chat");
    }

    #[test]
    fn forked_saved_session_writes_to_isolated_local_archive() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let archive_dir = std::env::temp_dir().join(format!(
            "feather-actions-fork-archive-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&archive_dir).unwrap();

        let cfg = json!({});
        let emit: crate::Emit = std::sync::Arc::new(|_| {});

        // Simulate original Claude and Codex sessions and their local archive files.
        for (backend, orig_id) in [("claude", "orig-cl-1"), ("codex", "orig-cx-1")] {
            let item = json!({
                "backend": backend,
                "native_id": orig_id,
                "cwd": "/tmp",
                "path": format!("/tmp/{orig_id}.jsonl"),
                "title": "Original chat"
            });

            let mut orig =
                prepare_saved_session(&item, "Original chat".into(), false, &cfg, &|_, _| {
                    String::new()
                });
            orig.set_local_archive_dir(Some(archive_dir.clone()));
            orig.event(
                &json!({"kind": "block", "key": "k1", "block": "text", "text": "original turn"}),
                &cfg,
                emit.clone(),
            );
            let orig_path = orig.archive_path().expect("original archive path");
            assert_eq!(
                orig_path,
                archive_dir.join(backend).join(format!("{orig_id}.jsonl"))
            );
            let orig_before = std::fs::read_to_string(&orig_path).unwrap();

            let mut forked =
                prepare_saved_session(&item, "Original chat".into(), true, &cfg, &|b, p| {
                    format!("Context {b}:{p}")
                });
            forked.set_local_archive_dir(Some(archive_dir.clone()));
            // Before any event, archive_path() must NOT point to orig_path.
            assert_ne!(forked.archive_path().as_ref(), Some(&orig_path));

            forked.event(
                &json!({"kind": "block", "key": "k2", "block": "text", "text": "forked turn"}),
                &cfg,
                emit.clone(),
            );
            let fork_path = forked.archive_path().expect("fork archive path");
            assert_ne!(fork_path, orig_path);
            assert!(fork_path.is_file());
            let fork_content = std::fs::read_to_string(&fork_path).unwrap();
            assert!(fork_content.contains("forked turn"));

            // Original archive file must remain completely untouched.
            let orig_after = std::fs::read_to_string(&orig_path).unwrap();
            assert_eq!(orig_before, orig_after);
            assert!(!orig_after.contains("forked turn"));
        }

        let _ = std::fs::remove_dir_all(&archive_dir);
    }
}
