//! One chat message as a document: its text, one style per byte, and the parts it is laid out in.
//! `chat_view.rs` gives the parts their places. All offsets are UTF-8 bytes of `text`.
use crate::file_icons::FileKind;
use crate::highlight;
use crate::markdown::*;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, TextMergeStream};
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

/// Styles only the chat uses. They take the characters `markdown.rs` leaves free.
pub const H1: char = 'P';
pub const H2: char = 'Q';
pub const SMALL: char = 'R';
pub const FILE: char = 'S';
/// The headline of a card, in the interface font. These two follow the banks of `highlight.rs`.
pub const UI: char = '~';
pub const UI_BOLD: char = '\x7f';

/// What a click does.
#[derive(Clone, Debug, PartialEq)]
pub enum Spot {
    Link(String),
    /// Opens or closes the message with this index.
    Fold(usize),
    /// Opens or closes a code block, by message and by number in it.
    FoldCode(usize, usize),
    CopyCode(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text,
    /// One line that opens and closes the rest of the message.
    Row {
        closed: bool,
        /// The line is the head of a card, which the notes and sections after it lie on.
        card: bool,
    },
    /// Small text on the card of the row above.
    Note,
    /// The input or output of a tool call, on the card of the row above.
    Section {
        title: &'static str,
        lang: String,
        number: usize,
    },
    Code {
        title: String,
        number: usize,
        closed: bool,
    },
    /// The ranges of the cells, row by row. The first row is the header.
    Table(Vec<Vec<Range<usize>>>),
    Images(Vec<String>),
    /// Text on a tinted card, for errors.
    Callout,
    Rule,
}

#[derive(Clone, Debug)]
pub struct Seg {
    pub range: Range<usize>,
    pub part: Part,
    /// List depth.
    pub indent: usize,
    pub quote: usize,
    /// Bytes of the list marker the text starts with.
    pub marker: usize,
    /// Shown as an icon in front of the text.
    pub progress: Option<Progress>,
    /// Follows the part above closely, as the items of a list do.
    pub tight: bool,
}

/// How far a step is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    Done,
    Failed,
    Pending,
}

#[derive(Default)]
pub struct Doc {
    pub text: String,
    pub styles: String,
    pub links: Vec<(Range<usize>, String)>,
    /// Labels of file links, in order. Each gets its icon in front.
    pub files: Vec<(Range<usize>, FileKind)>,
    pub segs: Vec<Seg>,
    cwd: String,
    closed: Vec<usize>,
    codes: usize,
}

impl Doc {
    /// `closed` lists the code blocks that are folded.
    pub fn new(cwd: &str, closed: &[usize]) -> Self {
        Self {
            cwd: cwd.into(),
            closed: closed.into(),
            ..Default::default()
        }
    }

    pub fn push(&mut self, text: &str, style: char) {
        if text.contains('\0') {
            return self.push(&text.replace('\0', "?"), style);
        }
        self.text.push_str(text);
        self.styles.extend(std::iter::repeat_n(style, text.len()));
    }

    /// Starts a part: the text pushed until `end` belongs to it.
    fn start(&mut self) -> usize {
        if !self.text.is_empty() {
            self.push("\n\n", BODY);
        }
        self.text.len()
    }

    fn end(&mut self, start: usize, part: Part) -> &mut Seg {
        self.segs.push(Seg {
            range: start..self.text.len(),
            part,
            indent: 0,
            quote: 0,
            marker: 0,
            progress: None,
            tight: false,
        });
        self.segs.last_mut().unwrap()
    }

    pub fn line(&mut self, text: &str, style: char) -> &mut Seg {
        let start = self.start();
        self.push(text, style);
        self.end(start, Part::Text)
    }

    /// Adds to the last part.
    pub fn extend(&mut self, text: &str, style: char) {
        self.push(text, style);
        if let Some(seg) = self.segs.last_mut() {
            seg.range.end = self.text.len();
        }
    }

