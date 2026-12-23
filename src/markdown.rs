//! Produce parallel text and style buffers. All action ranges are local UTF-8
//! byte offsets, so editing one streamed message never invalidates other links.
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
pub const SYN_KEYWORD: char = 'P';
pub const SYN_STRING: char = 'Q';
pub const SYN_COMMENT: char = 'R';
pub const SYN_NUMBER: char = 'S';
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

    /// Appends `text` with lightweight keyword/string/comment/number syntax highlighting for `lang`.
    /// Strictly preserves UTF-8 byte lengths (`self.text.len() == self.styles.len()`).
    pub fn highlight_code(&mut self, lang: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let norm = normalize_lang(lang);
        if norm == "diff" {
            let (diff_text, diff_styles) = highlight_diff(text);
            self.text.push_str(&diff_text);
            self.styles.push_str(&diff_styles);
            return;
        }

        let hash_comment = matches!(
            norm,
            "python" | "bash" | "toml" | "yaml" | "ruby" | "perl" | "makefile" | "ini"
        );
        let slash_comment = matches!(
            norm,
            "rust" | "js" | "ts" | "go" | "c" | "cpp" | "java" | "json" | "sql" | "generic"
        );
        let dash_comment = norm == "sql";
        let backtick_string = matches!(norm, "js" | "ts" | "go" | "bash" | "sql" | "generic");
        let rust_lifetimes = norm == "rust";

        let bytes = text.as_bytes();
        let n = bytes.len();
        let mut i = 0usize;

        while i < n {
            // Line comments
            if (slash_comment && bytes[i..].starts_with(b"//"))
                || (hash_comment && bytes[i] == b'#')
                || (dash_comment && bytes[i..].starts_with(b"--"))
            {
                let start = i;
                while i < n && bytes[i] != b'\n' {
                    i += 1;
                }
                self.push(&text[start..i], SYN_COMMENT);
                continue;
            }

            // Block comments /* ... */
            if slash_comment && bytes[i..].starts_with(b"/*") {
                let start = i;
                i += 2;
                while i < n {
                    if bytes[i..].starts_with(b"*/") {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                self.push(&text[start..i], SYN_COMMENT);
                continue;
            }

            // Triple-quoted strings in python/toml
            if matches!(norm, "python" | "toml")
                && (bytes[i..].starts_with(b"\"\"\"") || bytes[i..].starts_with(b"'''"))
            {
                let delim = &bytes[i..i + 3];
                let start = i;
                i += 3;
                while i < n {
                    if bytes[i] == b'\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if bytes[i..].starts_with(delim) {
                        i += 3;
                        break;
                    }
                    i += 1;
                }
                self.push(&text[start..i], SYN_STRING);
                continue;
            }

            // Double-quoted or backtick strings
            if bytes[i] == b'"' || (backtick_string && bytes[i] == b'`') {
                let quote = bytes[i];
                let start = i;
                i += 1;
                while i < n {
                    if bytes[i] == b'\\' && i + 1 < n {
                        let next_ch = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                        i += 1 + next_ch;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    if quote == b'"'
                        && bytes[i] == b'\n'
                        && !matches!(norm, "python" | "rust" | "go")
                    {
                        break;
                    }
                    i += 1;
                }
                self.push(&text[start..i], SYN_STRING);
                continue;
            }

            // Single-quoted string or char literal (guarding Rust lifetimes like `'a` / `'static`)
            if bytes[i] == b'\'' {
                if rust_lifetimes {
                    // Match `'x'`, `'\n'`, `'\x7f'`, `'\u{...}'`, `'\''` as char literal; otherwise lifetime `'ident` -> CODE.
                    let start = i;
                    let mut j = i + 1;
                    let mut is_char_lit = false;
                    if j < n {
                        if bytes[j] == b'\\' && j + 1 < n {
                            j += 1 + text[j + 1..].chars().next().map_or(1, char::len_utf8);
                            while j < n
                                && bytes[j] != b'\''
                                && bytes[j] != b'\n'
                                && (j - start) < 12
                            {
                                j += 1;
                            }
                            if j < n && bytes[j] == b'\'' {
                                j += 1;
                                is_char_lit = true;
                            }
                        } else if let Some(ch) = text[j..].chars().next() {
                            if ch != '\'' && ch != '\n' {
                                j += ch.len_utf8();
                                if j < n && bytes[j] == b'\'' {
                                    j += 1;
                                    is_char_lit = true;
                                }
                            }
                        }
                    }
                    if is_char_lit {
                        self.push(&text[start..j], SYN_STRING);
                        i = j;
                    } else {
                        self.push("'", CODE);
                        i += 1;
                    }
                    continue;
                } else {
                    let start = i;
                    i += 1;
                    while i < n {
                        if bytes[i] == b'\\' && i + 1 < n {
                            let next_ch = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                            i += 1 + next_ch;
                            continue;
                        }
                        if bytes[i] == b'\'' {
                            i += 1;
                            break;
                        }
                        if bytes[i] == b'\n' {
                            break;
                        }
                        i += 1;
                    }
                    self.push(&text[start..i], SYN_STRING);
                    continue;
                }
            }

            // Numbers at identifier boundary
            if bytes[i].is_ascii_digit() && (i == 0 || !is_ident_continue(bytes[i - 1])) {
                let start = i;
                i += 1;
                while i < n
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || (bytes[i] == b'.' && i + 1 < n && bytes[i + 1].is_ascii_digit()))
                {
                    i += 1;
                }
                self.push(&text[start..i], SYN_NUMBER);
                continue;
            }

            // Identifiers / Keywords
            if is_ident_start(bytes[i]) {
                let start = i;
                i += 1;
                while i < n && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let word = &text[start..i];
                let style = if is_keyword(norm, word) {
                    SYN_KEYWORD
                } else {
                    CODE
                };
                self.push(word, style);
                continue;
            }

            // Non-ASCII UTF-8 character or plain ASCII punctuation/whitespace
            let ch_len = if bytes[i] < 0x80 {
                1
            } else {
                text[i..].chars().next().map_or(1, char::len_utf8)
            };
            self.push(&text[i..i + ch_len], CODE);
            i += ch_len;
        }
    }
}

