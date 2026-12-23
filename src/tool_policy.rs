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

/// `mcp__server` or `mcp__server__tool` -> `server`.
pub fn mcp_server(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("mcp__")?;
    Some(rest.split_once("__").map_or(rest, |(server, _)| server))
}

/// Refuses lists that could not be enforced exactly.
pub fn check_names(allow: &[String], deny: &[String]) -> Result<(), String> {
    for t in allow.iter().chain(deny) {
        let t = t.trim();
        if t.is_empty() || t.contains(|c: char| c.is_whitespace() || ",()\"'".contains(c)) {
            return Err(format!(
                "'{t}' is not a plain tool name such as Read, Bash or mcp__server"
            ));
        }
    }
    for t in allow {
        if is_mcp(t.trim()) && t.trim()["mcp__".len()..].contains("__") {
            return Err(format!(
                "tools can only allow whole MCP servers (mcp__server), not '{t}'"
            ));
        }
    }
    Ok(())
}

/// Whether `tool` may be used. An empty `allow` allows everything.
pub fn allowed(allow: &[String], deny: &[String], tool: &str) -> bool {
    let tool = canonical(tool);
    let hit = |list: &[String]| list.iter().any(|t| canonical(t) == tool);
    !hit(deny) && (allow.is_empty() || hit(allow))
}

/// Limits of a worker under a caller that has limits itself: a worker never gets a tool that its caller lacks.
/// Fails when nothing is left, since an empty list would mean "all".
pub fn narrow(
    parent: (&[String], &[String]),
    own: (&[String], &[String]),
) -> Result<(Vec<String>, Vec<String>), String> {
    let clean = |list: &[String]| -> Vec<String> { list.iter().map(|t| canonical(t)).collect() };
    let (parent_allow, own_allow) = (clean(parent.0), clean(own.0));
    let allow = match (parent_allow.is_empty(), own_allow.is_empty()) {
        (true, _) => own_allow,
        (_, true) => parent_allow,
        _ => {
            let both: Vec<String> = own_allow
                .into_iter()
                .filter(|t| parent_allow.contains(t))
                .collect();
            if both.is_empty() {
                return Err(
                    "None of this worker's tools are allowed for the agent that starts it".into(),
                );
            }
            both
        }
    };
    let mut deny = clean(parent.1);
    for t in clean(own.1) {
        if !deny.contains(&t) {
            deny.push(t);
        }
    }
    Ok((allow, deny))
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
        assert_eq!(mcp_server("mcp__git__log"), Some("git"));
    }

    #[test]
    fn unenforceable_names_are_refused() {
        assert!(check_names(&v(&["Read", "mcp__git"]), &v(&["mcp__git__push"])).is_ok());
        assert!(check_names(&v(&["mcp__git__log"]), &[]).is_err());
        assert!(check_names(&v(&["Bash(git *)"]), &[]).is_err());
        assert!(check_names(&v(&[" "]), &[]).is_err());
    }

    #[test]
    fn a_worker_never_gets_more_than_its_caller() {
        let (allow, deny) = narrow(
            (&v(&["Read", "Bash"]), &v(&["WebFetch"])),
            (&v(&["bash", "Write"]), &v(&["Edit"])),
        )
        .unwrap();
        assert_eq!(allow, ["Bash"]);
        assert_eq!(deny, ["WebFetch", "Edit"]);
        assert_eq!(
            narrow((&v(&["Read"]), &[]), (&[], &[])).unwrap().0,
            ["Read"]
        );
        assert!(narrow((&v(&["Read"]), &[]), (&v(&["Write"]), &[])).is_err());
    }
}
