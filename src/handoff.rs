//! What a new conversation is told about the one it continues: the first request, then as many of the newest messages
//! as fit. The middle is what gets left out.

/// Roughly 3,000 tokens.
pub const MAX_CHARS: usize = 12_000;

const HEADER: &str = "Earlier conversation that this one continues (long messages are shortened):";
/// The newest messages say where the work stands, so they are kept nearly whole.
const NEWEST: usize = 4;
const NEWEST_CHARS: usize = 2_000;
const MESSAGE_CHARS: usize = 600;
const DETAIL_CHARS: usize = 160;

pub struct Entry {
    pub who: String,
    pub text: String,
    /// A tool call or a note rather than something said.
    pub detail: bool,
}

impl Entry {
    fn line(&self, max: usize) -> String {
        let text = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = match (self.who.is_empty(), text.is_empty()) {
            (true, _) => text,
            (_, true) => self.who.clone(),
            _ => format!("{}: {text}", self.who),
        };
        shorten(&line, max)
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    if max > 0 {
        out.push('…');
    }
    out
}

/// Never longer than `max_chars`; empty when nothing was said.
pub fn summary(entries: &[Entry], max_chars: usize) -> String {
    let said: Vec<usize> = (0..entries.len())
        .filter(|&i| !entries[i].detail && !entries[i].text.trim().is_empty())
        .collect();
    let Some(&first) = said.first() else {
        return String::new();
    };
    let newest = said[said.len() - 1];
    let newest_from = said[said.len().saturating_sub(NEWEST)];
    let limit = |i: usize| match (entries[i].detail, i >= newest_from) {
        (true, _) => DETAIL_CHARS,
        (_, true) => NEWEST_CHARS,
        _ => MESSAGE_CHARS,
    };
    // Room for the note about what was left out.
    let gap_chars = 40;
    let mut room = max_chars.saturating_sub(HEADER.chars().count() + gap_chars);
    let opening = entries[first].line(limit(first).min(room / 3));
    room = room.saturating_sub(opening.chars().count() + 1);

    let mut kept = Vec::new();
    let mut left_out = 0;
    // A long run of tool calls must not crowd out what was said.
    let mut detail_room = room / 4;
    for i in (first + 1..entries.len()).rev() {
        let mut line = entries[i].line(limit(i));
        if line.is_empty() {
            continue;
        }
        if entries[i].detail {
            let cost = line.chars().count() + 1;
            if left_out == 0 && cost <= detail_room {
                detail_room -= cost;
                room -= cost;
                kept.push(line);
            }
            continue;
        }
        // The newest message goes in whatever its length; after the first that does not fit, none older does.
        if i == newest {
            line = shorten(&line, room.saturating_sub(1));
        }
        let cost = line.chars().count() + 1;
        if left_out > 0 || cost > room {
            left_out += 1;
            continue;
        }
        room -= cost;
        kept.push(line);
    }
    let mut lines = vec![HEADER.to_string(), opening];
    if left_out > 0 {
        lines.push(format!("[{left_out} messages left out]"));
    }
    lines.extend(kept.into_iter().rev());
    lines.join("\n").chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(who: &str, text: impl Into<String>) -> Entry {
        Entry {
            who: who.into(),
            text: text.into(),
            detail: false,
        }
    }

    #[test]
    fn a_long_conversation_keeps_its_first_request_and_newest_messages() {
        let mut all = vec![said("User", "Build a parser")];
        for i in 0..200 {
            all.push(said("Assistant", format!("step {i} {}", "x".repeat(300))));
        }
        all.push(said("User", "Now fix the last test"));
        let s = summary(&all, 4_000);
        assert!(s.chars().count() <= 4_000);
        assert!(s.contains("User: Build a parser"));
        assert!(s.contains("messages left out]"));
        assert!(!s.contains("step 0 "));
        assert!(s.contains("step 199 "));
        assert!(s.ends_with("User: Now fix the last test"));
    }

    #[test]
    fn a_short_conversation_is_kept_whole_and_in_order() {
        let s = summary(&[said("User", "a\n b"), said("Assistant", "c")], 4_000);
        assert_eq!(s, format!("{HEADER}\nUser: a b\nAssistant: c"));
    }

    #[test]
    fn a_huge_newest_message_is_shortened_not_dropped() {
        let all = [said("User", "start"), said("Assistant", "y".repeat(9_000))];
        let s = summary(&all, 500);
        assert!(s.contains("Assistant: yyy") && s.ends_with('…'));
        assert!(s.chars().count() <= 500);
    }

    #[test]
    fn tool_output_is_brief_and_alone_makes_no_summary() {
        let tool = || Entry {
            who: "Bash".into(),
            text: "z".repeat(5_000),
            detail: true,
        };
        let s = summary(
            &[said("User", "go"), tool(), said("Assistant", "ok")],
            4_000,
        );
        assert!(s.chars().count() < 400);
        assert!(s.ends_with("Assistant: ok"));
        assert_eq!(summary(&[tool()], 4_000), "");
        let mut busy = vec![said("User", "go"), said("Assistant", "the plan")];
        busy.extend((0..500).map(|_| tool()));
        assert!(summary(&busy, 4_000).contains("Assistant: the plan"));
        assert_eq!(summary(&[], 4_000), "");
    }
}
