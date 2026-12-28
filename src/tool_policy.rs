//! Which tools a worker may use. Lists use Claude Code's tool names; other names for the same tools are translated.
//! An allowlist that a backend cannot enforce is an error, never a hint.

/// Claude Code's name for a tool, whatever backend named it.
pub fn canonical(name: &str) -> String {
    let name = name.trim();
    let known = match name.to_ascii_lowercase().as_str() {
        "read" | "read_file" => "Read",
        "write" | "write_file" => "Write",
        "edit" | "edit_file" => "Edit",
        "bash" | "shell" | "run_command" => "Bash",
        "glob" | "ls" | "list_files" => "Glob",
        "grep" => "Grep",
        "webfetch" => "WebFetch",
        "websearch" => "WebSearch",
        "notebookedit" => "NotebookEdit",
        _ => name,
    };
    known.to_string()
}

pub fn is_mcp(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// Whether `tool` may be used. An empty `allow` allows everything.
pub fn allowed(allow: &[String], deny: &[String], tool: &str) -> bool {
    let tool = canonical(tool);
    let hit = |list: &[String]| list.iter().any(|t| canonical(t) == tool);
    !hit(deny) && (allow.is_empty() || hit(allow))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_are_translated_and_deny_wins() {
        assert!(allowed(&v(&["Bash"]), &[], "run_command"));
        assert!(allowed(&[], &[], "anything"));
        assert!(!allowed(&v(&["Read"]), &[], "write_file"));
        assert!(!allowed(&v(&["Read"]), &v(&["read_file"]), "Read"));
    }
}