/// Highlights unified diff text into `(text, styles)` with matching UTF-8 byte lengths.
pub fn highlight_diff(diff: &str) -> (String, String) {
    if diff.is_empty() {
        return (String::new(), String::new());
    }
    let mut text = String::with_capacity(diff.len());
    let mut styles = String::with_capacity(diff.len());
    for line in diff.split_inclusive('\n') {
        let style = diff_line_style(line);
        text.push_str(line);
        styles.extend(std::iter::repeat_n(style, line.len()));
    }
    (text, styles)
}

fn diff_line_style(line: &str) -> char {
    if line.starts_with("@@")
        || line.starts_with("diff ")
        || line.starts_with("index ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
        || line.starts_with("new file mode")
        || line.starts_with("deleted file mode")
        || line.starts_with("rename ")
    {
        DIFF_HUNK
    } else if line.starts_with('+') {
        DIFF_ADD
    } else if line.starts_with('-') {
        DIFF_DEL
    } else {
        CODE
    }
}

fn normalize_lang(lang: &str) -> &'static str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "diff" | "patch" => "diff",
        "rs" | "rust" => "rust",
        "js" | "javascript" | "mjs" | "cjs" | "jsx" => "js",
        "ts" | "typescript" | "tsx" => "ts",
        "py" | "python" => "python",
        "go" | "golang" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "c++" => "cpp",
        "java" => "java",
        "sh" | "bash" | "zsh" | "shell" => "bash",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "sql" => "sql",
        "rb" | "ruby" => "ruby",
        "pl" | "perl" => "perl",
        "makefile" | "mk" => "makefile",
        "ini" | "conf" => "ini",
        _ => "generic",
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_keyword(lang: &str, word: &str) -> bool {
    match lang {
        "rust" => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        "js" | "ts" => matches!(
            word,
            "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "yield"
        ),
        "python" => matches!(
            word,
            "False"
                | "None"
                | "True"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        "go" => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        "c" | "cpp" | "java" => matches!(
            word,
            "auto"
                | "bool"
                | "break"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "final"
                | "finally"
                | "float"
                | "for"
                | "goto"
                | "if"
                | "import"
                | "int"
                | "interface"
                | "long"
                | "namespace"
                | "new"
                | "null"
                | "nullptr"
                | "override"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "short"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typedef"
                | "typename"
                | "union"
                | "unsigned"
                | "using"
                | "virtual"
                | "void"
                | "volatile"
                | "while"
        ),
        "bash" => matches!(
            word,
            "case"
                | "do"
                | "done"
                | "elif"
                | "else"
                | "esac"
                | "exit"
                | "export"
                | "false"
                | "fi"
                | "for"
                | "function"
                | "if"
                | "in"
                | "local"
                | "readonly"
                | "return"
                | "then"
                | "true"
                | "unset"
                | "until"
                | "while"
        ),
        "json" | "toml" | "yaml" => matches!(word, "true" | "false" | "null"),
        "sql" => matches!(
            word.to_ascii_uppercase().as_str(),
            "ALL"
                | "ALTER"
                | "AND"
                | "AS"
                | "ASC"
                | "BY"
                | "CREATE"
                | "DELETE"
                | "DESC"
                | "DISTINCT"
                | "DROP"
                | "FALSE"
                | "FOREIGN"
                | "FROM"
                | "GROUP"
                | "HAVING"
                | "INDEX"
                | "INNER"
                | "INSERT"
                | "INTO"
                | "JOIN"
                | "KEY"
                | "LEFT"
                | "LIMIT"
                | "NOT"
                | "NULL"
                | "OFFSET"
                | "ON"
                | "OR"
                | "ORDER"
                | "PRIMARY"
                | "REFERENCES"
                | "RIGHT"
                | "SELECT"
                | "SET"
                | "TABLE"
                | "TRUE"
                | "UNION"
                | "UPDATE"
                | "VALUES"
                | "WHERE"
        ),
        _ => matches!(
            word,
            "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "const"
                | "continue"
                | "def"
                | "else"
                | "enum"
                | "export"
                | "false"
                | "fn"
                | "for"
                | "func"
                | "function"
                | "if"
                | "impl"
                | "import"
                | "in"
                | "let"
                | "match"
                | "mut"
                | "nil"
                | "null"
                | "pub"
                | "return"
                | "struct"
                | "switch"
                | "trait"
                | "true"
                | "type"
                | "use"
                | "var"
                | "while"
        ),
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
        assert!(r.text.contains("☑  done\n☐  pending"));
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

        // Diff highlighting
        let diff = "--- a/src/m.rs\n+++ b/src/m.rs\n@@ -1,2 +1,2 @@\n-old café\n+new 🚀\n ctx\n";
        let (dtext, dstyles) = highlight_diff(diff);
        assert_eq!(dtext, diff);
        assert_eq!(dtext.len(), dstyles.len());
        let h_start = dtext.find("@@ -1,2").unwrap();
        assert_eq!(dstyles.as_bytes()[h_start] as char, DIFF_HUNK);
        let del_start = dtext.find("-old café").unwrap();
        assert!(dstyles[del_start..del_start + "-old café".len()]
            .chars()
            .all(|c| c == DIFF_DEL));
        let add_start = dtext.find("+new 🚀").unwrap();
        assert!(dstyles[add_start..add_start + "+new 🚀".len()]
            .chars()
            .all(|c| c == DIFF_ADD));
        let ctx_start = dtext.find(" ctx").unwrap();
        assert!(dstyles[ctx_start..ctx_start + " ctx".len()]
            .chars()
            .all(|c| c == CODE));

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
