//! Which agent last edited which file, and the file paths found in tool inputs.

use crate::platform::RealPath;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
pub struct AgentAttribution {
    map: HashMap<String, String>,
}

impl AgentAttribution {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Record that `agent_label` modified `file_path` (resolved against `cwd` if relative).
    pub fn record(&mut self, agent_label: &str, file_path: &str, cwd: &str) {
        let label = agent_label.trim();
        let raw = file_path.trim();
        if label.is_empty() || raw.is_empty() {
            return;
        }
        let abs = resolve_path_against_cwd(raw, cwd);
        let lex_key = normalize_lexical(&abs).to_string_lossy().into_owned();
        self.map.insert(lex_key, label.to_string());
        if let Ok(canon) = abs.real_path() {
            let canon_key = canon.to_string_lossy().into_owned();
            self.map.insert(canon_key, label.to_string());
        }
    }

    /// Inspect a tool call (`Edit`, `Write`, `MultiEdit`, `NotebookEdit`, `apply_patch`, etc.)
    /// and attribute any modified file paths to `agent_label`.
    pub fn record_tool_file_edit(
        &mut self,
        agent_label: &str,
        tool_name: &str,
        input: &Value,
        cwd: &str,
    ) {
        for path in extract_tool_file_paths(tool_name, input) {
            self.record(agent_label, &path, cwd);
        }
    }

    /// Look up the attributing agent for `abs_path`, falling back to `worktree_label` if present.
    pub fn attribute(&self, abs_path: &Path, worktree_label: Option<&str>) -> String {
        let lex_key = normalize_lexical(abs_path).to_string_lossy().into_owned();
        if let Some(found) = self.map.get(&lex_key) {
            return found.clone();
        }
        if let Ok(canon) = abs_path.real_path() {
            let canon_key = canon.to_string_lossy().into_owned();
            if let Some(found) = self.map.get(&canon_key) {
                return found.clone();
            }
        }
        worktree_label.unwrap_or("").to_string()
    }
}

fn resolve_path_against_cwd(raw: &str, cwd: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() || cwd.trim().is_empty() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

/// A map key for a path: `.` and `..` resolved as the filesystem would without symlinks, so `/..` is `/`.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir) | None
                ) {
                    if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                        out.pop();
                    } else {
                        out.push(comp);
                    }
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn push_unique(out: &mut Vec<String>, s: &str) {
    let trimmed = s.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn extract_paths_from_patch_text(text: &str, out: &mut Vec<String>) {
    for line in text.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File:",
            "*** Add File:",
            "*** Delete File:",
            "*** Move to:",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                push_unique(out, rest);
            }
        }
        if let Some(rest) = trimmed.strip_prefix("+++ ") {
            let clean = rest.strip_prefix("b/").unwrap_or(rest);
            if clean != "/dev/null" {
                push_unique(out, clean);
            }
        }
    }
}

/// Extract modified file paths from tool call inputs across Claude, Codex, Gemini, and ACP.
pub fn extract_tool_file_paths(tool_name: &str, input: &Value) -> Vec<String> {
    let lower = tool_name.trim().to_ascii_lowercase();
    let is_modifying = matches!(
        lower.as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "apply_patch"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "create_file"
    );
    if !is_modifying {
        return Vec::new();
    }

    let mut paths = Vec::new();
    if let Some(raw_str) = input.as_str() {
        if lower == "apply_patch" {
            extract_paths_from_patch_text(raw_str, &mut paths);
        } else {
            push_unique(&mut paths, raw_str);
        }
        return paths;
    }

    for key in [
        "file_path",
        "path",
        "notebook_path",
        "target_file",
        "TargetFile",
        "filename",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            push_unique(&mut paths, s);
        }
    }

    for arr_key in ["changes", "edits", "files"] {
        if let Some(arr) = input.get(arr_key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_unique(&mut paths, s);
                } else {
                    for key in ["file_path", "path", "target_file", "TargetFile"] {
                        if let Some(s) = item.get(key).and_then(Value::as_str) {
                            push_unique(&mut paths, s);
                        }
                    }
                }
            }
        }
    }

    if lower == "apply_patch" {
        for key in ["patch", "input", "raw", "diff"] {
            if let Some(s) = input.get(key).and_then(Value::as_str) {
                extract_paths_from_patch_text(s, &mut paths);
            }
        }
    }

    paths
}

#[cfg(test)]
mod tests {
    use super::AgentAttribution;
    use crate::inspector::tests_support::temp_repo_dir;
    use serde_json::json;

    #[test]
    fn agent_attribution_tracks_edit_write_multiedit_and_apply_patch() {
        let root = temp_repo_dir("attr");
        let sub = root.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.rs"), "fn a() {}\n").unwrap();

        let mut attr = AgentAttribution::new();
        let cwd = root.to_str().unwrap();

        attr.record_tool_file_edit("Main", "Edit", &json!({"file_path": "src/a.rs"}), cwd);
        attr.record_tool_file_edit(
            "worker#1",
            "Write",
            &json!({"file_path": root.join("src/b.rs").to_str().unwrap()}),
            cwd,
        );
        attr.record_tool_file_edit(
            "Task:reviewer",
            "MultiEdit",
            &json!({"edits": [{"file_path": "./src/c.rs"}]}),
            cwd,
        );
        attr.record_tool_file_edit(
            "coder",
            "apply_patch",
            &json!({"patch": "*** Begin Patch\n*** Update File: src/d.rs\n*** Add File: src/e.rs\n*** End Patch"}),
            cwd,
        );

        assert_eq!(attr.attribute(&root.join("src/a.rs"), None), "Main");
        assert_eq!(attr.attribute(&root.join("src/b.rs"), None), "worker#1");
        assert_eq!(
            attr.attribute(&root.join("src/c.rs"), None),
            "Task:reviewer"
        );
        assert_eq!(attr.attribute(&root.join("src/d.rs"), None), "coder");
        assert_eq!(attr.attribute(&root.join("src/e.rs"), None), "coder");
        // Worktree fallback attribution when no explicit tool edit was recorded
        assert_eq!(
            attr.attribute(&root.join("src/other.rs"), Some("worker#2")),
            "worker#2"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
