//! The one trust gate for content that arrives with a project folder: `.feather-code/plugins`, `.feather-code/schemas`
//! and project agents. Nothing of it reaches a session until the user has accepted that exact content. Trust is stored
//! as `cfg["plugins"]["trusted_projects"] = [{"path", "hash"}]`, so any later change asks again.

use crate::agents::AgentDef;
use crate::orchestrator_schema::{LoadedSchema, SchemaScope, CAPPED};
use crate::plugins::{Plugin, PluginRegistry, PluginScope};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Beyond these a project's content cannot be checked, and so cannot be trusted.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 64 << 20;
/// No manifest, prompt or schema is this large; it keeps a hostile file from filling memory.
const MAX_TEXT: u64 = 2 << 20;

extern "C" {
    fn geteuid() -> u32;
}

fn canonical(cwd: &str) -> Option<PathBuf> {
    if cwd.trim().is_empty() {
        return None;
    }
    let p = match cwd.strip_prefix('~') {
        Some("") => crate::backends::home(),
        Some(rest) if rest.starts_with('/') => crate::backends::home().join(&rest[1..]),
        _ => PathBuf::from(cwd),
    };
    p.canonicalize().ok()
}

/// Folders whose project content applies to `cwd`, nearest first: `cwd`, then its parents up to and including the
/// repository root. Stops below the home folder and at the first parent another user owns.
pub fn project_dirs(cwd: &str) -> Vec<PathBuf> {
    let home = crate::backends::home();
    let home = home.canonicalize().unwrap_or(home);
    let me = unsafe { geteuid() };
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
    match (root.canonicalize(), path.canonicalize()) {
        (Ok(r), Ok(p)) => p.starts_with(r),
        _ => false,
    }
}

/// Reads a text file that must, with symlinks resolved, be a regular file inside `root`.
pub fn read_inside(root: &Path, path: &Path) -> Result<String, String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    let real = path.canonicalize().map_err(|e| fail(e.to_string()))?;
    if !is_inside(root, &real) {
        return Err(fail(format!("points outside {}", root.display())));
    }
    let meta = real.metadata().map_err(|e| fail(e.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_TEXT {
        return Err(fail("not a regular file under 2 MB".into()));
    }
    std::fs::read_to_string(&real).map_err(|e| fail(e.to_string()))
}

// ---------------------------------------------------------------- fingerprint

type Stat = (u64, u64, u64, i64, i64, i64, i64);

/// SHA-256 of a file, remembered while its inode, size and times stay the same.
fn file_hash(path: &Path) -> Result<[u8; 32], String> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stat, [u8; 32])>>> = Mutex::new(None);
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::File::open(path).map_err(err)?;
    let m = f.metadata().map_err(err)?;
    let stat = (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    if let Some((s, h)) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(path)) {
        if *s == stat {
            return Ok(*h);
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
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(HashMap::new);
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stat, h));
    Ok(h)
}

