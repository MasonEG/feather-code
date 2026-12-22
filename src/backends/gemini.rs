//! Google Gemini CLI, through `gemini --output-format stream-json`: one process per turn,
//! continued with `--resume <session_id>`. Approval behavior is set by `--approval-mode`.

use super::{extract_images, home, Attachment, Backend, Emit, Leftovers, Proc, StartOpts};
use serde_json::{json, Value};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub fn locate(explicit: &str) -> Option<String> {
    let h = home();
    if let Some(path) = explicit.strip_prefix("~/") {
        return Some(h.join(path).to_string_lossy().into_owned());
    }
    let explicit = match explicit.trim() {
        "gemini" => "",
        _ => explicit,
    };
    super::find_program(
        explicit,
        "gemini",
        &[
            h.join(".local/bin/gemini").to_string_lossy().into(),
            h.join(".npm-global/bin/gemini").to_string_lossy().into(),
        ],
    )
}

pub fn models() -> Vec<String> {
    [
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-3-pro-preview",
        "gemini-3-flash-preview",
    ]
    .map(String::from)
    .to_vec()
}

pub struct Gemini {
    opts: Mutex<StartOpts>,
    prog: String,
    session_id: Arc<Mutex<String>>,
    cur: Arc<Mutex<Option<Arc<Proc>>>>,
    /// Servers and the like that earlier turns left running.
    leftovers: Arc<Leftovers>,
    /// The person ended this turn, so its exit is no failure.
    ended: Arc<AtomicBool>,
    turn: std::sync::atomic::AtomicU64,
    emit: Emit,
}

impl Gemini {
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Gemini, String> {
        let prog = locate(&o.program).ok_or(
            "Gemini CLI not found: install it (npm i -g @google/gemini-cli) or set its path in Settings",
        )?;
        emit(json!({"kind": "state", "state": "idle", "program": prog}));
        if !o.resume.is_empty() {
            emit(json!({"kind": "init", "native_id": o.resume, "model": o.model, "cwd": o.cwd}));
        }
        Ok(Gemini {
            opts: Mutex::new(o.clone()),
            prog,
            session_id: Arc::new(Mutex::new(o.resume.clone())),
            cur: Arc::new(Mutex::new(None)),
            leftovers: Default::default(),
            ended: Default::default(),
            turn: Default::default(),
            emit,
        })
    }
}

fn format_prompt(text: &str, atts: &[Attachment]) -> String {
    if atts.is_empty() {
        return text.to_string();
    }
    // Gemini CLI reads `@path` mentions directly for both files and images.
    let mentions: Vec<String> = atts
        .iter()
        .map(|a| {
            let p = a.path.replace(' ', "\\ ");
            format!("@{p}")
        })
        .collect();
    if text.is_empty() {
        mentions.join(" ")
    } else {
        format!("{}\n\n{text}", mentions.join(" "))
    }
}

