//! Produce parallel text and style buffers. All action ranges are local UTF-8
//! byte offsets, so editing one streamed message never invalidates other links.
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

pub const BODY: char = 'A';
pub const HEADING: char = 'B';
pub const USER: char = 'C';
pub const CODE: char = 'D';
pub const DIM: char = 'E';
pub const ERROR: char = 'F';
pub const TOOL: char = 'G';
pub const ITALIC: char = 'H';
pub const STRIKE: char = 'I';
pub const LINK: char = 'J';
pub const INLINE: char = 'K';
pub const GOOD: char = 'L';
pub const COLUMN: char = 'M';
pub const HEADER: char = 'N';
pub const TABLE_LINK: char = 'O';

#[derive(Clone)]
pub enum Hit {
    Link(String),
    Copy(Range<usize>),
    Fold,
}

#[derive(Default)]
pub struct Rich {
    pub text: String,
    pub styles: String,
    body_start: usize,
    pub hits: Vec<(Range<usize>, Hit)>,
}

impl Rich {
    pub fn push(&mut self, text: &str, style: char) {
        self.text.push_str(text);
        self.styles.extend(std::iter::repeat_n(style, text.len()));
    }
    pub fn action(&mut self, label: &str, style: char, hit: Hit) {
        let start = self.text.len();
        self.push(label, style);
        self.hits.push((start..self.text.len(), hit));
    }
    fn gap(&mut self, lines: usize) {
        if self.text.len() == self.body_start {
            return;
        }
        let present = self
            .text
            .as_bytes()
            .iter()
            .rev()
            .take(lines)
            .take_while(|&&b| b == b'\n')
            .count();
        self.push(&"\n".repeat(lines - present), BODY);
    }
    fn prose(&mut self, text: &str, style: char) {
        // CommonMark recognizes angle-bracket links. Also recognize bare web URLs.
        let mut rest = text;
        while let Some(i) = rest.find("http") {
            let url = rest[i..]
                .split_whitespace()
                .next()
                .unwrap()
                .trim_end_matches(['.', ',', ')', ']', ';', '!', '?']);
            if !url.starts_with("https://") && !url.starts_with("http://") {
                self.push(&rest[..i + 4], style);
                rest = &rest[i + 4..];
                continue;
            }
            self.push(&rest[..i], style);
            self.action(url, LINK, Hit::Link(url.into()));
            rest = &rest[i + url.len()..];
        }
        self.push(rest, style);
    }

