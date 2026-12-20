//! One tab owns a backend. Only the GUI thread mutates the tab; reader threads post events.
use crate::backends::{self, Attachment, Backend, Emit, StartOpts};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path, sync::Arc};

pub struct Session {
    pub backend: String,
    pub cwd: String,
    pub model: String,
    pub effort: String,
    pub acp_effort: Value,
    pub claude_efforts: Value,
    pub mode: String,
    pub agent: String,
    pub resume: String,
    pub history_path: String,
    pub title: String,
    pub draft: String,
    pub attachments: Vec<Attachment>,
    pub queue: VecDeque<(String, Vec<Attachment>)>,
    pub running: bool,
    pub live: Option<Arc<dyn Backend>>,
    selections: Value,
    pub fork: bool,
    generation: u64,
}

fn expand(path: &str) -> String {
    if path == "~" {
        backends::home().to_string_lossy().into_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        backends::home().join(rest).to_string_lossy().into_owned()
    } else {
        path.into()
    }
}

impl Session {
    pub fn new(cfg: &Value) -> Self {
        Self::restore(&Value::Null, cfg)
    }

    pub fn restore(s: &Value, cfg: &Value) -> Self {
        let backend = s["backend"]
            .as_str()
            .or(cfg["backend"].as_str())
            .unwrap_or("claude");
        let cwd = s["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(cfg["cwd"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("~");
        let mut tab = Self {
            cwd: expand(cwd),
            title: s["title"].as_str().unwrap_or_default().into(),
            draft: s["draft"].as_str().unwrap_or_default().into(),
            history_path: s["historyPath"]
                .as_str()
                .or(s["path"].as_str())
                .unwrap_or_default()
                .into(),
            agent: s["agent"].as_str().unwrap_or_default().into(),
            selections: s["selections"]
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into(),
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            acp_effort: Value::Null,
            claude_efforts: Value::Null,
            mode: String::new(),
            resume: String::new(),
            attachments: Vec::new(),
            queue: VecDeque::new(),
            live: None,
            running: false,
            fork: false,
            generation: 0,
        };
        tab.select(backend, s, cfg);
        // A few older snapshots kept the Claude transcript ID after switching CLIs.
        if backend != "claude" {
            let transcript_id = Path::new(&tab.history_path)
                .file_stem()
                .and_then(|x| x.to_str());
            if transcript_id == Some(tab.resume.as_str()) {
                tab.resume.clear();
                if backend == "codex" && tab.model == "gpt-5.2-codex" {
                    let models = backends::codex::models();
                    if !models.is_empty() && !models.contains(&tab.model) {
                        tab.model = cfg["codex_model"].as_str().unwrap_or_default().into();
                    }
                }
            }
            let source = s["sourceId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .or(transcript_id);
            if let Some(id) = source.filter(|_| tab.selections["claude"]["resume"].is_null()) {
                tab.selections["claude"]["resume"] = json!(id);
            }
        }
        if let Some(attachments) = s.get("attachments") {
            tab.attachments = serde_json::from_value(attachments.clone()).unwrap_or_default();
        }
        tab
    }

    fn select(&mut self, backend: &str, saved: &Value, cfg: &Value) {
        self.backend = backend.into();
        let mode = match backend {
            "codex" => cfg["sandbox"].as_str().unwrap_or("workspace-write"),
            "claude" => cfg["permission_mode"].as_str().unwrap_or("default"),
            _ => "",
        };
        self.mode = saved["mode"].as_str().unwrap_or(mode).into();
        self.model = saved["model"]
            .as_str()
            .or(cfg[format!("{backend}_model")].as_str())
            .unwrap_or_default()
            .into();
        self.effort = saved["effort"].as_str().unwrap_or_default().into();
        self.resume = saved["resume"]
            .as_str()
            .or(saved["native_id"].as_str())
            .unwrap_or_default()
            .into();
        self.fork = backend == "claude" && saved["fork"] == true;
    }

    pub fn switch_backend(&mut self, backend: &str, cfg: &Value) {
        if self.backend == backend {
            return;
        }
        self.stop();
        self.selections[&self.backend] = json!({
            "resume": self.resume, "model": self.model, "effort": self.effort, "mode": self.mode, "fork": self.fork
        });
        self.select(backend, &self.selections[backend].clone(), cfg);
    }

    // Unsent turns become drafts on restart. Never auto-submit a saved message.
    pub fn snapshot(&self) -> Value {
        let draft = self
            .queue
            .iter()
            .map(|(s, _)| s.as_str())
            .chain([self.draft.as_str()])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let attachments: Vec<_> = self
            .queue
            .iter()
            .flat_map(|(_, a)| a)
            .chain(&self.attachments)
            .map(|a| json!({"path":a.path, "mime":a.mime, "name":a.name}))
            .collect();
        json!({"backend":self.backend, "cwd":self.cwd, "title":self.title, "draft":draft,
            "model":self.model, "effort":self.effort, "mode":self.mode, "agent":self.agent, "resume":self.resume,
            "historyPath":self.history_path, "selections":self.selections, "fork":self.fork,
            "attachments":attachments})
    }

    pub fn set_model(&mut self, value: &str) -> Result<(), String> {
        let model = value.trim();
        if model != self.model {
            if let Some(b) = &self.live {
                b.set_option(
                    "model",
                    if model.is_empty() && self.backend == "claude" {
                        "default"
                    } else {
                        model
                    },
                )?;
            }
            self.model = model.into();
        }
        Ok(())
    }

    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        if let Some(b) = &self.live {
            b.set_option("effort", value)?;
        }
        if self.backend != "acp" {
            self.effort = value.into();
        }
        Ok(())
    }

    pub fn set_mode(&mut self, value: &str) -> Result<(), String> {
        if value != self.mode {
            if let Some(b) = &self.live {
                b.set_option(
                    if self.backend == "acp" {
                        "mode"
                    } else {
                        "permission_mode"
                    },
                    value,
                )?;
            }
            self.mode = value.into();
        }
        Ok(())
    }

    fn start(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        let folder = expand(if self.cwd.trim().is_empty() {
            "~"
        } else {
            self.cwd.trim()
        });
        self.cwd = Path::new(&folder)
            .canonicalize()
            .map_err(|e| format!("{folder}: {e}"))?
            .to_string_lossy()
            .into();
        if !Path::new(&self.cwd).is_dir() {
            return Err(format!("Not a folder: {}", self.cwd));
        }
        let path_key = match self.backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "acp" => "acp_command",
            other => return Err(format!("Unknown backend: {other}")),
        };
        let args = cfg[format!("{}_args", self.backend)]
            .as_str()
            .unwrap_or_default();
        let mut opts = StartOpts {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            resume: self.resume.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            program: expand(cfg[path_key].as_str().unwrap_or_default()),
            extra_args: shell_words::split(args)
                .map_err(|e| format!("Invalid extra arguments: {e}"))?,
            ..Default::default()
        };
        // A stopped child may still be draining stdout when its replacement starts.
        let generation = self.generation;
        let post: Emit = Arc::new(move |mut event| {
            event["generation"] = json!(generation);
            emit(event);
        });
        let live: Arc<dyn Backend> = match self.backend.as_str() {
            "claude" => {
                opts.permission_mode = self.mode.clone();
                opts.agent = self.agent.clone();
                if self.fork && !self.resume.is_empty() {
                    opts.extra_args.push("--fork-session".into());
                }
                if cfg["mcp_enabled"] == true {
                    opts.mcp_config = crate::mcp::write(&cfg["mcp"], &crate::config_dir())?;
                    opts.strict_mcp = cfg["mcp_strict"] != false;
                }
                Arc::new(backends::claude::Claude::start(&opts, post)?)
            }
            "codex" => {
                opts.sandbox = self.mode.clone();
                Arc::new(backends::codex::Codex::start(&opts, post)?)
            }
            _ => Arc::new(backends::acp::Acp::start(&opts, post)?),
        };
        self.live = Some(live);
        Ok(())
    }

