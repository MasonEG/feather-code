//! What the backends call their permission modes, how these compare, and the mode a subagent gets.

/// Use the same choices for a modal, a queued request and a worker. Legacy
/// events without options may be approved once. Never infer a repeat grant.
pub fn request_choices(event: &serde_json::Value) -> (Vec<String>, String) {
    let scope = event["grant_scope"].as_str().unwrap_or("").trim();
    let offered = |choice: &str| match event.get("options") {
        None => choice == "allow",
        Some(options) => options
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == choice)),
    };
    let mut choices = Vec::new();
    if offered("allow") {
        choices.push("allow".into());
    }
    if offered("always") && !scope.is_empty() {
        choices.push("always".into());
    }
    choices.push("deny".into());
    let scope = if scope.is_empty() {
        "No repeat permission is available."
    } else {
        scope
    };
    (choices, scope.into())
}

/// Prefix of a permission mode that is only a wish: the child gets it only as far as its parent session goes.
/// Installed plugins' modes are marked with it when loaded, so it travels with the value.
pub const CAPPED: &str = "max:";

/// `backend`'s name for a permission mode and how much it allows, or `None` for a mode nobody knows.
fn known_mode(backend: &str, raw: &str) -> Option<(&'static str, u8)> {
    let raw = raw.trim().to_ascii_lowercase();
    let level = match raw.as_str() {
        "chat" => 0,
        "plan" | "read-only" | "readonly" => 1,
        "dontask" | "dont_ask" => 2,
        "default" | "ask" => 3,
        "acceptedits" | "accept-edits" | "accept_edits" | "auto_edit" | "autoedit"
        | "workspace-write" => 4,
        "auto" => 5,
        "bypasspermissions" | "bypass" | "yolo" | "danger-full-access" | "full-access" => 6,
        _ => return None,
    };
    let names: [&'static str; 7] = match backend.trim().to_ascii_lowercase().as_str() {
        "codex" => [
            "read-only",
            "read-only",
            "workspace-write",
            "workspace-write",
            "workspace-write",
            "workspace-write",
            "danger-full-access",
        ],
        "acp" | "antigravity" => [
            "plan",
            "plan",
            "default",
            "default",
            "accept-edits",
            "auto",
            "auto",
        ],
        b if crate::backends::api::is_api_backend(b) => [
            "chat",
            "plan",
            "default",
            "default",
            "accept-edits",
            "auto",
            "auto",
        ],
        _ => [
            "plan",
            "plan",
            "dontAsk",
            "default",
            "acceptEdits",
            "auto",
            "bypassPermissions",
        ],
    };
    let name = names[level];
    // Modes that this backend does not tell apart are equal.
    Some((
        name,
        names.iter().position(|n| *n == name).unwrap_or(level) as u8,
    ))
}

/// The mode a child on `backend` gets from its parent session's mode alone.
fn inherited_mode(backend: &str, parent: &str) -> &'static str {
    let backend = backend.trim().to_ascii_lowercase();
    if parent.trim().is_empty() {
        return match backend.as_str() {
            "codex" => "workspace-write",
            _ => "default",
        };
    }
    match known_mode(&backend, parent) {
        Some((name, _)) => name,
        // ACP agents name their own modes; "default" asks before acting, and "plan" may not exist.
        None if matches!(backend.as_str(), "acp" | "antigravity") => "default",
        None => known_mode(&backend, "plan").map_or("plan", |m| m.0),
    }
}

/// `requested` in `backend`'s terms, but never more than the child would inherit from `parent`. Unknown modes become
/// the most restrictive one.
pub fn clamp_permission_mode(backend: &str, requested: &str, parent: &str) -> String {
    let inherited = inherited_mode(backend, parent);
    let requested = requested.trim().trim_start_matches(CAPPED).trim();
    if requested.is_empty() || requested.eq_ignore_ascii_case("inherit") {
        return inherited.to_string();
    }
    let limit = known_mode(backend, inherited).map_or(0, |m| m.1);
    let (name, level) = known_mode(backend, requested)
        .or_else(|| known_mode(backend, "plan"))
        .unwrap_or(("plan", 0));
    if level > limit { inherited } else { name }.to_string()
}

/// The permission mode for a child session. Modes from an installed plugin are clamped to the parent's; those from the
/// user's own or trusted project files are taken as written. Unknown modes become the most restrictive one.
pub fn resolve_permission_mode(backend: &str, raw: &str, parent: &str) -> String {
    let raw = raw.trim();
    match known_mode(backend, raw) {
        // The session's own mode, spelled as the backend that defined it does.
        _ if raw == parent.trim() => inherited_mode(backend, parent).to_string(),
        Some((name, _)) => name.to_string(),
        None => clamp_permission_mode(backend, raw, parent),
    }
}

/// Marks a mode as [`CAPPED`].
pub fn capped(mode: &str) -> String {
    let m = mode.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("inherit") || m.starts_with(CAPPED) {
        m.to_string()
    } else {
        format!("{CAPPED}{m}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_modes_never_rise_above_the_session_and_unknown_ones_fail_closed() {
        for (backend, requested, parent, want) in [
            ("claude", "bypassPermissions", "default", "default"),
            (
                "claude",
                "bypassPermissions",
                "bypassPermissions",
                "bypassPermissions",
            ),
            ("claude", "plan", "bypassPermissions", "plan"),
            ("claude", "", "acceptEdits", "acceptEdits"),
            ("claude", "danger-full-access", "", "default"),
            (
                "codex",
                "danger-full-access",
                "acceptEdits",
                "workspace-write",
            ),
            ("codex", "danger-full-access", "plan", "read-only"),
            ("codex", "nonsense", "bypassPermissions", "read-only"),
            ("codex", "workspace-write", "nonsense", "read-only"),
            ("acp", "yolo", "accept-edits", "accept-edits"),
            ("acp", "yolo", "agent-specific", "default"),
        ] {
            assert_eq!(
                clamp_permission_mode(backend, requested, parent),
                want,
                "{backend} {requested} {parent}"
            );
            let marked = capped(requested);
            assert_eq!(
                resolve_permission_mode(backend, &marked, parent),
                want,
                "{backend} {marked} {parent}"
            );
        }
        // What the user wrote or accepted may go higher, but a typo may not.
        assert_eq!(
            resolve_permission_mode("codex", "danger-full-access", "plan"),
            "danger-full-access"
        );
        assert_eq!(
            resolve_permission_mode("codex", "danger-ful-access", "yolo"),
            "read-only"
        );
    }

    #[test]
    fn grants_need_an_explicit_choice_and_repeat_scope() {
        use serde_json::json;
        assert_eq!(request_choices(&json!({})).0, ["allow", "deny"]);
        for options in [json!([]), json!(null), json!(["always"])] {
            assert_eq!(request_choices(&json!({"options":options})).0, ["deny"]);
        }
        let ev = json!({"options":["always"], "grant_scope":"All tool calls in this session"});
        let (choices, scope) = request_choices(&ev);
        assert_eq!(choices, ["always", "deny"]);
        assert_eq!(scope, ev["grant_scope"]);
    }
}
