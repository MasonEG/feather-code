//! Loads and saves config.json and native-state.json without losing what is already on disk: a file
//! that cannot be read is moved aside, and two running copies of the app do not undo each other.
use crate::sys;
use serde_json::{json, Map, Value};
use std::{
    fs::{File, TryLockError},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const CONFIG: &str = "config.json";
const STATE: &str = "native-state.json";

enum Read {
    Missing,
    Object(Value),
    Bad(String),
}

fn read(path: &Path) -> Read {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Err(e) => Read::Bad(e.to_string()),
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) if v.is_object() => Read::Object(v),
            Ok(_) => Read::Bad("not a JSON object".into()),
            Err(e) => Read::Bad(e.to_string()),
        },
    }
}

/// Renames a file we could not read to `<name>.<time>.bad`, never over an existing copy.
fn set_aside(path: &Path) -> Result<PathBuf, String> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut stamp = secs.to_string();
    let mut n = 1;
    loop {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{stamp}.bad"));
        let to = PathBuf::from(name);
        if to.symlink_metadata().is_err() {
            return std::fs::rename(path, &to)
                .map(|_| to)
                .map_err(|e| e.to_string());
        }
        n += 1;
        stamp = format!("{secs}-{n}");
    }
}

/// Our changes since `base`, applied on top of what is on disk now. Objects merge key by key; anything
/// else that both sides changed keeps our value.
fn merge(base: Option<&Value>, ours: Option<&Value>, disk: Option<&Value>) -> Option<Value> {
    if ours == base {
        return disk.cloned();
    }
    if disk == base {
        return ours.cloned();
    }
    if let (Some(Value::Object(o)), Some(Value::Object(d))) = (ours, disk) {
        let empty = Map::new();
        let b = base.and_then(Value::as_object).unwrap_or(&empty);
        let mut out = Map::new();
        for key in o.keys().chain(d.keys().filter(|k| !o.contains_key(*k))) {
            if let Some(v) = merge(b.get(key), o.get(key), d.get(key)) {
                out.insert(key.clone(), v);
            }
        }
        return Some(Value::Object(out));
    }
    ours.cloned()
}

pub struct Store {
    dir: PathBuf,
    /// Holds the lock for as long as the app runs.
    _lock: Option<File>,
    /// Another copy of the app owns native-state.json.
    second: bool,
    /// config.json as we last read or wrote it.
    config_base: Value,
    /// native-state.json could be neither read nor moved aside.
    state_blocked: bool,
    /// Problems to show once the window is up.
    pub warnings: Vec<String>,
}