    /// Text with one style per byte.
    pub fn styled(&mut self, text: &str, styles: &str) -> &mut Seg {
        let start = self.start();
        for (c, at) in text.char_indices().map(|(i, c)| (c, i)) {
            self.text.push(if c == '\0' { '?' } else { c });
            self.styles.push_str(&styles[at..at + c.len_utf8()]);
        }
        self.end(start, Part::Text)
    }

    pub fn callout(&mut self, text: &str) {
        let start = self.start();
        self.prose(text, ERROR);
        self.end(start, Part::Callout);
    }

    /// The line that folds a message. The pieces are joined as they are.
    pub fn row(&mut self, pieces: &[(&str, char)], closed: bool, card: bool) -> &mut Seg {
        let start = self.start();
        for (text, style) in pieces {
            self.push(&text.replace('\n', " "), *style);
        }
        self.end(start, Part::Row { closed, card })
    }

    pub fn note(&mut self, text: &str) {
        self.line(text, SMALL).part = Part::Note;
    }

    /// Like [`Self::code`], for a card that a row has started.
    pub fn section(&mut self, title: &'static str, lang: &str, text: &str, styles: &str) {
        let number = self.codes;
        self.code(lang, text, styles).part = Part::Section {
            title,
            lang: lang.into(),
            number,
        };
    }

    pub fn images(&mut self, paths: &[String]) {
        if !paths.is_empty() {
            let at = self.text.len();
            self.end(at, Part::Images(paths.to_vec()));
        }
    }

    /// `styles` has one style per byte of `text`.
    pub fn code(&mut self, title: &str, text: &str, styles: &str) -> &mut Seg {
        debug_assert_eq!(text.len(), styles.len());
        let start = self.start();
        let kept = text.trim_end_matches('\n').len();
        if text.contains('\0') {
            self.text.push_str(&text[..kept].replace('\0', "?"));
        } else {
            self.text.push_str(&text[..kept]);
        }
        self.styles.push_str(&styles[..kept]);
        let number = self.codes;
        self.codes += 1;
        let closed = self.closed.contains(&number);
        self.end(
            start,
            Part::Code {
                title: title.into(),
                number,
                closed,
            },
        )
    }

