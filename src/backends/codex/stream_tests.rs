use super::super::testing::{Events, TempDir};
use super::{Backend, Codex, StartOpts};
use serde_json::Value;
use std::fs;

const THREAD: &str = "01900000-0000-7000-8000-000000000001";
const PROMPT: &str = "Tell me something.\nThanks!";

const SERVER: &str = r#"
import json
import os
from pathlib import Path
import signal
import sys
import time

# Bound the lifetime of a fixture even if the backend leaves it waiting on stdin.
signal.alarm(15)
scenario = Path("scenario").read_text()
thread_id = Path("thread-id").read_text()
turn_id = "01900000-0000-7000-8000-000000000002"
item_id = "msg_123"

def log(path, value):
    with open(path, "a") as output:
        output.write(json.dumps(value) + "\n")

def receive(method):
    request = json.loads(sys.stdin.readline())
    log("requests", request)
    assert request["method"] == method, request
    return request

def send(message):
    print(json.dumps(message), flush=True)

def reply(request, result):
    send({"id": request["id"], "result": result})

def notify(method, **params):
    send({"method": method, "params": params})

def turn(status):
    return {"id": turn_id, "status": status, "items": [], "error": None}

def message(text):
    return {"type": "agentMessage", "id": item_id, "text": text}

log("launches", sys.argv[1:])
assert "app-server" in sys.argv[1:], sys.argv
assert "--feather-stream" not in sys.argv[1:], sys.argv
initialize = receive("initialize")
reply(initialize, {"userAgent": "test-app-server/0.1", "codexHome": os.environ["CODEX_HOME"],
                   "platformFamily": "unix", "platformOs": sys.platform})
assert "id" not in receive("initialized")

if scenario in ("resume","wrong-cwd","wrong-roots","wrong-sandbox"):
    opening = receive("thread/resume")
    assert opening["params"]["threadId"] == thread_id, opening
else:
    opening = receive("thread/start")
policy = {"type": "readOnly", "networkAccess": False}
if scenario in ("resume","wrong-roots","wrong-cwd"):
    policy["type"] = "workspaceWrite"
if scenario == "wrong-roots":
    policy["writableRoots"] = [str(Path.cwd().parent)]
reply(opening, {"thread": {"id": thread_id, "cwd": os.getcwd(), "turns": []},
                "model": "test-model", "modelProvider": "openai", "cwd": "/" if scenario == "wrong-cwd" else os.getcwd(),
                "approvalPolicy": "never", "sandbox": policy})
if scenario.startswith("wrong-"):
    assert not sys.stdin.readline()
    Path("closed").touch()
    sys.exit(0)

start = receive("turn/start")
assert start["params"]["threadId"] == thread_id, start
if scenario == "disconnect-before-reply":
    sys.exit(0)
reply(start, {"turn": turn("inProgress")})
notify("turn/started", threadId=thread_id, turn=turn("inProgress"))
if scenario == "disconnect-after-reply":
    sys.exit(0)

item_params = {"threadId": thread_id, "turnId": turn_id}
notify("item/agentMessage/delta", threadId="unrelated", turnId=turn_id, itemId=item_id, delta="wrong")
notify("item/agentMessage/delta", threadId=thread_id, turnId="old", itemId=item_id, delta="stale")
notify("item/started", item=message(""), **item_params)
if scenario in ("stream", "cancel"):
    notify("item/agentMessage/delta", itemId=item_id, delta="Hello, ", **item_params)

if scenario == "cancel":
    line = sys.stdin.readline()
    if line:
        interrupt = json.loads(line)
        log("requests", interrupt)
        assert interrupt["method"] == "turn/interrupt", interrupt
        assert interrupt["params"] == item_params, interrupt
        reply(interrupt, {})
        notify("turn/completed", threadId=thread_id, turn=turn("interrupted"))
    sys.exit(0)