    pub fn send(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if self.draft.trim().is_empty() && self.attachments.is_empty() {
            return Ok(());
        }
        self.queue.push_back((
            std::mem::take(&mut self.draft),
            std::mem::take(&mut self.attachments),
        ));
        if self.running {
            return Ok(());
        }
        self.dispatch(cfg, emit)
    }

    fn dispatch(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        if self.live.is_none() {
            if let Err(err) = self.start(cfg, emit.clone()) {
                self.stop();
                return Err(err);
            }
        }
        let (text, files) = self.queue.front().unwrap();
        if let Err(err) = self.live.as_ref().unwrap().send(text, files) {
            self.stop();
            return Err(err);
        }
        self.running = true;
        if self.title.is_empty() {
            self.title = text
                .trim()
                .lines()
                .next()
                .or_else(|| files.first().map(|a| a.name.as_str()))
                .unwrap_or_default()
                .chars()
                .take(60)
                .collect();
        }
        let (mut message, files) = self.queue.pop_front().unwrap();
        let mut images = Vec::new();
        for file in files {
            if file.mime.starts_with("image/") {
                images.push(json!({"path":file.path,"mime":file.mime}));
                continue;
            }
            if !message.is_empty() {
                message.push('\n');
            }
            message.push_str(&file.path);
        }
        emit(json!({"kind":"user", "text":message,"images":images}));
        Ok(())
    }