    /// Text with its web addresses as links.
    fn prose(&mut self, text: &str, style: char) {
        let mut rest = text;
        while let Some(i) = rest.find("http") {
            let url = rest[i..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(['.', ',', ')', ']', ';', '!', '?', '`', '"', '\'']);
            let known = ["https://", "http://"].iter().any(|s| url.starts_with(s));
            let (before, len) = if known { (i, url.len()) } else { (i + 4, 0) };
            self.push(&crate::emoji::expand_shortcodes(&rest[..before]), style);
            if known {
                let start = self.text.len();
                self.push(url, LINK);
                self.links.push((start..self.text.len(), url.into()));
            }
            rest = &rest[before + len..];
        }
        self.push(&crate::emoji::expand_shortcodes(rest), style);
    }

    fn file(&mut self, label: &str, target: &str) {
        let start = self.text.len();
        self.push(label, FILE);
        let range = start..self.text.len();
        let (path, _) = split_line(target);
        let kind = if resolve(target, &self.cwd).is_some_and(|p| p.is_dir()) {
            FileKind::Folder
        } else {
            FileKind::of(path)
        };
        self.files.push((range.clone(), kind));
        self.links.push((range, target.into()));
    }

    /// Code in backticks. The name of an existing file becomes a link to it.
    fn inline_code(&mut self, text: &str) {
        if names_file(text, &self.cwd) {
            self.file(&short_name(text), text);
        } else {
            self.push(text, INLINE);
        }
    }

    /// What a person typed: only code and web addresses are formatted.
    pub fn typed(&mut self, src: &str) {
        let mut plain = String::new();
        let mut lines = src.trim_end().split('\n').peekable();
        while let Some(line) = lines.next() {
            let fence = line.trim_start().strip_prefix("```");
            let closes = |l: &&str| l.trim() == "```";
            let info = fence.filter(|f| !f.contains('`') && lines.clone().any(|l| closes(&l)));
            let Some(info) = info else {
                plain.push_str(line);
                plain.push('\n');
                continue;
            };
            self.typed_text(&std::mem::take(&mut plain));
            let code: Vec<&str> = lines.by_ref().take_while(|l| !closes(l)).collect();
            let code = code.join("\n");
            let lang = info.split_whitespace().next().unwrap_or("code");
            self.code(lang, &code, &highlight::code(lang, &code));
        }
        self.typed_text(&plain);
    }

    fn typed_text(&mut self, text: &str) {
        let text = text.trim_matches('\n');
        if text.is_empty() {
            return;
        }
        let start = self.start();
        for (n, line) in text.split('\n').enumerate() {
            if n > 0 {
                self.push("\n", BODY);
            }
            let mut rest = line;
            while let Some((before, code, after)) = rest.split_once('`').and_then(|(b, r)| {
                let (code, after) = r.split_once('`')?;
                (!code.trim().is_empty()).then_some((b, code, after))
            }) {
                self.prose(before, BODY);
                self.inline_code(code);
                rest = after;
            }
            self.prose(rest, BODY);
        }
        self.end(start, Part::Text);
    }

    // The last reset of the state is not read again.
    #[allow(unused_assignments)]
    pub fn markdown(&mut self, src: &str) {
        let opts =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        // Merged text keeps URLs such as `/_next/` in one piece.
        let mut events = TextMergeStream::new(Parser::new_ext(src, opts)).peekable();
        let mut styles = vec![BODY];
        let mut lists: Vec<Option<u64>> = vec![];
        let mut quote = 0;
        let mut code: Option<(String, String)> = None;
        let mut link: Option<(usize, String, bool)> = None;
        // The open run of text, and how much of it is a list marker.
        let mut open: Option<usize> = None;
        let mut marker = 0;
        let mut tight = false;
        // Pictures are shown below the text they are in.
        let mut images: Vec<String> = vec![];
        let mut table: Option<Vec<Vec<Range<usize>>>> = None;
        let mut cell = 0;

        macro_rules! finish {
            () => {
                if let Some(start) = open.take() {
                    if self.text.len() > start {
                        let seg = self.end(start, Part::Text);
                        seg.indent = lists.len();
                        seg.quote = quote;
                        seg.marker = marker;
                        seg.tight = tight;
                    }
                    marker = 0;
                    tight = false;
                }
                if !images.is_empty() {
                    self.images(&std::mem::take(&mut images));
                    self.segs.last_mut().unwrap().indent = lists.len();
                }
            };
        }
        macro_rules! begin {
            () => {
                if open.is_none() && table.is_none() {
                    open = Some(self.start());
                }
            };
        }

        while let Some(event) = events.next() {
            let style = *styles.last().unwrap_or(&BODY);
            match event {
                Event::Start(Tag::Table(_)) => {
                    finish!();
                    cell = self.start();
                    table = Some(vec![]);
                }
                Event::Start(Tag::TableHead) => {
                    styles.push(HEADING);
                    table.get_or_insert_default().push(vec![]);
                }
                Event::Start(Tag::TableRow) => {
                    self.push("\n", BODY);
                    table.get_or_insert_default().push(vec![]);
                }
                Event::Start(Tag::TableCell) => {
                    if table
                        .as_ref()
                        .is_some_and(|t| t.last().is_some_and(|r| !r.is_empty()))
                    {
                        self.push("\t", BODY);
                    }
                    cell = self.text.len();
                }
                Event::End(TagEnd::TableCell) => {
                    let range = cell..self.text.len();
                    if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(range);
                    }
                }
                Event::End(TagEnd::TableHead) => {
                    styles.pop();
                }
                Event::End(TagEnd::Table) => {
                    if let Some(rows) = table.take() {
                        let start = rows
                            .first()
                            .and_then(|r| r.first())
                            .map_or(cell, |c| c.start);
                        let seg = self.end(start, Part::Table(rows));
                        seg.indent = lists.len();
                        seg.quote = quote;
                    }
                    finish!();
                }
                Event::Start(Tag::Heading { level, .. }) => {
                    finish!();
                    styles.push(match level as usize {
                        1 => H1,
                        2 => H2,
                        _ => HEADING,
                    });
                }
                Event::Start(Tag::Strong) => styles.push(if matches!(style, H1 | H2) {
                    style
                } else {
                    HEADING
                }),
                Event::Start(Tag::Emphasis) => styles.push(ITALIC),
                Event::Start(Tag::Strikethrough) => styles.push(STRIKE),
                Event::Start(Tag::BlockQuote(_)) => {
                    finish!();
                    quote += 1;
                    styles.push(DIM)
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    finish!();
                    quote -= 1;
                    styles.pop();
                }
                Event::End(TagEnd::Heading(_)) => {
                    finish!();
                    styles.pop();
                }
                Event::End(TagEnd::Paragraph) => {
                    finish!();
                }
                Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => {
                    styles.pop();
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    begin!();
                    link = Some((self.text.len(), dest_url.into_string(), false));
                    styles.push(LINK);
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    begin!();
                    link = Some((self.text.len(), dest_url.into_string(), true));
                    styles.push(LINK);
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    styles.pop();
                    if let Some((start, url, image)) = link.take() {
                        let label = self.text[start..].to_string();
                        if is_web(&url) || url.starts_with('#') {
                            if label.is_empty() {
                                self.push(&url, LINK);
                            }
                            self.links.push((start..self.text.len(), url));
                        } else {
                            self.text.truncate(start);
                            self.styles.truncate(start);
                            match resolve(&url, &self.cwd).filter(|p| image && is_picture(p)) {
                                Some(path) => images.push(path.to_string_lossy().into_owned()),
                                None => self.file(&file_label(&label, &url), &url),
                            }
                        }
                    }
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    finish!();
                    let lang = match &kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next(),
                        _ => None,
                    };
                    code = Some((lang.unwrap_or("code").into(), String::new()));
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((lang, text)) = code.take() {
                        let text = text.trim_end_matches('\n');
                        let seg = self.code(&lang, text, &highlight::code(&lang, text));
                        seg.indent = lists.len();
                        seg.quote = quote;
                    }
                }
                Event::Start(Tag::List(n)) => {
                    finish!();
                    tight = !lists.is_empty();
                    lists.push(n);
                }
                Event::End(TagEnd::List(_)) => {
                    finish!();
                    lists.pop();
                    tight = false;
                }
                Event::Start(Tag::Item) => {
                    finish!();
                    // The first item keeps the distance of a paragraph.
                    let first =
                        !tight && !self.segs.last().is_some_and(|s| s.indent >= lists.len());
                    begin!();
                    let start = self.text.len();
                    if let Some(Some(n)) = lists.last_mut() {
                        self.push(&format!("{n}. "), DIM);
                        *n += 1;
                    } else if !matches!(events.peek(), Some(Event::TaskListMarker(_))) {
                        self.push("• ", DIM);
                    }
                    marker = self.text.len() - start;
                    tight = !first;
                }
                Event::End(TagEnd::Item) => {
                    finish!();
                }
                Event::TaskListMarker(done) => {
                    begin!();
                    let start = self.text.len();
                    if done {
                        self.push("✓ ", GOOD)
                    } else {
                        self.push("○ ", DIM)
                    }
                    marker += self.text.len() - start;
                }
                Event::Rule => {
                    finish!();
                    let at = self.text.len();
                    self.end(at, Part::Rule);
                }
                Event::SoftBreak | Event::HardBreak => {
                    if link.is_some() || table.is_some() {
                        self.push(" ", style)
                    } else if open.is_some_and(|start| self.text.len() > start) {
                        self.push("\n", BODY)
                    }
                }
                Event::Text(text) if code.is_some() => {
                    if let Some((_, buf)) = code.as_mut() {
                        buf.push_str(&text);
                    }
                }
                Event::Text(text) => {
                    begin!();
                    if link.is_some() {
                        self.push(&text, LINK)
                    } else {
                        self.prose(&text, style)
                    }
                }
                Event::Code(text) => {
                    begin!();
                    if link.is_some() {
                        self.push(&text, LINK)
                    } else {
                        self.inline_code(&text)
                    }
                }
                Event::Html(text) | Event::InlineHtml(text) => {
                    begin!();
                    self.push(&text, CODE)
                }
                Event::End(TagEnd::HtmlBlock) => {
                    finish!();
                }
                _ => {}
            }
        }
        finish!();
    }
}

