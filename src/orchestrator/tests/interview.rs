//! Interview parsing and the RPC.

use super::*;

type Signal = Arc<(Mutex<bool>, Condvar)>;

#[test]
fn interview_request_validation_and_normalization() {
    // Invalid payloads
    assert!(parse_interview_request(&json!({})).is_err());
    assert!(parse_interview_request(&json!({"questions": []})).is_err());
    let too_many: Vec<Value> = (0..17)
        .map(|i| json!({"prompt": format!("q{i}")}))
        .collect();
    assert!(parse_interview_request(&json!({"questions": too_many})).is_err());
    assert!(parse_interview_request(&json!({"questions": [{"prompt": "   "}]})).is_err());
    assert!(parse_interview_request(&json!({
        "questions": [
            {"id": "dup", "prompt": "A"},
            {"id": "dup", "prompt": "B"}
        ]
    }))
    .is_err());
    assert!(parse_interview_request(&json!({
        "questions": [{"prompt": "Pick", "kind": "single_choice", "options": []}]
    }))
    .is_err());
    assert!(parse_interview_request(&json!({
        "questions": [{"prompt": "Pick", "kind": "bogus"}]
    }))
    .is_err());
    assert!(parse_interview_request(&json!({
        "questions": [{"prompt": "Pick"}],
        "timeout_ms": -5
    }))
    .is_err());

    // Normalization of aliases, options, allow_other, timeout_ms
    let req = parse_interview_request(&json!({
        "title": "  Clarify  ",
        "timeout_ms": 200,
        "questions": [
            {
                "question": "Which modules?",
                "multi_select": true,
                "options": ["auth", {"label": "Billing", "value": "billing", "description": "Stripe"}]
            },
            {
                "prompt": "Why?",
                "kind": "free_text"
            }
        ]
    }))
    .unwrap();
    assert_eq!(req.title, "Clarify");
    assert_eq!(req.timeout_ms, Some(1000));
    assert_eq!(req.questions[0].id, "q1");
    assert_eq!(req.questions[0].kind, QuestionKind::MultiChoice);
    assert!(req.questions[0].allow_other);
    assert_eq!(req.questions[0].options[0].label, "auth");
    assert_eq!(
        req.questions[0].options[1].value.as_deref(),
        Some("billing")
    );
    assert_eq!(req.questions[1].id, "q2");
    assert_eq!(req.questions[1].kind, QuestionKind::Text);
    assert!(!req.questions[1].allow_other);

    let no_timeout = parse_interview_request(&json!({
        "timeout_ms": 0,
        "questions": [{"prompt": "Wait forever?"}]
    }))
    .unwrap();
    assert_eq!(no_timeout.timeout_ms, Some(0));
}

