//! Tokens, the socket and the RPC surface.

use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn callers_are_identified_by_token_and_reach_only_their_own_descendants() {
    let dir = temp_dir("tokens");
    let mut schema = default_same_model();
    schema.max_depth = 3;
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, events) = start_test_orch(&dir, schema, test_ctx(&dir, &dir), None, spawner);
    let a = spawn(&orch, "a");
    let b = spawn(&orch, "b");

    for bad in ["", "wrong", &"0".repeat(64)] {
        let r = rpc_call(orch.sock_path(), bad, 1, "list_subagents", json!({}));
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("token is missing"));
    }

    // The child claims to be the main session; the server knows better.
    let forged = json!({"prompt": "c", "depth": 0, "parent_id": b});
    let c = as_child(&orch, &starts, 0, "spawn_subagent", forged).unwrap();
    assert_eq!(c["depth"], 2);
    let c = c["id"].as_str().unwrap().to_string();
    let snap = orch
        .subagent_snapshots()
        .into_iter()
        .find(|s| s.id == c)
        .unwrap();
    assert_eq!(snap.parent_id.as_deref(), Some(a.as_str()));

    // Siblings, its own parent and itself are out of reach, and look like unknown ids.
    for target in [&b, &a] {
        for (method, params) in [
            ("stop_subagent", json!({"id": target})),
            ("message_subagent", json!({"id": target, "message": "hi"})),
            ("wait_subagents", json!({"ids": [target], "timeout_ms": 0})),
        ] {
            let err = as_child(&orch, &starts, 0, method, params).unwrap_err();
            assert!(err.contains("Unknown subagent id"), "{method}: {err}");
        }
    }
    let seen = as_child(&orch, &starts, 0, "list_subagents", json!({})).unwrap();
    assert_eq!(seen["session_count"], 1);
    assert_eq!(seen["subagents"][0]["id"], c.as_str());

    // Stopping the parent takes the grandchild along, and a stopped child's token is dead.
    orch.stop_subagent(&a).unwrap();
    assert_eq!(status_of(&orch, &c), "stopped");
    assert_eq!(status_of(&orch, &b), "running");
    assert!(as_child(&orch, &starts, 0, "list_subagents", json!({})).is_err());

    let token = child_token(&starts, 1);
    let dump = format!("{:?}{:?}", events.lock().unwrap(), seen);
    assert!(!dump.contains(&token) && !dump.contains(&orch.orchestrator_context().token));
    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_files_are_per_process_and_removed() {
    let dir = temp_dir("cfg-files");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    // Pids are far below this on Linux.
    std::fs::write(cfg.join("mcp.generated.p999999999-t1-sub-1.json"), "{}").unwrap();
    std::fs::write(cfg.join("mcp.generated.json"), "{}").unwrap();
    let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, _) = start_test_orch(
        &dir,
        default_same_model(),
        test_ctx(&dir, &dir),
        None,
        spawner,
    );
    assert!(!cfg.join("mcp.generated.p999999999-t1-sub-1.json").exists());
    spawn(&orch, "a");
    let path = starts.lock().unwrap()[0].mcp_config.clone();
    assert!(path.contains(&format!("mcp.generated.p{}-t", std::process::id())));
    orch.shutdown();
    assert!(!Path::new(&path).exists());
    // Older versions shared this one name; nothing uses it any more, and it may hold secrets.
    assert!(!cfg.join("mcp.generated.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn socket_path_permissions_and_clean_shutdown() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = temp_dir("sock-perm");
    let orig_xdg = std::env::var_os("XDG_RUNTIME_DIR");

    // 1. With XDG_RUNTIME_DIR set
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    let p_xdg = socket_path(7);
    assert_eq!(
        p_xdg,
        dir.join("feather-code")
            .join(format!("orch-{}-7.sock", std::process::id()))
    );

    // 2. With XDG_RUNTIME_DIR unset (fallback)
    std::env::remove_var("XDG_RUNTIME_DIR");
    let p_fb = socket_path(7);
    assert_eq!(
        p_fb,
        std::env::temp_dir()
            .join(format!("feather-code-{}", crate::platform::geteuid()))
            .join(format!("orch-{}-7.sock", std::process::id()))
    );

    // Restore env
    match orig_xdg {
        Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
        None => std::env::remove_var("XDG_RUNTIME_DIR"),
    }

    // Start real socket server at custom path in temp dir
    let sock = dir.join("sub").join("orch-perm.sock");
    let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (emit, _) = noop_emit();
    let orch = Orchestrator::start_with_options(OrchestratorOptions {
        tab_id: 1,
        schema_slug: "default-same-model".into(),
        schema: default_same_model(),
        parent_ctx: ParentContext {
            backend: "claude".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        parent_emit: emit,
        global_active: None,
        spawner: Some(spawner),
        sock_path_override: Some(sock.clone()),
        worktree_base_override: Some(dir.join("wt")),
        interview_handler: None,
    })
    .unwrap();

    let dir_mode = std::fs::metadata(sock.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600);

    orch.shutdown();
    assert!(!sock.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_six_rpc_commands_over_unix_socket() {
    let dir = temp_dir("rpc-6");
    let (spawner, _, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
    let (orch, _events) = start_test_orch(
        &dir,
        default_same_model(),
        ParentContext {
            backend: "claude".into(),
            model: "claude-sonnet-4-6".into(),
            mode: "default".into(),
            cwd: dir.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        None,
        spawner,
    );
    let sock = orch.sock_path().to_path_buf();
    let token = orch.orchestrator_context().token;
    let rpc_call =
        |sock: &Path, id, method: &str, params| rpc_call(sock, &token, id, method, params);

    // 0-subagent wait_subagents fast return
    let empty_wait = rpc_call(&sock, 1, "wait_subagents", json!({}));
    assert_eq!(empty_wait["ok"], true);
    assert_eq!(empty_wait["result"]["timed_out"], false);
    assert_eq!(empty_wait["result"]["completed"], json!([]));
    assert_eq!(empty_wait["result"]["still_running"], json!([]));

    // Unknown ID error in wait_subagents
    let unknown_wait = rpc_call(&sock, 2, "wait_subagents", json!({"ids": ["sub-999"]}));
    assert_eq!(unknown_wait["ok"], false);
    assert!(unknown_wait["error"]
        .as_str()
        .unwrap()
        .contains("Unknown subagent id"));

    // 1. list_subagent_profiles
    let profs = rpc_call(&sock, 3, "list_subagent_profiles", json!({}));
    assert_eq!(profs["ok"], true);
    assert_eq!(profs["result"]["profiles"][0]["id"], "worker");
    assert_eq!(profs["result"]["concurrent_cap"], 10);
    assert_eq!(profs["result"]["session_limit"], 10);

    // 2. spawn_subagent
    let spawned = rpc_call(
        &sock,
        4,
        "spawn_subagent",
        json!({"slot_id": "worker", "prompt": "Check foo"}),
    );
    assert_eq!(spawned["ok"], true);
    let sub_id = spawned["result"]["id"].as_str().unwrap().to_string();
    assert_eq!(spawned["result"]["backend"], "claude");

    // 3. wait_subagents
    let waited = rpc_call(
        &sock,
        5,
        "wait_subagents",
        json!({"ids": [sub_id], "wait_all": true, "timeout_ms": 5000}),
    );
    assert_eq!(waited["ok"], true);
    assert_eq!(waited["result"]["timed_out"], false);
    assert_eq!(waited["result"]["completed"][0]["status"], "completed");
    assert_eq!(
        waited["result"]["completed"][0]["output"],
        "reply to: Check foo"
    );
    assert_eq!(
        waited["result"]["completed"][0]["files_touched"],
        json!(["src/lib.rs"])
    );

    // 4. message_subagent (re-activates completed subagent)
    let msg = rpc_call(
        &sock,
        6,
        "message_subagent",
        json!({"id": sub_id, "message": "Follow up"}),
    );
    assert_eq!(msg["ok"], true);
    assert_eq!(msg["result"]["status"], "running");

    let waited2 = rpc_call(
        &sock,
        7,
        "wait_subagents",
        json!({"ids": [sub_id], "wait_all": true, "timeout_ms": 5000}),
    );
    assert_eq!(waited2["ok"], true);
    assert!(waited2["result"]["completed"][0]["output"]
        .as_str()
        .unwrap()
        .contains("reply to: Follow up"));

    // 5. list_subagents
    let listed = rpc_call(
        &sock,
        8,
        "list_subagents",
        json!({"include_completed": true}),
    );
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["result"]["session_count"], 1);
    assert_eq!(listed["result"]["active_count"], 0);

    // 6. stop_subagent
    let stopped = rpc_call(&sock, 9, "stop_subagent", json!({"id": sub_id}));
    assert_eq!(stopped["ok"], true);
    assert_eq!(stopped["result"]["status"], "stopped");

    // message_subagent rejected after stop_subagent
    let msg_stopped = rpc_call(
        &sock,
        10,
        "message_subagent",
        json!({"id": sub_id, "message": "nope"}),
    );
    assert_eq!(msg_stopped["ok"], false);

    // Multiple requests on a single persistent connection
    {
        let stream = UnixStream::connect(&sock).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        for (req_id, meth) in [(11, "list_subagent_profiles"), (12, "list_subagents")] {
            let req = json!({"id": req_id, "token": token, "method": meth, "params": {}});
            writeln!(writer, "{}", req).unwrap();
            writer.flush().unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["id"], req_id);
            assert_eq!(v["ok"], true);
        }
    }

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