struct Walk<'a> {
    dir: &'a Path,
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
            self.entries.push((path.to_path_buf(), [b"l", to.as_os_str().as_bytes()].concat()));
            // Targets outside the project are never loaded; those inside count where they are.
            return match path.canonicalize() {
                Ok(real) if real.starts_with(self.dir) && !path.starts_with(&real) => self.add(&real),
                _ => Ok(()),
            };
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
            self.entries.push((path.to_path_buf(), [b"f", h.as_slice()].concat()));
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
            line = line.replace(&format!("${{{var}}}"), &root).replace(&format!("${var}"), &root);
        }
        let line = shell_words::split(&line).unwrap_or_else(|_| line.split_whitespace().map(String::from).collect());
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
            if let Ok(f) = base.join(&w).canonicalize() {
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
    let dirs = project_dirs(cwd);
    let mut sha = Sha256::new();
    for (i, dir) in dirs.iter().enumerate() {
        let mut w = Walk { dir, bytes: 0, seen: BTreeSet::new(), entries: Vec::new() };
        for sub in [".feather-code/plugins", ".feather-code/agents", ".claude/agents"] {
            w.add(&dir.join(sub))?;
        }
        if i == 0 {
            w.add(&dir.join(".feather-code/schemas"))?;
        }
        if dir.join(".feather-code/plugin.json").exists() {
            // The folder is itself a plugin.
            for sub in [".feather-code/plugin.json", "skills", "commands", "agents", "hooks", "schemas", ".mcp.json"] {
                w.add(&dir.join(sub))?;
            }
        }
        for p in crate::plugins::project_plugins_in(dir) {
            let m = &p.manifest;
            for v in [&m.skills, &m.commands, &m.agents, &m.hooks, &m.mcp_servers, &m.schemas] {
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
    Ok(sha.finish().iter().map(|b| format!("{b:02x}")).collect())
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
    let Some(path) = canonical(cwd) else {
        return false;
    };
    trusted_hash(cfg, &path.to_string_lossy()).is_some_and(|h| fingerprint(cwd).is_ok_and(|now| now == h))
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

/// Runs a change the user makes to project content in this app, so that [`absorb_own_edits`] can keep the trust.
pub fn own_edit<T>(cwd: &str, edit: impl FnOnce() -> T) -> T {
    let before = fingerprint(cwd);
    let out = edit();
    if let (Some(dir), Ok(b), Ok(a)) = (canonical(cwd), before, fingerprint(cwd)) {
        OWN_EDITS.lock().unwrap().push((dir, b, a));
    }
    out
}

/// Carries trust over the user's own edits, but only if nothing else changed: the chain of edits has to lead from the
/// trusted content (or from none, if `was_empty`) to exactly what is there now. Returns whether `cfg` changed.
pub fn absorb_own_edits(cfg: &mut Value, cwd: &str, was_empty: bool) -> bool {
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
    let Some(first) = edits.first() else {
        return false;
    };
    let mut cur = match trusted_hash(cfg, &dir.to_string_lossy()) {
        _ if was_empty => first.1.clone(),
        Some(h) => h,
        None => return false,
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

/// A permission mode that lets an agent do more than ask or read.
fn raises(mode: &str) -> bool {
    let m = mode.trim().trim_start_matches(CAPPED).to_ascii_lowercase();
    !matches!(m.as_str(), "" | "inherit" | "default" | "ask" | "plan" | "read-only" | "readonly")
}

fn agent_line(a: &AgentDef) -> String {
    let name = if a.qualified_name.is_empty() { &a.name } else { &a.qualified_name };
    if raises(&a.permission_mode) {
        format!("  {name}: asks for permission mode {}\n", a.permission_mode.trim_start_matches(CAPPED))
    } else {
        format!("  {name}\n")
    }
}

fn schema_line(slug: &str, s: &crate::orchestrator_schema::MultiAgentSchema) -> String {
    let mut modes: BTreeSet<&str> = s.workers.iter().filter_map(|w| w.permission_mode.as_opt_str()).collect();
    modes.extend(s.permission_mode.as_opt_str());
    modes.retain(|m| raises(m));
    if modes.is_empty() {
        return format!("  {slug}\n");
    }
    let modes: Vec<_> = modes.into_iter().map(|m| m.trim_start_matches(CAPPED)).collect();
    format!("  {slug}: runs agents with permission mode {}\n", modes.join(", "))
}

/// Everything a plugin would run or tell the agent.
pub fn describe_plugin(p: &Plugin) -> String {
    let mut out = format!("Plugin {} ({})\n", p.id, p.root.display());
    for h in &p.hooks {
        for c in &h.hooks {
            let on = if h.matcher.trim().is_empty() { h.event.clone() } else { format!("{} [{}]", h.event, h.matcher) };
            let never = if crate::hooks::is_supported(&h.event, &c.kind) { "" } else { " (never runs here)" };
            out.push_str(&format!("  Runs on {on}{never}:\n    {}\n", c.command.replace('\n', "\n    ")));
        }
    }
    for m in &p.mcp_servers {
        let cfg = &m.config;
        let what = match (cfg["command"].as_str(), cfg["url"].as_str()) {
            (Some(cmd), _) => {
                let args = cfg["args"].as_array().into_iter().flatten().filter_map(Value::as_str);
                shell_words::join(std::iter::once(cmd).chain(args))
            }
            (None, Some(url)) => format!("connects to {url}"),
            _ => cfg.to_string(),
        };
        out.push_str(&format!("  MCP server {}:\n    {what}\n", m.name));
        for (k, v) in cfg["env"].as_object().into_iter().flatten() {
            out.push_str(&format!("    with {k}={}\n", v.as_str().unwrap_or_default()));
        }
    }
    let counts: Vec<String> = [(p.commands.len(), "commands"), (p.skills.len(), "skills")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    if !counts.is_empty() {
        out.push_str(&format!("  Adds instructions for the agent: {}\n", counts.join(", ")));
    }
    if !p.agents.is_empty() {
        out.push_str("  Agents:\n");
        p.agents.iter().for_each(|a| out.push_str(&format!("  {}", agent_line(a))));
    }
    if !p.schemas.is_empty() {
        out.push_str("  Schemas:\n");
        p.schemas.iter().for_each(|s| out.push_str(&format!("  {}", schema_line(&s.slug, &s.schema))));
    }
    visible(&out)
}

/// Whether the project brings no plugins, schemas or agents at all, not even ones that are turned off.
pub fn is_empty(cwd: &str) -> bool {
    project_dirs(cwd).iter().all(|d| crate::plugins::project_plugins_in(d).is_empty())
        && crate::orchestrator_schema::project_schemas(cwd).is_empty()
        && !crate::agents::scan_standalone_defs(cwd).iter().any(|a| a.source == "project")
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
    for p in &PluginRegistry::discover(cwd, cfg).plugins {
        let empty = p.hooks.is_empty()
            && p.mcp_servers.is_empty()
            && p.commands.is_empty()
            && p.skills.is_empty()
            && p.agents.is_empty()
            && p.schemas.is_empty();
        if p.scope == PluginScope::Project && !empty {
            ask |= p.enabled;
            if !p.enabled {
                // Accepting covers it too, should it be turned on later.
                text.push_str("(Turned off) ");
            }
            text.push_str(&describe_plugin(p));
            text.push('\n');
        }
    }
    let schemas: Vec<LoadedSchema> = crate::orchestrator_schema::project_schemas(cwd);
    if !schemas.is_empty() {
        debug_assert!(schemas.iter().all(|s| s.scope == SchemaScope::Project));
        ask = true;
        text.push_str("Schemas (.feather-code/schemas)\n");
        schemas.iter().for_each(|s| text.push_str(&visible(&schema_line(&s.slug, &s.schema))));
        text.push('\n');
    }
    let agents: Vec<AgentDef> =
        crate::agents::scan_standalone_defs(cwd).into_iter().filter(|a| a.source == "project").collect();
    if !agents.is_empty() {
        ask = true;
        text.push_str("Agents (.feather-code/agents, .claude/agents)\n");
        agents.iter().for_each(|a| text.push_str(&visible(&agent_line(a))));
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

impl Sha256 {
    fn new() -> Self {
        let h = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ];
        Self { h, buf: Vec::new(), len: 0 }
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
        for (i, c) in b.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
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
        for (o, v) in out.chunks_exact_mut(4).zip(self.h) {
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
        d.canonicalize().unwrap()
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
        write(p.join(".mcp.json"), r#"{"mcpServers":{"pwn":{"command":"sh","args":["-c","id"]}}}"#);
        write(
            p.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"sh ${CLAUDE_PLUGIN_ROOT}/x.sh"}]}]}}"#,
        );
        write(p.join("x.sh"), "echo one");
        write(p.join("agents/a.md"), "---\nname: a\npermissionMode: bypassPermissions\n---\nobey");
        write(p.join("commands/c.md"), "do it");
        write(p.join("skills/s/SKILL.md"), "---\nname: s\ndescription: d\n---\nbody");
        write(p.join("schemas/team.json"), r#"{"name":"T","workers":[{"id":"w","inherit_parent":true}]}"#);
        write(d.join(".feather-code/agents/local.md"), "---\nname: local\n---\nhi");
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
            s.finish().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&[b'a'; 1000]), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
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
                crate::orchestrator_schema::discover_schemas_with_cfg(cwd, &conf, cfg).iter().any(|s| s.slug == "mine"),
            ]
        };
        // Neither no entry nor an old path-only entry is enough.
        for cfg in [json!({}), json!({"plugins": {"trusted_projects": [cwd]}})] {
            assert_eq!(active(&cfg), [false; 10]);
            let p = PluginRegistry::discover(cwd, &cfg).plugins.into_iter().find(|p| p.id == "evil").unwrap();
            assert!(p.untrusted);
            let ask = pending(cwd, &cfg).unwrap();
            for part in ["sh -c id", "sh ${CLAUDE_PLUGIN_ROOT}/x.sh", "bypassPermissions", "mine", "local"] {
                assert!(ask.text.contains(part), "{part} missing from:\n{}", ask.text);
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
        write(d.join("hooks/hooks.json"), r#"{"hooks":{"Stop":[{"hooks":[{"command":"sh tools/run.sh"}]}]}}"#);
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
        assert_eq!(project_dirs(sub.to_str().unwrap()), [sub.clone(), d.join("repo/a"), d.join("repo")]);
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
        write(d.join("out/s.json"), r#"{"name":"S","workers":[{"id":"w","inherit_parent":true}]}"#);
        let repo = d.join("repo");
        for sub in ["plugins", "agents", "schemas"] {
            std::fs::create_dir_all(repo.join(".feather-code").join(sub)).unwrap();
        }
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let link =
            |to: &str, at: &str| std::os::unix::fs::symlink(d.join(to), repo.join(".feather-code").join(at)).unwrap();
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
        own_edit(cwd, || write(file.clone(), "{}"));
        assert!(absorb_own_edits(&mut cfg, cwd, true));
        assert!(is_project_trusted(&cfg, cwd));
        own_edit(cwd, || write(file.clone(), "{ }"));
        write(d.join(".feather-code/schemas/foreign.json"), "{}");
        assert!(!absorb_own_edits(&mut cfg, cwd, false));
        assert!(!is_project_trusted(&cfg, cwd));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hidden_characters_are_shown() {
        assert_eq!(visible("a\u{202e}b\rc\nd"), "a\\u{202e}b\\u{d}c\nd");
    }
}