#[test]
fn ask_user_interview_rpc_caller_attribution_and_shutdown_unblock() {
    let dir = temp_dir("interview-rpc");
    let pctx = ParentContext {
        backend: "claude".into(),
        cwd: dir.to_string_lossy().into(),
        config_dir: dir.join("cfg"),
        ..Default::default()
    };

    // 1. Without interview_handler -> clear error
    {
        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (orch, _) = start_test_orch(&dir, default_same_model(), pctx.clone(), None, spawner);
        let err = orch
            .dispatch_rpc(
                "ask_user_interview",
                &json!({"questions": [{"prompt": "Ready?"}]}),
            )
            .unwrap_err();
        assert!(err.contains("not available"));
        orch.shutdown();
    }

    // 2. With mock handler -> caller attribution, answers, cancel/timeout summary clearing
    {
        let calls: Arc<Mutex<Vec<(String, InterviewRequest)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);
        let mode = Arc::new(Mutex::new("answer"));
        let mode_ref = Arc::clone(&mode);

        let handler: InterviewHandler = Arc::new(move |caller, req| {
            calls_ref
                .lock()
                .unwrap()
                .push((caller.to_string(), req.clone()));
            let cur_mode = *mode_ref.lock().unwrap();
            match cur_mode {
                "cancel" => Ok(InterviewResponse {
                    cancelled: true,
                    summary: "should be cleared".to_string(),
                    ..Default::default()
                }),
                "timeout" => Ok(InterviewResponse {
                    timed_out: true,
                    summary: "should be cleared".to_string(),
                    ..Default::default()
                }),
                _ => {
                    let mut answers = BTreeMap::new();
                    answers.insert(
                        req.questions[0].id.clone(),
                        InterviewAnswer {
                            selected: vec!["Yes".to_string()],
                            text: String::new(),
                            value: json!("Yes"),
                        },
                    );
                    Ok(InterviewResponse {
                        cancelled: false,
                        timed_out: false,
                        answers,
                        summary: String::new(),
                    })
                }
            }
        });

        let (spawner, starts, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (emit, _) = noop_emit();
        let sock = dir.join("interview.sock");
        let orch = Orchestrator::start_with_options(OrchestratorOptions {
            tab_id: 9,
            schema_slug: "test".into(),
            schema: default_same_model(),
            parent_ctx: pctx.clone(),
            parent_emit: emit,
            spawner: Some(spawner),
            sock_path_override: Some(sock.clone()),
            worktree_base_override: Some(dir.join("wt")),
            interview_handler: Some(handler),
            ..Default::default()
        })
        .unwrap();

        let spawned = orch
            .dispatch_rpc(
                "spawn_subagent",
                &json!({"prompt": "ask", "label": "Spec Interviewer"}),
            )
            .unwrap();
        assert_eq!(spawned["status"], "running");

        // Main session caller
        let r_main = orch
            .dispatch_rpc(
                "ask_user_interview",
                &json!({"questions": [{"id": "go", "prompt": "Proceed?", "options": ["Yes", "No"]}]}),
            )
            .unwrap();
        assert_eq!(r_main["cancelled"], false);
        assert_eq!(r_main["answers"]["go"]["value"], "Yes");
        assert!(r_main["summary"]
            .as_str()
            .unwrap()
            .contains("Q: Proceed?\nA: Yes"));

        // Subagent caller attribution
        as_child(
            &orch,
            &starts,
            0,
            "ask_user_interview",
            json!({"questions": [{"prompt": "Proceed?", "options": ["Yes", "No"]}]}),
        )
        .unwrap();

        {
            let recorded = calls.lock().unwrap();
            assert_eq!(recorded[0].0, "Main session");
            assert_eq!(recorded[1].0, "Spec Interviewer");
        }

        // Cancel & timeout clear summary
        *mode.lock().unwrap() = "cancel";
        let r_cancel = orch
            .dispatch_rpc(
                "ask_user_interview",
                &json!({"questions": [{"prompt": "Cancel?"}]}),
            )
            .unwrap();
        assert_eq!(r_cancel["cancelled"], true);
        assert_eq!(r_cancel["summary"], "");

        *mode.lock().unwrap() = "timeout";
        let r_to = orch
            .dispatch_rpc(
                "ask_user_interview",
                &json!({"questions": [{"prompt": "Timeout?"}]}),
            )
            .unwrap();
        assert_eq!(r_to["timed_out"], true);
        assert_eq!(r_to["summary"], "");

        orch.shutdown();
    }

    // 3. Shutdown unblocks waiting interview handler via shutdown_signal()
    {
        let sig_holder: Arc<Mutex<Option<Signal>>> = Arc::new(Mutex::new(None));
        let sig_ref = Arc::clone(&sig_holder);
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_ref = Arc::clone(&entered);

        let handler: InterviewHandler = Arc::new(move |_caller, _req| {
            {
                let (lk, cv) = &*entered_ref;
                *lk.lock().unwrap() = true;
                cv.notify_all();
            }
            let sig = loop {
                if let Some(s) = sig_ref.lock().unwrap().clone() {
                    break s;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            let (lock, cvar) = &*sig;
            let mut stopped = lock.lock().unwrap();
            while !*stopped {
                stopped = cvar.wait(stopped).unwrap();
            }
            Ok(InterviewResponse {
                cancelled: true,
                ..Default::default()
            })
        });

        let (spawner, _, _) = make_mock_spawner(MockBehavior::HoldRunning);
        let (emit, _) = noop_emit();
        let sock = dir.join("interview-unblock.sock");
        let orch = Arc::new(
            Orchestrator::start_with_options(OrchestratorOptions {
                tab_id: 10,
                schema_slug: "test".into(),
                schema: default_same_model(),
                parent_ctx: pctx,
                parent_emit: emit,
                spawner: Some(spawner),
                sock_path_override: Some(sock.clone()),
                worktree_base_override: Some(dir.join("wt")),
                interview_handler: Some(handler),
                ..Default::default()
            })
            .unwrap(),
        );
        *sig_holder.lock().unwrap() = Some(orch.shutdown_signal());

        let orch_call = Arc::clone(&orch);
        let jh = std::thread::spawn(move || {
            orch_call.dispatch_rpc(
                "ask_user_interview",
                &json!({"questions": [{"prompt": "Wait for shutdown"}]}),
            )
        });

        {
            let (lk, cv) = &*entered;
            let mut g = lk.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
        }

        orch.shutdown();
        let resp = jh.join().unwrap().unwrap();
        assert_eq!(resp["cancelled"], true);
    }

    let _ = std::fs::remove_dir_all(&dir);
}
