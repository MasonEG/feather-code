//! Claude Code agent definitions on disk (`~/.claude/agents` and `.claude/agents` in the folder and its parents),
//! for the new-tab agent picker. Only `name`, `model` and the first line of `description` are read from the
//! frontmatter; plugin and built-in agents come from the CLI's initialize reply instead.

use crate::backends::home;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Agents for a session started in `cwd`, sorted by name; a project agent hides a user agent of the same name.
pub fn scan(cwd: &str) -> Vec<Value> {
    let h = home();
    let mut found: BTreeMap<String, Value> = BTreeMap::new();
    read_dir_agents(&h.join(".claude/agents"), "user", &mut found);
    // Nearest folder last, so it wins.
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut d = Some(Path::new(cwd));
    while let Some(p) = d {
        if p == h || p.as_os_str().is_empty() {
            break;
        }
        dirs.push(p.join(".claude/agents"));
        d = p.parent();
    }
    for p in dirs.iter().rev() {
        read_dir_agents(p, "project", &mut found);
    }
    found.into_values().collect()
}

/// `*.md` in `dir` and one folder level below it.
fn read_dir_agents(dir: &Path, source: &str, out: &mut BTreeMap<String, Value>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                files.extend(sub.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")));
            }
        } else if p.extension().is_some_and(|x| x == "md") {
            files.push(p);
        }
    }
    files.sort();
    for p in files {
        let Some(f) = read_front(&p) else { continue };
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let name = f.get("name").cloned().filter(|s| !s.is_empty()).unwrap_or(stem);
        let v = json!({
            "name": name, "description": f.get("description").cloned().unwrap_or_default(),
            "model": f.get("model").cloned().unwrap_or_default(), "source": source, "path": p,
        });
        out.insert(name, v);
    }
}

/// The frontmatter keys we use, from the first 16 KB of the file.
fn read_front(p: &Path) -> Option<BTreeMap<String, String>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(p).ok()?.take(16 * 1024).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut out = BTreeMap::new();
    let mut want_next: Option<String> = None;
    for l in lines {
        if l.trim() == "---" {
            break;
        }
        // A block scalar (`description: >`): its first indented line stands for the whole value.
        if let Some(k) = want_next.take() {
            if l.starts_with(char::is_whitespace) && !l.trim().is_empty() {
                out.insert(k, clip(l.trim()));
                continue;
            }
        }
        if l.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((k, v)) = l.split_once(':') else { continue };
        let k = k.trim();
        if !matches!(k, "name" | "description" | "model") || out.contains_key(k) {
            continue;
        }
        let v = v.trim();
        if v.starts_with('>') || v.starts_with('|') {
            want_next = Some(k.to_string());
            continue;
        }
        let v = v.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(v);
        out.insert(k.to_string(), clip(v));
    }
    Some(out)
}

fn clip(s: &str) -> String {
    let s = s.replace("\\n", " ");
    if s.chars().count() > 200 {
        let mut t: String = s.chars().take(199).collect();
        t.push('…');
        t
    } else {
        s
    }
}
