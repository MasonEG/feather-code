//! Waiting, messaging, unloading and budget stops.

use super::*;

#[test]
fn wait_without_ids_returns_each_result_once_per_caller() {
    let dir = temp_dir("wait-once");
    let (spawner, _, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(10), test_ctx(&dir, &dir), spawner);
    let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
    let wait = || {
        orch.dispatch_rpc("wait_subagents", &json!({"timeout_ms": 30}))
            .unwrap()
    };

    finish(&emits, 0, "first");
    assert_eq!(wait()["completed"][0]["id"], a.as_str());
    let again = wait();
    assert_eq!(
        again["timed_out"], true,
        "the old result must not end the next wait"
    );
    assert_eq!(again["completed"], json!([]));
    assert_eq!(again["still_running"], json!([b]));
    // Asking by id still returns it, and nothing left to wait for returns at once.
    let by_id = orch
        .dispatch_rpc("wait_subagents", &json!({"ids": [a]}))
        .unwrap();
    assert_eq!(by_id["completed"][0]["output"], "first");
    finish(&emits, 1, "second");
    let result = wait();
    assert_eq!(result["completed"][0]["id"], b.as_str());
    assert_eq!(wait()["timed_out"], false);

    // A result the caller never received is handed out again.
    orch.inner.undeliver(&Caller::default(), &result);
    assert_eq!(wait()["completed"][0]["id"], b.as_str());

    // A new turn starts clean and counts as new.
    orch.message_subagent(&a, "more").unwrap();
    let snap = orch.subagent_snapshots().remove(0);
    assert_eq!(snap.output, "");
    assert_ne!(snap.duration_ms, 7);
    finish(&emits, 0, "third");
    assert_eq!(wait()["completed"][0]["output"], "third");
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn idle_children_are_unloaded_and_resumed_only_when_possible() {
    let dir = temp_dir("idle");
    let mut team = TeamPlan::of_one(10);
    team.add(WorkerSlot {
        id: "other".into(),
        source: AgentSource::Fixed,
        backend: "acp".into(),
        ..Default::default()
    });
    let (spawner, starts, emits) = manual_spawner();
    let (orch, events) = start_test_orch(&dir, team, test_ctx(&dir, &dir), spawner);
    let loaded = |orch: &Orchestrator| {
        let st = orch.inner.state.0.lock().unwrap();
        st.subagents
            .iter()
            .filter(|r| r.live.is_some())
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    };

    let acp = json!({"slot_id": "other", "prompt": "p"});
    let acp = orch.dispatch_rpc("spawn_subagent", &acp).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    finish(&emits, 0, "acp");
    let mut ids = Vec::new();
    for n in 1..=MAX_IDLE_LIVE + 1 {
        ids.push(
            orch.dispatch_rpc(
                "spawn_subagent",
                &json!({"slot_id": "worker", "prompt": "p"}),
            )
            .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
        finish(&emits, n, "done");
    }
    assert_eq!(loaded(&orch), ids[1..]);

    // The exit of an unloaded process is expected and does not turn its result into a failure.
    emits.lock().unwrap()[1].clone()(json!({"kind": "state", "state": "exited", "code": 143}));
    assert_eq!(status_of(&orch, &ids[0]), "completed");

    assert!(orch
        .message_subagent(&acp, "hi")
        .unwrap_err()
        .contains("cannot be resumed"));
    orch.message_subagent(&ids[0], "hi").unwrap();
    assert_eq!(starts.lock().unwrap().last().unwrap().resume, "native-1");
    assert!(loaded(&orch).contains(&ids[0]));
    // The new process counts its cost from zero; the total must not drop.
    finish(&emits, MAX_IDLE_LIVE + 2, "again");
    let last_cost = events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|e| e["cost"].as_f64());
    assert_eq!(last_cost, Some(2.0));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn budget_cap_stops_running_children() {
    let dir = temp_dir("budget-stop");
    let (spawner, _, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(10), test_ctx(&dir, &dir), spawner);
    let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
    finish(&emits, 0, "done");
    orch.set_budget_exceeded(true);
    assert_eq!(status_of(&orch, &a), "completed");
    assert_eq!(status_of(&orch, &b), "stopped");
    assert_eq!(orch.session_active_count(), 0);
    assert!(orch.subagent_snapshots()[1]
        .error
        .as_ref()
        .unwrap()
        .contains("budget cap"));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn message_subagent_counts_again_respects_the_limit_and_refires_the_stop_hook() {
    let dir = temp_dir("msg-stop-hook");
    let plugin_dir = dir.join(".feather-code/plugins/stop-counter");
    std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(
        plugin_dir.join(".feather-code/plugin.json"),
        r#"{"name": "stop-counter"}"#,
    )
    .unwrap();

    let stop_log = dir.join("stops.log");
    let hooks_json = json!({
        "hooks": {
            "SubagentStop": [{
                "matcher": "worker",
                "hooks": [{"type": "command", "command": format!("echo stop >> '{}'", stop_log.display())}]
            }]
        }
    });
    std::fs::write(
        plugin_dir.join("hooks/hooks.json"),
        serde_json::to_string_pretty(&hooks_json).unwrap(),
    )
    .unwrap();

    let wait_for_stops = |n: usize| {
        eventually(|| {
            (std::fs::read_to_string(&stop_log).ok()?.lines().count() == n).then_some(())
        });
    };
    let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
    let emits_ref = Arc::clone(&emits);
    let fail_next_send = Arc::new(AtomicBool::new(false));
    let fail_ref = Arc::clone(&fail_next_send);

    let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
        emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
        emits_ref.lock().unwrap().push(emit.clone());
        struct TwoTurnMock {
            emit: Emit,
            fail_send: Arc<AtomicBool>,
        }
        impl Backend for TwoTurnMock {
            fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                if self.fail_send.swap(false, Ordering::AcqRel) {
                    return Err("turn send error".to_string());
                }
                (self.emit)(json!({"kind": "state", "state": "running"}));
                Ok(())
            }
            fn respond(&self, _request_id: &str, _decision: &str) -> Result<(), String> {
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
        Ok(Arc::new(TwoTurnMock {
            emit,
            fail_send: Arc::clone(&fail_ref),
        }))
    });

    let (orch, _) = start_test_orch(
        &dir,
        TeamPlan::of_one(1),
        ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            cfg: crate::trust::trusting(&dir),
            trusted_project: true,
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        spawner,
    );

    let spawned = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "turn 1"}))
        .unwrap();
    let sub_id = spawned["id"].as_str().unwrap().to_string();
    assert_eq!(orch.session_active_count(), 1);

    // Messaging while still running must fail cleanly
    let running_err = orch.message_subagent(&sub_id, "too early").unwrap_err();
    assert!(running_err.contains("already running"));

    // Finish turn 1 -> the count drops to 0 and SubagentStop fires (count = 1)
    let child_emit = emits.lock().unwrap()[0].clone();
    child_emit(json!({"kind": "result", "is_error": false, "text": "t1"}));
    assert_eq!(orch.session_active_count(), 0);
    wait_for_stops(1);

    // Simulate SendError on turn 2 -> the count rolls back to 0 and status remains completed
    fail_next_send.store(true, Ordering::Release);
    let send_err = orch.message_subagent(&sub_id, "will fail").unwrap_err();
    assert!(send_err.contains("turn send error"));
    assert_eq!(orch.session_active_count(), 0);
    assert_eq!(orch.subagent_snapshots()[0].status, "completed");

    // Now send turn 2 successfully -> the count re-increments to 1
    orch.message_subagent(&sub_id, "turn 2").unwrap();
    assert_eq!(orch.session_active_count(), 1);

    // Finish turn 2 -> the count returns to 0 and SubagentStop fires AGAIN (count = 2)
    child_emit(json!({"kind": "result", "is_error": false, "text": "t2"}));
    assert_eq!(orch.session_active_count(), 0);
    wait_for_stops(2);

    // The limit of 1 blocks messaging a completed subagent while another subagent is active
    let sub2 = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "occupies session"}))
        .unwrap();
    let sub2_id = sub2["id"].as_str().unwrap().to_string();
    assert_eq!(orch.session_active_count(), 1);
    let sess_err = orch.message_subagent(&sub_id, "turn 3").unwrap_err();
    assert!(sess_err.contains("limit for 'worker' is reached"));
    assert_eq!(orch.session_active_count(), 1);
    orch.stop_subagent(&sub2_id).unwrap();

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wait_subagents_concurrent_completions_wait_all_vs_any_and_empty_ids() {
    let dir = temp_dir("wait-conc");
    let emits: Arc<Mutex<Vec<Emit>>> = Arc::new(Mutex::new(Vec::new()));
    let emits_ref = Arc::clone(&emits);

    let spawner: BackendSpawner = Arc::new(move |_opts, emit| {
        emit(json!({"kind": "state", "state": "idle", "program": "mock"}));
        emits_ref.lock().unwrap().push(emit.clone());
        struct HoldMock {
            emit: Emit,
        }
        impl Backend for HoldMock {
            fn send(&self, _text: &str, _atts: &[Attachment]) -> Result<(), String> {
                (self.emit)(json!({"kind": "state", "state": "running"}));
                Ok(())
            }
            fn respond(&self, _request_id: &str, _decision: &str) -> Result<(), String> {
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
        Ok(Arc::new(HoldMock { emit }))
    });

    let (orch, _) = start_test_orch(
        &dir,
        TeamPlan::of_one(10),
        ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        spawner,
    );
    let orch = Arc::new(orch);

    // Explicit empty ids array when 0 subagents exist returns immediately
    let empty_arr = orch
        .dispatch_rpc("wait_subagents", &json!({"ids": [], "wait_all": true}))
        .unwrap();
    assert_eq!(empty_arr["timed_out"], false);
    assert_eq!(empty_arr["completed"], json!([]));
    assert_eq!(empty_arr["still_running"], json!([]));

    let id1 = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "w1"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let id2 = orch
        .dispatch_rpc("spawn_subagent", &json!({"prompt": "w2"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Unknown id mixed with valid id errors immediately
    let err = orch
        .dispatch_rpc("wait_subagents", &json!({"ids": [id1, "sub-missing"]}))
        .unwrap_err();
    assert!(err.contains("Unknown subagent id: sub-missing"));

    let e1 = emits.lock().unwrap()[0].clone();
    let e2 = emits.lock().unwrap()[1].clone();

    // Complete e1 after 25ms -> wait_all = false wakes up with 1 completed, 1 still_running
    let t1 = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        e1(json!({"kind": "result", "is_error": false, "text": "one"}));
    });
    let any_res = orch
        .dispatch_rpc(
            "wait_subagents",
            &json!({"wait_all": false, "timeout_ms": 2000}),
        )
        .unwrap();
    t1.join().unwrap();
    assert_eq!(any_res["timed_out"], false);
    assert_eq!(any_res["completed"].as_array().unwrap().len(), 1);
    assert_eq!(any_res["completed"][0]["id"], id1);
    assert_eq!(any_res["still_running"], json!([id2]));

    // Complete e2 after 25ms -> wait_all = true blocks until both are done
    let t2 = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        e2(json!({"kind": "result", "is_error": false, "text": "two"}));
    });
    let all_res = orch
        .dispatch_rpc(
            "wait_subagents",
            &json!({"wait_all": true, "timeout_ms": 2000}),
        )
        .unwrap();
    t2.join().unwrap();
    assert_eq!(all_res["timed_out"], false);
    assert_eq!(all_res["completed"].as_array().unwrap().len(), 2);
    assert_eq!(all_res["still_running"], json!([]));

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stopping_does_not_wait_for_stop_hooks() {
    let dir = temp_dir("slow-hooks");
    let plugin = dir.join(".feather-code/plugins/slow");
    std::fs::create_dir_all(plugin.join(".feather-code")).unwrap();
    std::fs::create_dir_all(plugin.join("hooks")).unwrap();
    std::fs::write(
        plugin.join(".feather-code/plugin.json"),
        r#"{"name": "slow"}"#,
    )
    .unwrap();
    let log = dir.join("stops.log");
    let command = format!("sleep 2; echo stop >> '{}'", log.display());
    let hooks =
        json!({"hooks": {"SubagentStop": [{"hooks": [{"type": "command", "command": command}]}]}});
    std::fs::write(plugin.join("hooks/hooks.json"), hooks.to_string()).unwrap();
    let ctx = ParentContext {
        trusted_project: true,
        cfg: crate::trust::trusting(&dir),
        ..test_ctx(&dir, &dir)
    };
    let (spawner, _, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(10), ctx, spawner);
    let ids = [spawn(&orch, "a"), spawn(&orch, "b"), spawn(&orch, "c")];

    let started = Instant::now();
    finish(&emits, 2, "done");
    orch.stop_all();
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    for id in &ids[..2] {
        assert_eq!(status_of(&orch, id), "stopped");
    }
    // They still run, once for each child.
    eventually(|| (std::fs::read_to_string(&log).ok()?.lines().count() == 3).then_some(()));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn changed_round_limit_reaches_api_worker_restart_options() {
    let dir = temp_dir("api-limit");
    let mut team = TeamPlan::of_one(10);
    team.add(WorkerSlot {
        id: "other".into(),
        source: AgentSource::Fixed,
        backend: "openrouter".into(),
        ..Default::default()
    });
    let (spawner, _, _) = manual_spawner();
    let mut ctx = test_ctx(&dir, &dir);
    add_endpoint(&mut ctx);
    ctx.cfg["api_endpoints"][0]["tool_round_limit"] = json!(0);
    let (orch, _) = start_test_orch(&dir, team, ctx.clone(), spawner);
    orch.dispatch_rpc("spawn_subagent", &json!({"slot_id":"other","prompt":"p"}))
        .unwrap();
    let limit = || {
        orch.inner.state.0.lock().unwrap().subagents[0]
            .start_opts
            .api_tool_round_limit
    };
    assert_eq!(limit(), Some(0));
    ctx.cfg["api_endpoints"][0]["tool_round_limit"] = json!(5);
    orch.update_parent_context(ctx);
    assert_eq!(limit(), Some(5));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_api_childs_turns_add_up_once_also_after_a_resume() {
    let dir = temp_dir("api-cost");
    let mut team = TeamPlan::of_one(10);
    team.add(WorkerSlot {
        id: "other".into(),
        source: AgentSource::Fixed,
        backend: "openrouter".into(),
        ..Default::default()
    });
    let (spawner, _, emits) = manual_spawner();
    let mut ctx = test_ctx(&dir, &dir);
    add_endpoint(&mut ctx);
    let (orch, events) = start_test_orch(&dir, team, ctx, spawner);
    let last_cost = || {
        events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| e["cost"].as_f64())
    };
    let id = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"slot_id": "other", "prompt": "p"}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    finish(&emits, 0, "one");
    orch.message_subagent(&id, "more").unwrap();
    finish(&emits, 0, "two");
    assert_eq!(last_cost(), Some(2.0), "each turn reports its own cost");
    {
        let mut st = orch.inner.state.0.lock().unwrap();
        // What resuming sets. Only Claude children can be resumed so far.
        st.subagents[0].cost_base = st.subagents[0].cost_seen;
    }
    finish(&emits, 0, "three");
    assert_eq!(last_cost(), Some(3.0));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn servers_from_earlier_turns_are_waited_for_and_a_lost_session_is_forgotten() {
    struct Idle;
    impl Backend for Idle {
        fn send(&self, _: &str, _: &[Attachment]) -> Result<(), String> {
            Ok(())
        }
        fn respond(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn interrupt(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) {}
        fn pids(&self) -> Vec<u32> {
            Vec::new()
        }
        fn stop_groups(&self) -> Vec<u32> {
            vec![u32::MAX >> 1]
        }
    }
    let dir = temp_dir("leftover-groups");
    let emits: Emits = Arc::default();
    let e2 = Arc::clone(&emits);
    let spawner: BackendSpawner = Arc::new(move |_, emit| {
        e2.lock().unwrap().push(emit);
        Ok(Arc::new(Idle))
    });
    let (orch, _) = start_test_orch(&dir, TeamPlan::of_one(10), test_ctx(&dir, &dir), spawner);
    let (a, _b) = (spawn(&orch, "a"), spawn(&orch, "b"));
    assert_eq!(orch.live_pids().len(), 2);
    orch.stop_subagent(&a).unwrap();
    assert_eq!(orch.inner.exiting_pids(&a), [u32::MAX >> 1]);

    finish(&emits, 1, "done");
    emits.lock().unwrap()[1].clone()(
        json!({"kind": "state", "state": "exited", "code": 1, "resume_lost": true}),
    );
    assert_eq!(
        orch.inner.state.0.lock().unwrap().subagents[1].native_id,
        ""
    );
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
