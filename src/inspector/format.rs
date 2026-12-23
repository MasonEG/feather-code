//! Pure text, label and diff-buffer formatting for the inspector widgets.

use super::types::{
    BudgetInputValues, CheckpointListItem, InspectorStatusData, PendingPermissionItem,
    SubagentListItem,
};
use crate::orchestrator::ChatPost;
use crate::util::escape_menu_label;
use crate::{git_ops::ContextEntry, markdown};
use std::collections::HashSet;

// ---------------------------------------------------------------------------
// Formatting Helpers
// ---------------------------------------------------------------------------

/// FLTK replaces a menu item whose text is added again, which would shift every later
/// index onto the wrong value, so make each label unique. Compares what FLTK compares.
pub(super) fn unique_labels(items: &[(String, String)]) -> Vec<String> {
    let menu_key = |label: &str| escape_menu_label(label).replace('&', "");
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|(value, label)| {
            let mut unique = label.clone();
            if seen.contains(&menu_key(&unique)) {
                unique = format!("{label} · {value}");
            }
            let mut n = 2;
            while seen.contains(&menu_key(&unique)) {
                unique = format!("{label} · {value} ({n})");
                n += 1;
            }
            seen.insert(menu_key(&unique));
            unique
        })
        .collect()
}

pub(super) fn permission_row(p: &PendingPermissionItem) -> String {
    let mut lines = p.summary.trim().lines();
    let first = lines.next().unwrap_or_default();
    let mut short: String = first.chars().take(120).collect();
    if short.len() < first.len() || lines.next().is_some() {
        short.push('…');
    }
    format!("[{}] {} — {short}", p.source_label, p.tool_name)
}

pub(super) fn permission_detail(p: &PendingPermissionItem) -> String {
    format!(
        "[{}] {}\n{}",
        p.source_label,
        p.tool_name,
        p.summary.replace('\0', "?")
    )
}

/// Which request to select after the list changes. Selection never jumps to a
/// different request on its own: a click already on its way would answer it.
pub(super) fn next_permission_selection(
    selected: Option<&PendingPermissionItem>,
    was_empty: bool,
    just_emptied: bool,
    items: &[PendingPermissionItem],
) -> Option<usize> {
    match selected {
        Some(sel) => items.iter().position(|p| p == sel),
        None => (was_empty && !just_emptied && !items.is_empty()).then_some(0),
    }
}

pub(super) fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

/// `HH:MM` of a Unix time in milliseconds, shifted by the local offset. Without one the time is UTC and says so.
pub(super) fn format_chat_time(ms: u64, utc_offset_min: Option<i32>) -> String {
    let minutes = (ms / 60_000) as i64 + i64::from(utc_offset_min.unwrap_or(0));
    let day = minutes.rem_euclid(24 * 60);
    let zone = if utc_offset_min.is_none() { "Z" } else { "" };
    format!("{:02}:{:02}{zone}", day / 60, day % 60)
}

