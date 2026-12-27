//! A record of each session's subagents that outlives the app: one append-only JSON-lines file per session that starts
//! any, readable only by the user. Turn it off with `"orch_run_records": false` in the settings.

use super::*;
use crate::platform::OpenOptionsExt;
use std::time::{SystemTime, UNIX_EPOCH};

const KEEP: usize = 200;
/// Longest text kept of one tool call's input.
const MAX_INPUT: usize = 2 << 10;

pub(super) struct RunLog {
    path: PathBuf,
    header: Value,
    /// None until the first record, and again after a write failed.
    file: Mutex<Option<std::fs::File>>,
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `input` as text, cut to a useful length.
pub(super) fn clip(input: &Value) -> Value {
    let text = input.to_string();
    if text.len() <= MAX_INPUT {
        return input.clone();
    }
    json!(format!("{}…", &text[..text.floor_char_boundary(MAX_INPUT)]))
}

/// Removes the oldest records, so that `KEEP` are left with a new one. Their names sort by time.
fn prune(dir: &Path) {
    let mut old: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("run-") && name.ends_with(".jsonl")
        })
        .collect();
    old.sort();
    let extra = (old.len() + 1).saturating_sub(KEEP);
    for p in &old[..extra] {
        let _ = std::fs::remove_file(p);
    }
}

impl RunLog {
    pub(super) fn new(
        tab_id: usize,
        slug: &str,
        schema: &str,
        ctx: &ParentContext,
    ) -> Option<Self> {
        if ctx.config_dir.as_os_str().is_empty() || ctx.cfg["orch_run_records"] == false {
            return None;
        }
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "run-{:013}-p{}-t{tab_id}-{}.jsonl",
            now_ms(),
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        Some(Self {
            path: ctx.config_dir.join("orchestrator-runs").join(name),
            header: json!({
                "version": 1,
                "app": env!("CARGO_PKG_VERSION"),
                "schema_slug": slug,
                "schema": schema,
                "cwd": ctx.cwd,
                "backend": ctx.backend,
                "model": ctx.model,
                "mode": ctx.mode,
            }),
            file: Mutex::new(None),
        })
    }

    fn open(&self) -> std::io::Result<std::fs::File> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        set_mode(dir, 0o700)?;
        if !self.path.exists() {
            prune(dir);
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        if file.metadata()?.len() == 0 {
            write_line(&mut file, "run", self.header.clone())?;
        }
        Ok(file)
    }

    /// Never fails the work it records: an unwritable log only loses lines.
    fn write(&self, kind: &str, fields: Value) {
        let mut slot = self.file.lock().unwrap();
        if slot.is_none() {
            *slot = self.open().ok();
        }
        if let Some(file) = slot.as_mut() {
            if write_line(file, kind, fields).is_err() {
                *slot = None;
            }
        }
    }
}

fn write_line(file: &mut std::fs::File, kind: &str, mut fields: Value) -> std::io::Result<()> {
    fields["type"] = json!(kind);
    fields["ms"] = json!(now_ms());
    let mut line = fields.to_string();
    line.push('\n');
    file.write_all(line.as_bytes())
}

impl OrchestratorInner {
    pub(super) fn log(&self, kind: &str, fields: Value) {
        if let Some(log) = &self.run_log {
            log.write(kind, fields);
        }
    }

    /// Records how a subagent's turn ended.
    pub(super) fn log_end(&self, id: &str) {
        if self.run_log.is_none() {
            return;
        }
        let rec = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.subagents.iter().find(|r| r.id == id).map(|r| {
                let mut v = r.summary_json();
                v["output"] = json!(r.output);
                v["usage"] = r.usage.clone();
                v
            })
        };
        if let Some(rec) = rec {
            self.log("end", rec);
        }
    }
}

impl Orchestrator {
    /// The session's run record, once it has one.
    pub fn run_log_path(&self) -> Option<PathBuf> {
        let path = &self.inner.run_log.as_ref()?.path;
        path.is_file().then(|| path.clone())
    }
}

#[test]
fn prune_keeps_the_newest_records_and_other_files() {
    let d = crate::util::temp_dir("run-log-prune");
    for n in 0..KEEP + 5 {
        std::fs::write(d.join(format!("run-{n:013}-p1-t1-0.jsonl")), "x").unwrap();
    }
    std::fs::write(d.join("notes.txt"), "x").unwrap();
    prune(&d);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), KEEP);
    assert!(d.join("notes.txt").exists());
    assert!(d
        .join(format!("run-{:013}-p1-t1-0.jsonl", KEEP + 4))
        .exists());
    let _ = std::fs::remove_dir_all(&d);
}
