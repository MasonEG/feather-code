//! The local archive: a JSONL record of each conversation that feather-code keeps itself.
use super::*;

static ARCHIVE_SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_archive_session_key() -> String {
    let seq = ARCHIVE_SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("sess-{}-{seq}", std::process::id())
}

fn sanitize_archive_segment(s: &str, fallback: &str) -> String {
    let clean: String = s
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let clean = clean.trim_matches('.');
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean.to_string()
    }
}

#[derive(Clone, Debug)]
pub(super) struct ArchiveDelta {
    key: String,
    block: String,
    text: String,
    parent: Value,
}

impl Session {
    #[cfg(test)]
    pub fn set_local_archive_dir(&mut self, dir: Option<PathBuf>) {
        self.local_archive_dir = dir;
        self.archive_meta_written = false;
    }

    pub fn reset_archive_key_for_fork(&mut self) {
        self.archive_key.clear();
        self.archive_meta_written = false;
    }

    pub(super) fn ensure_archive_key(&mut self) {
        if self.archive_key.trim().is_empty() {
            let seq = ARCHIVE_SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            let prefix = if self.fork { "fork" } else { "sess" };
            let backend = sanitize_archive_segment(&self.backend, "session");
            self.archive_key = format!("{prefix}-{backend}-{}-{seq}", std::process::id());
        }
    }

    pub fn archive_path(&self) -> Option<PathBuf> {
        let base = self.local_archive_dir.as_ref()?;
        if self.archive_key.trim().is_empty() {
            return None;
        }
        let backend = sanitize_archive_segment(&self.backend, "unknown");
        let key = sanitize_archive_segment(&self.archive_key, "session");
        Some(base.join(backend).join(format!("{key}.jsonl")))
    }

    pub(super) fn append_archive_record(&self, record: &Value) {
        let Some(target) = self.archive_path() else {
            return;
        };
        let _ = crate::history::append_local_record(&target, record);
    }

    pub(super) fn write_archive_meta(&mut self) {
        if self.local_archive_dir.is_none() {
            return;
        }
        self.ensure_archive_key();
        let native_id = if self.resume.trim().is_empty() || self.fork {
            self.archive_key.as_str()
        } else {
            self.resume.trim()
        };
        let meta = json!({
            "type": "meta",
            "backend": self.backend,
            "native_id": native_id,
            "cwd": self.cwd,
            "title": self.title,
            "model": self.model,
            "updated_at": unix_now_secs(),
        });
        self.append_archive_record(&meta);
        self.archive_meta_written = true;
    }

    pub(super) fn flush_archive_deltas(&mut self) {
        let Some(buf) = self.archive_delta_buf.take() else {
            return;
        };
        if buf.text.is_empty() || self.local_archive_dir.is_none() {
            return;
        }
        if !self.archive_meta_written {
            self.write_archive_meta();
        }
        let mut rec = json!({
            // A Codex item can resume after an interleaved tool or message.
            "kind": if self.backend == "codex" { "delta" } else { "block" },
            "key": buf.key,
            "block": buf.block,
            "text": buf.text,
        });
        if !buf.parent.is_null() {
            rec["parent"] = buf.parent;
        }
        self.append_archive_record(&rec);
    }

