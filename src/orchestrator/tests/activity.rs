//! What a waiting agent learns about its workers, their logs, and going on after a stop.

use super::*;

fn ask(emits: &Emits, n: usize, request: &str) {
    let emit = emits.lock().unwrap()[n].clone();
    emit(
        json!({"kind": "tool", "id": "t1", "name": "Bash", "input": {"command": "cargo  test\n--all"}}),
    );
    emit(
        json!({"kind": "permission", "request_id": request, "tool": "Bash",
        "input": {"command": "cargo test --all"}, "reason": "Runs tests"}),
    );
}

fn wait(orch: &Orchestrator, params: Value) -> Value {
    orch.dispatch_rpc("wait_subagents", &params).unwrap()
}

#[test]
fn an_unanswered_approval_ends_a_wait_once() {
    let dir = temp_dir("approval-wait");
    let (spawner, starts, emits) = manual_spawner();
    let mut schema = default_schema();
    schema.max_depth = 3;
    let (orch, events) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
    let boss = spawn(&orch, "boss");
    let worker = as_child(&orch, &starts, 0, "spawn_subagent", json!({"prompt": "w"})).unwrap();
    let worker = worker["id"].as_str().unwrap().to_string();
    ask(&emits, 1, "r1");

    let begin = Instant::now();
    // Also with wait_all, and for a worker below the one that is waited for.
    let params = json!({"ids": [boss], "wait_all": true, "timeout_ms": 10_000});
    let res = wait(&orch, params.clone());
    assert!(begin.elapsed() < Duration::from_secs(5));
    assert_eq!(res["timed_out"], false);
    assert_eq!(res["still_running"], json!([boss]));
    let open = &res["waiting_for_approval"][0];
    assert_eq!(open["id"], worker.as_str());
    assert_eq!(open["request"], "Bash: cargo test --all");
    assert!(res["note"].as_str().unwrap().contains("Tell the user"));

    // It is still listed, but does not end the next wait.
    let short = json!({"timeout_ms": 250});
    let again = wait(&orch, short.clone());
    assert_eq!(again["timed_out"], true);
    assert_eq!(again["waiting_for_approval"].as_array().unwrap().len(), 1);
    let doing: Vec<&str> = again["progress"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["activity"].as_str().unwrap())
        .collect();
    assert_eq!(doing, ["working", "waiting_for_approval"]);
    // The worker's starter has its own notice, and one that did not arrive is given again.
    let theirs = as_child(
        &orch,
        &starts,
        0,
        "wait_subagents",
        json!({"timeout_ms": 9000}),
    )
    .unwrap();
    assert_eq!(theirs["timed_out"], false);
    orch.inner.undeliver(&Caller::default(), &again);
    assert_eq!(wait(&orch, json!({"timeout_ms": 9000}))["timed_out"], false);

    orch.respond_permission(&worker, "r1", "allow").unwrap();
    let after = wait(&orch, short);
    assert!(after.get("waiting_for_approval").is_none());
    assert_eq!(after["progress"][1]["activity"], "running_tool");
    assert_eq!(after["progress"][1]["tool"], "Bash: cargo test --all");

    // A stop takes the request with it, and says so.
    let waited = |orch: &Orchestrator| {
        let st = orch.inner.state.0.lock().unwrap();
        st.record(&worker).unwrap().approval_wait_ms
    };
    let before = waited(&orch);
    ask(&emits, 1, "r2");
    std::thread::sleep(Duration::from_millis(20));
    orch.stop_subagent(&worker).unwrap();
    assert!(orch.pending_permissions().is_empty());
    assert!(waited(&orch) >= before + 20);
    assert!(events.lock().unwrap().iter().any(|e| {
        e["kind"] == "orch_permission_resolved"
            && e["request_id"] == "r2"
            && e["decision"] == "cancelled"
    }));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_log_is_read_from_where_the_last_read_ended() {
    let dir = temp_dir("read-log");
    let (spawner, starts, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, default_schema(), test_ctx(&dir, &dir), None, spawner);
    let (a, b) = (spawn(&orch, "a"), spawn(&orch, "b"));
    let read = |params: Value| orch.dispatch_rpc("read_subagent_log", &params).unwrap();
    let texts = |v: &Value| -> Vec<String> {
        v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["text"].as_str().unwrap().into())
            .collect()
    };
    let emit = emits.lock().unwrap()[0].clone();
    let delta = |t: &str| emit(json!({"kind": "delta", "block": "text", "text": t}));
    delta("Look");
    let first = read(json!({"id": a}));
    assert_eq!(
        (texts(&first), &first["more"]),
        (vec!["Look".into()], &json!(false))
    );
    delta("ing");
    ask(&emits, 0, "r1");
    let next = read(json!({"id": a, "after": first["next_after"], "limit": 2}));
    assert_eq!(texts(&next), ["Looking", "[tool] Bash: cargo test --all"]);
    assert_eq!(next["more"], true);
    let rest = read(json!({"id": a, "after": next["next_after"]}));
    assert_eq!(
        texts(&rest),
        ["[approval] waiting for you: Bash: cargo test --all"]
    );
    assert_eq!(rest["activity"], "waiting_for_approval");
    assert_eq!(read(json!({"id": a, "limit": 1}))["lines"], rest["lines"]);
    orch.respond_permission(&a, "r1", "deny").unwrap();
    assert!(texts(&read(json!({"id": a})))[3].starts_with("[approval] deny, after"));

    // Only those above it may read it.
    assert!(as_child(&orch, &starts, 1, "read_subagent_log", json!({"id": a})).is_err());
    let _ = b;
    orch.shutdown();
    let log = std::fs::read_to_string(orch.run_log_path().unwrap()).unwrap();
    assert!(log.contains("\"waited_ms\""), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_worker_goes_on_with_its_conversation() {
    let dir = temp_dir("resume-stopped");
    let mut schema = default_schema();
    for (id, backend) in [("codex", "codex"), ("acp", "acp")] {
        schema.workers.push(WorkerSlot {
            id: id.into(),
            source: AgentSource::Fixed,
            backend: backend.into(),
            ..Default::default()
        });
    }
    let (spawner, starts, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
    let start = |slot: &str| {
        let p = json!({"slot_id": slot, "prompt": "p"});
        orch.dispatch_rpc("spawn_subagent", &p).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let message =
        |id: &str| orch.dispatch_rpc("message_subagent", &json!({"id": id, "message": "go on"}));
    let stop = |id: &str| {
        orch.dispatch_rpc("stop_subagent", &json!({"id": id}))
            .unwrap()
    };
    let init = |n: usize, can: bool| {
        emits.lock().unwrap()[n].clone()(
            json!({"kind": "init", "native_id": format!("native-{n}"), "can_reopen": can}),
        )
    };

    for (n, slot) in ["worker", "codex", "acp"].into_iter().enumerate() {
        let (at, id) = (n * 2, start(slot));
        init(at, true);
        stop(&id);
        let res = wait(&orch, json!({"ids": [id]}));
        assert_eq!(res["completed"][0]["stopped_by"], "main");
        assert_eq!(res["completed"][0]["resumable"], true);
        message(&id).unwrap();
        assert_eq!(
            starts.lock().unwrap()[at + 1].resume,
            format!("native-{at}"),
            "{slot}"
        );
        // The old process is gone; what it still says is not about the new turn.
        emits.lock().unwrap()[at].clone()(json!({"kind": "state", "state": "exited", "code": 143}));
        assert_eq!(status_of(&orch, &id), "running");
        finish(&emits, at + 1, "done");
        assert_eq!(status_of(&orch, &id), "completed");
    }

    // Without a conversation to open there is nothing to go on with.
    let acp = start("acp");
    init(6, false);
    stop(&acp);
    assert!(message(&acp).unwrap_err().contains("cannot be resumed"));
    let early = start("worker");
    stop(&early);
    assert!(message(&early).unwrap_err().contains("cannot be resumed"));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_the_user_stopped_waits_for_the_user() {
    let dir = temp_dir("user-stop");
    let (spawner, _, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, default_schema(), test_ctx(&dir, &dir), None, spawner);
    let id = spawn(&orch, "p");
    emits.lock().unwrap()[0].clone()(json!({"kind": "init", "native_id": "n"}));
    let agent = || orch.dispatch_rpc("message_subagent", &json!({"id": id, "message": "go on"}));
    orch.stop_running("Stopped by you");
    assert!(agent().unwrap_err().contains("The user stopped"));
    orch.user_wrote();
    agent().unwrap();
    orch.stop_subagent(&id).unwrap();
    assert!(agent().is_err());
    // Writing to the worker itself will do as well.
    orch.message_subagent(&id, "go on").unwrap();
    assert_eq!(status_of(&orch, &id), "running");
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_late_idle_report_does_not_end_the_next_turn() {
    let dir = temp_dir("late-idle");
    let (spawner, _, emits) = manual_spawner();
    let (orch, _) = start_test_orch(&dir, default_schema(), test_ctx(&dir, &dir), None, spawner);
    let id = spawn(&orch, "p");
    let emit = emits.lock().unwrap()[0].clone();
    let idle = || emit(json!({"kind": "state", "state": "idle"}));
    finish(&emits, 0, "one");
    orch.message_subagent(&id, "more").unwrap();
    idle();
    assert_eq!(status_of(&orch, &id), "running");
    emit(json!({"kind": "block", "block": "text", "text": "two"}));
    idle();
    assert_eq!(status_of(&orch, &id), "completed");
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_message_during_a_passing_check_is_delivered() {
    let dir = temp_dir("late-message");
    let mut schema = default_schema();
    let gate = dir.join("gate");
    schema.workers[0].check_command =
        format!("until [ -e '{}' ]; do sleep 0.01; done", gate.display());
    let (inner, _, prompts) = make_mock_spawner(MockBehavior::HoldRunning);
    let emits: Emits = Arc::default();
    let e2 = Arc::clone(&emits);
    let spawner: BackendSpawner = Arc::new(move |opts, emit| {
        e2.lock().unwrap().push(emit.clone());
        inner(opts, emit)
    });
    let (orch, _) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
    let id = spawn(&orch, "p");
    finish(&emits, 0, "one");
    eventually(|| {
        let st = orch.inner.state.0.lock().unwrap();
        st.subagents[0].check_pid.map(|_| ())
    });
    let sent = orch
        .dispatch_rpc(
            "send_message",
            &json!({"to": id, "message": "one more thing"}),
        )
        .unwrap();
    assert_eq!(sent["delivery"], "queued");
    std::fs::write(&gate, "").unwrap();
    eventually(|| {
        let p = prompts.lock().unwrap();
        p.iter().any(|t| t.contains("one more thing")).then_some(())
    });
    assert_eq!(status_of(&orch, &id), "running");
    finish(&emits, 0, "two");
    eventually(|| (status_of(&orch, &id) == "completed").then_some(()));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