fn map(
    v: &Value,
    emit: &dyn Fn(Value),
    session_id: &Mutex<String>,
    model: &str,
    cwd: &str,
    turn: u64,
    seg: &mut u64,
) {
    match v["type"].as_str().unwrap_or("") {
        "init" => {
            let sid = v["session_id"].as_str().unwrap_or("").to_string();
            if !sid.is_empty() {
                *session_id.lock().unwrap() = sid.clone();
            }
            let m = v["model"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(model);
            emit(json!({"kind": "init", "native_id": sid, "model": m, "cwd": cwd}));
        }
        "message" => {
            let role = v["role"].as_str().unwrap_or("");
            if role != "assistant" && role != "model" {
                return;
            }
            let text = v["content"].as_str().unwrap_or("");
            if text.is_empty() {
                return;
            }
            let kind = if v["delta"] == true { "delta" } else { "block" };
            emit(
                json!({"kind": kind, "key": format!("{turn}:msg:{seg}"), "block": "text", "text": text}),
            );
            if kind == "block" {
                *seg += 1;
            }
        }
        "tool_use" => {
            // Text after a tool is a new block, not more of the one above the tool.
            *seg += 1;
            let tid = v["tool_id"].as_str().unwrap_or("");
            let id = format!("{turn}:{tid}");
            let name = v["tool_name"]
                .as_str()
                .or(v["name"].as_str())
                .unwrap_or("tool");
            let input = v
                .get("parameters")
                .or_else(|| v.get("input"))
                .cloned()
                .unwrap_or(Value::Null);
            emit(json!({"kind": "tool", "id": id, "name": name, "input": input}));
        }
        "tool_result" => {
            let tid = v["tool_id"].as_str().unwrap_or("");
            let id = format!("{turn}:{tid}");
            let is_error = v["status"].as_str() == Some("error") || v["is_error"] == true;
            let raw = v
                .get("output")
                .or_else(|| v.get("content"))
                .unwrap_or(&Value::Null);
            let mut ev = json!({
                "kind": "tool_result",
                "id": id,
                "content": super::flatten_text(raw),
                "is_error": is_error,
            });
            let imgs = extract_images(raw);
            if !imgs.is_empty() {
                ev["images"] = json!(imgs);
            }
            emit(ev);
        }
        "error" => {
            let msg = v["message"]
                .as_str()
                .or(v["error"].as_str())
                .unwrap_or("Gemini error");
            emit(json!({"kind": "error", "text": msg}));
        }
        "result" => {
            let is_error = v["status"].as_str() == Some("error") || v["is_error"] == true;
            let stats = &v["stats"];
            let mut ev = json!({
                "kind": "result",
                "usage": stats,
                "is_error": is_error,
            });
            if let Some(cost) = stats["total_cost_usd"].as_f64() {
                ev["cost"] = json!(cost);
            }
            if let Some(ms) = stats["duration_ms"].as_f64() {
                ev["duration_ms"] = json!(ms);
            }
            if is_error {
                if let Some(msg) = v["error"]["message"].as_str().or(v["message"].as_str()) {
                    ev["text"] = json!(msg);
                }
            }
            emit(ev);
        }
        _ => {}
    }
}

impl Backend for Gemini {
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
        let mut current = self.cur.lock().unwrap();
        if current.is_some() {
            return Err("Gemini is still working on the last message".into());
        }
        let o = self.opts.lock().unwrap().clone();
        let prompt = format_prompt(text, atts);

        let mut cmd = Command::new(&self.prog);
        cmd.current_dir(&o.cwd)
            .args(["--output-format", "stream-json"]);
        if !o.model.is_empty() {
            cmd.args(["-m", &o.model]);
        }
        let mode = if o.permission_mode.is_empty() {
            "auto_edit"
        } else {
            &o.permission_mode
        };
        cmd.args(["--approval-mode", mode]);
        let sid = self.session_id.lock().unwrap().clone();
        if !sid.is_empty() {
            cmd.args(["--resume", &sid]);
        }
        cmd.args(&o.extra_args);
        for (k, v) in &o.env {
            cmd.env(k, v);
        }
        // Short prompts go via -p; very large prompts go on stdin to stay well below ARG_MAX.
        let use_stdin = prompt.len() > 65_536;
        if use_stdin {
            cmd.args(["-p", ""]);
        } else {
            cmd.args(["-p", &prompt]);
        }

        (self.emit)(json!({"kind": "state", "state": "running"}));
        let (watched, opening) = super::watch_opening(&self.emit);
        let (e2, e3) = (watched.clone(), self.emit.clone());
        let resuming = !sid.is_empty();
        self.ended.store(false, Ordering::Release);
        let ended = self.ended.clone();
        let sid_ref = self.session_id.clone();
        let (model, cwd) = (o.model.clone(), o.cwd.clone());
        let cur = self.cur.clone();
        let mut seg = 0;
        let turn = self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let proc = Proc::spawn_turn(
            cmd,
            watched,
            &self.leftovers,
            move |line| match serde_json::from_str::<Value>(line) {
                Ok(v) => map(&v, &*e2, &sid_ref, &model, &cwd, turn, &mut seg),
                Err(_) => e2(json!({"kind": "stderr", "text": line})),
            },
            move |code| {
                cur.lock().unwrap().take();
                if !ended.load(Ordering::Acquire)
                    && opening
                        .lock()
                        .unwrap()
                        .report_unopened(&e3, "Gemini", resuming, true, code)
                {
                    return;
                }
                if code.unwrap_or(0) != 0 {
                    e3(
                        json!({"kind": "error", "text": format!("gemini exited with status {}", code.unwrap_or(-1))}),
                    );
                }
                e3(json!({"kind": "state", "state": "idle", "failed": code != Some(0)}));
            },
        )?;
        *current = Some(proc.clone());
        drop(current);
        proc.write_and_close(if use_stdin { prompt } else { String::new() })
            .map_err(|e| format!("cannot send prompt to Gemini: {e}"))
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        let mut opts = self.opts.lock().unwrap();
        match key {
            "model" => opts.model = value.into(),
            "permission_mode" => opts.permission_mode = value.into(),
            // Changing the model resets the effort; Gemini has none, so there is nothing to reset.
            "effort" if value.is_empty() => {}
            _ => return Err(format!("unknown Gemini option: {key}")),
        }
        Ok(())
    }

    fn respond(&self, _: &str, _: &str) -> Result<(), String> {
        Err(
            "Gemini headless mode does not prompt for approval; change the approval mode instead"
                .into(),
        )
    }

    fn interrupt(&self) -> Result<(), String> {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            self.ended.store(true, Ordering::Release);
            p.interrupt();
        }
        self.leftovers.sweep();
        Ok(())
    }

    fn stop(&self) {
        if let Some(p) = self.cur.lock().unwrap().as_ref() {
            self.ended.store(true, Ordering::Release);
            p.kill();
        }
        self.leftovers.stop();
    }

    fn pids(&self) -> Vec<u32> {
        self.cur
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| vec![p.pid])
            .unwrap_or_default()
    }

    fn stop_groups(&self) -> Vec<u32> {
        let mut ids = self
            .cur
            .lock()
            .unwrap()
            .as_ref()
            .map(|p| p.groups())
            .unwrap_or_default();
        ids.extend(self.leftovers.ids());
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_gemini_stream_json_events() {
        let sid = Mutex::new(String::new());
        let events = Mutex::new(Vec::new());
        let emit = |v: Value| events.lock().unwrap().push(v);
        let mut seg = 0;

        map(
            &json!({"type": "init", "session_id": "gem-123", "model": "gemini-2.5-pro"}),
            &emit,
            &sid,
            "",
            "/tmp",
            1,
            &mut seg,
        );
        map(
            &json!({"type": "message", "role": "assistant", "content": "Hello ", "delta": true}),
            &emit,
            &sid,
            "",
            "/tmp",
            1,
            &mut seg,
        );
        map(
            &json!({"type": "tool_use", "tool_id": "t1", "tool_name": "read_file", "parameters": {"path": "a.rs"}}),
            &emit,
            &sid,
            "",
            "/tmp",
            1,
            &mut seg,
        );
        map(
            &json!({"type": "tool_result", "tool_id": "t1", "status": "success", "output": "fn main() {}"}),
            &emit,
            &sid,
            "",
            "/tmp",
            1,
            &mut seg,
        );
        map(
            &json!({"type": "result", "status": "success", "stats": {"input_tokens": 100, "output_tokens": 20}}),
            &emit,
            &sid,
            "",
            "/tmp",
            1,
            &mut seg,
        );

        assert_eq!(*sid.lock().unwrap(), "gem-123");
        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 5);
        assert_eq!(evs[0]["kind"], "init");
        assert_eq!(evs[0]["native_id"], "gem-123");
        assert_eq!(evs[1]["kind"], "delta");
        assert_eq!(evs[1]["text"], "Hello ");
        assert_eq!(evs[2]["kind"], "tool");
        assert_eq!(evs[2]["name"], "read_file");
        assert_eq!(evs[3]["kind"], "tool_result");
        assert_eq!(evs[3]["is_error"], false);
        assert_eq!(evs[4]["kind"], "result");
    }

    #[test]
    fn formats_attachments_as_at_mentions() {
        let atts = vec![Attachment {
            path: "/tmp/my file.png".into(),
            mime: "image/png".into(),
            name: "my file.png".into(),
        }];
        assert_eq!(
            format_prompt("describe", &atts),
            "@/tmp/my\\ file.png\n\ndescribe"
        );
    }

    #[test]
    fn text_after_a_tool_starts_a_new_block() {
        let sid = Mutex::new(String::new());
        let events = Mutex::new(Vec::new());
        let emit = |v: Value| events.lock().unwrap().push(v);
        let mut seg = 0;
        for v in [
            json!({"type": "message", "role": "assistant", "content": "a", "delta": true}),
            json!({"type": "message", "role": "assistant", "content": "b", "delta": true}),
            json!({"type": "tool_use", "tool_id": "t1", "tool_name": "x"}),
            json!({"type": "message", "role": "assistant", "content": "c", "delta": true}),
            json!({"type": "message", "role": "assistant", "content": "whole"}),
            json!({"type": "message", "role": "assistant", "content": "next"}),
        ] {
            map(&v, &emit, &sid, "", "/tmp", 1, &mut seg);
        }
        let ev = events.lock().unwrap();
        assert_eq!(ev[0]["key"], ev[1]["key"]);
        assert_ne!(ev[1]["key"], ev[3]["key"]);
        // A whole message completes the text streamed so far; the one after it is separate.
        assert_eq!(ev[3]["key"], ev[4]["key"]);
        assert_ne!(ev[4]["key"], ev[5]["key"]);
    }

    #[test]
    fn clearing_the_effort_is_not_an_error() {
        let g = Gemini::start(
            &StartOpts {
                program: "/bin/true".into(),
                ..Default::default()
            },
            Arc::new(|_| {}),
        )
        .unwrap();
        assert!(g.set_option("effort", "").is_ok());
        assert!(g.set_option("effort", "high").is_err());
    }

    #[test]
    fn a_session_that_cannot_be_resumed_returns_the_message_and_is_given_up() {
        use super::super::testing::{Events, TempDir};
        let dir = TempDir::new();
        let ev = Events::default();
        let program = dir.script("echo 'Error resuming session' >&2; exit 42");
        let opts = StartOpts {
            program,
            cwd: dir.0.display().to_string(),
            resume: "gone".into(),
            ..Default::default()
        };
        let g = Gemini::start(&opts, ev.emit()).unwrap();
        g.send("hi", &[]).unwrap();
        let end = ev.wait("exit", |v| v["state"] == "exited");
        assert_eq!(
            (&end["unsent"], &end["resume_lost"]),
            (&json!(true), &json!(true))
        );
    }
}