    pub(super) fn archive_event(&mut self, ev: &Value) {
        if self.local_archive_dir.is_none() {
            return;
        }
        let kind = ev["kind"].as_str().unwrap_or("");
        if kind == "delta" {
            let key = ev["key"].as_str().unwrap_or("stream").to_string();
            let block = ev["block"].as_str().unwrap_or("text").to_string();
            let text = ev["text"].as_str().unwrap_or("");
            let parent = ev.get("parent").cloned().unwrap_or(Value::Null);
            if text.is_empty() {
                return;
            }
            if let Some(buf) = self.archive_delta_buf.as_mut() {
                if buf.key == key && buf.block == block && buf.parent == parent {
                    buf.text.push_str(text);
                    return;
                }
            }
            self.flush_archive_deltas();
            self.archive_delta_buf = Some(ArchiveDelta {
                key,
                block,
                text: text.to_string(),
                parent,
            });
            return;
        }

        if matches!(
            kind,
            "user" | "block" | "tool" | "tool_result" | "plan" | "result" | "error" | "note"
        ) {
            if self.backend == "codex"
                && kind == "block"
                && self
                    .archive_delta_buf
                    .as_ref()
                    .is_some_and(|b| ev["key"] == b.key && ev["parent"] == b.parent)
            {
                // A corrected final snapshot supersedes the buffered prefix.
                self.archive_delta_buf = None;
            }
            self.flush_archive_deltas();
            if !self.archive_meta_written {
                self.write_archive_meta();
            }
            let mut clean = ev.clone();
            if let Some(obj) = clean.as_object_mut() {
                obj.remove("generation");
                obj.remove("archive");
            }
            self.append_archive_record(&clean);
        } else if matches!(kind, "state") && matches!(ev["state"].as_str(), Some("idle" | "exited"))
        {
            self.flush_archive_deltas();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn codex_archive_keeps_interleaved_chunks_and_corrected_snapshots() {
        let tmp = temp_session_dir("codex-stream");
        let mut tab = Session::new(&json!({}));
        tab.backend = "codex".into();
        tab.set_local_archive_dir(Some(tmp.clone()));
        tab.ensure_archive_key();
        for ev in [
            json!({"kind":"user","text":"Test"}),
            json!({"kind":"delta","key":"1:a","text":"First "}),
            json!({"kind":"delta","key":"1:b","text":"obsolete"}),
            json!({"kind":"delta","key":"1:a","text":"answer"}),
            json!({"kind":"block","key":"1:b","text":"Second answer"}),
            json!({"kind":"result"}),
        ] {
            tab.archive_event(&ev);
        }
        let path = tab.archive_path().unwrap();
        let summary = crate::history::summarize_for_fork("codex", path.to_str().unwrap(), 2000);
        assert!(summary.contains("First answer"), "{summary}");
        assert!(summary.contains("Second answer"), "{summary}");
        assert!(!summary.contains("obsolete"), "{summary}");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn local_archive_emits_normalized_records_without_spam_or_failing_turns() {
        let tmp = temp_session_dir("archive");
        let cfg = json!({});

        for backend in ["claude", "codex", "antigravity", "acp"] {
            let mut tab = Session::new(&cfg);
            tab.backend = backend.into();
            tab.cwd = tmp.to_string_lossy().into_owned();
            tab.model = "test-model".into();
            tab.set_local_archive_dir(Some(tmp.clone()));
            let mock = MockBackend::new(false);
            tab.live = Some(mock);

            let emitted = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
            let e_clone = emitted.clone();
            let emit: Emit = Arc::new(move |v| e_clone.lock().unwrap().push(v));

            tab.draft = format!("Hello {backend}");
            tab.send(&cfg, emit.clone()).unwrap();

            // Simulate Desktop::event forwarding the emitted "user" event back into Session::event
            let user_ev = emitted
                .lock()
                .unwrap()
                .iter()
                .find(|v| v["kind"] == "user")
                .unwrap()
                .clone();
            tab.event(&user_ev, &cfg, emit.clone());

            tab.event(
                &json!({"kind": "init", "native_id": format!("{backend}-id-1")}),
                &cfg,
                emit.clone(),
            );
            // Stream deltas -> coalesced into one block without spamming disk
            tab.event(
                &json!({"kind": "delta", "key": "k1", "block": "text", "text": "Part 1 "}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "delta", "key": "k1", "block": "text", "text": "Part 2"}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "tool", "id": "t1", "name": "Read", "input": {"file_path": "a.rs"}}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "tool_result", "id": "t1", "content": "ok", "is_error": false}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "plan", "entries": [{"content": "step 1", "status": "completed"}]}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "note", "text": "Note text"}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "result", "duration_ms": 100, "cost": 0.01, "is_error": false}),
                &cfg,
                emit.clone(),
            );
            tab.event(
                &json!({"kind": "error", "text": "Minor err"}),
                &cfg,
                emit.clone(),
            );
            // Replayed events must never be re-archived
            tab.event(
                &json!({"kind": "note", "text": "Replayed only", "replay": true}),
                &cfg,
                emit.clone(),
            );

            let archive_file = tab.archive_path().unwrap();
            let replayed = std::cell::RefCell::new(Vec::new());
            crate::history::replay_for_backend(backend, archive_file.to_str().unwrap(), &|ev| {
                replayed.borrow_mut().push(ev)
            })
            .unwrap();
            let replayed = replayed.into_inner();

            assert_eq!(
                replayed.iter().filter(|v| v["kind"] == "user").count(),
                1,
                "user event must not be duplicated for {backend}"
            );
            let expected = if backend == "codex" { "delta" } else { "block" };
            let blocks: Vec<_> = replayed.iter().filter(|v| v["kind"] == expected).collect();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0]["text"], "Part 1 Part 2");
            assert!(replayed.iter().any(|v| v["kind"] == "tool"));
            assert!(replayed.iter().any(|v| v["kind"] == "tool_result"));
            assert!(replayed.iter().any(|v| v["kind"] == "plan"));
            assert!(replayed
                .iter()
                .any(|v| v["kind"] == "note" && v["text"] == "Note text"));
            assert!(replayed.iter().any(|v| v["kind"] == "result"));
            assert!(replayed.iter().any(|v| v["kind"] == "error"));
            assert!(!replayed.iter().any(|v| v["text"] == "Replayed only"));
        }

        // Disk failure (local_archive_dir points to a regular file) must not fail turns.
        let bad_dir = tmp.join("not-a-dir");
        std::fs::write(&bad_dir, b"file").unwrap();
        let mut resilient = Session::new(&cfg);
        resilient.set_local_archive_dir(Some(bad_dir));
        resilient.live = Some(MockBackend::new(false));
        resilient.draft = "Should succeed".into();
        resilient.send(&cfg, Arc::new(|_| {})).unwrap();

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reset_archive_key_for_fork_isolates_local_archive() {
        let tmp = temp_session_dir("fork-archive-iso");
        let cfg = json!({});

        // Seed an original archive file for "orig-123"
        let orig_path = tmp.join("codex").join("orig-123.jsonl");
        crate::history::append_local_record(
            &orig_path,
            &json!({"type": "meta", "backend": "codex", "native_id": "orig-123", "title": "Original"}),
        )
        .unwrap();
        crate::history::append_local_record(
            &orig_path,
            &json!({"kind": "user", "text": "Original message"}),
        )
        .unwrap();
        let orig_before = std::fs::read_to_string(&orig_path).unwrap();

        // Restore as a forked session and isolate its archive key
        let mut forked = Session::restore(
            &json!({
                "backend": "codex",
                "cwd": tmp.to_string_lossy(),
                "resume": "orig-123",
                "fork": true,
                "fork_context": "Prior context",
            }),
            &cfg,
        );
        forked.set_local_archive_dir(Some(tmp.clone()));
        forked.reset_archive_key_for_fork();
        assert!(forked.archive_path().is_none());

        forked.live = Some(MockBackend::new(false));
        forked.draft = "Forked turn 1".into();
        forked.send(&cfg, Arc::new(|_| {})).unwrap();

        let fork_path = forked
            .archive_path()
            .expect("fork should allocate a fresh archive path");
        assert_ne!(fork_path, orig_path);
        assert!(fork_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("fork-codex-")));

        // Original archive file is completely untouched
        let orig_after = std::fs::read_to_string(&orig_path).unwrap();
        assert_eq!(orig_before, orig_after);

        // A second fork allocates a distinct archive path (never collides)
        let mut forked2 = Session::restore(
            &json!({
                "backend": "codex",
                "cwd": tmp.to_string_lossy(),
                "resume": "orig-123",
                "fork": true,
                "fork_context": "Prior context",
            }),
            &cfg,
        );
        forked2.set_local_archive_dir(Some(tmp.clone()));
        forked2.reset_archive_key_for_fork();
        forked2.live = Some(MockBackend::new(false));
        forked2.draft = "Forked2 turn 1".into();
        forked2.send(&cfg, Arc::new(|_| {})).unwrap();
        let fork2_path = forked2.archive_path().unwrap();
        assert_ne!(fork2_path, orig_path);
        assert_ne!(fork2_path, fork_path);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_replayed_conversation_is_archived_once_and_a_cancelled_permission_forgotten() {
        let tmp = temp_session_dir("replay");
        let cfg = json!({"backend": "acp"});
        let emit: Emit = Arc::new(|_| {});
        let mut tab = Session::new(&cfg);
        tab.set_local_archive_dir(Some(tmp.clone()));
        tab.resume = "s1".into();
        assert!(tab.needs_agent_replay());
        tab.event(
            &json!({"kind": "user", "text": "old", "replay": true, "archive": true}),
            &cfg,
            emit.clone(),
        );
        // From disk: already there.
        tab.event(
            &json!({"kind": "user", "text": "disk", "replay": true}),
            &cfg,
            emit.clone(),
        );
        let saved = std::fs::read_to_string(tab.archive_path().unwrap()).unwrap();
        assert_eq!(saved.matches("\"old\"").count(), 1);
        assert!(!saved.contains("disk"));
        // Once it has been opened here, restarting the agent must not show it again.
        tab.event(
            &json!({"kind": "init", "native_id": "s1"}),
            &cfg,
            emit.clone(),
        );
        assert!(!tab.needs_agent_replay());

        tab.queue_main_permission(&json!({"request_id": "p1", "tool": "Run"}));
        tab.event(
            &json!({"kind": "permission_cancelled", "request_id": "p1"}),
            &cfg,
            emit,
        );
        assert!(tab.pending_main_perms.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
