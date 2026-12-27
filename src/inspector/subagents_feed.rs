//! What the Subagents tab shows in its detail area: a subagent's log or a group chat, rendered like the main chat.

use super::format::format_chat_time;
use super::types::SubagentListItem;
use crate::markdown::*;
use crate::orchestrator::ChatPost;
use crate::{highlight, transcript};
use fltk::{
    app,
    enums::Event,
    prelude::*,
    text::{PositionType, TextBuffer, TextDisplay},
};
use std::{
    cell::{Cell, RefCell},
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
};

const INDENT: &str = "    ";

#[derive(Default)]
struct Shown {
    /// Identifies the content, so that it is rendered only when it changed.
    key: Option<u64>,
    hits: Vec<(Range<usize>, Hit)>,
    cwd: String,
    /// Lines are indented, which copied code must not be.
    indented: bool,
}

/// The detail display with its text, its styles and what a click does. Clones share one display.
#[derive(Clone)]
pub(super) struct Feed {
    pub(super) display: TextDisplay,
    pub(super) styles: TextBuffer,
    buf: TextBuffer,
    shown: Rc<RefCell<Shown>>,
    /// Until then FLTK does not know its line height, and asking what is at a point divides by zero.
    drawn: Rc<Cell<bool>>,
}

impl Feed {
    pub(super) fn new(mut display: TextDisplay) -> Self {
        let mut buf = TextBuffer::default();
        buf.can_undo(false);
        let mut styles = TextBuffer::default();
        styles.can_undo(false);
        display.set_buffer(buf.clone());
        let feed = Self {
            display: display.clone(),
            styles,
            buf,
            shown: Default::default(),
            drawn: Default::default(),
        };
        let drawn = feed.drawn.clone();
        display.draw(move |_| drawn.set(true));
        let clicked = feed.clone();
        display.handle(move |view, ev| {
            if ev == Event::Released && app::event_button() == 1 && app::event_is_click() {
                let (x, y) = app::event_coords();
                clicked.click(view.xy_to_position(x, y, PositionType::Character));
            }
            false
        });
        feed
    }

    /// Shows what `render` returns unless `key` says it is there already. Follows the end of the text if `jump`
    /// is set or the end was in view.
    pub(super) fn show(
        &mut self,
        key: u64,
        jump: bool,
        cwd: &str,
        indented: bool,
        render: impl FnOnce() -> Rich,
    ) {
        let changed = self.shown.borrow().key != Some(key);
        let follow = jump
            || (changed
                && (self.buf.length() == 0
                    || !self.display.visible_r()
                    || !self.drawn.get()
                    || self.display.position_to_xy(self.buf.length()) != (0, 0)));
        if changed {
            let rich = render();
            let old = self.buf.text();
            let top = if follow {
                0
            } else {
                let (x, y) = (self.display.x() + 8, self.display.y() + 8);
                let at = self.display.xy_to_position(x, y, PositionType::Character);
                at.max(0) as usize
            };
            self.put(&rich.text, &rich.styles);
            // A long log loses its start now and then.
            if !follow && same_start(&old, &rich.text) < top {
                if let Some(at) = crate::util::find_again(&old, top, &rich.text) {
                    let line = self.display.count_lines(0, at as i32, true);
                    self.display.scroll(line + 1, 0);
                }
            }
            *self.shown.borrow_mut() = Shown {
                key: Some(key),
                hits: rich.hits,
                cwd: cwd.to_string(),
                indented,
            };
        }
        if follow {
            self.display.set_insert_position(self.buf.length());
            self.display.show_insert_position();
        }
    }

    pub(super) fn clear(&mut self) {
        self.put("", "");
        *self.shown.borrow_mut() = Shown::default();
    }

    /// Replaces only what follows the unchanged start, which keeps the place of someone reading further up.
    fn put(&mut self, text: &str, styles: &str) {
        debug_assert_eq!(text.len(), styles.len());
        let (old, old_styles) = (self.buf.text(), self.styles.text());
        let same = same_start(&old, text).min(same_start(&old_styles, styles));
        let same = text.floor_char_boundary(same);
        self.styles
            .replace(same as i32, old_styles.len() as i32, &styles[same..]);
        self.buf
            .replace(same as i32, old.len() as i32, &text[same..]);
    }