if scenario == "stream":
    while not Path("release").exists():
        time.sleep(0.01)
    notify("item/agentMessage/delta", itemId=item_id, delta="world!", **item_params)

notify("item/completed", item=message("Hello, world!"), completedAtMs=1720000000000, **item_params)
notify("turn/completed", threadId=thread_id, turn=turn("completed"))
assert not sys.stdin.readline(), "unexpected request after turn completion"
Path("closed").touch()
"#;

struct Fixture {
    dir: TempDir,
    events: Events,
    codex: Codex,
}

impl Fixture {
    fn start(scenario: &str, resume: &str, sandbox: &str) -> Self {
        let dir = TempDir::new();
        fs::write(dir.0.join("server.py"), SERVER).unwrap();
        fs::write(dir.0.join("scenario"), scenario).unwrap();
        fs::write(dir.0.join("thread-id"), THREAD).unwrap();
        let opts = StartOpts {
            backend: "codex".into(),
            program: dir.script(r#"exec python3 ./server.py "$@""#),
            cwd: dir.0.display().to_string(),
            model: "test-model".into(),
            resume: resume.into(),
            sandbox: sandbox.into(),
            env: vec![("CODEX_HOME".into(), dir.0.display().to_string())],
            ..Default::default()
        };
        let events = Events::default();
        let codex = Codex::start(&opts, events.emit()).unwrap();
        let fixture = Self { dir, events, codex };
        fixture.codex.send(PROMPT, &[]).unwrap();
        fixture
    }

    fn first_delta(&self) -> Value {
        self.events.wait("first assistant delta", |v| {
            v["kind"] == "delta" && v["block"] == "text" && v["text"] == "Hello, "
        })
    }

    fn idle(&self) -> Value {
        let idle = self.events.wait("end of turn", |v| {
            v["kind"] == "state" && v["state"] == "idle" && v.get("program").is_none()
        });
        assert!(self.codex.pids().is_empty());
        idle
    }

    fn log(&self, path: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.0.join(path))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn check_opening(&self, method: &str, sandbox: &str) {
        let requests = self.log("requests");
        let methods: Vec<_> = requests.iter().map(|v| &v["method"]).take(4).collect();
        assert_eq!(methods, ["initialize", "initialized", method, "turn/start"]);
        let params = &requests[2]["params"];
        assert_eq!(params["sandbox"], sandbox);
        assert_eq!(params["approvalPolicy"], "never");
        assert_eq!(requests[3]["params"]["input"][0]["type"], "text");
        assert_eq!(requests[3]["params"]["input"][0]["text"], PROMPT);
    }

    fn assistant_text(&self) -> Vec<Value> {
        self.events
            .all()
            .into_iter()
            .filter(|v| (v["kind"] == "delta" || v["kind"] == "block") && v["block"] == "text")
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.codex.stop();
    }
}

#[test]
fn streams_before_completion_without_repeating_the_final_text() {
    let fixture = Fixture::start("stream", "", "read-only");
    let first = fixture.first_delta();
    assert_eq!(fixture.assistant_text(), std::slice::from_ref(&first));
    assert_eq!(fixture.events.count(|v| v["kind"] == "result"), 0);
    fs::write(fixture.dir.0.join("release"), "").unwrap();

    assert_ne!(fixture.idle()["failed"], true);
    assert!(fixture.dir.0.join("closed").is_file());
    fixture.check_opening("thread/start", "read-only");
    fixture.events.wait("thread id", |v| {
        v["kind"] == "init" && v["native_id"] == THREAD
    });
    let text = fixture.assistant_text();
    assert_eq!(text.len(), 2, "assistant events: {text:#?}");
    assert_eq!(text[1]["kind"], "delta");
    assert_eq!(text[1]["text"], "world!");
    assert!(first["key"].as_str().is_some_and(|key| !key.is_empty()));
    assert_eq!(text[1]["key"], first["key"]);
    assert_eq!(fixture.events.count(|v| v["kind"] == "result"), 1);
    let result = fixture
        .events
        .wait("successful turn result", |v| v["kind"] == "result");
    assert_ne!(result["is_error"], true);
}

#[test]
fn resumes_with_the_selected_sandbox_and_accepts_an_item_without_deltas() {
    let fixture = Fixture::start("resume", THREAD, "workspace-write");
    assert_ne!(fixture.idle()["failed"], true);
    fixture.check_opening("thread/resume", "workspace-write");
    let text = fixture.assistant_text();
    assert_eq!(text.len(), 1, "assistant events: {text:#?}");
    assert_eq!(text[0]["text"], "Hello, world!");
}

#[test]
fn disconnect_after_turn_submission_does_not_replay_the_prompt() {
    for scenario in ["disconnect-before-reply", "disconnect-after-reply"] {
        let fixture = Fixture::start(scenario, "", "read-only");
        let idle = fixture.idle();
        assert_eq!(idle["failed"], true, "{scenario}: {idle}");
        assert_ne!(idle["unsent"], true, "{scenario}: {idle}");
        let launches = fixture.log("launches");
        assert_eq!(launches.len(), 1, "{scenario}: {launches:?}");
        fixture.check_opening("thread/start", "read-only");
        assert!(fixture.assistant_text().is_empty());
    }
}

#[test]
fn interrupt_ends_a_streaming_turn_without_requeuing_the_prompt() {
    let fixture = Fixture::start("cancel", "", "read-only");
    let first = fixture.first_delta();
    assert_eq!(fixture.codex.pids().len(), 1);
    fixture.codex.interrupt().unwrap();

    assert_eq!(fixture.idle()["failed"], true);
    assert_eq!(
        fixture.log("requests").last().unwrap()["method"],
        "turn/interrupt"
    );
    assert_eq!(fixture.events.count(|v| v["kind"] == "result"), 1);
    assert_eq!(fixture.events.count(|v| v["interrupted"] == true), 1);
    assert_eq!(fixture.assistant_text(), [first]);
    assert_eq!(fixture.log("launches").len(), 1);
    assert_eq!(
        fixture
            .events
            .count(|v| v["unsent"] == true || v["resume_lost"] == true),
        0
    );
}

#[test]
fn rejected_resume_keeps_the_thread_and_never_sends_the_input() {
    for scenario in ["wrong-cwd", "wrong-roots", "wrong-sandbox"] {
        let f = Fixture::start(scenario, THREAD, "workspace-write");
        let idle = f.idle();
        assert_eq!(idle["failed"], true);
        assert_eq!(idle["unsent"], true);
        assert_ne!(idle["resume_lost"], true);
        assert!(f.dir.0.join("closed").is_file());
        assert_eq!(f.events.count(|v| v["kind"] == "result"), 1);
    }
}

#[test]
fn legacy_flag_is_ignored_and_custom_arguments_keep_exec() {
    for (args, stream) in [
        (vec!["--feather-stream"], true),
        (vec!["--profile", "work"], false),
        (vec!["--feather-stream", "--profile", "work"], false),
    ] {
        let dir = TempDir::new();
        let events = Events::default();
        let opts = StartOpts {
            program: dir.script(
                r#"printf '%s\n' "$@" > args
cat >/dev/null"#,
            ),
            cwd: dir.0.display().to_string(),
            extra_args: args.into_iter().map(String::from).collect(),
            ..Default::default()
        };
        let codex = Codex::start(&opts, events.emit()).unwrap();
        assert_eq!(codex.stream, stream);
        if !stream {
            codex.send("hello", &[]).unwrap();
            events.wait("exec exit", |v| {
                v["state"] == "idle" && v.get("program").is_none()
            });
            let argv = fs::read_to_string(dir.0.join("args")).unwrap();
            assert!(argv.starts_with("exec\n"));
            assert!(argv.contains("\n--profile\nwork\n"));
            assert!(!argv.contains("--feather-stream"));
        }
    }
}