pub fn is_web(url: &str) -> bool {
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|s| url.starts_with(s))
}

pub fn is_picture(path: &Path) -> bool {
    matches!(
        crate::sys::mime_of(path),
        "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
    )
}

/// Splits `src/a.rs:12:3` and `src/a.rs#L12` into the path and the first line, as `:12`.
fn split_line(target: &str) -> (&str, String) {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    if let Some((path, rest)) = target.split_once("#L") {
        let n = digits(rest);
        if n > 0 {
            return (path, format!(":{}", &rest[..n]));
        }
    }
    let (mut path, mut line) = (target, String::new());
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((head, n)) if !head.is_empty() && digits(n) > 0 && digits(n) == n.len() => {
                path = head;
                line = format!(":{n}");
            }
            _ => break,
        }
    }
    (path, line)
}

/// `src/a.rs:12` as `a.rs:12`.
fn short_name(target: &str) -> String {
    let (path, line) = split_line(target);
    let name = path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next();
    match name.filter(|n| !n.is_empty()) {
        Some(name) => format!("{name}{line}"),
        None => target.into(),
    }
}

/// A label that is itself a path becomes the file's name. Other words stay as written.
fn file_label(label: &str, target: &str) -> String {
    let name = short_name(target);
    let (bare, line) = split_line(label);
    let path_like = bare.contains(['/', '\\']) && !bare.contains(char::is_whitespace);
    if label.is_empty() || path_like || bare == split_line(&name).0 {
        if split_line(&name).1.is_empty() && !line.is_empty() {
            return format!("{name}{line}");
        }
        return name;
    }
    label.into()
}