fn retire_stream_flag(cfg: &mut Value) {
    if cfg["codex_args"]
        .as_str()
        .is_some_and(|args| args.trim() == "--feather-stream")
    {
        if let Some(settings) = cfg.as_object_mut() {
            settings.remove("codex_args");
        }
    }
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let mut second = false;
        let mut lock = None;
        // Where locks are unsupported, run as the only copy.
        if let Ok(file) = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("instance.lock"))
        {
            match file.try_lock() {
                Ok(()) => lock = Some(file),
                Err(TryLockError::WouldBlock) => second = true,
                Err(TryLockError::Error(_)) => {}
            }
        }
        let warnings = if second {
            vec![
                "feather-code is already running. Tabs in this window will not be \
                  remembered after you quit. Settings are still saved."
                    .into(),
            ]
        } else {
            Vec::new()
        };
        Self {
            dir,
            _lock: lock,
            second,
            config_base: json!({}),
            state_blocked: false,
            warnings,
        }
    }

    fn load(&mut self, name: &str, lost: &str) -> Result<Option<Value>, ()> {
        let path = self.dir.join(name);
        let error = match read(&path) {
            Read::Missing => return Ok(None),
            Read::Object(v) => return Ok(Some(v)),
            Read::Bad(e) => e,
        };
        let kept = set_aside(&path);
        self.warnings.push(match &kept {
            Ok(to) => format!(
                "{name} could not be read, so {lost}.\nThe old file was kept as:\n{}\n\n{error}",
                to.display()
            ),
            Err(e) => format!(
                "{name} could not be read, so {lost}.\nIt will not be saved until you move or fix it:\n{}\n\n{error}\n{e}",
                path.display()
            ),
        });
        if name == STATE {
            self.state_blocked = kept.is_err();
        }
        Err(())
    }

    pub fn load_config(&mut self) -> Value {
        let mut cfg = self
            .load(CONFIG, "settings are back to their defaults")
            .ok()
            .flatten()
            .unwrap_or_else(|| json!({}));
        // Normalize both sides of the merge so cleanup never counts as a local edit.
        retire_stream_flag(&mut cfg);
        self.config_base = cfg.clone();
        cfg
    }

    /// The saved tabs, or those of the older Tauri app when this one has not saved any yet.
    pub fn load_state(&mut self) -> Value {
        match self.load(STATE, "your open tabs were not restored") {
            Ok(Some(v)) => v,
            Ok(None) => match read(&self.dir.join("state.json")) {
                Read::Object(v) => v,
                _ => Value::Null,
            },
            Err(()) => Value::Null,
        }
    }

    /// Writes our changes to config.json, keeping what another copy of the app changed meanwhile.
    pub fn save_config(&mut self, cfg: &mut Value) -> Result<(), String> {
        let path = self.dir.join(CONFIG);
        let mut merged = match read(&path) {
            Read::Missing => cfg.clone(),
            Read::Object(disk) => merge(Some(&self.config_base), Some(cfg), Some(&disk))
                .unwrap_or_else(|| cfg.clone()),
            Read::Bad(e) => {
                set_aside(&path).map_err(|e2| {
                    format!(
                        "Settings were not saved because {} cannot be read ({e}) or moved ({e2}).",
                        path.display()
                    )
                })?;
                cfg.clone()
            }
        };
        retire_stream_flag(&mut merged);
        let bytes = serde_json::to_vec_pretty(&merged).map_err(|e| e.to_string())?;
        sys::write_atomic(&path, &bytes)
            .map_err(|e| format!("Settings could not be saved to {}: {e}", path.display()))?;
        self.config_base = merged.clone();
        *cfg = merged;
        Ok(())
    }

    pub fn save_state(&mut self, state: &Value) -> Result<(), String> {
        if self.second {
            return Ok(());
        }
        let path = self.dir.join(STATE);
        if self.state_blocked {
            if let Read::Bad(e) = read(&path) {
                set_aside(&path).map_err(|_| format!("{} cannot be read: {e}", path.display()))?;
            }
            self.state_blocked = false;
        }
        sys::write_atomic(&path, state.to_string().as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::temp_dir;

    fn bad_copies(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".bad"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn unreadable_files_are_kept_and_reported() {
        let dir = temp_dir("store");
        std::fs::write(dir.join(CONFIG), "{\"font_size\": 1").unwrap();
        std::fs::write(dir.join(STATE), "[1]").unwrap();
        // The older app's file must not come back in place of the broken one.
        std::fs::write(dir.join("state.json"), "{\"old\": true}").unwrap();
        let mut store = Store::open(dir.clone());
        let mut cfg = store.load_config();
        assert_eq!(cfg, json!({}));
        assert_eq!(store.load_state(), Value::Null);
        assert_eq!(store.warnings.len(), 2);
        cfg["a"] = json!(1);
        store.save_config(&mut cfg).unwrap();
        store.save_state(&json!({"v": 1})).unwrap();
        assert_eq!(bad_copies(&dir), ["[1]", "{\"font_size\": 1"]);

        // Damaged while we run: still not overwritten.
        std::fs::write(dir.join(CONFIG), "oops").unwrap();
        cfg["a"] = json!(2);
        store.save_config(&mut cfg).unwrap();
        assert!(bad_copies(&dir).contains(&"oops".to_string()));
        assert!(matches!(read(&dir.join(CONFIG)), Read::Object(v) if v == json!({"a": 2})));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_files_load_quietly_and_import_the_older_state() {
        let dir = temp_dir("store");
        std::fs::write(dir.join("state.json"), "{\"old\": true}").unwrap();
        let mut store = Store::open(dir.clone());
        assert_eq!(store.load_config(), json!({}));
        assert_eq!(store.load_state(), json!({"old": true}));
        assert!(store.warnings.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_config_retires_the_standalone_codex_streaming_opt_in() {
        let dir = temp_dir("store");
        let path = dir.join(CONFIG);
        let mut store = Store::open(dir.clone());
        for (args, expected) in [
            (" \t--feather-stream\n", json!({"theme": "a"})),
            (
                "--feather-stream --search",
                json!({"theme": "a", "codex_args": "--feather-stream --search"}),
            ),
        ] {
            let original = json!({"theme": "a", "codex_args": args});
            sys::write_atomic(&path, original.to_string().as_bytes()).unwrap();
            let mut cfg = store.load_config();
            assert_eq!(cfg, expected);
            assert!(matches!(read(&path), Read::Object(v) if v == original));
            store.save_config(&mut cfg).unwrap();
            assert!(matches!(read(&path), Read::Object(v) if v == expected));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn retiring_the_stream_flag_preserves_another_windows_custom_args() {
        let dir = temp_dir("store");
        let path = dir.join(CONFIG);
        sys::write_atomic(&path, br#"{"codex_args":"--feather-stream"}"#).unwrap();
        let mut store = Store::open(dir.clone());
        let mut cfg = store.load_config();
        sys::write_atomic(&path, br#"{"codex_args":"--profile work"}"#).unwrap();
        cfg["theme"] = json!("a");
        store.save_config(&mut cfg).unwrap();
        assert_eq!(cfg["codex_args"], "--profile work");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn second_copy_warns_leaves_tabs_alone_and_merges_settings() {
        let dir = temp_dir("store");
        std::fs::write(
            dir.join(CONFIG),
            r#"{"theme":"a","drop":1,"titles":{"x":"1"}}"#,
        )
        .unwrap();
        let mut first = Store::open(dir.clone());
        let mut second = Store::open(dir.clone());
        assert!(first.warnings.is_empty());
        assert_eq!(second.warnings.len(), 1);
        let mut cfg1 = first.load_config();
        let mut cfg2 = second.load_config();

        first.save_state(&json!({"tabs": 1})).unwrap();
        second.save_state(&json!({"tabs": 2})).unwrap();
        assert_eq!(first.load_state(), json!({"tabs": 1}));

        cfg1["theme"] = json!("b");
        cfg1["titles"]["y"] = json!("2");
        cfg1.as_object_mut().unwrap().remove("drop");
        first.save_config(&mut cfg1).unwrap();
        cfg2["titles"]["z"] = json!("3");
        cfg2["size"] = json!(14);
        second.save_config(&mut cfg2).unwrap();
        let want = json!({"theme":"b","size":14,"titles":{"x":"1","y":"2","z":"3"}});
        assert_eq!(cfg2, want);
        assert_eq!(first.load_config(), want);

        drop(first);
        // A process that another test is just starting may hold a copy of the lock until its exec.
        let free = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            Store::open(dir.clone()).warnings.is_empty()
        });
        assert!(free);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_state_save_is_an_error_and_can_be_retried() {
        let dir = temp_dir("store");
        let mut store = Store::open(dir.clone());
        // A file cannot replace a directory.
        std::fs::create_dir_all(dir.join(STATE).join("x")).unwrap();
        assert!(store.save_state(&json!({"v": 1})).is_err());
        std::fs::remove_dir_all(dir.join(STATE)).unwrap();
        store.save_state(&json!({"v": 1})).unwrap();
        assert_eq!(store.load_state(), json!({"v": 1}));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