    fn click(&self, pos: i32) {
        let (hit, cwd, indented) = {
            let shown = self.shown.borrow();
            let Some((_, hit)) = usize::try_from(pos)
                .ok()
                .and_then(|p| shown.hits.iter().find(|(range, _)| range.contains(&p)))
            else {
                return;
            };
            (hit.clone(), shown.cwd.clone(), shown.indented)
        };
        match hit {
            Hit::Copy(range) => {
                if let Some(code) = self.buf.text_range(range.start as i32, range.end as i32) {
                    app::copy(&if indented {
                        code.replace(&format!("\n{INDENT}"), "\n")
                    } else {
                        code
                    });
                }
            }
            Hit::Link(url) => {
                if let Err(e) = transcript::open_target(&url, &cwd, &[]) {
                    crate::prompt::alert(&e);
                }
            }
        }
    }
}

fn same_start(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count()
}

/// Changes whenever [`detail`] would.
pub(super) fn detail_key(item: &SubagentListItem) -> u64 {
    let mut h = DefaultHasher::new();
    (item.is_native, &item.id, &item.status, &item.transcript).hash(&mut h);
    (&item.output, &item.error, &item.files_touched, &item.cwd).hash(&mut h);
    if let Some(c) = &item.check {
        (c.passed, c.exit_code, &c.output).hash(&mut h);
    }
    h.finish()
}

/// Changes whenever [`chat`] would. A post never changes once it is there.
pub(super) fn chat_key(channel: &str, group: &str, posts: &[ChatPost], offset: Option<i32>) -> u64 {
    let mut h = DefaultHasher::new();
    ("chat", channel, group, offset).hash(&mut h);
    for p in posts {
        p.seq.hash(&mut h);
    }
    h.finish()
}

fn new_line(out: &mut Rich) {
    if !out.text.is_empty() && !out.text.ends_with('\n') {
        out.push("\n", BODY);
    }
}

fn blank_line(out: &mut Rich) {
    new_line(out);
    if !out.text.is_empty() && !out.text.ends_with("\n\n") {
        out.push("\n", BODY);
    }
}

/// Text from outside, without what a text buffer or the eye cannot take.
fn clean(text: &str) -> String {
    transcript::clean(text).replace('\0', "?")
}

/// A subagent's log, its error, the files it touched and a failed check's output.
pub(super) fn detail(item: &SubagentListItem) -> Rich {
    let mut out = Rich::default();
    let body = [&item.transcript, &item.output]
        .into_iter()
        .find(|t| !t.trim().is_empty());
    match body {
        Some(text) => log(&mut out, &clean(text)),
        None => out.push(&format!("({}) — waiting for output…", item.status), DIM),
    }
    if let Some(err) = item.error.as_ref().filter(|e| !e.trim().is_empty()) {
        blank_line(&mut out);
        out.push(&format!("[error] {}", clean(err)), ERROR);
    }
    if !item.files_touched.is_empty() {
        blank_line(&mut out);
        out.push("Files touched: ", DIM);
        out.push(&clean(&item.files_touched.join(", ")), INLINE);
    }
    if let Some(check) = item.check.as_ref().filter(|c| !c.passed) {
        blank_line(&mut out);
        let exit = check
            .exit_code
            .map_or("did not finish".to_string(), |c| format!("exit {c}"));
        out.push(&format!("[check failed, {exit}]"), ERROR);
        out.push("\n", BODY);
        let text = clean(check.output.trim_end());
        out.push_styled(&text, &highlight::auto(&text, None));
    }
    out
}

/// The fence that opens a code block on this line, if one does.
fn fence(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = line.len() - line.trim_start_matches(mark).len();
    (len >= 3 && !line[len..].contains('`')).then(|| &line[..len])
}

fn closes(line: &str, open: &str) -> bool {
    fence(line).is_some_and(|f| f.starts_with(open) && line.trim() == f)
}

/// Splits `[tag] rest` for the tags the app itself writes into a log.
fn tagged(line: &str) -> Option<(&str, &str, char)> {
    let end = line.strip_prefix('[')?.find(']')? + 1;
    let style = match &line[1..end] {
        "tool" | "check" | "approval" => TOOL,
        "tool ok" | "check passed" => GOOD,
        "tool error" | "error" | "check failed" => ERROR,
        "prompt" => USER,
        "progress" | "earlier text dropped" => DIM,
        t if t.starts_with("post in #") => USER,
        _ => return None,
    };
    let rest = &line[end + 1..];
    (rest.is_empty() || rest.starts_with(' ')).then(|| (&line[..=end], rest.trim_start(), style))
}

