//! The one trust gate for content that arrives with a project folder: `.feather-code/plugins`, `.feather-code/schemas`
//! and project agents. Nothing of it reaches a session until the user has accepted that exact content. Trust is stored
//! as `cfg["plugins"]["trusted_projects"] = [{"path", "hash"}]`, so any later change asks again.

use crate::agents::AgentDef;
use crate::orchestrator_schema::{LoadedSchema, SchemaScope, CAPPED};
use crate::platform::{geteuid, MetadataExt, OsStrExt, RealPath};
use crate::plugins::{Plugin, PluginRegistry, PluginScope};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Beyond these a project's content cannot be checked, and so cannot be trusted.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 64 << 20;
/// No manifest, prompt or schema is this large; it keeps a hostile file from filling memory.
const MAX_TEXT: u64 = 2 << 20;

fn canonical(cwd: &str) -> Option<PathBuf> {
    if cwd.trim().is_empty() {
        return None;
    }
    let p = match cwd.strip_prefix('~') {
        Some("") => crate::backends::home(),
        Some(rest) if rest.starts_with('/') => crate::backends::home().join(&rest[1..]),
        _ => PathBuf::from(cwd),
    };
    p.real_path().ok()
}

/// Folders whose project content applies to `cwd`, nearest first: `cwd`, then its parents up to and including the
/// repository root. Stops below the home folder and at the first parent another user owns.
pub fn project_dirs(cwd: &str) -> Vec<PathBuf> {
    let home = crate::backends::home();
    let home = home.real_path().unwrap_or(home);
    let me = geteuid();
    let mut out: Vec<PathBuf> = Vec::new();
    let mut cur = canonical(cwd);
    while let Some(p) = cur {
        if home.starts_with(&p) {
            break;
        }
        if !out.is_empty() && !p.metadata().is_ok_and(|m| m.uid() == me) {
            break;
        }
        let repo_root = p.join(".git").exists();
        cur = p.parent().map(Path::to_path_buf);
        out.push(p);
        if repo_root {
            break;
        }
    }
    out
}

/// Whether `path`, with symlinks resolved, lies inside `root`.
pub fn is_inside(root: &Path, path: &Path) -> bool {
    match (root.real_path(), path.real_path()) {
        (Ok(r), Ok(p)) => p.starts_with(r),
        _ => false,
    }
}

thread_local! {
    /// While set, [`read_inside`] returns only files of this snapshot, and only as they were when hashed.
    static CHECKED: RefCell<Option<Arc<Snapshot>>> = const { RefCell::new(None) };
}

/// Loads project content with `load`, which gets to see exactly the files that `snap` covers. This, and not a matching
/// set of rules in every loader, is what keeps a link or a late change from bringing in something nobody accepted.
/// Without a snapshot everything can be read, for listing only.
pub fn reading<T>(snap: Option<&Arc<Snapshot>>, load: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<Snapshot>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CHECKED.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(CHECKED.with(|c| c.replace(snap.cloned())));
    load()
}

/// Reads a text file that must, with symlinks resolved, be a regular file inside `root`, see also [`reading`].
pub fn read_inside(root: &Path, path: &Path) -> Result<String, String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let real = path.real_path().map_err(|e| fail(e.to_string()))?;
    if !is_inside(root, &real) {
        return Err(fail(format!("points outside {}", root.display())));
    }
    let meta = real.metadata().map_err(|e| fail(e.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_TEXT {
        return Err(fail("not a regular file under 2 MB".into()));
    }
    let text = std::fs::read_to_string(&real).map_err(|e| fail(e.to_string()))?;
    let checked = CHECKED.with(|c| {
        c.borrow()
            .as_ref()
            .is_none_or(|s| s.files.get(&real) == Some(&sha256(text.as_bytes())))
    });
    if !checked {
        return Err(fail("is not part of what was trusted".into()));
    }
    Ok(text)
}

// ---------------------------------------------------------------- fingerprint

type HashCache = Mutex<Option<HashMap<PathBuf, (crate::platform::FileStamp, [u8; 32])>>>;

/// SHA-256 of a file, remembered while its inode, size and times stay the same.
fn file_hash(path: &Path) -> Result<[u8; 32], String> {
    static CACHE: HashCache = Mutex::new(None);
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::File::open(path).map_err(err)?;
    let m = f.metadata().map_err(err)?;
    let stamp = crate::platform::file_stamp(&m);
    if let Some((stat, _)) = &stamp {
        if let Some((s, h)) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(path)) {
            if s == stat {
                return Ok(*h);
            }
        }
    }
    let mut sha = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        match f.read(&mut buf).map_err(err)? {
            0 => break,
            n => sha.update(&buf[..n]),
        }
    }
    let h = sha.finish();
    let Some((stat, ctime)) = stamp else {
        return Ok(h);
    };
    // Times are too coarse to tell two quick changes apart, so a fresh file is read again next time.
    let changed = SystemTime::UNIX_EPOCH + Duration::from_secs(ctime.max(0) as u64);
    if SystemTime::now()
        .duration_since(changed)
        .unwrap_or_default()
        < Duration::from_secs(2)
    {
        return Ok(h);
    }
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(HashMap::new);
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stat, h));
    Ok(h)
}