/// The local file or folder a link points to, if it exists.
pub fn resolve(target: &str, cwd: &str) -> Option<PathBuf> {
    let path = target.strip_prefix("file://").unwrap_or(target);
    // Asking for a network path would contact its server.
    if is_web(path) || path.is_empty() || path.starts_with("//") || path.starts_with("\\\\") {
        return None;
    }
    let full = |path: &str| match path.strip_prefix("~/") {
        Some(rest) => crate::backends::home().join(rest),
        None => Path::new(cwd).join(path),
    };
    [path, split_line(path).0]
        .into_iter()
        .map(full)
        .find(|p| p.exists())
}

fn names_file(text: &str, cwd: &str) -> bool {
    let shaped = text.len() <= 260
        && text.contains(['.', '/'])
        && !text.starts_with('-')
        && !text.contains(char::is_whitespace)
        && text.contains(char::is_alphanumeric);
    shaped && resolve(text, cwd).is_some_and(|p| p.is_file() || text.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(src: &str) -> Doc {
        let mut d = Doc::new(env!("CARGO_MANIFEST_DIR"), &[]);
        d.markdown(src);
        assert_eq!(d.text.len(), d.styles.len());
        for s in &d.segs {
            assert!(d.text.is_char_boundary(s.range.start) && d.text.is_char_boundary(s.range.end));
        }
        d
    }

    #[test]
    fn markdown_becomes_parts() {
        let d =
            doc("# Té\n\nOne **two**\n\n- a\n  - b\n- c\n\n```rust\nfn é() {}\n```\n\n---\n\n> q");
        let got: Vec<_> = d
            .segs
            .iter()
            .map(|s| (&d.text[s.range.clone()], s.indent))
            .collect();
        assert_eq!(
            got,
            [
                ("Té", 0),
                ("One two", 0),
                ("• a", 1),
                ("• b", 2),
                ("• c", 1),
                ("fn é() {}", 0),
                ("", 0),
                ("q", 0)
            ]
        );
        let tight: Vec<_> = d.segs[2..5].iter().map(|s| s.tight).collect();
        assert_eq!(tight, [false, true, true]);
        assert!(matches!(&d.segs[5].part, Part::Code { title, .. } if title == "rust"));
        assert_eq!(d.segs[7].quote, 1);
    }

    #[test]
    fn tables_keep_the_format_of_their_cells() {
        let d = doc("| A | B |\n|---|---|\n| `x` | [猫](https://a.test) |\n\nafter");
        let Part::Table(rows) = &d.segs[0].part else {
            panic!("no table")
        };
        let cells: Vec<Vec<_>> = rows
            .iter()
            .map(|r| r.iter().map(|c| &d.text[c.clone()]).collect())
            .collect();
        assert_eq!(cells, [["A", "B"], ["x", "猫"]]);
        assert_eq!(d.styles.as_bytes()[rows[1][0].start], INLINE as u8);
        assert_eq!(&d.text[d.links[0].0.clone()], "猫");
        assert_eq!(&d.text[d.segs[1].range.clone()], "after");
    }

    #[test]
    fn file_links_show_only_the_name() {
        let d = doc("[src/main.rs](src/main.rs) [src/ui.rs:12](src/ui.rs:12) [the parser](src/markdown.rs) `src/theme.rs` `no/such.rs` `std::fmt` [x](a/b.py#L7)");
        let shown: Vec<_> = d.files.iter().map(|(r, _)| &d.text[r.clone()]).collect();
        assert_eq!(
            shown,
            ["main.rs", "ui.rs:12", "the parser", "theme.rs", "x"]
        );
        assert_eq!(d.links[1].1, "src/ui.rs:12");
        assert_eq!(d.files[0].1, FileKind::Rust);
        assert!(d.text.contains("no/such.rs"));
        assert_eq!(file_label("a/b.py", "a/b.py#L7"), "b.py:7");
        assert_eq!(file_label("", "/x/y z.txt"), "y z.txt");
        assert_eq!(short_name("src/"), "src");
    }

    #[test]
    fn local_pictures_are_shown_and_others_are_links() {
        let d =
            doc("See ![icon](assets/icon.png) and ![far](https://a.test/x.png) ![no](gone.png)");
        let Part::Images(paths) = &d.segs[1].part else {
            panic!("no picture")
        };
        assert!(paths[0].ends_with("icon.png"));
        assert_eq!(d.links.len(), 2);
    }

    #[test]
    fn typed_text_stays_as_written() {
        let mut d = Doc::new("", &[]);
        d.typed(
            "# not a title\n  * x `let a` see https://a.test/_b_.\n```js\nlet é\n```\nend `open",
        );
        let got: Vec<_> = d.segs.iter().map(|s| &d.text[s.range.clone()]).collect();
        assert_eq!(
            got,
            [
                "# not a title\n  * x let a see https://a.test/_b_.",
                "let é",
                "end `open"
            ]
        );
        assert_eq!(d.links[0].1, "https://a.test/_b_");
        let at = d.text.find("let a").unwrap();
        assert_eq!(d.styles.as_bytes()[at], INLINE as u8);
        // A fence that never closes is text.
        let mut d = Doc::new("", &[]);
        d.typed("```\nabc");
        assert_eq!(d.text, "```\nabc");
    }
}
