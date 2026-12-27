//! Spawning: inheritance, permission modes, limits and undo.

use super::*;

#[test]
fn nested_workers_use_the_callers_profile_and_custom_prompt() {
    use crate::orchestrator_schema::SystemPromptPolicy;
    let dir = temp_dir("worker-prompt");
    let mut schema = default_schema();
    schema.max_depth = 3;
    schema.peer_messaging = false; // It adds to the prompt.
    schema.workers = vec![
        WorkerSlot {
            id: "lead".into(),
            source: AgentSource::Fixed,
            backend: "claude".into(),
            model: "lead-model".into(),
            system_prompt_policy: SystemPromptPolicy::Custom,
            system_prompt: "Lead prompt".into(),
            ..Default::default()
        },
        WorkerSlot {
            id: "helper".into(),
            source: AgentSource::SameAgent,
            system_prompt_policy: SystemPromptPolicy::Inherit,
            inherit_orchestrator_instructions: false,
            can_spawn: Some(Vec::new()),
            ..Default::default()
        },
    ];
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let orch = Orchestrator::in_process(OrchestratorOptions {
        schema,
        parent_ctx: test_ctx(&dir, &dir),
        spawner: Some(spawner),
        sock_path_override: Some(dir.join("orch.sock")),
        worktree_base_override: Some(dir.join("wt")),
        ..Default::default()
    });
    let lead = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id":"lead","prompt":"review"}),
        )
        .unwrap();
    let caller = Caller {
        id: Some(lead["id"].as_str().unwrap().into()),
        depth: 1,
    };
    orch.update_parent_system_prompt("New root prompt".into());
    let profiles = orch
        .inner
        .dispatch_rpc(&caller, "list_subagent_profiles", &json!({}))
        .unwrap();
    assert_eq!(profiles["profiles"][1]["model"], "lead-model");
    let task = json!({"slot_id":"helper","prompt":"check"});
    let child = orch
        .inner
        .dispatch_rpc(&caller, "spawn_subagent", &task)
        .unwrap();
    let leaf = Caller {
        id: Some(child["id"].as_str().unwrap().into()),
        depth: 2,
    };
    assert!(orch
        .inner
        .dispatch_rpc(&leaf, "spawn_subagent", &task)
        .unwrap_err()
        .contains("leaf worker"));
    orch.dispatch_rpc("spawn_subagent", &task).unwrap();
    {
        let starts = starts.lock().unwrap();
        assert_eq!(starts[1].system_prompt, "Lead prompt");
        assert_eq!(starts[2].system_prompt, "New root prompt");
    }
    orch.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn grandchildren_inherit_worktree_model_and_mode_from_their_caller() {
    let dir = temp_dir("inherit");
    let repo = dir.join("repo");
    init_repo(&repo);
    let mut schema = default_schema();
    schema.max_depth = 3;
    schema.workers = vec![
        WorkerSlot {
            id: "impl".into(),
            source: AgentSource::Fixed,
            backend: "claude".into(),
            model: "impl-model".into(),
            permission_mode: PermissionModePolicy::Override("acceptEdits".into()),
            worktree_isolation: true,
            ..Default::default()
        },
        WorkerSlot {
            id: "helper".into(),
            source: AgentSource::SameAgent,
            ..Default::default()
        },
        WorkerSlot {
            id: "wild".into(),
            source: AgentSource::Fixed,
            backend: "codex".into(),
            permission_mode: PermissionModePolicy::Override("danger-full-access".into()),
            worktree_isolation: true,
            ..Default::default()
        },
    ];
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &repo), None, spawner);
    let a = orch
        .dispatch_rpc("spawn_subagent", &json!({"slot_id": "impl", "prompt": "a"}))
        .unwrap();
    let wt = a["worktree_path"].as_str().unwrap();
    std::fs::write(Path::new(wt).join("new.txt"), "x").unwrap();
    for args in [&["add", "."][..], &["commit", "-m", "child work"]] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(wt)
            .output()
            .unwrap()
            .status
            .success());
    }

    let h = json!({"slot_id": "helper", "prompt": "h"});
    let h = as_child(&orch, &starts, 0, "spawn_subagent", h).unwrap();
    assert_eq!(h["cwd"], wt);
    assert_eq!(h["model"], "impl-model");
    assert_eq!(h["permission_mode"], "acceptEdits");

    // Its own worktree starts from the caller's commit, and its mode is capped at the caller's.
    let w = json!({"slot_id": "wild", "prompt": "w"});
    let w = as_child(&orch, &starts, 0, "spawn_subagent", w).unwrap();
    assert!(Path::new(w["worktree_path"].as_str().unwrap())
        .join("new.txt")
        .is_file());
    assert_eq!(w["permission_mode"], "workspace-write");

    // The nested, unchanged worktree goes; the one with a commit stays.
    orch.shutdown();
    let kept = orch.cleanup_worktrees();
    assert_eq!(
        kept.iter().map(|k| k.path.as_str()).collect::<Vec<_>>(),
        [wt]
    );
    assert!(!Path::new(w["worktree_path"].as_str().unwrap()).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn permission_modes_are_capped_across_backends() {
    let cap = |b: &str, m: &str, cb: &str, cm: &str| cap_permission_mode(b, m.into(), cb, cm);
    assert_eq!(cap("claude", "bypassPermissions", "claude", "plan"), "plan");
    assert_eq!(cap("claude", "plan", "claude", "bypassPermissions"), "plan");
    assert_eq!(
        cap("codex", "workspace-write", "claude", "default"),
        "read-only"
    );
    assert_eq!(
        cap("gemini", "yolo", "codex", "workspace-write"),
        "auto_edit"
    );
    assert_eq!(cap("acp", "auto", "claude", "auto"), "accept-edits");
    assert_eq!(
        cap("claude", "bypassPermissions", "acp", "auto"),
        "bypassPermissions"
    );
    assert_eq!(cap("claude", "default", "acp", "made-up"), "plan");
}

#[test]
fn a_spawn_in_flight_is_undone_by_shutdown_and_by_stop() {
    for shut_down in [true, false] {
        let dir = temp_dir("race");
        let repo = dir.join("repo");
        init_repo(&repo);
        let mut schema = default_schema();
        schema.workers[0].worktree_isolation = true;
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped2 = Arc::clone(&stopped);
        let (inner, starts, prompts) = make_mock_spawner(MockBehavior::HoldRunning);
        let gate = Arc::new(std::sync::Barrier::new(2));
        let gate2 = Arc::clone(&gate);
        struct Tracked(Arc<dyn Backend>, Arc<AtomicBool>);
        impl Backend for Tracked {
            fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
                self.0.send(text, atts)
            }
            fn respond(&self, id: &str, decision: &str) -> Result<(), String> {
                self.0.respond(id, decision)
            }
            fn interrupt(&self) -> Result<(), String> {
                Ok(())
            }
            fn stop(&self) {
                self.1.store(true, Ordering::Release);
            }
            fn pids(&self) -> Vec<u32> {
                Vec::new()
            }
        }
        let spawner: BackendSpawner = Arc::new(move |opts, emit| {
            gate2.wait(); // the backend is starting
            gate2.wait(); // the test has begun the stop
            Ok(Arc::new(Tracked(inner(opts, emit)?, Arc::clone(&stopped2))))
        });
        let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &repo), None, spawner);

        // An already open connection.
        let stream = UnixStream::connect(orch.sock_path()).unwrap();
        let token = orch.orchestrator_context().token;
        let request = |mut s: &UnixStream| {
            let req = json!({"id": 1, "token": token, "method": "spawn_subagent", "params": {"prompt": "p"}});
            writeln!(s, "{req}").unwrap();
        };
        let reply = |s: &UnixStream| {
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        request(&stream);
        gate.wait();
        std::thread::scope(|s| {
            if shut_down {
                s.spawn(|| orch.shutdown());
                while !orch.shutdown_flag().load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            } else {
                orch.stop_running("Stopped by you");
            }
            gate.wait();
            assert_eq!(reply(&stream)["ok"], false);
        });
        assert!(stopped.load(Ordering::Acquire));
        assert!(prompts.lock().unwrap().is_empty());
        assert!(orch.subagent_snapshots().is_empty());
        assert_eq!(orch.global_active_count(), 0);
        assert_eq!(std::fs::read_dir(dir.join("worktrees")).unwrap().count(), 0);

        if shut_down {
            request(&stream);
            assert!(reply(&stream)["error"]
                .as_str()
                .unwrap()
                .contains("shutting down"));
            assert_eq!(starts.lock().unwrap().len(), 1);
        }
        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn limit_and_depth_enforcement_matrix() {
    let dir = temp_dir("limits");
    let pctx = ParentContext {
        backend: "claude".into(),
        cwd: dir.to_string_lossy().into(),
        config_dir: dir.join("cfg"),
        ..Default::default()
    };

    // Case A: Default schema (concurrent_cap=10, session_limit=10) -> 10 succeed, 11th blocked
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, default_schema(), pctx.clone(), None, spawner);
        for i in 0..10 {
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                .unwrap();
            assert_eq!(r["status"], "running");
        }
        assert_eq!(orch.global_active_count(), 10);
        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 10"}))
            .unwrap_err();
        assert!(err.contains("Concurrent max cap reached"));
        assert_eq!(orch.global_active_count(), 10);
        orch.shutdown();
        assert_eq!(orch.global_active_count(), 0);
    }

    // Case B: Disabled concurrent cap with session_limit=14 -> 14 succeed, 15th blocked
    {
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = false;
        schema.concurrent_cap = 10;
        schema.session_limit = 14;
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
        for i in 0..14 {
            orch.dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                .unwrap();
        }
        assert_eq!(orch.global_active_count(), 14);
        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 14"}))
            .unwrap_err();
        assert!(err.contains("Per-session subagent limit reached"));
        assert_eq!(orch.global_active_count(), 14);
        orch.shutdown();
    }

    // Case C: Enabled concurrent_cap=10 with session_limit=15 -> 10 succeed, 11th blocked, after stop 11th succeeds
    {
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = true;
        schema.concurrent_cap = 10;
        schema.session_limit = 15;
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
        let mut ids = Vec::new();
        for i in 0..10 {
            let r = orch
                .dispatch_rpc("spawn_subagent", &json!({"prompt": format!("task {i}")}))
                .unwrap();
            ids.push(r["id"].as_str().unwrap().to_string());
        }
        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "task 10"}))
            .unwrap_err();
        assert!(err.contains("Concurrent max cap reached"));
        orch.stop_subagent(&ids[0]).unwrap();
        assert_eq!(orch.global_active_count(), 9);
        orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "task 11"}))
            .unwrap();
        assert_eq!(orch.global_active_count(), 10);
        orch.shutdown();
    }

    // Case D: session_limit=3 < concurrent_cap=10 -> 3 succeed, 4th blocked; per-slot limit enforced
    {
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = true;
        schema.concurrent_cap = 10;
        schema.session_limit = 3;
        schema.workers[0].session_limit = Some(2);
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
        orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "a"}))
            .unwrap();
        orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "b"}))
            .unwrap();
        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "c"}))
            .unwrap_err();
        assert!(err.contains("Slot 'worker' session limit reached"));
        assert_eq!(orch.global_active_count(), 2);
        orch.shutdown();
    }

    // Case E: max_depth enforcement
    {
        let mut schema = default_schema();
        schema.max_depth = 2;
        let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, schema, pctx.clone(), None, spawner);
        orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "d1"}))
            .unwrap();
        let d2 = as_child(&orch, &starts, 0, "spawn_subagent", json!({"prompt": "d2"})).unwrap();
        assert_eq!(d2["depth"], 2);
        // A caller-supplied depth or parent is ignored: this caller is at depth 2.
        let forged = json!({"prompt": "d3", "depth": 0, "parent_id": null});
        let err = as_child(&orch, &starts, 1, "spawn_subagent", forged).unwrap_err();
        assert!(err.contains("Max orchestration depth"));
        orch.shutdown();
    }

    // Case F: message_subagent limit re-check
    {
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = true;
        schema.concurrent_cap = 1;
        schema.session_limit = 5;
        let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
        let shared_global = Arc::new(AtomicUsize::new(0));
        let (orch, _) = start_test_orch(
            &dir,
            schema,
            pctx.clone(),
            Some(Arc::clone(&shared_global)),
            spawner,
        );
        let r = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "done fast"}))
            .unwrap();
        let sub_id = r["id"].as_str().unwrap().to_string();
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
        // Simulate another tab holding the global slot
        shared_global.store(1, Ordering::Release);
        let err = orch.message_subagent(&sub_id, "retry").unwrap_err();
        assert!(err.contains("Concurrent max cap reached"));
        assert_eq!(shared_global.load(Ordering::Acquire), 1);
        shared_global.store(0, Ordering::Release);
        orch.message_subagent(&sub_id, "now ok").unwrap();
        orch.shutdown();
    }

    // Case G: SendError rolls back global_active cleanly
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::SendError);
        let (orch, _) = start_test_orch(&dir, default_schema(), pctx, None, spawner);
        let err = orch
            .dispatch_rpc("spawn_subagent", &json!({"prompt": "will fail"}))
            .unwrap_err();
        assert!(err.contains("mock send failure"));
        assert_eq!(orch.global_active_count(), 0);
        assert_eq!(orch.session_active_count(), 0);
        orch.shutdown();
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agent_def_attachment_and_cross_backend_permission_normalization() {
    let dir = temp_dir("agentdef");
    let agents_dir = dir.join(".feather-code/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("auditor.md"),
        "---\nname: auditor\ndescription: Audits code\nmodel: gpt-5.4\neffort: high\npermissionMode: bypassPermissions\n---\nAlways verify invariants.",
    )
    .unwrap();

    let mut schema = default_schema();
    schema.workers = vec![
        WorkerSlot {
            id: "claude-auditor".into(),
            source: AgentSource::Fixed,
            backend: "claude".into(),
            agent_def: Some("auditor".into()),
            ..Default::default()
        },
        WorkerSlot {
            id: "codex-auditor".into(),
            source: AgentSource::Fixed,
            backend: "codex".into(),
            agent_def: Some("auditor".into()),
            ..Default::default()
        },
        WorkerSlot {
            id: "codex-plan".into(),
            source: AgentSource::Fixed,
            backend: "codex".into(),
            permission_mode: PermissionModePolicy::Inherit,
            ..Default::default()
        },
        WorkerSlot {
            id: "missing-agent".into(),
            source: AgentSource::SameAgent,
            agent_def: Some("does-not-exist".into()),
            ..Default::default()
        },
    ];

    let (spawner, starts, prompts) =
        make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
    let (orch, _) = start_test_orch(
        &dir,
        schema,
        ParentContext {
            backend: "claude".into(),
            model: "claude-sonnet-4-6".into(),
            mode: "plan".into(),
            cwd: dir.to_string_lossy().into(),
            cfg: crate::trust::trusting(&dir),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        None,
        spawner,
    );

    // Missing AgentDef fails loudly
    let err = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "missing-agent", "prompt": "hi"}),
        )
        .unwrap_err();
    assert!(err.contains("Configured agent definition 'does-not-exist' not found"));

    // Claude gets agents_json + opts.agent + fallbacks
    orch.dispatch_rpc(
        "spawn_subagent",
        &json!({"slot_id": "claude-auditor", "prompt": "audit A"}),
    )
    .unwrap();
    // Codex gets <agent_instructions> in prompt + danger-full-access from bypassPermissions
    orch.dispatch_rpc(
        "spawn_subagent",
        &json!({"slot_id": "codex-auditor", "prompt": "audit B"}),
    )
    .unwrap();
    // Codex inheriting parent's "plan" mode maps to "read-only"
    orch.dispatch_rpc(
        "spawn_subagent",
        &json!({"slot_id": "codex-plan", "prompt": "inspect C"}),
    )
    .unwrap();

    let recorded_starts = starts.lock().unwrap();
    assert_eq!(recorded_starts[0].backend, "claude");
    assert_eq!(recorded_starts[0].agent, "auditor");
    assert_eq!(recorded_starts[0].model, "gpt-5.4");
    assert_eq!(recorded_starts[0].effort, "high");
    assert_eq!(recorded_starts[0].permission_mode, "bypassPermissions");
    let agents_v: Value = serde_json::from_str(&recorded_starts[0].agents_json).unwrap();
    assert_eq!(agents_v["auditor"]["prompt"], "Always verify invariants.");

    assert_eq!(recorded_starts[1].backend, "codex");
    assert_eq!(recorded_starts[1].sandbox, "danger-full-access");
    assert_eq!(recorded_starts[1].model, "gpt-5.4");

    assert_eq!(recorded_starts[2].backend, "codex");
    assert_eq!(recorded_starts[2].sandbox, "read-only");
    assert_eq!(recorded_starts[2].model, "");

    let sent = prompts.lock().unwrap();
    assert!(!sent[0].contains("<agent_instructions"));
    assert!(sent[1].contains(
        "<agent_instructions name=\"auditor\">\nAlways verify invariants.\n</agent_instructions>"
    ));

    use crate::orchestrator_schema::resolve_permission_mode;
    assert_eq!(resolve_permission_mode("codex", "plan", ""), "read-only");
    assert_eq!(
        resolve_permission_mode("codex", "acceptEdits", ""),
        "workspace-write"
    );
    assert_eq!(
        resolve_permission_mode("codex", "bypassPermissions", ""),
        "danger-full-access"
    );
    assert_eq!(
        resolve_permission_mode("claude", "workspace-write", ""),
        "acceptEdits"
    );
    assert_eq!(
        resolve_permission_mode("claude", "yolo", ""),
        "bypassPermissions"
    );
    assert_eq!(
        resolve_permission_mode("gemini", "acceptEdits", ""),
        "auto_edit"
    );
    assert_eq!(
        resolve_permission_mode("gemini", "danger-full-access", ""),
        "yolo"
    );
    assert_eq!(
        resolve_permission_mode("acp", "acceptEdits", ""),
        "accept-edits"
    );
    assert_eq!(resolve_permission_mode("acp", "yolo", ""), "auto");

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_tab_concurrent_global_cap_stress() {
    let dir = temp_dir("multi-tab-stress");
    let pctx = ParentContext {
        backend: "claude".into(),
        cwd: dir.to_string_lossy().into(),
        config_dir: dir.join("cfg"),
        ..Default::default()
    };

    // Phase 1: two tabs sharing global_active with concurrent_cap = 5, 12 concurrent spawners
    {
        let shared_global = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = true;
        schema.concurrent_cap = 5;
        schema.session_limit = 10;

        let (spawner_a, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (spawner_b, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch_a, _) = start_test_orch(
            &dir,
            schema.clone(),
            pctx.clone(),
            Some(Arc::clone(&shared_global)),
            spawner_a,
        );
        let (orch_b, _) = start_test_orch(
            &dir,
            schema,
            pctx.clone(),
            Some(Arc::clone(&shared_global)),
            spawner_b,
        );
        let orch_a = Arc::new(orch_a);
        let orch_b = Arc::new(orch_b);

        let barrier = Arc::new(std::sync::Barrier::new(12));
        let mut handles = Vec::new();
        for i in 0..12 {
            let b = Arc::clone(&barrier);
            let target = if i % 2 == 0 {
                Arc::clone(&orch_a)
            } else {
                Arc::clone(&orch_b)
            };
            let g = Arc::clone(&shared_global);
            let pk = Arc::clone(&peak);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let res = target
                    .dispatch_rpc("spawn_subagent", &json!({"prompt": format!("stress {i}")}));
                let cur = g.load(Ordering::Acquire);
                pk.fetch_max(cur, Ordering::AcqRel);
                res
            }));
        }
        let mut ok_count = 0usize;
        let mut cap_err_count = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(_) => ok_count += 1,
                Err(e) if e.contains("Concurrent max cap reached") => cap_err_count += 1,
                Err(other) => panic!("unexpected error: {other}"),
            }
        }
        assert_eq!(ok_count, 5);
        assert_eq!(cap_err_count, 7);
        assert_eq!(shared_global.load(Ordering::Acquire), 5);
        assert!(peak.load(Ordering::Acquire) <= 5);
        assert_eq!(
            orch_a.session_active_count() + orch_b.session_active_count(),
            5
        );

        orch_a.shutdown();
        orch_b.shutdown();
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
    }

    // Phase 2: concurrent_cap_enabled = false with concurrent_cap = 2, session_limit = 6 per tab
    {
        let shared_global = Arc::new(AtomicUsize::new(0));
        let mut schema = default_schema();
        schema.concurrent_cap_enabled = false;
        schema.concurrent_cap = 2;
        schema.session_limit = 6;

        let (spawner_a, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (spawner_b, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch_a, _) = start_test_orch(
            &dir,
            schema.clone(),
            pctx.clone(),
            Some(Arc::clone(&shared_global)),
            spawner_a,
        );
        let (orch_b, _) = start_test_orch(
            &dir,
            schema,
            pctx,
            Some(Arc::clone(&shared_global)),
            spawner_b,
        );
        let orch_a = Arc::new(orch_a);
        let orch_b = Arc::new(orch_b);

        let barrier = Arc::new(std::sync::Barrier::new(14));
        let mut handles = Vec::new();
        for i in 0..14 {
            let b = Arc::clone(&barrier);
            let is_a = i < 7;
            let target = if is_a {
                Arc::clone(&orch_a)
            } else {
                Arc::clone(&orch_b)
            };
            handles.push(std::thread::spawn(move || {
                b.wait();
                (
                    is_a,
                    target.dispatch_rpc("spawn_subagent", &json!({"prompt": format!("nocap {i}")})),
                )
            }));
        }
        let mut a_ok = 0usize;
        let mut b_ok = 0usize;
        let mut sess_err = 0usize;
        for h in handles {
            let (is_a, res) = h.join().unwrap();
            match res {
                Ok(_) if is_a => a_ok += 1,
                Ok(_) => b_ok += 1,
                Err(e) if e.contains("Per-session subagent limit reached") => sess_err += 1,
                Err(other) => panic!("unexpected error: {other}"),
            }
        }
        assert_eq!(a_ok, 6);
        assert_eq!(b_ok, 6);
        assert_eq!(sess_err, 2);
        assert_eq!(shared_global.load(Ordering::Acquire), 12);

        orch_a.shutdown();
        orch_b.shutdown();
        assert_eq!(shared_global.load(Ordering::Acquire), 0);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Claude leads; it may start orchestrators on Codex, and only those may start workers, on Antigravity.
#[test]
fn a_team_can_mix_connections_by_role() {
    use crate::agent_catalog::AgentChoice;
    let dir = temp_dir("mixed-team");
    let mut schema = default_schema();
    schema.main_can_spawn = Some(vec!["orchestrator".into()]);
    schema.workers = vec![
        WorkerSlot {
            id: "orchestrator".into(),
            source: AgentSource::Catalog,
            catalog: vec![AgentChoice {
                backend: "codex".into(),
                ..Default::default()
            }],
            can_spawn: Some(vec!["worker".into()]),
            ..Default::default()
        },
        WorkerSlot {
            id: "worker".into(),
            source: AgentSource::Catalog,
            catalog: vec![
                AgentChoice {
                    backend: "antigravity".into(),
                    model: "ag-pro".into(),
                    ..Default::default()
                },
                AgentChoice {
                    backend: "antigravity".into(),
                    model: "ag-flash".into(),
                    ..Default::default()
                },
            ],
            can_spawn: Some(Vec::new()),
            ..Default::default()
        },
    ];
    let mut ctx = test_ctx(&dir, &dir);
    ctx.backend = "claude".into();
    ctx.model = "opus".into();
    ctx.effort = "max".into();
    ctx.cfg["cached_models"] = json!({"codex": ["gpt-test"]});
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, schema, ctx, None, spawner);

    let listed = orch
        .dispatch_rpc("list_subagent_profiles", &json!({}))
        .unwrap();
    let profiles = listed["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0]["choices"][0]["connection"], "codex");
    assert_eq!(profiles[0]["can_spawn"], json!(["worker"]));

    let e = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "worker", "prompt": "x"}),
        )
        .unwrap_err();
    assert!(
        e.contains("may not start") && e.contains("orchestrator"),
        "{e}"
    );
    let e = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"connection": "claude", "prompt": "x"}),
        )
        .unwrap_err();
    assert!(e.contains("does not offer"), "{e}");

    let lead = json!({"model": "gpt-test", "prompt": "plan"});
    let lead = orch.dispatch_rpc("spawn_subagent", &lead).unwrap();
    assert_eq!(lead["backend"], "codex");
    assert_eq!(lead["model"], "gpt-test");
    // Claude's effort is not carried over to another connection.
    assert_eq!(lead["effort"], "");

    let task = json!({"model": "ag-flash", "prompt": "build"});
    let worker = as_child(&orch, &starts, 0, "spawn_subagent", task.clone()).unwrap();
    assert_eq!(worker["backend"], "antigravity");
    assert_eq!(worker["model"], "ag-flash");
    let e = as_child(&orch, &starts, 1, "spawn_subagent", task).unwrap_err();
    assert!(e.contains("leaf worker"), "{e}");

    orch.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn choosing_a_connection_does_not_shed_an_agent_definitions_tool_limits() {
    let dir = temp_dir("def-limits");
    let agents = dir.join(".feather-code/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("reader.md"),
        "---\nname: reader\ndescription: Reads\nmodel: sonnet\ntools: [Read, Grep]\n---\nOnly read.",
    )
    .unwrap();
    let mut schema = default_schema();
    schema.workers[0].source = AgentSource::AnyConnection;
    schema.workers[0].agent_def = Some("reader".into());
    let mut ctx = test_ctx(&dir, &dir);
    ctx.backend = "claude".into();
    ctx.cfg = crate::trust::trusting(&dir);
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, schema, ctx, None, spawner);
    let e = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"connection": "codex", "prompt": "x"}),
        )
        .unwrap_err();
    assert!(e.contains("tool limits"), "{e}");
    let listed = orch
        .dispatch_rpc("list_subagent_profiles", &json!({}))
        .unwrap();
    let choices = listed["profiles"][0]["choices"].as_array().unwrap();
    assert!(!choices.iter().any(|c| c["connection"] == "codex"));
    orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "x"}))
        .unwrap();
    assert_eq!(starts.lock().unwrap()[0].model, "sonnet");
    orch.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}