    pub fn accepts(&self, ev: &Value) -> bool {
        ev["generation"]
            .as_u64()
            .is_none_or(|g| g == self.generation)
    }

    pub fn event(&mut self, ev: &Value, cfg: &Value, emit: Emit) {
        if !self.accepts(ev) || ev["replay"] == true {
            return;
        }
        match ev["kind"].as_str() {
            Some("init") => {
                if let Some(id) = ev["native_id"].as_str().filter(|s| !s.is_empty()) {
                    self.resume = id.into();
                    if self.fork {
                        self.history_path.clear();
                        self.fork = false;
                    }
                }
                if self.backend == "acp" {
                    if let Some(mode) = ev["modes"]["currentModeId"].as_str() {
                        self.mode = mode.into();
                    }
                }
            }
            Some("commands") if self.backend == "claude" => {
                self.claude_efforts = ev["efforts"].clone()
            }
            Some("effort") if self.backend == "acp" => self.acp_effort = ev.clone(),
            Some("result") if ev["is_error"] == true => self.unqueue(),
            Some("state") => match ev["state"].as_str() {
                Some("running" | "waiting") => self.running = true,
                Some("exited") => {
                    self.live = None;
                    self.stop();
                }
                // The initial idle announcement precedes the first running event.
                Some("idle") if ev.get("program").is_none() => {
                    self.running = false;
                    if ev["failed"] == true {
                        self.unqueue();
                    } else if !self.queue.is_empty() {
                        if let Err(err) = self.dispatch(cfg, emit.clone()) {
                            emit(json!({"kind":"error","text":err}));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn unqueue(&mut self) {
        while let Some((mut text, mut files)) = self.queue.pop_back() {
            if !text.is_empty() && !self.draft.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&self.draft);
            self.draft = text;
            files.append(&mut self.attachments);
            self.attachments = files;
        }
    }

    pub fn interrupt(&mut self) -> Result<(), String> {
        self.unqueue();
        if let Some(b) = &self.live {
            b.interrupt()?;
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        self.generation += 1;
        self.acp_effort = Value::Null;
        self.claude_efforts = Value::Null;
        self.running = false;
        self.unqueue();
        if let Some(b) = self.live.take() {
            b.stop();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(b) = self.live.take() {
            b.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_preserves_the_right_thread_and_model() {
        let cfg = json!({"codex_model":"test-model", "sandbox":"read-only"});
        let saved =
            json!({"backend":"claude","resume":"original","model":"sonnet","effort":"medium"});
        let mut tab = Session::restore(&saved, &cfg);
        tab.switch_backend("codex", &cfg);
        assert!(tab.resume.is_empty());
        assert_eq!(tab.model, "test-model");
        assert_eq!(tab.mode, "read-only");
        assert!(tab.effort.is_empty());
        tab.set_effort("high").unwrap();
        tab.resume = "second".into();
        let mut restored = Session::restore(&tab.snapshot(), &cfg);
        restored.switch_backend("claude", &cfg);
        assert_eq!(restored.resume, "original");
        assert_eq!(restored.model, "sonnet");
        assert_eq!(restored.effort, "medium");
        restored.switch_backend("codex", &cfg);
        assert_eq!(restored.resume, "second");
        assert_eq!(restored.effort, "high");
    }

    #[test]
    fn queued_messages_reopen_as_a_draft_in_order() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.running = true;
        tab.draft = "first".into();
        tab.attachments.push(Attachment {
            path: "/tmp/test.png".into(),
            ..Default::default()
        });
        tab.send(&cfg, Arc::new(|_| panic!("queued turns must wait")))
            .unwrap();
        tab.draft = "second".into();
        let restored = Session::restore(&tab.snapshot(), &cfg);
        assert_eq!(restored.draft, "first\n\nsecond");
        assert_eq!(restored.attachments[0].path, "/tmp/test.png");
        assert!(restored.queue.is_empty());
        assert!(restored.live.is_none());
    }

    #[test]
    fn failed_start_preserves_input_and_invalidates_stale_events() {
        let cfg = json!({"backend":"codex","codex_path":"/dev/null/missing-cli"});
        let mut tab = Session::new(&cfg);
        tab.draft = "retry me".into();
        let old = json!({"kind":"state","state":"idle","generation":tab.generation});
        assert!(tab.send(&cfg, Arc::new(|_| {})).is_err());
        assert_eq!(tab.draft, "retry me");
        assert!(!tab.running);
        assert!(tab.live.is_none());
        assert!(!tab.accepts(&old));
    }
}