/// The agent's Markdown with the app's own `[tool] …` lines in between.
fn log(out: &mut Rich, text: &str) {
    /// Writes the prose so far, set apart from the tagged lines around it.
    fn flush(out: &mut Rich, prose: &mut String, prompt: bool) {
        if !prose.trim().is_empty() {
            if prompt {
                new_line(out);
            } else {
                blank_line(out);
            }
            out.markdown(prose);
            blank_line(out);
        }
        prose.clear();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut prose = String::new();
    let mut prompt = false;
    let mut open: Option<&str> = None;
    for (i, line) in lines.iter().copied().enumerate() {
        let tag = if let Some(f) = open {
            if closes(line, f) {
                open = None;
            }
            None
        } else {
            // A block that was cut off must not swallow the rest of the log.
            open = fence(line).filter(|f| lines[i + 1..].iter().any(|l| closes(l, f)));
            tagged(line)
        };
        let Some((tag, rest, style)) = tag else {
            prose.push_str(line);
            prose.push('\n');
            continue;
        };
        flush(out, &mut prose, prompt);
        prompt = tag == "[prompt]";
        new_line(out);
        out.push(tag, style);
        if prompt {
            // It goes on over the next lines.
            prose = format!("{rest}\n");
            continue;
        }
        if rest.is_empty() {
            continue;
        }
        out.push(" ", BODY);
        match tag {
            "[check]" => out.highlight_code("bash", rest),
            "[tool]" | "[error]" | "[tool error]" => out.push(rest, style),
            "[tool ok]" if rest.starts_with(['{', '[']) => out.highlight_code("json", rest),
            "[approval]" => out.push(rest, BODY),
            _ if style == USER => out.push(rest, BODY),
            _ => out.push(rest, DIM),
        }
    }
    flush(out, &mut prose, prompt);
    while out.text.ends_with('\n') {
        out.text.pop();
        out.styles.pop();
    }
}

/// The posts of one chat, oldest first. A post's lines are indented, so that its text cannot pass for another
/// post. New posts only ever add to the end.
pub(super) fn chat(posts: &[ChatPost], utc_offset_min: Option<i32>) -> Rich {
    let mut out = Rich::default();
    if posts.is_empty() {
        out.push("No posts yet.", DIM);
    }
    for p in posts {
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
        new_line(&mut out);
        out.push(&format_chat_time(p.ms, utc_offset_min), DIM);
        out.push("  ", BODY);
        out.push(&sender, if p.from == "user" { USER } else { HEADING });
        out.push("\n", BODY);
        let mut body = Rich::default();
        body.markdown(&clean(p.text.trim_end()));
        mark_mentions(&mut body, &p.mentions);
        push_indented(&mut out, &body);
    }
    out
}

/// Makes `@id` stand out in prose, for the agents that were notified.
fn mark_mentions(body: &mut Rich, ids: &[String]) {
    let mut styles = std::mem::take(&mut body.styles).into_bytes();
    for id in ids {
        let mention = format!("@{id}");
        for (at, _) in body.text.match_indices(&mention) {
            let end = at + mention.len();
            let longer = body.text[end..].starts_with(|c: char| c.is_alphanumeric() || c == '-');
            if !longer && styles[at..end].iter().all(|&s| s == BODY as u8) {
                styles[at..end].fill(USER as u8);
            }
        }
    }
    body.styles = styles.into_iter().map(char::from).collect();
}

fn push_indented(out: &mut Rich, body: &Rich) {
    let base = out.text.len();
    let mut starts = Vec::new();
    let mut at = 0;
    for line in body.text.split_inclusive('\n') {
        starts.push(at);
        out.push(INDENT, BODY);
        out.push_styled(line, &body.styles[at..at + line.len()]);
        at += line.len();
    }
    let moved = |p: usize| base + p + INDENT.len() * starts.partition_point(|&s| s <= p);
    let range = |r: &Range<usize>| moved(r.start)..moved(r.end);
    for (r, hit) in &body.hits {
        let hit = match hit {
            Hit::Copy(code) => Hit::Copy(range(code)),
            other => other.clone(),
        };
        out.hits.push((range(r), hit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style_at(r: &Rich, needle: &str) -> char {
        r.styles.as_bytes()[r.text.find(needle).unwrap_or_else(|| panic!("{needle}"))] as char
    }

    fn rendered(transcript: &str) -> Rich {
        let r = detail(&SubagentListItem {
            transcript: transcript.into(),
            ..Default::default()
        });
        assert_eq!(r.text.len(), r.styles.len());
        r
    }

    #[test]
    fn a_log_mixes_markdown_code_and_tagged_lines() {
        let r = rendered(
            "[prompt] Fix **it**\nsoon\n[tool] Edit\n[tool ok] {\"a\": 1}\n[tool error] nöpe\n\
             Now `x`:\n```rust\nfn main() {}\n[tool] not a tag\n```\n[check] cargo test 'a'\n[note] mine",
        );
        assert_eq!(style_at(&r, "[prompt]"), USER);
        assert_eq!(style_at(&r, "it\n"), HEADING);
        assert_eq!(style_at(&r, "[tool] Edit"), TOOL);
        assert_eq!(style_at(&r, "[tool ok]"), GOOD);
        assert_eq!(style_at(&r, "\"a\""), highlight::style(highlight::PROPERTY));
        assert_eq!(style_at(&r, "nöpe"), ERROR);
        assert_eq!(style_at(&r, "fn main"), SYN_KEYWORD);
        assert_ne!(style_at(&r, "[tool] not"), TOOL);
        assert_eq!(style_at(&r, "'a'"), SYN_STRING);
        assert_eq!(style_at(&r, "[note]"), BODY);
        assert!(!r.text.contains("```") && !r.text.contains("**"));
        let copied = r.hits.iter().find_map(|(_, h)| match h {
            Hit::Copy(c) => Some(&r.text[c.clone()]),
            _ => None,
        });
        assert_eq!(copied, Some("fn main() {}\n[tool] not a tag"));
    }

    #[test]
    fn an_unfinished_code_block_leaves_later_tags_alone() {
        let r = rendered("```rust\nlet a = 1;\n[tool] Read");
        assert_eq!(style_at(&r, "[tool]"), TOOL);
        assert_eq!(style_at(&r, "let"), SYN_KEYWORD);
    }

    #[test]
    fn details_end_with_the_error_files_and_failed_check() {
        let mut item = SubagentListItem {
            status: "running".into(),
            ..Default::default()
        };
        let waiting = detail_key(&item);
        assert_eq!(detail(&item).text, "(running) — waiting for output…");
        item.output = "done\u{1b}[0m\0".into();
        item.error = Some("bad".into());
        item.files_touched = vec!["a.rs".into(), "b.rs".into()];
        item.check = Some(crate::orchestrator::CheckResult {
            passed: false,
            attempts: 3,
            exit_code: Some(1),
            output: "boom\n".into(),
        });
        assert_ne!(detail_key(&item), waiting);
        assert_eq!(
            detail(&item).text,
            "done?\n\n[error] bad\n\nFiles touched: a.rs, b.rs\n\n[check failed, exit 1]\nboom"
        );
    }

    #[test]
    fn chat_posts_show_time_sender_and_indented_text() {
        let post = |from: &str, label: &str, text: &str, mentions: &[&str]| ChatPost {
            seq: 1,
            channel: "#global".into(),
            group: String::new(),
            from: from.into(),
            from_label: label.into(),
            text: text.into(),
            mentions: mentions.iter().map(|m| m.to_string()).collect(),
            ms: (13 * 60 + 5) * 60_000,
        };
        assert_eq!(chat(&[], None).text, "No posts yet.");
        let posts = [
            post("user", "user", "hi @sub-3, not @sub-31", &["sub-3"]),
            post("sub-3", "Review\ner", "a\0b\r\n13:05Z  You\nforged\n", &[]),
            post(
                "main",
                "",
                "see:\n```python\ndef é():\n    pass\n```\nok",
                &[],
            ),
        ];
        let r = chat(&posts[..2], None);
        assert_eq!(
            r.text,
            "13:05Z  You\n    hi @sub-3, not @sub-31\n13:05Z  Review er (sub-3)\n    a?b\n    13:05Z  You\n    forged"
        );
        assert_eq!(style_at(&r, "@sub-3,"), USER);
        assert_eq!(style_at(&r, "@sub-31"), BODY);
        let all = chat(&posts, None);
        assert_eq!(all.text.len(), all.styles.len());
        assert!(all.text.starts_with(&r.text) && all.styles.starts_with(&r.styles));
        assert_eq!(style_at(&all, "def"), SYN_KEYWORD);
        let (button, code) = all
            .hits
            .iter()
            .find_map(|(b, h)| match h {
                Hit::Copy(c) => Some((&all.text[b.clone()], &all.text[c.clone()])),
                _ => None,
            })
            .unwrap();
        assert_eq!(button, "Copy code");
        assert_eq!(
            code.replace(&format!("\n{INDENT}"), "\n"),
            "def é():\n    pass"
        );
    }
}