    pub fn markdown(&mut self, src: &str) {
        self.body_start = self.text.len();
        let opts =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut events = Parser::new_ext(src, opts).peekable();
        let mut styles = vec![BODY];
        let mut lists: Vec<Option<u64>> = vec![];
        let mut quotes = 0;
        let mut code = None;
        let mut link = None;
        let mut item_start = false;
        while let Some(event) = events.next() {
            match event {
                Event::Start(Tag::Table(_)) => {
                    self.gap(2);
                    self.table(
                        events
                            .by_ref()
                            .take_while(|e| !matches!(e, Event::End(TagEnd::Table))),
                    );
                    self.gap(2);
                }
                Event::Start(Tag::Heading { .. }) => {
                    self.gap(2);
                    styles.push(HEADING)
                }
                Event::Start(Tag::Paragraph) => {
                    if !item_start {
                        self.gap(2);
                    }
                    if quotes > 0 {
                        self.push("│ ", DIM);
                    }
                }
                Event::Start(Tag::Strong) => styles.push(HEADING),
                Event::Start(Tag::Emphasis) => styles.push(ITALIC),
                Event::Start(Tag::Strikethrough) => styles.push(STRIKE),
                Event::Start(Tag::BlockQuote(_)) => {
                    quotes += 1;
                    styles.push(DIM)
                }
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    link = Some((self.text.len(), dest_url.into_string()));
                    styles.push(LINK);
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    if let Some((start, url)) = link.take() {
                        if start == self.text.len() {
                            self.push(&url, LINK);
                        }
                        self.hits.push((start..self.text.len(), Hit::Link(url)));
                    }
                    styles.pop();
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    quotes -= 1;
                    styles.pop();
                }
                Event::End(
                    TagEnd::Heading(_) | TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough,
                ) => {
                    styles.pop();
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    self.gap(2);
                    let lang = match &kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("code")
                        }
                        _ => "code",
                    };
                    self.push(lang, DIM);
                    self.push("    ", BODY);
                    let button = self.text.len();
                    self.push("Copy code", LINK);
                    self.push("\n", BODY);
                    code = Some((button, self.text.len()));
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((button, start)) = code.take() {
                        let end = self
                            .text
                            .strip_suffix('\n')
                            .unwrap_or(&self.text)
                            .len()
                            .max(start);
                        self.hits.push((button..button + 9, Hit::Copy(start..end)));
                    }
                    self.gap(2);
                }
                Event::Start(Tag::List(n)) => {
                    if lists.is_empty() {
                        self.gap(2);
                    }
                    lists.push(n);
                }
                Event::End(TagEnd::List(_)) => {
                    lists.pop();
                    if lists.is_empty() {
                        self.gap(2);
                    }
                }
                Event::Start(Tag::Item) => {
                    self.gap(1);
                    self.push(&"  ".repeat(lists.len().saturating_sub(1).min(16)), BODY);
                    if let Some(Some(n)) = lists.last_mut() {
                        self.push(&format!("{n}. "), USER);
                        *n += 1;
                    } else if !matches!(events.peek(), Some(Event::TaskListMarker(_))) {
                        self.push("•  ", USER);
                    }
                    item_start = true;
                }
                Event::TaskListMarker(done) => {
                    if done {
                        self.push("☑  ", GOOD)
                    } else {
                        self.push("☐  ", DIM)
                    }
                }
                Event::Rule => {
                    self.gap(1);
                    self.push("────────────────────────", DIM);
                    self.gap(1);
                }
                Event::SoftBreak | Event::HardBreak => {
                    self.push("\n", BODY);
                    if quotes > 0 {
                        self.push("│ ", DIM);
                    }
                }
                Event::Text(text) if code.is_some() => self.push(&text, CODE),
                Event::Text(text) => {
                    item_start = false;
                    let style = *styles.last().unwrap_or(&BODY);
                    if link.is_some() {
                        self.push(&text, LINK)
                    } else {
                        self.prose(&text, style)
                    }
                }
                Event::Code(text) => {
                    item_start = false;
                    self.push(&text, INLINE);
                }
                Event::Html(text) | Event::InlineHtml(text) => self.push(&text, CODE),
                Event::End(TagEnd::Item) => item_start = false,
                _ => {}
            }
        }
        let min_len = self
            .hits
            .iter()
            .filter_map(|(_, hit)| match hit {
                Hit::Copy(range) => Some(range.end),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        while self.text.len() > min_len && self.text.ends_with('\n') {
            self.text.pop();
            self.styles.pop();
        }
    }

    fn table<'a>(&mut self, events: impl Iterator<Item = Event<'a>>) {
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut cell = String::new();
        let mut links = Vec::new();
        let mut link = None;
        let mut widths: Vec<usize> = Vec::new();
        for event in events {
            match event {
                Event::Text(s) | Event::Code(s) | Event::InlineHtml(s) => cell.push_str(&s),
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    link = Some((cell.len(), dest_url.into_string()))
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    if let Some((start, url)) = link.take() {
                        if cell.len() == start {
                            cell.push_str(&url);
                        }
                        links.push((start..cell.len(), url));
                    }
                }
                Event::End(TagEnd::TableCell) => {
                    let width = cell.width().min(48);
                    if row.len() == widths.len() {
                        widths.push(width)
                    } else {
                        widths[row.len()] = widths[row.len()].max(width)
                    }
                    row.push((std::mem::take(&mut cell), std::mem::take(&mut links)));
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                    rows.push(std::mem::take(&mut row))
                }
                _ => {}
            }
        }
        for (i, row) in rows.iter().enumerate() {
            if i > 0 {
                self.push("\n", BODY);
            }
            for (j, (s, links)) in row.iter().enumerate() {
                if j > 0 {
                    self.push(" │ ", COLUMN);
                }
                let offset = self.text.len();
                self.push(s, if i == 0 { HEADER } else { COLUMN });
                for (range, url) in links {
                    let span = offset + range.start..offset + range.end;
                    self.styles
                        .replace_range(span.clone(), &TABLE_LINK.to_string().repeat(range.len()));
                    self.hits.push((span, Hit::Link(url.clone())));
                }
                if j + 1 < row.len() {
                    self.push(&" ".repeat(widths[j].saturating_sub(s.width())), COLUMN);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting_and_clicks_use_utf8_bytes() {
        let mut r = Rich::default();
        r.markdown("# Héllo\n\n**bold** *italic* ~~strike~~ [→ here](https://example.com)\n\n```rust\n  **é**\n```");
        assert_eq!(r.styles.len(), r.text.len());
        for (word, style) in [
            ("Héllo", HEADING),
            ("italic", ITALIC),
            ("strike", STRIKE),
            ("**é**", CODE),
        ] {
            let start = r.text.find(word).unwrap();
            assert!(r.styles[start..start + word.len()]
                .chars()
                .all(|c| c == style));
        }
        assert_eq!(&r.text[r.hits[0].0.clone()], "→ here");
        let Hit::Copy(range) = &r.hits[1].1 else {
            panic!()
        };
        assert_eq!(&r.text[range.clone()], "  **é**");
    }

    #[test]
    fn lists_tables_and_quotes_are_readable() {
        let mut r = Rich::default();
        r.markdown("- [x] done\n- [ ] pending\n\n> quote\n\n| Item | State |\n|---|---|\n| [猫](cat.png) | ok |");
        assert!(r.text.contains("☑  done\n☐  pending"));
        assert!(r.text.contains("│ quote"));
        assert!(r.text.contains("Item │ State\n猫   │ ok"));
        assert_eq!(r.text.len(), r.styles.len());
        assert_eq!(&r.text[r.hits[0].0.clone()], "猫");
    }
}
