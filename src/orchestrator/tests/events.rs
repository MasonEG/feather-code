//! Child events: status, permissions, hooks, usage.

use super::*;

#[test]
fn late_results_and_killed_children_get_the_right_status() {
    let dir = temp_dir("late");
    let (spawner, _, emits) = manual_spawner();
    let (orch, events) = start_test_orch(
        &dir,
        default_same_model(),
        test_ctx(&dir, &dir),
        None,
        spawner,
    );
    let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
    orch.stop_subagent(&a).unwrap();
    finish(&emits, 0, "too late");
    assert_eq!(status_of(&orch, &a), "stopped");
    // What it spent still reaches the session's total.
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "orch_event" && e["cost"] == 1.0));

    emits.lock().unwrap()[1].clone()(json!({"kind": "state", "state": "exited", "code": null}));
    assert_eq!(status_of(&orch, &b), "failed");
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cancelled_permission_request_is_dropped_and_reported() {
    let dir = temp_dir("perm-cancel");
    let (spawner, _, emits) = manual_spawner();
    let (orch, events) = start_test_orch(
        &dir,
        default_same_model(),
        test_ctx(&dir, &dir),
        None,
        spawner,
    );
    spawn(&orch, "a");
    let emit = emits.lock().unwrap()[0].clone();
    for id in ["r1", "r2"] {
        emit(json!({"kind": "permission", "request_id": id, "tool": "Bash"}));
    }
    emit(json!({"kind": "permission_cancelled", "request_id": "r1"}));
    emit(json!({"kind": "permission_cancelled", "request_id": "unknown"}));
    let left: Vec<String> = orch
        .pending_permissions()
        .into_iter()
        .map(|p| p.request_id)
        .collect();
    assert_eq!(left, ["r2"]);
    let events = events.lock().unwrap();
    let resolved: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "orch_permission_resolved")
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["request_id"], "r1");
    drop(events);
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_permission_answer_that_did_not_get_through_can_be_given_again() {
    struct Answers(Mutex<Vec<Result<(), String>>>);
    impl Backend for Answers {
        fn send(&self, _: &str, _: &[Attachment]) -> Result<(), String> {
            Ok(())
        }
        fn respond(&self, _: &str, _: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(0)
        }
        fn interrupt(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) {}
        fn pids(&self) -> Vec<u32> {
            Vec::new()
        }
    }
    let dir = temp_dir("perm-retry");
    let emits: Emits = Arc::default();
    let e2 = Arc::clone(&emits);
    let spawner: BackendSpawner = Arc::new(move |_, emit| {
        e2.lock().unwrap().push(emit);
        let gone = crate::backends::NOT_WAITING.to_string();
        Ok(Arc::new(Answers(Mutex::new(vec![
            Err("write failed".into()),
            Ok(()),
            Err(gone),
        ]))))
    });
    let (orch, events) = start_test_orch(
        &dir,
        default_same_model(),
        test_ctx(&dir, &dir),
        None,
        spawner,
    );
    let id = spawn(&orch, "a");
    let emit = emits.lock().unwrap()[0].clone();
    let resolved = || {
        let events = events.lock().unwrap();
        events
            .iter()
            .filter(|e| e["kind"] == "orch_permission_resolved")
            .count()
    };
    for r in ["r1", "r2"] {
        emit(json!({"kind": "permission", "request_id": r, "tool": "Bash"}));
    }

    assert!(orch.respond_permission(&id, "r1", "allow").is_err());
    assert_eq!((orch.pending_permissions().len(), resolved()), (2, 0));
    orch.respond_permission(&id, "r1", "allow").unwrap();
    assert_eq!((orch.pending_permissions().len(), resolved()), (1, 1));
    // The agent moved on: the request can never be answered, so it must not linger.
    assert!(orch.respond_permission(&id, "r2", "allow").is_err());
    assert_eq!((orch.pending_permissions().len(), resolved()), (0, 2));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subagent_start_and_stop_hooks_dispatch() {
    let dir = temp_dir("hooks");
    let plugin_dir = dir.join(".feather-code/plugins/guard-plugin");
    std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(
        plugin_dir.join(".feather-code/plugin.json"),
        r#"{"name": "guard-plugin"}"#,
    )
    .unwrap();

    let stop_marker = dir.join("stop_fired.txt");
    let hooks_json = json!({
        "hooks": {
            "SubagentStart": [
                {
                    "matcher": "blocked-slot",
                    "hooks": [{"type": "command", "command": "echo 'nope from hook' >&2; exit 2"}]
                },
                {
                    "matcher": "ctx-slot",
                    "hooks": [{"type": "command", "command": r#"printf '%s' '{"additionalContext":"HOOK_CTX_LINE"}'"#}]
                }
            ],
            "SubagentStop": [
                {
                    "matcher": "ctx-slot",
                    "hooks": [{"type": "command", "command": format!("cat > '{}'", stop_marker.display())}]
                }
            ]
        }
    });
    std::fs::write(
        plugin_dir.join("hooks/hooks.json"),
        serde_json::to_string_pretty(&hooks_json).unwrap(),
    )
    .unwrap();

    let mut schema = default_same_model();
    schema.workers = vec![
        WorkerSlot {
            id: "blocked-slot".into(),
            inherit_parent: true,
            ..Default::default()
        },
        WorkerSlot {
            id: "ctx-slot".into(),
            inherit_parent: true,
            ..Default::default()
        },
    ];

    // Untrusted project skips project hooks
    {
        let (spawner, _, prompts) =
            make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _) = start_test_orch(
            &dir,
            schema.clone(),
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                trusted_project: false,
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );
        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "blocked-slot", "prompt": "hi"}),
        )
        .unwrap();
        assert!(!stop_marker.exists());
        assert_eq!(prompts.lock().unwrap()[0], "hi");
        orch.shutdown();
    }

    // Trusted project runs SubagentStart (block + additionalContext) and SubagentStop
    {
        let (spawner, _, prompts) =
            make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            ParentContext {
                backend: "claude".into(),
                cwd: dir.to_string_lossy().into(),
                trusted_project: true,
                cfg: crate::trust::trusting(&dir),
                config_dir: dir.join("cfg"),
                ..Default::default()
            },
            None,
            spawner,
        );
        let err = orch
            .dispatch_rpc(
                "spawn_subagent",
                &json!({"slot_id": "blocked-slot", "prompt": "hi"}),
            )
            .unwrap_err();
        assert_eq!(err, "nope from hook");
        assert_eq!(orch.global_active_count(), 0);

        orch.dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "ctx-slot", "prompt": "run task"}),
        )
        .unwrap();
        assert!(prompts.lock().unwrap()[0].contains("HOOK_CTX_LINE"));
        let stop_payload: Value =
            eventually(|| serde_json::from_str(&std::fs::read_to_string(&stop_marker).ok()?).ok());
        assert_eq!(stop_payload["event"], "SubagentStop");
        assert_eq!(stop_payload["slot_id"], "ctx-slot");
        assert_eq!(stop_payload["status"], "completed");
        orch.shutdown();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_gemini_state_idle_and_exited_failure_mapping() {
    let dir = temp_dir("failures");
    let pctx = ParentContext {
        backend: "codex".into(),
        cwd: dir.to_string_lossy().into(),
        config_dir: dir.join("cfg"),
        ..Default::default()
    };

    // state: idle with failed: true -> failed
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::StateIdle { failed: true });
        let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
        let r = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "fail turn"}))
            .unwrap();
        let w = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"ids": [r["id"]], "wait_all": true}),
            )
            .unwrap();
        assert_eq!(w["completed"][0]["status"], "failed");
        assert_eq!(orch.global_active_count(), 0);
        orch.shutdown();
    }

    // state: idle with failed: false -> completed
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::StateIdle { failed: false });
        let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
        let r = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "ok turn"}))
            .unwrap();
        let w = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"ids": [r["id"]], "wait_all": true}),
            )
            .unwrap();
        assert_eq!(w["completed"][0]["status"], "completed");
        assert_eq!(w["completed"][0]["output"], "codex ok");
        orch.shutdown();
    }

    // state: exited with code != 0 -> failed
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::ExitedCrash { code: 127 });
        let (orch, _) = start_test_orch(&dir, default_same_model(), pctx, None, spawner);
        let r = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "crash"}))
            .unwrap();
        let w = orch
            .dispatch_rpc(
                "wait_subagents",
                &json!({"ids": [r["id"]], "wait_all": true}),
            )
            .unwrap();
        assert_eq!(w["completed"][0]["status"], "failed");
        assert_eq!(orch.global_active_count(), 0);
        orch.shutdown();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn telemetry_permissions_wait_partial_and_snapshots() {
    let dir = temp_dir("telemetry");
    let emits_by_sub: Arc<Mutex<Vec<(String, Emit)>>> = Arc::new(Mutex::new(Vec::new()));
    let responses: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let e_ref = Arc::clone(&emits_by_sub);
    let r_ref = Arc::clone(&responses);

    let spawner: BackendSpawner = Arc::new(move |opts, emit| {
        emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
        let prompt_slot = Arc::new(Mutex::new(Vec::new()));
        let resp_ref = Arc::clone(&r_ref);
        let e_clone = emit.clone();
        struct PermMock {
            emit: Emit,
            responses: Arc<Mutex<Vec<(String, String)>>>,
            prompts: Arc<Mutex<Vec<String>>>,
            emits_by_sub: Arc<Mutex<Vec<(String, Emit)>>>,
        }
        impl Backend for PermMock {
            fn send(&self, text: &str, _atts: &[Attachment]) -> Result<(), String> {
                self.prompts.lock().unwrap().push(text.to_string());
                self.emits_by_sub
                    .lock()
                    .unwrap()
                    .push((text.to_string(), self.emit.clone()));
                (self.emit)(json!({"kind": "state", "state": "running"}));
                if text == "ask-perm" {
                    (self.emit)(json!({
                        "kind": "permission",
                        "request_id": "req-42",
                        "tool": "Bash",
                        "reason": "run tests",
                        "input": {"command": "cargo test"},
                        "options": ["allow", "always", "deny"]
                    }));
                } else if text == "finish-fast" {
                    (self.emit)(json!({"kind": "result", "is_error": false, "text": "fast done"}));
                }
                Ok(())
            }
            fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
                self.responses
                    .lock()
                    .unwrap()
                    .push((request_id.to_string(), decision.to_string()));
                Ok(())
            }
            fn interrupt(&self) -> Result<(), String> {
                Ok(())
            }
            fn stop(&self) {}
            fn pids(&self) -> Vec<u32> {
                vec![1]
            }
        }
        let _ = opts;
        Ok(Arc::new(PermMock {
            emit: e_clone,
            responses: resp_ref,
            prompts: prompt_slot,
            emits_by_sub: Arc::clone(&e_ref),
        }))
    });

    let (orch, events) = start_test_orch(
        &dir,
        default_same_model(),
        ParentContext {
            backend: "claude".into(),
            model: "sonnet".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        None,
        spawner,
    );

    let r1 = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "ask-perm"}))
        .unwrap();
    let id1 = r1["id"].as_str().unwrap().to_string();
    let r2 = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "finish-fast"}))
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();

    // Permission was queued and emitted to parent_emit
    let perms = orch.pending_permissions();
    assert_eq!(perms.len(), 1);
    assert_eq!(perms[0].subagent_id, id1);
    assert_eq!(perms[0].request_id, "req-42");
    assert_eq!(perms[0].tool, "Bash");

    orch.respond_permission(&id1, "req-42", "allow").unwrap();
    assert!(orch.pending_permissions().is_empty());
    assert_eq!(
        *responses.lock().unwrap(),
        vec![("req-42".to_string(), "allow".to_string())]
    );

    // wait_subagents with wait_all: false returns immediately with id2 completed and id1 still running
    let partial = orch
        .dispatch_rpc(
            "wait_subagents",
            &json!({"ids": [id1, id2], "wait_all": false, "timeout_ms": 2000}),
        )
        .unwrap();
    assert_eq!(partial["timed_out"], false);
    assert_eq!(partial["completed"].as_array().unwrap().len(), 1);
    assert_eq!(partial["completed"][0]["id"], id2);
    assert_eq!(partial["still_running"], json!([id1]));

    // wait_subagents timeout while id1 is still running
    let timed = orch
        .dispatch_rpc(
            "wait_subagents",
            &json!({"ids": [id1], "wait_all": true, "timeout_ms": 30}),
        )
        .unwrap();
    assert_eq!(timed["timed_out"], true);
    assert_eq!(timed["still_running"], json!([id1]));

    // Snapshot helpers
    let slots = orch.active_slot_counts();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].active, 1);
    assert_eq!(slots[0].limit, 10);
    assert_eq!(orch.subagent_snapshots().len(), 2);
    assert_eq!(
        orch.orchestrator_context().sock_path,
        orch.socket_path_str()
    );
    let (slug, mut next_schema) = orch.schema_snapshot();
    assert_eq!(slug, "test-schema");
    next_schema.session_limit = 7;
    orch.update_schema("updated".into(), next_schema);
    assert_eq!(orch.schema_snapshot().0, "updated");
    assert!(orch.tab_id() > 0 || orch.tab_id() == 0);
    orch.update_parent_context(ParentContext {
        backend: "codex".into(),
        cwd: dir.to_string_lossy().into(),
        config_dir: dir.join("cfg"),
        ..Default::default()
    });

    {
        let evs = events.lock().unwrap();
        assert!(evs.iter().any(|e| e["kind"] == "orch_permission"));
        assert!(evs.iter().any(|e| e["kind"] == "orch_permission_resolved"));
        assert!(evs.iter().any(|e| e["kind"] == "orch_subagent"));
        assert!(evs.iter().any(|e| e["kind"] == "orch_event"));
    }

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subagent_stop_matches_agent_def_when_slot_id_differs() {
    let dir = temp_dir("stop-agent-def-matcher");
    let agents_dir = dir.join(".feather-code/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews\n---\nCheck carefully.",
    )
    .unwrap();

    let plugin_dir = dir.join(".feather-code/plugins/agent-matcher");
    std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(
        plugin_dir.join(".feather-code/plugin.json"),
        r#"{"name": "agent-matcher"}"#,
    )
    .unwrap();

    let start_marker = dir.join("start_hit.txt");
    let stop_marker = dir.join("stop_hit.txt");
    let hooks_json = json!({
        "hooks": {
            "SubagentStart": [{
                "matcher": "reviewer",
                "hooks": [{"type": "command", "command": format!("echo start > '{}'", start_marker.display())}]
            }],
            "SubagentStop": [{
                "matcher": "reviewer",
                "hooks": [{"type": "command", "command": format!("echo stop > '{}'", stop_marker.display())}]
            }]
        }
    });
    std::fs::write(
        plugin_dir.join("hooks/hooks.json"),
        serde_json::to_string_pretty(&hooks_json).unwrap(),
    )
    .unwrap();

    let mut schema = default_same_model();
    schema.workers = vec![WorkerSlot {
        id: "custom-slot".into(),
        inherit_parent: true,
        agent_def: Some("reviewer".into()),
        ..Default::default()
    }];

    let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
    let (orch, _) = start_test_orch(
        &dir,
        schema,
        ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            cfg: crate::trust::trusting(&dir),
            trusted_project: true,
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        None,
        spawner,
    );

    orch.dispatch_rpc(
        "spawn_subagent",
        &json!({"slot_id": "custom-slot", "prompt": "review"}),
    )
    .unwrap();
    assert!(
        start_marker.is_file(),
        "SubagentStart should match agent_def"
    );
    // SubagentStop should match agent_def too; it runs in the background.
    eventually(|| stop_marker.is_file().then_some(()));

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn budget_exceeded_gate_and_child_cost_usage_forwarding() {
    let dir = temp_dir("budget-gate");
    let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
    let emits_ref = Arc::clone(&emits);

    let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
        emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
        emits_ref.lock().unwrap().push(emit.clone());
        struct CostMock {
            emit: Emit,
        }
        impl Backend for CostMock {
            fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                (self.emit)(json!({"kind": "state", "state": "running"}));
                (self.emit)(json!({
                    "kind": "result",
                    "is_error": false,
                    "total_cost_usd": 0.125,
                    "usage": {"input_tokens": 300, "output_tokens": 75}
                }));
                Ok(())
            }
            fn respond(&self, _r: &str, _d: &str) -> Result<(), String> {
                Ok(())
            }
            fn interrupt(&self) -> Result<(), String> {
                Ok(())
            }
            fn stop(&self) {}
            fn pids(&self) -> Vec<u32> {
                vec![1]
            }
        }
        Ok(Arc::new(CostMock { emit }))
    });

    let (orch, events) = start_test_orch(
        &dir,
        default_same_model(),
        ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        None,
        spawner,
    );

    assert!(!orch.is_budget_exceeded());
    let spawned = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "run once"}))
        .unwrap();
    let sub_id = spawned["id"].as_str().unwrap().to_string();

    // Check forwarded cost and usage on orch_event
    {
        let evs = events.lock().unwrap();
        let res_ev = evs
            .iter()
            .find(|e| e["kind"] == "orch_event" && e["event"]["kind"] == "result")
            .expect("expected forwarded result orch_event");
        assert_eq!(res_ev["cost"], 0.125);
        assert_eq!(res_ev["event"]["cost"], 0.125);
        assert_eq!(res_ev["usage"]["input_tokens"], 300);
        assert_eq!(res_ev["event"]["usage"]["output_tokens"], 75);
    }

    // Trip budget gate -> blocks both spawn_subagent and message_subagent
    orch.set_budget_exceeded(true);
    assert!(orch.is_budget_exceeded());
    let spawn_err = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "blocked"}))
        .unwrap_err();
    assert!(spawn_err.contains("budget cap exceeded"));
    let msg_err = orch.message_subagent(&sub_id, "blocked").unwrap_err();
    assert!(msg_err.contains("budget cap exceeded"));

    // Clear budget gate -> messaging resumes cleanly
    orch.set_budget_exceeded(false);
    assert!(!orch.is_budget_exceeded());
    orch.message_subagent(&sub_id, "resumed").unwrap();

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