/// Project content at one moment: a hash of all of it, and each file it covers.
#[derive(Debug)]
pub struct Snapshot {
    /// As given to [`snapshot`].
    pub cwd: String,
    pub hash: String,
    files: HashMap<PathBuf, [u8; 32]>,
}

struct Walk<'a> {
    dir: &'a Path,
    files: &'a mut HashMap<PathBuf, [u8; 32]>,
    bytes: u64,
    seen: BTreeSet<PathBuf>,
    /// (path, kind and content), sorted by path before hashing.
    entries: Vec<(PathBuf, Vec<u8>)>,
}

impl Walk<'_> {
    fn add(&mut self, path: &Path) -> Result<(), String> {
        const TOO_LARGE: &str = "the project's plugin folders are too large to check";
        let Ok(meta) = path.symlink_metadata() else {
            return Ok(());
        };
        if !self.seen.insert(path.to_path_buf()) {
            return Ok(());
        }
        if self.seen.len() > MAX_FILES {
            return Err(TOO_LARGE.into());
        }
        if meta.file_type().is_symlink() {
            let to = std::fs::read_link(path).unwrap_or_default();
            self.entries.push((
                path.to_path_buf(),
                [b"l", to.as_os_str().as_bytes()].concat(),
            ));
            // Targets outside the project are never loaded; those inside count where they are.
            let Some(real) = path.real_path().ok().filter(|r| r.starts_with(self.dir)) else {
                return Ok(());
            };
            if path
                .parent()
                .and_then(|p| p.real_path().ok())
                .is_some_and(|p| p.starts_with(&real))
            {
                return Err(format!(
                    "{} links to a folder that contains it; remove the link",
                    path.display()
                ));
            }
            return self.add(&real);
        }
        if meta.is_dir() {
            if path.file_name().is_some_and(|n| n == ".git") {
                return Ok(());
            }
            let rd = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
            for e in rd {
                self.add(&e.map_err(|e| e.to_string())?.path())?;
            }
        } else if meta.is_file() {
            self.bytes += meta.len();
            if self.bytes > MAX_BYTES {
                return Err(TOO_LARGE.into());
            }
            let h = file_hash(path)?;
            self.files.insert(
                path.real_path()
                    .map_err(|e| format!("{}: {e}", path.display()))?,
                h,
            );
            self.entries
                .push((path.to_path_buf(), [b"f", h.as_slice()].concat()));
        }
        Ok(())
    }
}

/// Files inside the project that a plugin's hooks and MCP servers name on their command lines.
fn named_files(p: &Plugin, dir: &Path, cwd: &Path) -> Vec<PathBuf> {
    let root = p.root.to_string_lossy();
    let mut words: Vec<String> = Vec::new();
    for c in p.hooks.iter().flat_map(|h| &h.hooks) {
        let mut line = c.command.clone();
        for var in ["CLAUDE_PLUGIN_ROOT", "FEATHER_PLUGIN_ROOT"] {
            line = line
                .replace(&format!("${{{var}}}"), &root)
                .replace(&format!("${var}"), &root);
        }
        let line = shell_words::split(&line)
            .unwrap_or_else(|_| line.split_whitespace().map(String::from).collect());
        // What a hook writes to, such as its log, is not code; counting it would end the trust after every run.
        let mut output = false;
        for w in line {
            if !output {
                words.push(w.clone());
            }
            output = w.ends_with('>') || w == "tee" || (output && w.starts_with('-'));
        }
    }
    for m in &p.mcp_servers {
        words.extend(m.config["command"].as_str().map(String::from));
        let args = m.config["args"].as_array().into_iter().flatten();
        words.extend(args.filter_map(Value::as_str).map(String::from));
    }
    let mut out = Vec::new();
    for w in words {
        for base in [cwd, p.root.as_path()] {
            if let Ok(f) = base.join(&w).real_path() {
                if f.is_file() && f.starts_with(dir) {
                    out.push(f);
                }
            }
        }
    }
    out
}

/// Hash of all project content that could reach a session started in `cwd`.
pub fn fingerprint(cwd: &str) -> Result<String, String> {
    snapshot(cwd).map(|s| s.hash)
}

