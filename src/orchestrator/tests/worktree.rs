//! Worktree isolation, rollback and discard.

use super::*;
use crate::platform::RealPath;

#[test]
fn git_worktree_isolation_creates_isolates_and_cleans_up() {
    let dir = temp_dir("worktree");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    std::fs::write(repo.join("hello.txt"), "base\n").unwrap();
    git(&["add", "hello.txt"]);
    git(&["commit", "-m", "initial"]);

    let team = TeamPlan::of_one(10);

    let (spawner, starts, _) = make_mock_spawner(MockBehavior::ImmediateResult { is_error: false });
    let (orch, _) = start_test_orch(
        &dir,
        team,
        ParentContext {
            backend: "claude".into(),
            cwd: repo.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        spawner,
    );

    let spawned = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"prompt": "edit in isolation", "worktree": true}),
        )
        .unwrap();
    let wt_path = PathBuf::from(spawned["worktree_path"].as_str().unwrap());
    assert!(wt_path.is_dir());
    assert_ne!(wt_path.real_path().unwrap(), repo.real_path().unwrap());
    assert_eq!(starts.lock().unwrap()[0].cwd, wt_path.to_string_lossy());

    // Write a change inside the isolated worktree and verify main repo is untouched
    std::fs::write(wt_path.join("hello.txt"), "modified in worktree\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
        "base\n"
    );

    let tracked = orch.worktree_paths();
    assert_eq!(tracked.len(), 1);
    assert_eq!(tracked[0].2, wt_path.to_string_lossy());

    let clean = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"prompt": "only read", "worktree": true}),
        )
        .unwrap();
    let clean_path = PathBuf::from(clean["worktree_path"].as_str().unwrap());

    // Closing removes the untouched worktree and keeps the one with work in it, on record
    orch.shutdown();
    let kept = orch.cleanup_worktrees();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].path, wt_path.to_string_lossy());
    assert_eq!(
        std::fs::read_to_string(wt_path.join("hello.txt")).unwrap(),
        "modified in worktree\n"
    );
    assert!(!clean_path.exists());
    assert_eq!(worktrees::list(&dir.join("worktrees")), kept);
    drop(orch);
    assert!(wt_path.is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn worktree_cleaned_up_when_spawner_fails() {
    let dir = temp_dir("wt-fail-cleanup");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-m", "init"]);

    let team = TeamPlan::of_one(10);

    let failing_spawner: BackendSpawner =
        Arc::new(|_opts, _emit| Err("boom spawner failed".to_string()));
    let (orch, _) = start_test_orch(
        &dir,
        team,
        ParentContext {
            backend: "claude".into(),
            cwd: repo.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        failing_spawner,
    );

    let err = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"prompt": "fail after wt", "worktree": true}),
        )
        .unwrap_err();
    assert!(err.contains("boom spawner failed"));
    assert_eq!(orch.session_active_count(), 0);
    assert!(orch.worktree_paths().is_empty());

    let wt_base = dir.join("worktrees");
    if wt_base.exists() {
        assert_eq!(std::fs::read_dir(&wt_base).unwrap().count(), 0);
    }
    let wt_list = Command::new("git")
        .args([
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "list",
            "--porcelain",
        ])
        .output()
        .unwrap();
    let list_txt = String::from_utf8_lossy(&wt_list.stdout);
    assert_eq!(list_txt.matches("worktree ").count(), 1);

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn worktree_base_oid_records_and_discard_worktree() {
    let dir = temp_dir("wt-discard");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    std::fs::write(repo.join("file.txt"), "v1\n").unwrap();
    git(&["add", "file.txt"]);
    git(&["commit", "-m", "init"]);
    let head_oid = git(&["rev-parse", "HEAD"]);

    let team = TeamPlan::of_one(10);

    let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
    let (orch, events) = start_test_orch(
        &dir,
        team,
        ParentContext {
            backend: "claude".into(),
            cwd: repo.to_string_lossy().into(),
            config_dir: dir.join("cfg"),
            ..Default::default()
        },
        spawner,
    );

    let spawned = orch
        .dispatch_rpc(
            "spawn_subagent",
            &json!({"prompt": "work", "label": "WT Worker", "worktree": true}),
        )
        .unwrap();
    let sub_id = spawned["id"].as_str().unwrap().to_string();
    let wt_path = PathBuf::from(spawned["worktree_path"].as_str().unwrap());
    assert!(wt_path.is_dir());

    let snaps = orch.subagent_snapshots();
    assert_eq!(snaps[0].base_oid.as_deref(), Some(head_oid.as_str()));

    let records = orch.worktree_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].subagent_id, sub_id);
    assert_eq!(records[0].label, "WT Worker");
    assert_eq!(records[0].base_oid.as_deref(), Some(head_oid.as_str()));

    orch.discard_worktree(&sub_id).unwrap();
    assert!(!wt_path.exists());
    assert!(orch.worktree_records().is_empty());
    assert!(orch.worktree_paths().is_empty());
    assert_eq!(orch.session_active_count(), 0);
    let snaps_after = orch.subagent_snapshots();
    assert_eq!(snaps_after[0].status, "stopped");
    assert!(snaps_after[0].worktree_path.is_none());
    assert!(snaps_after[0].repo_root.is_none());
    assert!(snaps_after[0].base_oid.is_none());
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "orch_subagent" && e["subagent"]["status"] == "stopped"));

    orch.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_agent_definition_isolates_only_where_it_can_and_the_spawn_can_say_no() {
    let dir = temp_dir("def-isolation");
    let (plain, repo) = (dir.join("plain"), dir.join("repo"));
    std::fs::create_dir_all(&plain).unwrap();
    init_repo(&repo);
    for cwd in [&plain, &repo] {
        let agents = cwd.join(".feather-code/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("loner.md"),
            "---\nname: loner\ndescription: Alone\nisolation: worktree\n---\nWork.",
        )
        .unwrap();
    }
    let start = |cwd: &Path| {
        let mut team = TeamPlan::of_one(10);
        team.workers[0].agent_def = Some("loner".into());
        let mut ctx = test_ctx(&dir, cwd);
        ctx.cfg = crate::trust::trusting(cwd);
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        start_test_orch(&dir, team, ctx, spawner).0
    };
    let listed = |orch: &Orchestrator| {
        orch.dispatch_rpc("list_subagent_profiles", &json!({}))
            .unwrap()["profiles"][0]["worktree_isolation"]
            .clone()
    };
    let task = json!({"prompt": "x"});

    // No repository: the definition's wish is dropped, but not the spawner's.
    let orch = start(&plain);
    assert_eq!(listed(&orch), false);
    let got = orch.dispatch_rpc("spawn_subagent", &task).unwrap();
    assert!(got["worktree_path"].is_null());
    assert_eq!(got["cwd"], plain.to_string_lossy().as_ref());
    let asked = json!({"prompt": "x", "worktree": true});
    assert!(orch.dispatch_rpc("spawn_subagent", &asked).is_err());
    orch.shutdown();

    // A repository: it is isolated, the list says so, and an explicit no wins.
    let orch = start(&repo);
    assert_eq!(listed(&orch), true);
    let got = orch.dispatch_rpc("spawn_subagent", &task).unwrap();
    assert!(got["worktree_path"].is_string());
    let refused = json!({"prompt": "x", "worktree": false});
    let got = orch.dispatch_rpc("spawn_subagent", &refused).unwrap();
    assert!(got["worktree_path"].is_null());
    orch.shutdown();
    orch.cleanup_worktrees();
    let _ = std::fs::remove_dir_all(&dir);
}
