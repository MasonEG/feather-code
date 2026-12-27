//! Attention jumping, notification gating and compare summaries.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttentionCandidate {
    pub tab_id: usize,
    pub pending_orch_perms: usize,
    pub pending_main_perms: usize,
    pub unread: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AttentionTarget {
    pub tab_index: usize,
    pub tab_id: usize,
    pub has_pending_perm: bool,
}

/// Round-robin attention selector starting at `active + 1`:
/// Priority 1: tabs with pending permissions (`pending_orch_perms > 0 || pending_main_perms > 0`).
/// Priority 2: tabs with `unread == true`.
pub fn next_attention_target(
    tabs: &[AttentionCandidate],
    active: usize,
) -> Option<AttentionTarget> {
    if tabs.is_empty() {
        return None;
    }
    let n = tabs.len();
    let start = (active + 1) % n;
    for offset in 0..n {
        let idx = (start + offset) % n;
        let c = &tabs[idx];
        if c.pending_orch_perms > 0 || c.pending_main_perms > 0 {
            return Some(AttentionTarget {
                tab_index: idx,
                tab_id: c.tab_id,
                has_pending_perm: true,
            });
        }
    }
    for offset in 0..n {
        let idx = (start + offset) % n;
        let c = &tabs[idx];
        if c.unread {
            return Some(AttentionTarget {
                tab_index: idx,
                tab_id: c.tab_id,
                has_pending_perm: false,
            });
        }
    }
    None
}

pub fn notifications_enabled(cfg: &Value) -> bool {
    cfg["notifications_enabled"].as_bool() != Some(false)
}

pub fn notify_min_secs(cfg: &Value) -> u64 {
    cfg["notify_min_secs"].as_u64().unwrap_or(10)
}

pub fn should_notify_attention_event(cfg: &Value, is_foreground_active: bool) -> bool {
    notifications_enabled(cfg) && !is_foreground_active
}

pub fn should_notify_turn_finished(
    cfg: &Value,
    is_foreground_active: bool,
    turn_duration: Option<Duration>,
    result_duration_ms: u64,
    had_subagents: bool,
) -> bool {
    if !notifications_enabled(cfg) || is_foreground_active {
        return false;
    }
    if had_subagents {
        return true;
    }
    let min_ms = notify_min_secs(cfg).saturating_mul(1000);
    let dur_ms = turn_duration
        .map(|d| d.as_millis() as u64)
        .unwrap_or(result_duration_ms);
    dur_ms >= min_ms
}

pub fn format_compare_summary(summaries: &[&session::TurnSummary]) -> String {
    let parts: Vec<String> = summaries
        .iter()
        .map(|sum| {
            let secs = sum.duration_ms as f64 / 1000.0;
            let name = if sum.model.trim().is_empty() {
                sum.backend.clone()
            } else {
                format!("{}:{}", sum.backend, sum.model.trim())
            };
            let cost = if sum.cost_usd > 0.0 {
                format!(" (${:.4})", sum.cost_usd)
            } else {
                String::new()
            };
            let err = if sum.is_error { " [error]" } else { "" };
            format!("{name} {secs:.1}s{cost}{err}")
        })
        .collect();
    format!("Compare: {}", parts.join(" · "))
}