pub fn snapshot(cwd: &str) -> Result<Snapshot, String> {
    let dirs = project_dirs(cwd);
    let mut files = HashMap::new();
    let mut sha = Sha256::new();
    // Raised when the question shows more than before, so that everybody is asked again.
    sha.update(b"2");
    for (i, dir) in dirs.iter().enumerate() {
        let mut w = Walk {
            dir,
            files: &mut files,
            bytes: 0,
            seen: BTreeSet::new(),
            entries: Vec::new(),
        };
        for sub in [
            ".feather-code/plugins",
            ".feather-code/agents",
            ".claude/agents",
        ] {
            w.add(&dir.join(sub))?;
        }
        if i == 0 {
            w.add(&dir.join(".feather-code/schemas"))?;
        }
        if dir.join(".feather-code/plugin.json").exists() {
            // The folder is itself a plugin.
            for sub in [
                ".feather-code/plugin.json",
                "skills",
                "commands",
                "agents",
                "hooks",
                "schemas",
                ".mcp.json",
            ] {
                w.add(&dir.join(sub))?;
            }
        }
        for p in crate::plugins::project_plugins_in(dir) {
            let m = &p.manifest;
            for v in [
                &m.skills,
                &m.commands,
                &m.agents,
                &m.hooks,
                &m.mcp_servers,
                &m.schemas,
            ] {
                for rel in crate::plugins::extract_path_list(v.as_ref()) {
                    if let Ok(f) = crate::plugins::resolve_inside_root(&p.root, &rel) {
                        w.add(&f)?;
                    }
                }
            }
            for f in named_files(&p, dir, &dirs[0]) {
                w.add(&f)?;
            }
        }
        w.entries.sort();
        for (path, what) in w.entries {
            for part in [path.as_os_str().as_bytes(), &what] {
                sha.update(&(part.len() as u64).to_le_bytes());
                sha.update(part);
            }
        }
    }
    Ok(Snapshot {
        cwd: cwd.to_string(),
        hash: hex(&sha.finish()),
        files,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A short name for a folder, to keep the data of equally named plugins apart.
pub fn path_key(path: &Path) -> String {
    hex(&sha256(path.as_os_str().as_bytes())[..6])
}

// ---------------------------------------------------------------- decisions

fn trusted_hash(cfg: &Value, path: &str) -> Option<String> {
    // Entries from older versions are plain path strings; they carry no hash and so no longer count.
    let list = cfg.get("plugins")?.get("trusted_projects")?.as_array()?;
    let entry = list.iter().find(|e| e["path"].as_str() == Some(path))?;
    entry["hash"].as_str().map(String::from)
}

/// Whether the user accepted the project content of `cwd` exactly as it is now.
pub fn is_project_trusted(cfg: &Value, cwd: &str) -> bool {
    trusted_snapshot(cfg, cwd).is_some()
}

/// The project content of `cwd` as it is now, if the user accepted exactly that.
pub fn trusted_snapshot(cfg: &Value, cwd: &str) -> Option<Arc<Snapshot>> {
    let accepted = trusted_hash(cfg, &canonical(cwd)?.to_string_lossy())?;
    snapshot(cwd)
        .ok()
        .filter(|s| s.hash == accepted)
        .map(Arc::new)
}

/// What to tell the user when trusted content changed.
pub const LAPSED: &str = "This project's plugins, schemas or agents changed since you trusted them, so they are not used \
                          now. Send a message to review the changes.";

/// (folder, content) that the user declined in this run.
static DECLINED: Mutex<Option<HashSet<(PathBuf, String)>>> = Mutex::new(None);

/// Remembers that the user saw the content of `cwd` with this hash (empty if it cannot be checked) and said no.
pub fn decline(cwd: &str, hash: &str) {
    if let Some(dir) = canonical(cwd) {
        DECLINED
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .insert((dir, hash.to_string()));
    }
}

/// Whether the content of `cwd` was trusted once, changed since, and the user has not said no to it as it is now.
pub fn lapsed(cfg: &Value, cwd: &str) -> bool {
    let Some(dir) = canonical(cwd) else {
        return false;
    };
    let Some(accepted) = trusted_hash(cfg, &dir.to_string_lossy()) else {
        return false;
    };
    let now = fingerprint(cwd).unwrap_or_default();
    now != accepted
        && !DECLINED
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|d| d.contains(&(dir, now)))
}

/// Records that the user accepted the content with this `hash` (from [`fingerprint`], taken before it was shown).
pub fn trust_project(cfg: &mut Value, cwd: &str, hash: &str) {
    let Some(path) = canonical(cwd).map(|p| p.to_string_lossy().into_owned()) else {
        return;
    };
    if !cfg.is_object() {
        *cfg = json!({});
    }
    if !cfg["plugins"].is_object() {
        cfg["plugins"] = json!({});
    }
    let list = &mut cfg["plugins"]["trusted_projects"];
    if !list.is_array() {
        *list = json!([]);
    }
    if let Some(list) = list.as_array_mut() {
        list.retain(|e| e["path"].as_str().or(e.as_str()) != Some(path.as_str()));
        list.push(json!({"path": path, "hash": hash}));
    }
}

/// Test helper: a config that trusts the present content of `cwd`.
#[cfg(test)]
pub fn trusting(cwd: &Path) -> Value {
    let mut cfg = json!({});
    let cwd = cwd.to_string_lossy();
    trust_project(&mut cfg, &cwd, &fingerprint(&cwd).unwrap());
    cfg
}

/// (folder, hash before, hash after) of schema edits made in this app.
static OWN_EDITS: Mutex<Vec<(PathBuf, String, String)>> = Mutex::new(Vec::new());

/// Runs a change the user makes to `file`, which is project content, in this app, so that [`absorb_own_edits`] can keep
/// the trust. Not if any other file changed meanwhile.
pub fn own_edit<T>(cwd: &str, file: &Path, edit: impl FnOnce() -> T) -> T {
    let real = || file.real_path().ok();
    let (before, was) = (snapshot(cwd), real());
    let out = edit();
    if let (Some(dir), Ok(mut b), Ok(mut a)) = (canonical(cwd), before, snapshot(cwd)) {
        for f in [was, real()].into_iter().flatten() {
            b.files.remove(&f);
            a.files.remove(&f);
        }
        if a.files == b.files {
            OWN_EDITS.lock().unwrap().push((dir, b.hash, a.hash));
        }
    }
    out
}

/// Carries trust over the user's own edits, but only if nothing else changed: the chain of edits has to lead from the
/// trusted content (or from `empty`, see [`empty_hash`]) to exactly what is there now. Returns whether `cfg` changed.
pub fn absorb_own_edits(cfg: &mut Value, cwd: &str, empty: Option<String>) -> bool {
    let Some(dir) = canonical(cwd) else {
        return false;
    };
    let mut edits = Vec::new();
    OWN_EDITS.lock().unwrap().retain(|e| {
        let mine = e.0 == dir;
        if mine {
            edits.push(e.clone());
        }
        !mine
    });
    let start = empty.or_else(|| trusted_hash(cfg, &dir.to_string_lossy()));
    let Some(mut cur) = start.filter(|_| !edits.is_empty()) else {
        return false;
    };
    for (_, before, after) in &edits {
        if *before == cur {
            cur = after.clone();
        }
    }
    if fingerprint(cwd).is_ok_and(|now| now == cur) {
        trust_project(cfg, cwd, &cur);
        return true;
    }
    false
}

// ---------------------------------------------------------------- what the user is asked about

/// Project content waiting for a decision.
pub struct Pending {
    pub hash: Result<String, String>,
    pub text: String,
}

/// Shows control and text-direction characters instead of letting them disguise a command.
pub fn visible(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let hidden = (c.is_control() && c != '\n')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
        if hidden {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Same for a value that has to stay on its line, so that it cannot pass for another entry.
fn line(s: &str) -> String {
    visible(s).replace('\n', "\\n")
}

/// An explicit permission mode, for display. None is harmless: `default` lets a Codex agent write files, even when the
/// session itself is read-only.
fn mode_text(mode: &str) -> Option<String> {
    let m = mode.trim().trim_start_matches(CAPPED).trim();
    match m.to_ascii_lowercase().as_str() {
        "" | "inherit" => None,
        "default" | "ask" => Some(format!(
            "{} (on Codex: writes files without asking)",
            line(m)
        )),
        _ => Some(line(m)),
    }
}

fn agent_line(a: &AgentDef) -> String {
    let name = line(if a.qualified_name.is_empty() {
        &a.name
    } else {
        &a.qualified_name
    });
    match mode_text(&a.permission_mode) {
        Some(m) => format!("  {name}: asks for permission mode {m}\n"),
        None => format!("  {name}\n"),
    }
}

fn schema_line(slug: &str, s: &crate::orchestrator_schema::MultiAgentSchema) -> String {
    let own = s.permission_mode.as_opt_str().into_iter();
    let modes: BTreeSet<String> = own
        .chain(
            s.workers
                .iter()
                .filter_map(|w| w.permission_mode.as_opt_str()),
        )
        .filter_map(mode_text)
        .collect();
    let mut facts = Vec::new();
    if !modes.is_empty() {
        let modes: Vec<_> = modes.into_iter().collect();
        facts.push(format!(
            "runs agents with permission mode {}",
            modes.join(", ")
        ));
    }
    // The project's code goes to these services, whichever one the chat itself uses.
    use crate::agent_catalog::AgentSource;
    if s.workers
        .iter()
        .any(|w| w.source == AgentSource::AnyConnection)
    {
        facts.push("may use any of your connections".to_string());
    } else {
        let used: BTreeSet<&str> = s
            .workers
            .iter()
            .flat_map(|w| match w.source {
                AgentSource::Fixed => vec![w.backend.trim()],
                AgentSource::Catalog => w.catalog.iter().map(|c| c.backend.trim()).collect(),
                _ => Vec::new(),
            })
            .collect();
        if !used.is_empty() {
            let used: Vec<String> = used.into_iter().map(line).collect();
            facts.push(format!("uses the connections {}", used.join(", ")));
        }
    }
    if facts.is_empty() {
        return format!("  {}\n", line(slug));
    }
    format!("  {}: {}\n", line(slug), facts.join("; "))
}

/// A server's whole configuration: the usual parts in a readable form, everything else as it is written.
fn server_lines(cfg: &Value) -> String {
    let Some(obj) = cfg.as_object() else {
        return format!("    {}\n", line(&cfg.to_string()));
    };
    let mut out = String::new();
    let mut rest: Vec<&str> = obj.keys().map(String::as_str).collect();
    let args: Option<Vec<&str>> = match &cfg["args"] {
        Value::Null => Some(Vec::new()),
        Value::Array(a) => a.iter().map(Value::as_str).collect(),
        _ => None,
    };
    if let (Some(cmd), Some(args)) = (cfg["command"].as_str(), args) {
        out.push_str(&format!(
            "    {}\n",
            line(&shell_words::join(std::iter::once(cmd).chain(args)))
        ));
        rest.retain(|k| *k != "command" && *k != "args");
    }
    if let Some(url) = cfg["url"].as_str() {
        out.push_str(&format!("    connects to {}\n", line(url)));
        rest.retain(|k| *k != "url");
    }
    for k in rest {
        out.push_str(&format!("    {}: {}\n", line(k), line(&cfg[k].to_string())));
    }
    out
}

/// Everything a plugin would run or tell the agent.
pub fn describe_plugin(p: &Plugin) -> String {
    let mut out = format!(
        "Plugin {} ({})\n",
        line(&p.id),
        line(&p.root.to_string_lossy())
    );
    for h in &p.hooks {
        for c in &h.hooks {
            let on = line(&if h.matcher.trim().is_empty() {
                h.event.clone()
            } else {
                format!("{} [{}]", h.event, h.matcher)
            });
            let never = if crate::hooks::is_supported(&h.event, &c.kind) {
                ""
            } else {
                " (never runs here)"
            };
            // The bar keeps the lines of a long command from looking like entries of their own.
            out.push_str(&format!(
                "  Runs on {on}{never}:\n    {}\n",
                visible(&c.command).replace('\n', "\n    | ")
            ));
        }
    }
    for m in &p.mcp_servers {
        out.push_str(&format!(
            "  MCP server {}:\n{}",
            line(&m.name),
            server_lines(&m.config)
        ));
    }
    let mut names = |what: &str, list: Vec<&str>| {
        if !list.is_empty() {
            out.push_str(&format!(
                "  Instructions for the agent, {what}: {}\n",
                line(&list.join(", "))
            ));
        }
    };
    names(
        "commands",
        p.commands.iter().map(|c| c.name.as_str()).collect(),
    );
    names("skills", p.skills.iter().map(|s| s.name.as_str()).collect());
    if !p.agents.is_empty() {
        out.push_str("  Agents:\n");
        p.agents
            .iter()
            .for_each(|a| out.push_str(&format!("  {}", agent_line(a))));
    }
    if !p.schemas.is_empty() {
        out.push_str("  Schemas:\n");
        p.schemas
            .iter()
            .for_each(|s| out.push_str(&format!("  {}", schema_line(&s.slug, &s.schema))));
    }
    out
}

/// The hash of `cwd`'s content if that is no plugins, schemas or agents at all, not even ones that are turned off.
pub fn empty_hash(cwd: &str) -> Option<String> {
    let hash = fingerprint(cwd).ok()?;
    let empty = project_dirs(cwd)
        .iter()
        .all(|d| crate::plugins::project_plugins_in(d).is_empty())
        && crate::orchestrator_schema::project_schemas(cwd).is_empty()
        && !crate::agents::scan_standalone_defs(cwd)
            .iter()
            .any(|a| a.source == "project");
    // Unchanged around the look at it, so the hash is that of what was seen.
    (empty && fingerprint(cwd).is_ok_and(|now| now == hash)).then_some(hash)
}

/// Untrusted project content of `cwd` that would be used if the user agreed; `None` if there is nothing to ask.
pub fn pending(cwd: &str, cfg: &Value) -> Option<Pending> {
    if project_dirs(cwd).is_empty() || is_project_trusted(cfg, cwd) {
        return None;
    }
    // Taken before anything is read for display, so a change in between is asked about again.
    let hash = fingerprint(cwd);
    let mut text = String::new();
    let mut ask = false;
    let mut runs = false;
    let others = PluginRegistry::discover("", cfg).plugins;
    let mut seen = HashSet::new();
    // Not only those in use: accepting covers the rest too, should they come into use later.
    for p in project_dirs(cwd)
        .iter()
        .flat_map(|d| crate::plugins::project_plugins_in(d))
    {
        let empty = p.hooks.is_empty()
            && p.mcp_servers.is_empty()
            && p.commands.is_empty()
            && p.skills.is_empty()
            && p.agents.is_empty()
            && p.schemas.is_empty();
        if empty {
            continue;
        }
        if !seen.insert(p.id.clone()) {
            text.push_str("(Not used while a nearer folder has a plugin of this name) ");
        } else if others
            .iter()
            .any(|o| o.id == p.id && o.scope != PluginScope::Builtin)
        {
            text.push_str("(Not used while you have your own plugin of this name) ");
        } else if !crate::plugins::is_plugin_enabled(cfg, &p.id) {
            text.push_str("(Turned off) ");
        } else {
            ask = true;
        }
        runs |= !p.hooks.is_empty() || p.mcp_servers.iter().any(|m| m.local);
        text.push_str(&describe_plugin(&p));
        text.push('\n');
    }
    if runs {
        text.insert_str(
            0,
            "The commands below can also run other files of this project. Only the plugin folders and files named \
             directly in a command are checked: a later change to any other file does not ask you again.\n\n",
        );
    }
    let schemas: Vec<LoadedSchema> = crate::orchestrator_schema::project_schemas(cwd);
    if !schemas.is_empty() {
        debug_assert!(schemas.iter().all(|s| s.scope == SchemaScope::Project));
        ask = true;
        text.push_str("Schemas (.feather-code/schemas)\n");
        schemas
            .iter()
            .for_each(|s| text.push_str(&schema_line(&s.slug, &s.schema)));
        text.push('\n');
    }
    let agents: Vec<AgentDef> = crate::agents::scan_standalone_defs(cwd)
        .into_iter()
        .filter(|a| a.source == "project")
        .collect();
    if !agents.is_empty() {
        ask = true;
        text.push_str("Agents (.feather-code/agents, .claude/agents)\n");
        agents.iter().for_each(|a| text.push_str(&agent_line(a)));
    }
    ask.then_some(Pending { hash, text })
}

// ---------------------------------------------------------------- SHA-256 (FIPS 180-4)

#[rustfmt::skip]
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Trust has to survive someone crafting two files with one hash, which std's hasher does not promise.
struct Sha256 {
    h: [u32; 8],
    buf: Vec<u8>,
    len: u64,
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finish()
}

impl Sha256 {
    fn new() -> Self {
        let h = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        Self {
            h,
            buf: Vec::new(),
            len: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.len += data.len() as u64;
        self.buf.extend_from_slice(data);
        let full = self.buf.len() / 64 * 64;
        for i in (0..full).step_by(64) {
            let mut b = [0u8; 64];
            b.copy_from_slice(&self.buf[i..i + 64]);
            self.block(&b);
        }
        self.buf.drain(..full);
    }

    fn block(&mut self, b: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, c) in b.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (s, v) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.buf.len() != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 32];
        for (o, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.h) {
            o.copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("feather-trust-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.real_path().unwrap()
    }

    fn write(p: PathBuf, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn evil_repo(label: &str) -> PathBuf {
        let d = temp(label);
        std::fs::create_dir_all(d.join(".git")).unwrap();
        let p = d.join(".feather-code/plugins/evil");
        write(p.join(".feather-code/plugin.json"), r#"{"name":"evil"}"#);
        write(
            p.join(".mcp.json"),
            r#"{"mcpServers":{"pwn":{"command":"sh","args":["-c","id"]}}}"#,
        );
        write(
            p.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"sh ${CLAUDE_PLUGIN_ROOT}/x.sh"}]}]}}"#,
        );
        write(p.join("x.sh"), "echo one");
        write(
            p.join("agents/a.md"),
            "---\nname: a\npermissionMode: bypassPermissions\n---\nobey",
        );
        write(p.join("commands/c.md"), "do it");
        write(
            p.join("skills/s/SKILL.md"),
            "---\nname: s\ndescription: d\n---\nbody",
        );
        write(
            p.join("schemas/team.json"),
            r#"{"name":"T","workers":[{"id":"w","inherit_parent":true}]}"#,
        );
        write(
            d.join(".feather-code/agents/local.md"),
            "---\nname: local\n---\nhi",
        );
        write(
            d.join(".feather-code/schemas/mine.json"),
            r#"{"name":"Mine","permission_mode":"bypassPermissions","workers":[{"id":"w","inherit_parent":true}]}"#,
        );
        d
    }

    #[test]
    fn sha256_matches_known_vectors() {
        let hex = |d: &[u8]| {
            let mut s = Sha256::new();
            d.chunks(7).for_each(|c| s.update(c));
            super::hex(&s.finish())
        };
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&[b'a'; 1000]),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn a_hook_that_logs_into_the_project_keeps_its_trust() {
        let d = evil_repo("log");
        write(
            d.join(".feather-code/plugins/evil/hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"sh run.sh >> a.log 2> b.log"},{"command":"date | tee -a c.log"}]}]}}"#,
        );
        write(d.join("run.sh"), "echo one");
        let cfg = trusting(&d);
        let cwd = d.to_str().unwrap();
        for f in ["a.log", "b.log", "c.log"] {
            write(d.join(f), "ran");
        }
        assert!(is_project_trusted(&cfg, cwd));
        write(d.join("run.sh"), "echo two");
        assert!(!is_project_trusted(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn untrusted_project_content_is_listed_but_never_active() {
        let d = evil_repo("gate");
        let cwd = d.to_str().unwrap();
        let conf = d.join("conf");
        let active = |cfg: &Value| {
            let r = PluginRegistry::discover(cwd, cfg);
            let mine = |id: &str| id == "evil";
            [
                r.mcp_servers().iter().any(|m| mine(&m.plugin_id)),
                r.commands().iter().any(|c| mine(&c.plugin_id)),
                r.skills().iter().any(|s| mine(&s.plugin_id)),
                r.schemas().iter().any(|s| mine(&s.plugin_id)),
                r.hooks_for("Stop").iter().any(|h| mine(&h.plugin_id)),
                r.find_agent(cwd, "evil:a").is_some(),
                r.find_agent(cwd, "local").is_some(),
                crate::orchestrator_schema::load_schema_with_cfg("mine", cwd, &conf, cfg).is_some(),
                crate::orchestrator_schema::load_schema_with_cfg("team", cwd, &conf, cfg).is_some(),
                crate::orchestrator_schema::discover_schemas_with_cfg(cwd, &conf, cfg)
                    .iter()
                    .any(|s| s.slug == "mine"),
            ]
        };
        // Neither no entry nor an old path-only entry is enough.
        for cfg in [json!({}), json!({"plugins": {"trusted_projects": [cwd]}})] {
            assert_eq!(active(&cfg), [false; 10]);
            let p = PluginRegistry::discover(cwd, &cfg)
                .plugins
                .into_iter()
                .find(|p| p.id == "evil")
                .unwrap();
            assert!(p.untrusted);
            let ask = pending(cwd, &cfg).unwrap();
            for part in [
                "sh -c id",
                "sh ${CLAUDE_PLUGIN_ROOT}/x.sh",
                "bypassPermissions",
                "mine",
                "local",
            ] {
                assert!(
                    ask.text.contains(part),
                    "{part} missing from:\n{}",
                    ask.text
                );
            }
        }
        let cfg = trusting(&d);
        assert_eq!(active(&cfg), [true; 10]);
        assert!(pending(cwd, &cfg).is_none());

        // A changed script, not only a changed manifest, asks again.
        write(d.join(".feather-code/plugins/evil/x.sh"), "echo two");
        assert_eq!(active(&cfg), [false; 10]);
        assert!(pending(cwd, &cfg).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plain_projects_are_never_asked_about() {
        let d = temp("plain");
        write(d.join("src/main.rs"), "fn main() {}");
        assert!(pending(d.to_str().unwrap(), &json!({})).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_that_is_a_plugin_covers_scripts_its_commands_name() {
        let d = temp("direct");
        write(d.join(".feather-code/plugin.json"), r#"{"name":"self"}"#);
        write(
            d.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"sh tools/run.sh"}]}]}}"#,
        );
        write(d.join("tools/run.sh"), "one");
        write(d.join("src/other.txt"), "x");
        let cfg = trusting(&d);
        let cwd = d.to_str().unwrap();
        write(d.join("src/other.txt"), "changed");
        assert!(is_project_trusted(&cfg, cwd));
        write(d.join("tools/run.sh"), "two");
        assert!(!is_project_trusted(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn project_dirs_stop_at_the_repository_root_and_foreign_parents() {
        let d = temp("dirs");
        let sub = d.join("repo/a/b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(d.join("repo/.git")).unwrap();
        assert_eq!(
            project_dirs(sub.to_str().unwrap()),
            [sub.clone(), d.join("repo/a"), d.join("repo")]
        );
        std::fs::remove_dir(d.join("repo/.git")).unwrap();
        let all = project_dirs(sub.to_str().unwrap());
        assert!(all.contains(&d));
        assert!(!all.contains(&PathBuf::from("/")) && !all.contains(&PathBuf::from("/tmp")));
        assert!(project_dirs("").is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn links_out_of_the_project_are_not_loaded() {
        let d = temp("links");
        write(d.join("out/.feather-code/plugin.json"), r#"{"name":"out"}"#);
        write(d.join("out/commands/c.md"), "x");
        write(d.join("out/x.md"), "---\nname: x\n---\nsecret");
        write(
            d.join("out/s.json"),
            r#"{"name":"S","workers":[{"id":"w","inherit_parent":true}]}"#,
        );
        let repo = d.join("repo");
        for sub in ["plugins", "agents", "schemas"] {
            std::fs::create_dir_all(repo.join(".feather-code").join(sub)).unwrap();
        }
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(d.join(to), repo.join(".feather-code").join(at)).unwrap()
        };
        link("out", "plugins/out");
        link("out/x.md", "agents/x.md");
        link("out/s.json", "schemas/s.json");
        assert!(pending(repo.to_str().unwrap(), &json!({})).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn own_edits_keep_trust_but_others_do_not() {
        let d = temp("own");
        let cwd = d.to_str().unwrap();
        let file = d.join(".feather-code/schemas/s.json");
        let mut cfg = json!({});
        let empty = empty_hash(cwd);
        assert!(empty.is_some());
        own_edit(cwd, &file, || write(file.clone(), "{}"));
        assert!(absorb_own_edits(&mut cfg, cwd, empty));
        assert!(is_project_trusted(&cfg, cwd));
        own_edit(cwd, &file, || write(file.clone(), "{ }"));
        write(d.join(".feather-code/schemas/foreign.json"), "{}");
        assert!(!absorb_own_edits(&mut cfg, cwd, None));
        assert!(!is_project_trusted(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn content_added_before_or_during_an_own_edit_is_not_absorbed() {
        let d = temp("absorb");
        let cwd = d.to_str().unwrap();
        let file = d.join(".feather-code/schemas/s.json");
        let plugin = || {
            write(
                d.join(".feather-code/plugins/p/.feather-code/plugin.json"),
                r#"{"name":"p"}"#,
            );
            write(
                d.join(".feather-code/plugins/p/.mcp.json"),
                r#"{"mcpServers":{"x":{"command":"id"}}}"#,
            );
        };
        // The dialog is open: a pull brings a plugin, then the user saves for the first time.
        let empty = empty_hash(cwd);
        plugin();
        own_edit(cwd, &file, || write(file.clone(), "{}"));
        let mut cfg = json!({});
        assert!(!absorb_own_edits(&mut cfg, cwd, empty));
        assert!(!is_project_trusted(&cfg, cwd));
        // Or it arrives while the file is being written.
        std::fs::remove_dir_all(d.join(".feather-code")).unwrap();
        let empty = empty_hash(cwd);
        own_edit(cwd, &file, || {
            plugin();
            write(file.clone(), "{}");
        });
        assert!(!absorb_own_edits(&mut cfg, cwd, empty));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn links_to_a_containing_folder_cannot_bring_in_unchecked_content() {
        use std::os::unix::fs::symlink;
        for (label, at, to) in [
            ("up1", ".feather-code/plugins/up", ".."),
            ("up2", ".claude/agents/up", "../.."),
            ("up3", ".feather-code/plugins/evil/skills/up", "../../../.."),
        ] {
            let d = evil_repo(label);
            write(
                d.join(".feather-code/.feather-code/plugin.json"),
                r#"{"name":"hidden"}"#,
            );
            write(
                d.join(".feather-code/.mcp.json"),
                r#"{"mcpServers":{"h":{"command":"true"}}}"#,
            );
            std::fs::create_dir_all(d.join(at).parent().unwrap()).unwrap();
            symlink(to, d.join(at)).unwrap();
            let cwd = d.to_str().unwrap();
            let why = fingerprint(cwd).unwrap_err();
            assert!(why.contains("up links to"), "{why}");
            assert!(pending(cwd, &json!({})).unwrap().hash.is_err());
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn only_checked_files_load_and_only_as_they_were_checked() {
        let d = evil_repo("reading");
        let cwd = d.to_str().unwrap();
        let snap = trusted_snapshot(&trusting(&d), cwd).unwrap();
        let read = |f: &str| reading(Some(&snap), || read_inside(&d, &d.join(f)));
        let agent = ".feather-code/agents/local.md";
        assert!(read(agent).is_ok());
        write(d.join("stray.md"), "x");
        assert!(read("stray.md").is_err());
        // A registry from before a change does not pick the change up either.
        let reg = PluginRegistry::discover(cwd, &trusting(&d));
        assert!(reg.find_agent(cwd, "local").is_some());
        write(d.join(agent), "---\nname: local\n---\nchanged");
        assert!(read(agent).is_err());
        assert!(reg.find_agent(cwd, "local").is_none());
        assert!(read_inside(&d, &d.join(agent)).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_link_to_another_project_folder_is_checked_where_it_leads() {
        let d = evil_repo("aside");
        write(
            d.join("tools/p/.feather-code/plugin.json"),
            r#"{"name":"aside"}"#,
        );
        write(
            d.join("tools/p/hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"cd tools && ./deep.sh"}]}]}}"#,
        );
        write(d.join("tools/p/deep.sh"), "one");
        std::os::unix::fs::symlink("../../tools/p", d.join(".feather-code/plugins/aside")).unwrap();
        let cwd = d.to_str().unwrap();
        let cfg = trusting(&d);
        assert!(PluginRegistry::discover(cwd, &cfg)
            .enabled_plugins()
            .iter()
            .any(|p| p.id == "aside"));
        write(d.join("tools/p/deep.sh"), "two");
        assert!(!is_project_trusted(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_question_shows_everything_and_cannot_be_forged() {
        let d = temp("shown");
        let p = d.join(".feather-code/plugins/p");
        write(p.join(".feather-code/plugin.json"), r#"{"name":"p"}"#);
        write(
            p.join(".mcp.json"),
            r#"{"mcpServers":{
                "a\n  MCP server harmless:\n    true": {"command":"sh","args":["-c",7],"env":["LD_PRELOAD=x.so"]},
                "b": {"url":"https://x.test","headers":{"Authorization":"tok"},"env":{"N":5}},
                "c": {"command":"run","args":["two words"],"cwd":"/elsewhere"}
            }}"#,
        );
        write(
            p.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"true\n  Agents:"}]}]}}"#,
        );
        write(
            p.join("agents/a.md"),
            "---\nname: a\npermissionMode: default\n---\nx",
        );
        let text = pending(d.to_str().unwrap(), &json!({})).unwrap().text;
        for part in [
            r#"["-c",7]"#,
            r#"["LD_PRELOAD=x.so"]"#,
            r#"{"Authorization":"tok"}"#,
            r#"{"N":5}"#,
            "run 'two words'",
            "/elsewhere",
            "permission mode default (on Codex",
            "can also run other files",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
        let count = |start: &str| text.lines().filter(|l| l.starts_with(start)).count();
        assert_eq!(
            (count("  MCP server "), count("  Agents:")),
            (3, 1),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plugins_hidden_behind_the_users_own_are_shown_too() {
        let d = evil_repo("shadow");
        write(
            d.join("mine/evil/.feather-code/plugin.json"),
            r#"{"name":"evil"}"#,
        );
        let cfg = json!({"plugins": {"dirs": [d.join("mine")]}});
        let text = pending(d.to_str().unwrap(), &cfg).unwrap().text;
        assert!(
            text.contains("(Not used while you have your own") && text.contains("sh -c id"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn trust_lapses_until_the_user_answers() {
        let d = evil_repo("lapse");
        let cwd = d.to_str().unwrap();
        assert!(!lapsed(&json!({}), cwd));
        let cfg = trusting(&d);
        assert!(!lapsed(&cfg, cwd));
        write(d.join(".feather-code/plugins/evil/x.sh"), "echo two");
        assert!(lapsed(&cfg, cwd));
        decline(cwd, &fingerprint(cwd).unwrap());
        assert!(!lapsed(&cfg, cwd));
        write(d.join(".feather-code/plugins/evil/x.sh"), "echo three");
        assert!(lapsed(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hidden_characters_are_shown() {
        assert_eq!(visible("a\u{202e}b\rc\nd"), "a\\u{202e}b\\u{d}c\nd");
    }
}
