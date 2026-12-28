//! Spawning: inheritance, permission modes, limits and undo.

use super::*;

#[test]
fn nested_workers_use_the_callers_profile_and_only_starters_get_the_instructions() {
    let dir = temp_dir("worker-prompt");
    let mut team = TeamPlan::of(vec![
        WorkerSlot {
            id: "lead".into(),
            source: AgentSource::Fixed,
            backend: "claude".into(),
            model: "lead-model".into(),
            can_spawn: vec!["helper".into()],
            ..Default::default()
        },
        WorkerSlot {
            id: "helper".into(),
            ..Default::default()
        },
    ]);
    team.instructions = "Plan first.".into();
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let orch = Orchestrator::in_process(OrchestratorOptions {
        team,
        parent_ctx: test_ctx(&dir, &dir),
        spawner: Some(spawner),
        sock_path_override: Some(dir.join("orch.sock")),
        worktree_base_override: Some(dir.join("wt")),
        ..Default::default()
    });
    let task = json!({"slot_id":"lead","prompt":"review"});
    let lead = orch.dispatch_rpc("spawn_subagent", &task).unwrap();
    let caller = Caller {
        id: Some(lead["id"].as_str().unwrap().into()),
        depth: 1,
    };
    let profiles = orch
        .inner
        .dispatch_rpc(&caller, "list_subagent_profiles", &json!({}))
        .unwrap();
    let profiles = profiles["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(
        (&profiles[0]["id"], &profiles[0]["model"]),
        (&json!("helper"), &json!("lead-model"))
    );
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
        .contains("does not let you start agents"));
    {
        let starts = starts.lock().unwrap();
        assert!(starts[0].system_prompt.contains("Plan first."));
        assert!(!starts[1].system_prompt.contains("Plan first."));
    }
    orch.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn grandchildren_inherit_worktree_model_and_mode_from_their_caller() {
    let dir = temp_dir("inherit");
    let repo = dir.join("repo");
    init_repo(&repo);
    write_agent(
        &repo,
        "impl",
        "permissionMode: acceptEdits\nisolation: worktree",
    );
    write_agent(
        &repo,
        "wild",
        "permissionMode: bypassPermissions\nisolation: worktree",
    );
    let team = TeamPlan::of(vec![
        WorkerSlot {
            id: "impl".into(),
            source: AgentSource::Fixed,
            backend: "claude".into(),
            model: "impl-model".into(),
            agent_def: Some("impl".into()),
            can_spawn: vec!["helper".into(), "wild".into()],
            ..Default::default()
        },
        WorkerSlot {
            id: "helper".into(),
            ..Default::default()
        },
        WorkerSlot {
            id: "wild".into(),
            source: AgentSource::Fixed,
            backend: "codex".into(),
            agent_def: Some("wild".into()),
            ..Default::default()
        },
    ]);
    let mut ctx = test_ctx(&dir, &repo);
    ctx.cfg = crate::trust::trusting(&repo);
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, team, ctx, spawner);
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
        cap("antigravity", "auto", "codex", "workspace-write"),
        "accept-edits"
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
        let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(10), test_ctx(&dir, &repo), spawner);

        // An already open connection.
        let stream = UnixStream::connect(orch.sock_path()).unwrap();
        let token = orch.orchestrator_context().token;
        let request = |mut s: &UnixStream| {
            let req = json!({"id": 1, "token": token, "method": "spawn_subagent", "params": {"prompt": "p", "worktree": true}});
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
        assert_eq!(orch.session_active_count(), 0);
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
fn each_agent_has_its_own_limit_and_teams_a_depth() {
    let dir = temp_dir("limits");
    let ctx = test_ctx(&dir, &dir);
    let task = |slot: &str| json!({"slot_id": slot, "prompt": "p"});
    let slot = |id: &str, limit: usize| WorkerSlot {
        id: id.into(),
        limit,
        ..Default::default()
    };

    // A full slot leaves the others open, and a stopped agent makes room.
    let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let team = TeamPlan::of(vec![slot("two", 2), slot("one", 1)]);
    let (orch, _) = start_test_orch(&dir, team, ctx.clone(), spawner);
    let first = orch.dispatch_rpc("spawn_subagent", &task("two")).unwrap();
    orch.dispatch_rpc("spawn_subagent", &task("two")).unwrap();
    let err = orch
        .dispatch_rpc("spawn_subagent", &task("two"))
        .unwrap_err();
    assert!(
        err.contains("limit for 'two' is reached (2/2 running)"),
        "{err}"
    );
    orch.dispatch_rpc("spawn_subagent", &task("one")).unwrap();
    let id = first["id"].as_str().unwrap();
    orch.stop_subagent(id).unwrap();
    assert_eq!(orch.session_active_count(), 2);
    orch.dispatch_rpc("spawn_subagent", &task("two")).unwrap();
    orch.shutdown();
    assert_eq!(orch.session_active_count(), 0);

    // Depth.
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let team = TeamPlan::of_one(10).open(2);
    let (orch, _) = start_test_orch(&dir, team, ctx.clone(), spawner);
    spawn(&orch, "d1");
    let d2 = as_child(&orch, &starts, 0, "spawn_subagent", json!({"prompt": "d2"})).unwrap();
    assert_eq!(d2["depth"], 2);
    // A caller-supplied depth or parent is ignored: this caller is at depth 2.
    let forged = json!({"prompt": "d3", "depth": 0, "parent_id": null});
    let err = as_child(&orch, &starts, 1, "spawn_subagent", forged).unwrap_err();
    assert!(err.contains("Max orchestration depth"));
    orch.shutdown();

    // A start that fails does not take up a place.
    let (spawner, _, _) = make_mock_spawner(MockBehavior::SendError);
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(1), ctx.clone(), spawner);
    for _ in 0..2 {
        let err = orch
            .dispatch_rpc("spawn_subagent", &task("worker"))
            .unwrap_err();
        assert!(err.contains("mock send failure"));
        assert_eq!(orch.session_active_count(), 0);
    }
    orch.shutdown();

    // No team.
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, TeamPlan::default(), ctx, spawner);
    let err = orch
        .dispatch_rpc("spawn_subagent", &task("worker"))
        .unwrap_err();
    assert!(err.contains("has no team"), "{err}");
    assert!(starts.lock().unwrap().is_empty());
    orch.shutdown();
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

    let slot = |id: &str, backend: &str, agent: Option<&str>| WorkerSlot {
        id: id.into(),
        source: AgentSource::Fixed,
        backend: backend.into(),
        agent_def: agent.map(str::to_string),
        ..Default::default()
    };
    let auditor = |id: &str, backend: &str| WorkerSlot {
        model: "gpt-5.4".into(),
        effort: "high".into(),
        ..slot(id, backend, Some("auditor"))
    };
    let team = TeamPlan::of(vec![
        auditor("claude-auditor", "claude"),
        auditor("codex-auditor", "codex"),
        slot("codex-plan", "codex", None),
        slot("missing-agent", "claude", Some("does-not-exist")),
    ]);

    let (spawner, starts, prompts) =
        make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
    let (orch, _) = start_test_orch(
        &dir,
        team,
        ParentContext {
            backend: "claude".into(),
            model: "claude-sonnet-4-6".into(),
            mode: "plan".into(),
            cwd: dir.to_string_lossy().into(),
            cfg: crate::trust::trusting(&dir),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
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

    use crate::permission_modes::resolve_permission_mode;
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
        resolve_permission_mode("acp", "acceptEdits", ""),
        "accept-edits"
    );
    assert_eq!(resolve_permission_mode("acp", "yolo", ""), "auto");

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn spawns_at_the_same_time_never_pass_the_limit() {
    let dir = temp_dir("limit-stress");
    let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(5), test_ctx(&dir, &dir), spawner);
    let barrier = std::sync::Barrier::new(12);
    let results: Vec<_> = std::thread::scope(|s| {
        let all: Vec<_> = (0..12)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    orch.dispatch_rpc("spawn_subagent", &json!({"prompt": "p"}))
                })
            })
            .collect();
        all.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let refused: Vec<_> = results.into_iter().filter_map(Result::err).collect();
    assert_eq!(refused.len(), 7);
    assert!(refused.iter().all(|e| e.contains("limit for 'worker'")));
    assert_eq!(orch.session_active_count(), 5);
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Claude leads; it may start orchestrators on Codex, and only those may start workers, on Antigravity.
#[test]
fn a_team_can_mix_connections_by_role() {
    let dir = temp_dir("mixed-team");
    let mut team = TeamPlan::of(vec![
        WorkerSlot {
            id: "orchestrator".into(),
            source: AgentSource::Connection,
            backend: "codex".into(),
            can_spawn: vec!["worker".into()],
            ..Default::default()
        },
        WorkerSlot {
            id: "worker".into(),
            source: AgentSource::Connection,
            backend: "antigravity".into(),
            ..Default::default()
        },
    ]);
    team.main_can_spawn = vec!["orchestrator".into()];
    let mut ctx = test_ctx(&dir, &dir);
    ctx.backend = "claude".into();
    ctx.model = "opus".into();
    ctx.effort = "max".into();
    ctx.cfg["cached_models"] = json!({"codex": ["gpt-test"], "antigravity": ["ag-flash"]});
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, team, ctx, spawner);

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
    assert!(e.contains("runs on the connection 'codex' only"), "{e}");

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
    assert!(e.contains("does not let you start agents"), "{e}");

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
    let mut team = TeamPlan::of_one(10);
    team.workers[0].source = AgentSource::AnyConnection;
    team.workers[0].agent_def = Some("reader".into());
    let mut ctx = test_ctx(&dir, &dir);
    ctx.backend = "claude".into();
    ctx.cfg = crate::trust::trusting(&dir);
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(&dir, team, ctx, spawner);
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