pub fn max_compare_group_seq<'a>(groups: impl Iterator<Item = &'a str>) -> u64 {
    groups
        .filter_map(|g| g.strip_prefix("cmp-")?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

/// Minutes after which an unanswered request of a subagent is announced again.
const REMIND_AFTER: [u64; 3] = [2, 15, 60];

fn reminder_due(waited: Duration, sent: usize) -> bool {
    REMIND_AFTER
        .get(sent)
        .is_some_and(|m| waited >= Duration::from_secs(m * 60))
}

impl Desktop {
    /// Announces approvals that have waited long, also in the window in front: there they are easy to miss.
    pub(crate) fn remind_of_approvals(&mut self) {
        if !notifications_enabled(&self.cfg) {
            return;
        }
        for tab in &mut self.tabs {
            let open = tab
                .session
                .orchestrator
                .as_ref()
                .map(|o| o.pending_permissions())
                .unwrap_or_default();
            let Some(oldest) = open.iter().min_by_key(|p| p.since_ms) else {
                tab.approval_reminders = 0;
                continue;
            };
            let waited = oldest.waited();
            if !reminder_due(waited, tab.approval_reminders) {
                continue;
            }
            tab.approval_reminders += 1;
            let others = match open.len() - 1 {
                0 => String::new(),
                n => format!(", and {n} more"),
            };
            let _ = sys::desktop_notify(
                &format!("Still waiting for your approval: {}", tab.title()),
                &format!(
                    "{} asked {} min ago{others}",
                    oldest.subagent_label,
                    waited.as_secs() / 60
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminders_come_at_growing_intervals_and_end() {
        let min = |m: u64| Duration::from_secs(m * 60);
        assert!(!reminder_due(min(1), 0));
        assert!(reminder_due(min(2), 0));
        assert!(!reminder_due(min(3), 1));
        assert!(reminder_due(min(15), 1));
        assert!(reminder_due(min(60), 2));
        assert!(!reminder_due(min(600), 3));
    }

    #[test]
    fn next_attention_target_prioritizes_perms_over_unread_round_robin() {
        let tabs = vec![
            AttentionCandidate {
                tab_id: 10,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 20,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 30,
                pending_orch_perms: 1,
                pending_main_perms: 0,
                unread: false,
            },
            AttentionCandidate {
                tab_id: 40,
                pending_orch_perms: 0,
                pending_main_perms: 1,
                unread: true,
            },
        ];

        // Starting from active=0: should pick index 2 (tab 30) because perms outrank unread at index 1.
        let t1 = next_attention_target(&tabs, 0).unwrap();
        assert_eq!(
            t1,
            AttentionTarget {
                tab_index: 2,
                tab_id: 30,
                has_pending_perm: true,
            }
        );

        // Starting from active=2: round-robin picks index 3 (tab 40, pending_main_perms=1).
        let t2 = next_attention_target(&tabs, 2).unwrap();
        assert_eq!(
            t2,
            AttentionTarget {
                tab_index: 3,
                tab_id: 40,
                has_pending_perm: true,
            }
        );

        // Without any pending perms, round-robin picks unread starting from active+1.
        let unread_only = vec![
            AttentionCandidate {
                tab_id: 10,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 20,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: false,
            },
            AttentionCandidate {
                tab_id: 30,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
        ];
        assert_eq!(
            next_attention_target(&unread_only, 0),
            Some(AttentionTarget {
                tab_index: 2,
                tab_id: 30,
                has_pending_perm: false,
            })
        );
        assert_eq!(
            next_attention_target(&unread_only, 2),
            Some(AttentionTarget {
                tab_index: 0,
                tab_id: 10,
                has_pending_perm: false,
            })
        );

        // Empty or all clear -> None.
        assert_eq!(next_attention_target(&[], 0), None);
    }

    #[test]
    fn notification_gating_respects_config_focus_duration_and_subagents() {
        let default_cfg = json!({});
        assert!(!should_notify_attention_event(&default_cfg, true));
        assert!(should_notify_attention_event(&default_cfg, false));

        // Short foreground or short background turn without subagents -> no notify
        assert!(!should_notify_turn_finished(
            &default_cfg,
            true,
            Some(Duration::from_secs(30)),
            30_000,
            true
        ));
        assert!(!should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(4)),
            4_000,
            false
        ));

        // Background turn >= default 10s -> notify
        assert!(should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(10)),
            10_000,
            false
        ));

        // Background turn with subagents even if < 10s -> notify
        assert!(should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(2)),
            2_000,
            true
        ));

        // Custom threshold & disabled notifications
        let custom_cfg = json!({"notify_min_secs": 3});
        assert!(should_notify_turn_finished(
            &custom_cfg,
            false,
            None,
            3_500,
            false
        ));
        let disabled_cfg = json!({"notifications_enabled": false});
        assert!(!should_notify_attention_event(&disabled_cfg, false));
        assert!(!should_notify_turn_finished(
            &disabled_cfg,
            false,
            Some(Duration::from_secs(60)),
            60_000,
            true
        ));
    }

    #[test]
    fn format_compare_summary_includes_timings_costs_and_errors() {
        let s1 = session::TurnSummary {
            backend: "claude".into(),
            model: "sonnet".into(),
            duration_ms: 12_400,
            cost_usd: 0.042,
            is_error: false,
            completed_seq: 1,
        };
        let s2 = session::TurnSummary {
            backend: "codex".into(),
            model: "".into(),
            duration_ms: 9_800,
            cost_usd: 0.0,
            is_error: true,
            completed_seq: 2,
        };
        let line = format_compare_summary(&[&s1, &s2]);
        assert_eq!(
            line,
            "Compare: claude:sonnet 12.4s ($0.0420) · codex 9.8s [error]"
        );
    }

    #[test]
    fn max_compare_group_seq_seeds_from_restored_cmp_groups() {
        assert_eq!(max_compare_group_seq(std::iter::empty()), 0);
        assert_eq!(
            max_compare_group_seq(["cmp-1", "cmp-4", "other", "cmp-bad", "cmp-2"].into_iter()),
            4
        );
    }
}
