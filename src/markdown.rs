//! Produce parallel text and style buffers. All action ranges are local UTF-8
//! byte offsets, so editing one streamed message never invalidates other links.
use crate::highlight;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream};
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
// 'P' to 'S' are spare: syntax colours now come from the banks after 'V', see
// `crate::highlight`.
#[cfg(test)]
pub const SYN_KEYWORD: char = highlight::style(highlight::KEYWORD);
#[cfg(test)]
pub const SYN_STRING: char = highlight::style(highlight::STRING);
#[cfg(test)]
pub const SYN_COMMENT: char = highlight::style(highlight::COMMENT);
#[cfg(test)]
pub const SYN_NUMBER: char = highlight::style(highlight::NUMBER);
pub const DIFF_ADD: char = 'T';
pub const DIFF_DEL: char = 'U';
pub const DIFF_HUNK: char = 'V';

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
                let seg = crate::emoji::expand_shortcodes(&rest[..i + 4]);
                self.push(&seg, style);
                rest = &rest[i + 4..];
                continue;
            }
            let prefix = crate::emoji::expand_shortcodes(&rest[..i]);
            self.push(&prefix, style);
            self.action(url, LINK, Hit::Link(url.into()));
            rest = &rest[i + url.len()..];
        }
        let tail = crate::emoji::expand_shortcodes(rest);
        self.push(&tail, style);
    }

    pub fn markdown(&mut self, src: &str) {
        self.body_start = self.text.len();
        let opts =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        // Merged text keeps URLs such as `/_next/` in one piece.
        let mut events = TextMergeStream::new(Parser::new_ext(src, opts)).peekable();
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
                    code = Some((button, self.text.len(), lang.to_string(), String::new()));
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((button, start, lang, code_buf)) = code.take() {
                        self.highlight_code(&lang, &code_buf);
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
                        self.push("✓  ", GOOD)
                    } else {
                        self.push("○  ", DIM)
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
                Event::Text(text) if code.is_some() => {
                    if let Some((_, _, _, buf)) = code.as_mut() {
                        buf.push_str(&text);
                    }
                }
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
                Event::Text(s) => cell.push_str(&crate::emoji::expand_shortcodes(&s)),
                Event::Code(s) | Event::InlineHtml(s) => cell.push_str(&s),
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

    /// Appends text whose styles were worked out already, one per byte.
    pub fn push_styled(&mut self, text: &str, styles: &str) {
        debug_assert_eq!(text.len(), styles.len());
        self.text.push_str(text);
        self.styles.push_str(styles);
    }

    /// Appends `text` with syntax highlighting for `lang`.
    pub fn highlight_code(&mut self, lang: &str, text: &str) {
        self.push_styled(text, &highlight::code(lang, text));
    }
}

/// Highlights unified diff text into `(text, styles)` with matching UTF-8 byte lengths.
pub fn highlight_diff(diff: &str) -> (String, String) {
    (diff.to_string(), highlight::diff(diff))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting_and_clicks_use_utf8_bytes() {
        let mut r = Rich::default();
        r.markdown("# Héllo\n\n**bold** *italic* ~~strike~~ [→ here](https://example.com)\n\n```\n  **é**\n```");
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
    fn bare_urls_with_emphasis_characters_stay_whole() {
        for url in [
            "https://site.test/_next/x",
            "https://site.test/a*b?q=[1]&w=_y",
        ] {
            let mut r = Rich::default();
            r.markdown(&format!("See {url} now."));
            assert!(matches!(&r.hits[..], [(_, Hit::Link(u))] if u == url));
            assert_eq!(&r.text[r.hits[0].0.clone()], url);
        }
    }

    #[test]
    fn lists_tables_and_quotes_are_readable() {
        let mut r = Rich::default();
        r.markdown("- [x] done\n- [ ] pending\n\n> quote\n\n| Item | State |\n|---|---|\n| [猫](cat.png) | ok |");
        assert!(r.text.contains("✓  done\n○  pending"));
        assert!(r.text.contains("│ quote"));
        assert!(r.text.contains("Item │ State\n猫   │ ok"));
        assert_eq!(r.text.len(), r.styles.len());
        assert_eq!(&r.text[r.hits[0].0.clone()], "猫");
    }

    #[test]
    fn highlight_code_and_diff_preserve_utf8_byte_lengths() {
        let mut r = Rich::default();
        let src = "```rust\n// café comment\nfn greet(n: usize) -> &'static str {\n    let s = \"héllo 🚀\";\n    let x = 42;\n    s\n}\n```";
        r.markdown(src);
        assert_eq!(r.text.len(), r.styles.len());

        let c_start = r.text.find("// café comment").unwrap();
        assert!(r.styles[c_start..c_start + "// café comment".len()]
            .chars()
            .all(|c| c == SYN_COMMENT));

        let fn_start = r.text.find("fn greet").unwrap();
        assert!(r.styles[fn_start..fn_start + 2]
            .chars()
            .all(|c| c == SYN_KEYWORD));

        let str_lit = "\"héllo 🚀\"";
        let s_start = r.text.find(str_lit).unwrap();
        assert!(r.styles[s_start..s_start + str_lit.len()]
            .chars()
            .all(|c| c == SYN_STRING));

        let num_start = r.text.find("42").unwrap();
        assert!(r.styles[num_start..num_start + 2]
            .chars()
            .all(|c| c == SYN_NUMBER));

        // Lifetime `'static` should not break string highlighting for subsequent tokens.
        let let_s = r.text.find("let s").unwrap();
        assert!(r.styles[let_s..let_s + 3].chars().all(|c| c == SYN_KEYWORD));

        // Fenced diff block inside markdown preserves Copy hit range and UTF-8 bytes
        let mut rdiff = Rich::default();
        rdiff.markdown("```diff\n@@ -1 +1 @@\n-old\n+new\n```");
        assert_eq!(rdiff.text.len(), rdiff.styles.len());
        let Hit::Copy(copy_range) = &rdiff.hits[0].1 else {
            panic!("expected Copy hit");
        };
        assert_eq!(&rdiff.text[copy_range.clone()], "@@ -1 +1 @@\n-old\n+new");

        // Python & SQL highlighting
        let mut rpy = Rich::default();
        rpy.highlight_code("python", "# py\ndef f():\n    return True\n");
        assert_eq!(rpy.text.len(), rpy.styles.len());
        assert_eq!(rpy.styles.as_bytes()[0] as char, SYN_COMMENT);
        let def_i = rpy.text.find("def").unwrap();
        assert!(rpy.styles[def_i..def_i + 3]
            .chars()
            .all(|c| c == SYN_KEYWORD));

        let mut rsql = Rich::default();
        rsql.highlight_code("sql", "-- note\nselect 123 from users;\n");
        assert_eq!(rsql.text.len(), rsql.styles.len());
        assert_eq!(rsql.styles.as_bytes()[0] as char, SYN_COMMENT);
        let sel_i = rsql.text.find("select").unwrap();
        assert!(rsql.styles[sel_i..sel_i + 6]
            .chars()
            .all(|c| c == SYN_KEYWORD));
        let num_i = rsql.text.find("123").unwrap();
        assert!(rsql.styles[num_i..num_i + 3]
            .chars()
            .all(|c| c == SYN_NUMBER));
    }

    #[test]
    fn markdown_expands_emoji_shortcodes_in_prose_only() {
        let mut r = Rich::default();
        r.markdown("Ship it :rocket: and keep `:rocket:` and `std::fmt` literal.");
        assert_eq!(r.text.len(), r.styles.len());
        assert!(r.text.contains("Ship it 🚀"));
        assert!(r.text.contains("keep :rocket:"));
        assert!(r.text.contains("std::fmt"));
    }
}