/// The posts of one chat, oldest first. A post's further lines are indented, so that its text cannot pass for
/// another post. New posts only ever add to the end.
pub(super) fn format_chat_posts(posts: &[ChatPost], utc_offset_min: Option<i32>) -> String {
    if posts.is_empty() {
        return "No posts yet.".to_string();
    }
    let clean = |s: &str| {
        s.replace('\0', "?")
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    };
    posts
        .iter()
        .map(|p| {
            let label = clean(&p.from_label).replace('\n', " ");
            let sender = if p.from == "user" {
                "You".to_string()
            } else if label.is_empty() {
                p.from.clone()
            } else if label.contains(&p.from) {
                label
            } else {
                // The id is what an @mention needs.
                format!("{label} ({})", p.from)
            };
            format!(
                "{}  {sender}\n    {}",
                format_chat_time(p.ms, utc_offset_min),
                clean(p.text.trim_end()).replace('\n', "\n    ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn format_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(super) fn format_duration_ms(ms: u64) -> String {
    if ms == 0 {
        "—".to_string()
    } else if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

pub(super) fn format_rss_kb(rss_kb: Option<u64>) -> String {
    match rss_kb {
        None => "—".to_string(),
        Some(kb) if kb >= 1024 => format!("{:.1} MiB", kb as f64 / 1024.0),
        Some(kb) => format!("{kb} KiB"),
    }
}

// ---------------------------------------------------------------------------
// Pure View-Model Helpers (Test Seams)
// ---------------------------------------------------------------------------

/// Produce `(display_text, style_text)` with guaranteed equal UTF-8 byte lengths.
pub fn compute_diff_display_buffers(
    diff_text: &str,
    is_diff: bool,
    is_error: bool,
) -> (String, String) {
    let sanitized = if diff_text.contains('\0') {
        std::borrow::Cow::Owned(diff_text.replace('\0', "?"))
    } else {
        std::borrow::Cow::Borrowed(diff_text)
    };
    if sanitized.is_empty() {
        return (String::new(), String::new());
    }
    if is_diff {
        let (text, styles) = markdown::highlight_diff(&sanitized);
        debug_assert_eq!(text.len(), styles.len());
        (text, styles)
    } else {
        let style_ch = if is_error {
            markdown::ERROR
        } else {
            markdown::DIM
        };
        let styles: String = std::iter::repeat_n(style_ch, sanitized.len()).collect();
        debug_assert_eq!(sanitized.len(), styles.len());
        (sanitized.into_owned(), styles)
    }
}

/// Parse user-entered budget text fields into `BudgetInputValues`.
pub fn parse_budget_inputs(
    warn_cost: &str,
    max_cost: &str,
    warn_tokens: &str,
    max_tokens: &str,
) -> Result<BudgetInputValues, String> {
    let parse_opt_f64 = |raw: &str, label: &str| -> Result<Option<f64>, String> {
        let t = raw.trim().trim_start_matches('$').trim();
        if t.is_empty() {
            return Ok(None);
        }
        let v: f64 = t.parse().map_err(|_| format!("Invalid {label}: '{raw}'"))?;
        if !v.is_finite() || v <= 0.0 {
            return Err(format!("{label} must be a positive number"));
        }
        Ok(Some(v))
    };
    let parse_opt_u64 = |raw: &str, label: &str| -> Result<Option<u64>, String> {
        let cleaned = raw.trim().replace([',', '_'], "");
        if cleaned.is_empty() {
            return Ok(None);
        }
        let v: u64 = cleaned
            .parse()
            .map_err(|_| format!("Invalid {label}: '{raw}'"))?;
        if v == 0 {
            return Err(format!("{label} must be greater than 0"));
        }
        Ok(Some(v))
    };

    let warn_cost_usd = parse_opt_f64(warn_cost, "Warn cost (USD)")?;
    let max_cost_usd = parse_opt_f64(max_cost, "Max cost (USD)")?;
    let warn_tokens_val = parse_opt_u64(warn_tokens, "Warn tokens")?;
    let max_tokens_val = parse_opt_u64(max_tokens, "Max tokens")?;

    if let (Some(w), Some(m)) = (warn_cost_usd, max_cost_usd) {
        if w > m {
            return Err("Warn cost cannot exceed max cost".to_string());
        }
    }
    if let (Some(w), Some(m)) = (warn_tokens_val, max_tokens_val) {
        if w > m {
            return Err("Warn tokens cannot exceed max tokens".to_string());
        }
    }

    Ok(BudgetInputValues {
        warn_cost_usd,
        max_cost_usd,
        warn_tokens: warn_tokens_val,
        max_tokens: max_tokens_val,
    })
}

/// Format the budget/guardrail line and theme color key (`"bad"`, `"exec"`, or `"dim"`).
pub fn format_budget_status_line(data: &InspectorStatusData) -> (String, &'static str) {
    let billed = if data.billed_tokens > 0 {
        data.billed_tokens
    } else {
        data.input_tokens.saturating_add(data.output_tokens)
    };
    let billed_str = format_commas(billed);

    let mut caps = Vec::new();
    if let Some(m) = data.budget_max_cost {
        caps.push(format!("max ${m:.2}"));
    } else if let Some(w) = data.budget_warn_cost {
        caps.push(format!("warn ${w:.2}"));
    }
    if let Some(m) = data.budget_max_tokens {
        caps.push(format!("max {} tok", format_commas(m)));
    } else if let Some(w) = data.budget_warn_tokens {
        caps.push(format!("warn {} tok", format_commas(w)));
    }

    let mut cap_part = if caps.is_empty() {
        "No budget cap".to_string()
    } else {
        caps.join(" / ")
    };
    if data.budget_max_cost.is_some() && !data.budget_unpriced.is_empty() {
        cap_part.push_str(&format!(
            "; $ cap not enforced for {}",
            data.budget_unpriced.join(", ")
        ));
    }

    if data.budget_exceeded {
        (
            format!("CAP EXCEEDED · Billed: {billed_str} tok ({cap_part})"),
            "bad",
        )
    } else if data.budget_warned {
        (
            format!("Budget warning · Billed: {billed_str} tok ({cap_part})"),
            "exec",
        )
    } else {
        (format!("Billed: {billed_str} tok · {cap_part}"), "dim")
    }
}

pub fn format_checkpoint_row(cp: &CheckpointListItem) -> String {
    let ts = if cp.timestamp_label.trim().is_empty() {
        String::new()
    } else {
        format!(" · {}", cp.timestamp_label.trim())
    };
    let fs_note = if cp.has_storage { "" } else { " [no fs]" };
    format!("Turn {} · {}{ts}{fs_note}", cp.turn_index, cp.label)
}

#[cfg(test)]
pub fn format_context_row(entry: &ContextEntry) -> String {
    let marker = if entry.active_for_backend {
        "●"
    } else {
        "○"
    };
    format!(
        "{marker} [{}] {} ({})",
        entry.kind.as_str(),
        entry.label,
        entry.scope
    )
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Concise single-line label for the simplified sidebar Context & Rules card.
pub fn format_context_row_compact(entry: &ContextEntry) -> String {
    let marker = if entry.active_for_backend {
        "●"
    } else {
        "○"
    };
    format!("{marker} {}", entry.label)
}

/// Rich row for the full Context & Rules manager modal.
pub fn format_context_row_detailed(entry: &ContextEntry) -> String {
    let marker = if entry.active_for_backend {
        "●"
    } else {
        "○"
    };
    format!(
        "{marker} [{}] {}  ·  {}  ·  {}",
        entry.kind.as_str(),
        entry.label,
        entry.scope,
        format_bytes(entry.size_bytes)
    )
}

/// Short summary for the sidebar Context & Rules card (e.g. "3 active · 2 rules, 1 skill").
pub fn format_context_summary(entries: &[ContextEntry]) -> String {
    use crate::git_ops::ContextKind;
    if entries.is_empty() {
        return "No context or rule files found.".to_string();
    }
    let active = entries.iter().filter(|e| e.active_for_backend).count();
    let mut rules = 0usize;
    let mut skills = 0usize;
    let mut cmds = 0usize;
    let mut agents = 0usize;
    for e in entries {
        match e.kind {
            ContextKind::Rules => rules += 1,
            ContextKind::Skill => skills += 1,
            ContextKind::Command => cmds += 1,
            ContextKind::Agent => agents += 1,
        }
    }
    let mut parts = Vec::new();
    if rules > 0 {
        parts.push(if rules == 1 {
            "1 rule".to_string()
        } else {
            format!("{rules} rules")
        });
    }
    if skills > 0 {
        parts.push(if skills == 1 {
            "1 skill".to_string()
        } else {
            format!("{skills} skills")
        });
    }
    if cmds > 0 {
        parts.push(if cmds == 1 {
            "1 cmd".to_string()
        } else {
            format!("{cmds} cmds")
        });
    }
    if agents > 0 {
        parts.push(if agents == 1 {
            "1 agent".to_string()
        } else {
            format!("{agents} agents")
        });
    }
    if parts.is_empty() {
        format!("{active}/{} active", entries.len())
    } else {
        format!("{active}/{} active · {}", entries.len(), parts.join(", "))
    }
}

/// Compact badge shown on the right of the Plugins & MCP header (e.g. "2 plug · 3 MCP").
pub fn format_extensions_badge(plugins_summary: &str, mcp_summary: &str) -> String {
    let parse_count = |s: &str| -> usize {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("none") {
            return 0;
        }
        t.split_whitespace()
            .next()
            .and_then(|w| w.parse::<usize>().ok())
            .unwrap_or(1)
    };
    let p = parse_count(plugins_summary);
    let m = parse_count(mcp_summary);
    match (p, m) {
        (0, 0) => "None".to_string(),
        (p, 0) => format!("{p} plugin{}", if p == 1 { "" } else { "s" }),
        (0, m) => format!("{m} MCP"),
        (p, m) => format!("{p} plug · {m} MCP"),
    }
}

/// ` · cost · check · unread`, for whichever of them are known.
pub(super) fn format_subagent_badges(item: &SubagentListItem) -> String {
    let mut out = String::new();
    if let Some(cost) = &item.cost {
        out.push_str(&format!(" · {cost}"));
    }
    match &item.check {
        Some(c) if c.passed => out.push_str(" · check passed"),
        Some(c) => {
            let tries = if c.attempts == 1 { "try" } else { "tries" };
            out.push_str(&format!(" · check failed ({} {tries})", c.attempts));
        }
        None => {}
    }
    if item.unread > 0 {
        out.push_str(&format!(" · {} unread", item.unread));
    }
    out
}

pub(super) fn format_subagent_detail_text(item: &SubagentListItem) -> String {
    let mut out = if !item.transcript.trim().is_empty() {
        item.transcript.clone()
    } else if !item.output.trim().is_empty() {
        item.output.clone()
    } else {
        format!("({}) — waiting for output…", item.status)
    };
    if let Some(err) = &item.error {
        if !err.trim().is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("\n[error] {err}\n"));
        }
    }
    if !item.files_touched.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!(
            "\nFiles touched: {}",
            item.files_touched.join(", ")
        ));
    }
    if let Some(check) = item.check.as_ref().filter(|c| !c.passed) {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        let exit = check
            .exit_code
            .map_or("did not finish".to_string(), |c| format!("exit {c}"));
        out.push_str(&format!(
            "\n[check failed, {exit}]\n{}",
            check.output.trim_end()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::{
        revert::is_entry_staged,
        types::{ChangesSnapshot, InspectorStatusData},
    };
    use crate::{git_ops::ContextEntry, markdown};
    use std::path::PathBuf;

    #[test]
    fn diff_display_buffers_preserve_utf8_byte_lockstep() {
        let diff = "--- a/café.rs\n+++ b/café.rs\n@@ -1,2 +1,2 @@\n-let x = \"α\";\n+let x = \"🚀\";\n context café\n";
        let (text, styles) = compute_diff_display_buffers(diff, true, false);
        assert_eq!(text, diff);
        assert_eq!(text.len(), styles.len());
        let h_idx = text.find("@@ -1,2").unwrap();
        assert_eq!(styles.as_bytes()[h_idx] as char, markdown::DIFF_HUNK);
        let del_str = "-let x = \"α\";";
        let del_idx = text.find(del_str).unwrap();
        assert!(styles[del_idx..del_idx + del_str.len()]
            .chars()
            .all(|c| c == markdown::DIFF_DEL));
        let add_str = "+let x = \"🚀\";";
        let add_idx = text.find(add_str).unwrap();
        assert!(styles[add_idx..add_idx + add_str.len()]
            .chars()
            .all(|c| c == markdown::DIFF_ADD));

        // Clean message
        let (clean_txt, clean_sty) =
            compute_diff_display_buffers("Working tree is clean. — ✓", false, false);
        assert_eq!(clean_txt.len(), clean_sty.len());
        assert!(clean_sty.chars().all(|c| c == markdown::DIM));

        // Error message
        let (err_txt, err_sty) =
            compute_diff_display_buffers("Not a git repository — café", false, true);
        assert_eq!(err_txt.len(), err_sty.len());
        assert!(err_sty.chars().all(|c| c == markdown::ERROR));

        // Empty message
        let (empty_txt, empty_sty) = compute_diff_display_buffers("", false, false);
        assert_eq!(empty_txt, "");
        assert_eq!(empty_sty, "");

        // NUL sanitization preserves byte lockstep
        let (nul_txt, nul_sty) = compute_diff_display_buffers("+a\0b 🚀\n", true, false);
        assert!(!nul_txt.contains('\0'));
        assert_eq!(nul_txt.len(), nul_sty.len());
    }

    #[test]
    fn stage_toggle_budget_checkpoints_and_context_view_models() {
        assert!(!is_entry_staged(" M"));
        assert!(!is_entry_staged("??"));
        assert!(!is_entry_staged(""));
        assert!(is_entry_staged("A "));
        assert!(is_entry_staged("M "));
        assert!(is_entry_staged("MM"));
        assert!(is_entry_staged("D "));
        assert!(is_entry_staged("R "));

        let parsed = parse_budget_inputs("1.50", "5", "80,000", "100_000").unwrap();
        assert_eq!(parsed.warn_cost_usd, Some(1.5));
        assert_eq!(parsed.max_cost_usd, Some(5.0));
        assert_eq!(parsed.warn_tokens, Some(80_000));
        assert_eq!(parsed.max_tokens, Some(100_000));

        let cleared = parse_budget_inputs("", "  ", "", "").unwrap();
        assert_eq!(cleared, BudgetInputValues::default());

        assert!(parse_budget_inputs("-1", "", "", "").is_err());
        assert!(parse_budget_inputs("", "", "0", "").is_err());
        assert!(parse_budget_inputs("10", "5", "", "").is_err());
        assert!(parse_budget_inputs("", "", "200", "100").is_err());

        let mut status = InspectorStatusData::default();
        assert!(status.checkpoints.is_empty());
        assert!(status.context_entries.is_empty());
        status.input_tokens = 1200;
        status.output_tokens = 300;
        let (line_ok, col_ok) = format_budget_status_line(&status);
        assert_eq!(col_ok, "dim");
        assert!(line_ok.contains("1,500 tok"));
        assert!(line_ok.contains("No budget cap"));

        status.billed_tokens = 85_000;
        status.budget_warn_tokens = Some(80_000);
        status.budget_max_tokens = Some(100_000);
        status.budget_warned = true;
        let (line_warn, col_warn) = format_budget_status_line(&status);
        assert_eq!(col_warn, "exec");
        assert!(line_warn.contains("Budget warning"));
        assert!(line_warn.contains("85,000 tok"));

        status.budget_exceeded = true;
        status.budget_max_cost = Some(2.5);
        let (line_bad, col_bad) = format_budget_status_line(&status);
        assert_eq!(col_bad, "bad");
        assert!(line_bad.contains("CAP EXCEEDED"));
        assert!(line_bad.contains("$2.50"));

        let cp = CheckpointListItem {
            turn_index: 3,
            label: "Refactor parser".into(),
            timestamp_label: "12:04".into(),
            has_storage: true,
        };
        assert_eq!(
            format_checkpoint_row(&cp),
            "Turn 3 · Refactor parser · 12:04"
        );

        let cp_no_fs = CheckpointListItem {
            turn_index: 1,
            label: "Init".into(),
            timestamp_label: String::new(),
            has_storage: false,
        };
        assert_eq!(format_checkpoint_row(&cp_no_fs), "Turn 1 · Init [no fs]");

        let ctx_active = ContextEntry {
            label: "CLAUDE.md".into(),
            kind: crate::git_ops::ContextKind::Rules,
            scope: "project".into(),
            path: PathBuf::from("/tmp/CLAUDE.md"),
            active_for_backend: true,
            size_bytes: 128,
        };
        assert_eq!(
            format_context_row(&ctx_active),
            "● [rules] CLAUDE.md (project)"
        );

        let ctx_inactive = ContextEntry {
            label: "AGENTS.md".into(),
            kind: crate::git_ops::ContextKind::Rules,
            scope: "ancestor".into(),
            path: PathBuf::from("/tmp/AGENTS.md"),
            active_for_backend: false,
            size_bytes: 64,
        };
        assert_eq!(
            format_context_row(&ctx_inactive),
            "○ [rules] AGENTS.md (ancestor)"
        );

        let snap = ChangesSnapshot::default();
        assert!(snap.worktrees.is_empty());
    }

    #[test]
    fn subagent_badges_and_failed_check_output() {
        let mut item = SubagentListItem::default();
        assert_eq!(format_subagent_badges(&item), "");
        item.cost = Some("$0.0100".into());
        item.unread = 2;
        item.check = Some(crate::orchestrator::CheckResult {
            passed: false,
            attempts: 3,
            exit_code: Some(1),
            output: "boom\n".into(),
        });
        assert_eq!(
            format_subagent_badges(&item),
            " · $0.0100 · check failed (3 tries) · 2 unread"
        );
        assert!(format_subagent_detail_text(&item).ends_with("[check failed, exit 1]\nboom"));
    }

    #[test]
    fn chat_posts_show_time_sender_and_indented_text() {
        let post = |from: &str, label: &str, text: &str| ChatPost {
            seq: 1,
            channel: "#global".into(),
            group: String::new(),
            from: from.into(),
            from_label: label.into(),
            text: text.into(),
            mentions: Vec::new(),
            ms: (13 * 60 + 5) * 60_000,
        };
        assert_eq!(format_chat_time(0, Some(-90)), "22:30");
        assert_eq!(format_chat_posts(&[], None), "No posts yet.");
        let posts = [
            post("user", "user", "hi @sub-3"),
            post("sub-3", "Review\ner", "a\0b\r\n13:05Z  You\nforged\n"),
        ];
        let text = format_chat_posts(&posts, None);
        assert_eq!(
            text,
            "13:05Z  You\n    hi @sub-3\n13:05Z  Review er (sub-3)\n    a?b\n    13:05Z  You\n    forged"
        );
        assert!(format_chat_posts(&posts[..1], None).len() < text.len());
        assert!(text.starts_with(&format_chat_posts(&posts[..1], None)));
    }

    #[test]
    fn menu_labels_stay_unique() {
        let items: Vec<(String, String)> = [
            ("1", "worker (2)"),
            ("2", "worker (2)"),
            ("3", "A&B"),
            ("4", "AB"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(
            unique_labels(&items),
            ["worker (2)", "worker (2) · 2", "A&B", "AB · 4"]
        );
    }

    #[test]
    fn permission_selection_never_jumps_to_another_request() {
        let item = |id: &str| PendingPermissionItem {
            request_id: id.into(),
            tool_name: "Bash".into(),
            summary: format!("run {id}\nsecond line"),
            ..Default::default()
        };
        let (a, b) = (item("a"), item("b"));
        let both = [a.clone(), b.clone()];
        let only_b = [b.clone()];
        assert_eq!(next_permission_selection(None, true, false, &both), Some(0));
        assert_eq!(
            next_permission_selection(Some(&b), false, false, &both),
            Some(1)
        );
        // The selected request resolved: nothing is selected, now or later.
        assert_eq!(
            next_permission_selection(Some(&a), false, false, &only_b),
            None
        );
        assert_eq!(next_permission_selection(None, false, false, &only_b), None);
        // A new request right after the list emptied needs a click too.
        assert_eq!(next_permission_selection(None, true, true, &only_b), None);
        // Same id, different request (another tab).
        let other = PendingPermissionItem {
            tool_name: "Write".into(),
            ..a.clone()
        };
        assert_eq!(
            next_permission_selection(Some(&a), false, false, &[other]),
            None
        );
        assert_eq!(permission_row(&a), "[] Bash — run a…");
        assert!(permission_detail(&a).ends_with("run a\nsecond line"));
    }

    #[test]
    fn context_and_extensions_summary_formatters() {
        use crate::git_ops::{ContextEntry, ContextKind};
        let entries = vec![
            ContextEntry {
                label: "CLAUDE.md".into(),
                kind: ContextKind::Rules,
                scope: "project".into(),
                path: std::path::PathBuf::from("/tmp/CLAUDE.md"),
                active_for_backend: true,
                size_bytes: 1536,
            },
            ContextEntry {
                label: "deploy".into(),
                kind: ContextKind::Skill,
                scope: "plugin:ops".into(),
                path: std::path::PathBuf::from("/tmp/deploy/SKILL.md"),
                active_for_backend: false,
                size_bytes: 512,
            },
        ];
        assert_eq!(format_context_row_compact(&entries[0]), "● CLAUDE.md");
        assert!(format_context_row_detailed(&entries[0]).contains("1.5 KiB"));
        assert_eq!(
            format_context_summary(&entries),
            "1/2 active · 1 rule, 1 skill"
        );
        assert_eq!(
            format_extensions_badge("2 (a, b)", "3 (x, y, z)"),
            "2 plug · 3 MCP"
        );
        assert_eq!(format_extensions_badge("None", "None"), "None");
    }
}
