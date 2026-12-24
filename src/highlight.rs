//! Syntax highlighting for code, JSON and diffs. Every function returns a style
//! string with one ASCII style character per byte of the text, ready to sit next
//! to it in an FLTK style buffer. Scanning is linear and only ever matches bytes,
//! so no input can split a UTF-8 character or panic.
use crate::markdown::{CODE, DIFF_ADD, DIFF_DEL, DIFF_HUNK};
use serde_json::Value;

/// Theme roles, in the order each bank lists them.
pub const ROLES: [&str; 13] = [
    "keyword",
    "string",
    "comment",
    "number",
    "function",
    "type",
    "property",
    "attribute",
    "punctuation",
    "plain",
    "bracket1",
    "bracket2",
    "bracket3",
];
pub const KEYWORD: u8 = 0;
pub const STRING: u8 = 1;
pub const COMMENT: u8 = 2;
pub const NUMBER: u8 = 3;
pub const FUNCTION: u8 = 4;
pub const TYPE: u8 = 5;
pub const PROPERTY: u8 = 6;
pub const ATTRIBUTE: u8 = 7;
pub const PUNCT: u8 = 8;
pub const PLAIN: u8 = 9;
/// The first of the colors that nested brackets take in turn.
const BRACKET: u8 = 10;
const BRACKETS: usize = ROLES.len() - BRACKET as usize;

/// First style character of each bank: plain background, added and removed lines.
pub const NORMAL: u8 = b'W';
pub const ADDED: u8 = NORMAL + ROLES.len() as u8;
pub const REMOVED: u8 = ADDED + ROLES.len() as u8;

/// Larger texts are shown without colour.
const MAX_HIGHLIGHT: usize = 200 * 1024;
/// Larger texts are not tried as JSON.
const MAX_JSON: usize = 256 * 1024;

/// The style character of a role on the plain background.
#[cfg(test)]
pub const fn style(role: u8) -> char {
    (NORMAL + role) as char
}

/// Styles for `text` in the language named `lang` (a fence label or a name from
/// [`lang_for_path`]). Without a known language only JSON and diffs are coloured.
pub fn code(lang: &str, text: &str) -> String {
    if text.len() > MAX_HIGHLIGHT {
        return plain(text);
    }
    let lang = normalize(lang);
    match lang {
        "diff" => diff(text),
        "" if looks_like_json(text) => code("json", text),
        "" if looks_like_diff(text) => diff(text),
        "" => plain(text),
        _ => {
            let mut out = vec![NORMAL + PLAIN; text.len()];
            scan(lang, text.as_bytes(), &mut out);
            ascii(out)
        }
    }
}

/// Styles for a unified diff, taking the language of each file from its headers.
pub fn diff(text: &str) -> String {
    diff_styles(text, "", true)
}

/// Styles for bare `-`/`+` lines of one language, without file headers.
pub fn diff_lang(lang: &str, text: &str) -> String {
    diff_styles(text, normalize(lang), false)
}

/// Styles for output of unknown kind, such as a file read or a command's result.
pub fn auto(text: &str, path: Option<&str>) -> String {
    if text.len() > MAX_HIGHLIGHT {
        return plain(text);
    }
    if looks_like_diff(text) {
        return diff(text);
    }
    // Long JSON loses its middle before it gets here, so it no longer parses.
    if looks_like_json(text) || (starts_like_json(text) && text.contains("\n… output shortened"))
    {
        return code("json", text);
    }
    match path.map(lang_for_path) {
        Some("") | None => plain(text),
        Some(lang) if number_prefix(text.as_bytes()) > 0 => numbered(lang, text),
        Some(lang) => code(lang, text),
    }
}

fn is_shell(tool: &str) -> Option<&'static str> {
    let name = tool.to_ascii_lowercase();
    if name.contains("powershell") {
        return Some("powershell");
    }
    ["bash", "shell", "run_command", "exec", "terminal"]
        .iter()
        .any(|s| name.contains(s))
        .then_some("bash")
}

/// The language of the shell a tool call with a command runs it in.
pub fn shell_lang(tool: &str, input: &Value) -> Option<&'static str> {
    // Other agents title a call with the command itself.
    let pathless = input.get("path").is_none() && input.get("file_path").is_none();
    is_shell(tool).or_else(|| pathless.then_some("bash"))
}

/// Styles for `shown`, the text of a tool call's input as a permission dialog
/// displays it: usually pretty JSON, which may have been cut short.
pub fn tool_input(tool: &str, input: &Value, shown: &str) -> String {
    let structured = input.is_object() || input.is_array();
    if structured && starts_like_json(shown) {
        return code("json", shown);
    }
    let shell = if input.is_string() {
        is_shell(tool)
    } else {
        input.get("command").and_then(|_| shell_lang(tool, input))
    };
    if let Some(lang) = shell {
        return code(lang, shown);
    }
    let path = ["file_path", "path", "absolute_path", "notebook_path"]
        .iter()
        .find_map(|k| input[*k].as_str());
    auto(shown, path)
}

fn starts_like_json(text: &str) -> bool {
    text.trim_start().starts_with(['{', '['])
}

/// Whether the text is a JSON object or array.
pub fn looks_like_json(text: &str) -> bool {
    text.len() <= MAX_JSON
        && starts_like_json(text)
        && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

fn looks_like_diff(text: &str) -> bool {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    first.starts_with("diff --git ")
        || first.starts_with("@@ -")
        || (first.starts_with("--- ") && lines.next().is_some_and(|l| l.starts_with("+++ ")))
}

/// The language of a file, or `""` when it is not known.
pub fn lang_for_path(path: &str) -> &'static str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name {
        "Dockerfile" | "Containerfile" => return "dockerfile",
        "Makefile" | "makefile" | "GNUmakefile" => return "makefile",
        "Cargo.lock" => return "toml",
        ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" => return "bash",
        ".gitconfig" | ".editorconfig" => return "ini",
        ".env" => return "ini",
        _ => {}
    }
    match name.rsplit_once('.') {
        Some((_, ext)) => normalize(ext),
        None => "",
    }
}

fn normalize(lang: &str) -> &'static str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "diff" | "patch" => "diff",
        "rs" | "rust" => "rust",
        "js" | "javascript" | "mjs" | "cjs" | "jsx" => "js",
        "ts" | "typescript" | "tsx" | "mts" | "cts" => "ts",
        "py" | "python" | "pyi" => "python",
        "go" | "golang" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => "cpp",
        "java" => "java",
        "cs" | "csharp" | "c#" => "csharp",
        "swift" => "swift",
        "kt" | "kts" | "kotlin" => "kotlin",
        "php" => "php",
        "rb" | "ruby" => "ruby",
        "pl" | "pm" | "perl" => "perl",
        "lua" => "lua",
        "sh" | "bash" | "zsh" | "shell" | "fish" => "bash",
        "ps1" | "psm1" | "powershell" | "pwsh" => "powershell",
        "sql" => "sql",
        "json" | "jsonc" | "json5" | "jsonl" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "ini" | "conf" | "cfg" | "properties" | "env" | "desktop" | "service" | "theme" => "ini",
        "makefile" | "make" | "mk" => "makefile",
        "dockerfile" | "docker" => "dockerfile",
        "html" | "htm" | "xml" | "svg" | "xhtml" | "vue" | "svelte" | "plist" => "html",
        "css" => "css",
        "scss" | "sass" | "less" => "scss",
        "md" | "markdown" | "mdx" => "markdown",
        _ => "",
    }
}

/// Uncoloured code.
fn plain(text: &str) -> String {
    std::iter::repeat_n(CODE, text.len()).collect()
}

fn ascii(styles: Vec<u8>) -> String {
    // Every style byte is ASCII.
    String::from_utf8(styles).unwrap_or_default()
}

fn paint(out: &mut [u8], from: usize, to: usize, role: u8) {
    let to = to.min(out.len());
    if from < to {
        out[from..to].fill(NORMAL + role);
    }
}

fn scan(lang: &str, b: &[u8], out: &mut [u8]) {
    tokens(lang, b, out);
    if lang != "markdown" {
        brackets(b, out);
    }
}

/// Colors matching brackets alike and nested ones differently. Brackets in strings, comments and
/// the like are not marked as punctuation, and one that closes nothing stays as it is.
fn brackets(b: &[u8], out: &mut [u8]) {
    let mut open: Vec<usize> = Vec::new();
    // How many of each kind are open.
    let mut counts = [0usize; 3];
    for (&c, o) in b.iter().zip(out) {
        if *o != NORMAL + PUNCT {
            continue;
        }
        if let Some(kind) = b"([{".iter().position(|&x| x == c) {
            *o = NORMAL + BRACKET + (open.len() % BRACKETS) as u8;
            open.push(kind);
            counts[kind] += 1;
        } else if let Some(kind) = b")]}".iter().position(|&x| x == c) {
            if counts[kind] == 0 {
                continue;
            }
            // Brackets left open inside this pair end with it.
            while let Some(top) = open.pop() {
                counts[top] -= 1;
                if top == kind {
                    break;
                }
            }
            *o = NORMAL + BRACKET + (open.len() % BRACKETS) as u8;
        }
    }
}

fn tokens(lang: &str, b: &[u8], out: &mut [u8]) {
    match lang {
        "html" => html(b, out),
        "yaml" => yaml(b, out),
        "markdown" => markdown(b, out),
        "css" | "scss" => css(lang == "scss", b, out),
        _ => general(lang, b, out),
    }
}

/// Bytes of a non-ASCII character count as letters, so words end between characters.
fn ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn ident(c: u8) -> bool {
    ident_start(c) || c.is_ascii_digit()
}

fn run(b: &[u8], mut i: usize, f: impl Fn(u8) -> bool) -> usize {
    while i < b.len() && f(b[i]) {
        i += 1;
    }
    i
}

fn line_end(b: &[u8], i: usize) -> usize {
    run(b, i, |c| c != b'\n')
}

fn blanks(b: &[u8], i: usize) -> usize {
    run(b, i, |c| c == b' ' || c == b'\t')
}

fn at(b: &[u8], i: usize, pat: &[u8]) -> bool {
    b.get(i..).is_some_and(|rest| rest.starts_with(pat))
}

/// The end of the text up to and including `close`, or the end of the input.
fn through(b: &[u8], mut i: usize, close: &[u8]) -> usize {
    while i < b.len() {
        if at(b, i, close) {
            return i + close.len();
        }
        i += 1;
    }
    b.len()
}

/// The end of a string whose opening quote is just before `i`.
fn quoted(b: &[u8], mut i: usize, close: &[u8], escapes: bool, multiline: bool) -> usize {
    while i < b.len() {
        if escapes && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if at(b, i, close) {
            return i + close.len();
        }
        if !multiline && b[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    b.len()
}

fn number(b: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < b.len() {
        let c = b[i];
        let fraction = c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit);
        let sign = matches!(c, b'+' | b'-')
            && matches!(b[i - 1], b'e' | b'E')
            && b.get(i + 1).is_some_and(u8::is_ascii_digit);
        if !(c.is_ascii_alphanumeric() || c == b'_' || fraction || sign) {
            break;
        }
        i += 1;
    }
    i
}

fn keywords(lang: &str) -> &'static str {
    match lang {
        "rust" => "as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait type union unsafe use where while yield",
        "js" | "ts" => "abstract any as asserts async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in infer instanceof interface is keyof let namespace new of private protected public readonly return satisfies set static super switch this throw try type typeof var void while with yield",
        "python" => "and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield",
        "go" => "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var",
        "c" | "cpp" => "alignas alignof asm auto break case catch class concept const constexpr continue decltype default delete do else enum explicit export extern final for friend goto if inline mutable namespace new noexcept operator override private protected public register requires return sizeof static struct switch template this throw try typedef typename union unsigned signed using virtual volatile while",
        "java" => "abstract assert break case catch class const continue default do else enum extends final finally for goto if implements import instanceof interface native new package permits private protected public record return sealed static strictfp super switch synchronized this throw throws transient try var volatile while yield",
        "csharp" => "abstract as async await base break case catch checked class const continue default delegate do else enum event explicit extern finally fixed for foreach get goto if implicit in init interface internal is lock namespace new operator out override params private protected public readonly record ref return sealed set sizeof stackalloc static struct switch this throw try typeof unchecked unsafe using var virtual volatile when where while yield",
        "swift" => "actor any as associatedtype async await break case catch class continue default defer deinit do else enum extension fallthrough fileprivate final for func guard if import in init inout internal is lazy let mutating open operator override private protocol public repeat rethrows return self Self some static struct subscript super switch throw throws try typealias unowned var weak where while",
        "kotlin" => "abstract actual annotation as break by catch class companion const constructor continue crossinline data do else enum expect external final finally for fun if import in infix init inline inner interface internal is lateinit noinline object open operator out override package private protected public reified return sealed super suspend tailrec this throw try typealias val var vararg when where while",
        "php" => "abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enddeclare endfor endforeach endif endswitch endwhile enum extends final finally fn for foreach function global goto if implements include include_once instanceof insteadof interface isset list match namespace new or print private protected public readonly require require_once return static switch throw trait try unset use var while xor yield",
        "ruby" => "alias and begin break case class def defined do else elsif end ensure extend for if in include module next not or prepend private protected public raise redo require require_relative rescue retry return self super then undef unless until when while yield attr_accessor attr_reader attr_writer",
        "perl" => "bless do else elsif for foreach if last local my next our package print return sub unless until use require while",
        "lua" => "and break do else elseif end for function goto if in local not or repeat return then until while",
        "bash" | "dockerfile" => "break case continue coproc declare do done elif else esac exit export fi for function if in local readonly return select set shift source then trap unset until while",
        "powershell" => "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function if in param process return switch throw trap try until using while",
        "sql" => "add all alter and as asc begin between by cascade case check column commit constraint create cross database declare default delete desc distinct drop else end except exists explain foreign from full function grant group having if ilike in index inner insert intersect into is join key left like limit not offset on or order outer over partition primary procedure references returning revoke right rollback schema select set table then transaction trigger truncate union unique update using values view when where window with",
        "makefile" => "define else endef endif export ifdef ifeq ifndef ifneq include override unexport vpath",
        _ => "",
    }
}

const CONSTANTS: &str = "true false null None True False nil undefined NULL nullptr NaN Infinity";
const PRIMITIVES: &str = "u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize f32 f64 str bool char int long short float double void byte uint string number boolean symbol bigint never unknown object int8 int16 int32 int64 uint8 uint16 uint32 uint64 float32 float64 rune error size_t ssize_t";
const DOCKER: &str = "FROM RUN CMD LABEL EXPOSE ENV ADD COPY ENTRYPOINT VOLUME USER WORKDIR ARG ONBUILD STOPSIGNAL HEALTHCHECK SHELL MAINTAINER AS";

fn listed(list: &str, word: &[u8]) -> bool {
    list.split(' ').any(|k| k.as_bytes() == word)
}

fn listed_any_case(list: &str, word: &[u8]) -> bool {
    list.split(' ')
        .any(|k| k.as_bytes().eq_ignore_ascii_case(word))
}

/// Whether a word is written like `MAX_SIZE`. A single letter is a type parameter.
fn constant(word: &[u8]) -> bool {
    word.len() > 1 && !word.iter().any(u8::is_ascii_lowercase)
}

/// The scanner for languages built from comments, strings, words and punctuation.
fn general(lang: &str, b: &[u8], out: &mut [u8]) {
    let shell = matches!(lang, "bash" | "dockerfile");
    let power = lang == "powershell";
    let hash = shell
        || power
        || matches!(
            lang,
            "python" | "toml" | "ruby" | "perl" | "makefile" | "ini" | "php"
        );
    let slash = matches!(
        lang,
        "rust"
            | "js"
            | "ts"
            | "go"
            | "c"
            | "cpp"
            | "java"
            | "csharp"
            | "swift"
            | "kotlin"
            | "php"
            | "json"
    );
    let block = slash || lang == "sql";
    let config = matches!(lang, "toml" | "ini");
    let script = matches!(lang, "js" | "ts");
    let dollar = shell || power || matches!(lang, "php" | "perl" | "makefile");
    let words = keywords(lang);

    let n = b.len();
    let mut i = 0;
    // Only blanks since the last newline.
    let mut fresh = true;
    // The next shell word names a command.
    let mut command = shell;
    // The last byte that was neither blank nor part of a comment.
    let mut last = 0u8;
    let mut heredocs: Vec<(&[u8], bool)> = Vec::new();

    while i < n {
        let c = b[i];
        let start = i;
        if c == b'\n' {
            i += 1;
            fresh = true;
            if shell && last != b'\\' {
                command = true;
            }
            for (word, tabs) in heredocs.drain(..) {
                let body = i;
                while i < n {
                    let end = line_end(b, i);
                    let mut line = &b[i..end];
                    while tabs && line.first() == Some(&b'\t') {
                        line = &line[1..];
                    }
                    i = (end + 1).min(n);
                    if line == word {
                        break;
                    }
                }
                paint(out, body, i, STRING);
            }
            continue;
        }
        if c == b' ' || c == b'\t' || c == b'\r' {
            i += 1;
            continue;
        }
        let first = std::mem::replace(&mut fresh, false);
        let spaced = i == 0 || b[i - 1].is_ascii_whitespace();

        // Comments.
        let comment = if slash && at(b, i, b"//") {
            Some(line_end(b, i))
        } else if block && at(b, i, b"/*") {
            let mut depth = 1;
            let mut j = i + 2;
            while j < n && depth > 0 {
                if at(b, j, b"*/") {
                    depth -= 1;
                    j += 2;
                } else if lang == "rust" && at(b, j, b"/*") {
                    depth += 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            Some(j.min(n))
        } else if power && at(b, i, b"<#") {
            Some(through(b, i + 2, b"#>"))
        } else if lang == "lua" && at(b, i, b"--[[") {
            Some(through(b, i + 4, b"]]"))
        } else if (matches!(lang, "sql" | "lua") && at(b, i, b"--"))
            || (config && c == b';' && first)
            || (hash
                && c == b'#'
                && (!shell || spaced || matches!(last, b';' | b'(' | b'|' | b'&')))
                && !(lang == "php" && at(b, i, b"#["))
        {
            Some(line_end(b, i))
        } else {
            None
        };
        if let Some(end) = comment {
            paint(out, i, end, COMMENT);
            i = end;
            continue;
        }

        let was_command = std::mem::replace(&mut command, false);
        last = c;

        // Attributes, decorators, preprocessor lines and section headings.
        if lang == "rust" && c == b'#' && (at(b, i, b"#[") || at(b, i, b"#![")) {
            let mut depth = 0usize;
            while i < n {
                match b[i] {
                    b'[' => depth += 1,
                    b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    b'"' => {
                        i = quoted(b, i + 1, b"\"", true, true);
                        continue;
                    }
                    _ => {}
                }
                i += 1;
            }
            paint(out, start, i, ATTRIBUTE);
            continue;
        }
        if c == b'@'
            && matches!(lang, "python" | "js" | "ts" | "java" | "kotlin" | "swift")
            && b.get(i + 1).copied().is_some_and(ident_start)
        {
            i = run(b, i + 1, |c| ident(c) || c == b'.');
            paint(out, start, i, ATTRIBUTE);
            continue;
        }
        if c == b'#' && first && matches!(lang, "c" | "cpp" | "csharp" | "swift") {
            i = run(b, blanks(b, i + 1), ident);
            paint(out, start, i, ATTRIBUTE);
            if b[start..i].ends_with(b"include") {
                let open = blanks(b, i);
                if b.get(open) == Some(&b'<') {
                    i = quoted(b, open + 1, b">", false, false);
                    paint(out, open, i, STRING);
                }
            }
            continue;
        }
        if config && c == b'[' && first {
            let end = line_end(b, i);
            let line = b[i..end].trim_ascii_end();
            if line.ends_with(b"]") && !line.contains(&b',') {
                paint(out, i, end, TYPE);
                i = end;
                continue;
            }
        }

        // Strings.
        if shell && c == b'\\' {
            i += 2;
            last = if b.get(start + 1) == Some(&b'\n') {
                fresh = true;
                b'\\'
            } else {
                c
            };
            paint(out, start, i.min(n), PUNCT);
            continue;
        }
        if shell && at(b, i, b"<<") && !at(b, i, b"<<<") {
            let tabs = b.get(i + 2) == Some(&b'-');
            let mut j = blanks(b, i + 2 + usize::from(tabs));
            let quote = b.get(j).copied().filter(|&q| q == b'\'' || q == b'"');
            j += usize::from(quote.is_some() || b.get(j) == Some(&b'\\'));
            let end = run(b, j, ident);
            if end > j && !b[j].is_ascii_digit() {
                heredocs.push((&b[j..end], tabs));
                paint(out, i, j, PUNCT);
                i = end + usize::from(quote.is_some() && b.get(end).copied() == quote);
                paint(out, j, i, STRING);
                continue;
            }
        }
        if lang == "lua" && at(b, i, b"[[") {
            i = through(b, i + 2, b"]]");
            paint(out, start, i, STRING);
            continue;
        }
        if lang == "rust" && matches!(c, b'r' | b'b' | b'c') {
            let mut j = i + usize::from(c != b'r');
            if b.get(j) == Some(&b'r') {
                j += 1;
                let hashes = run(b, j, |c| c == b'#') - j;
                if b.get(j + hashes) == Some(&b'"') && hashes < 16 {
                    let mut close = [b'#'; 16];
                    close[0] = b'"';
                    i = quoted(b, j + hashes + 1, &close[..=hashes], false, true);
                    paint(out, start, i, STRING);
                    continue;
                }
            }
        }
        if matches!(lang, "python" | "toml") && (at(b, i, b"\"\"\"") || at(b, i, b"'''")) {
            i = quoted(b, i + 3, &b[i..i + 3], true, true);
            paint(out, start, i, STRING);
            continue;
        }
        if c == b'\'' && lang == "rust" {
            // A character literal, or else a lifetime or label.
            let end = run(b, i + 1, ident);
            let literal = if b.get(i + 1) == Some(&b'\\') {
                Some(quoted(b, i + 1, b"'", true, false))
            } else {
                let width = match b.get(i + 1) {
                    Some(&x) if x >= 0xf0 => 4,
                    Some(&x) if x >= 0xe0 => 3,
                    Some(&x) if x >= 0xc0 => 2,
                    _ => 1,
                };
                (b.get(i + 1 + width) == Some(&b'\'')).then_some(i + 2 + width)
            };
            if let Some(end) = literal {
                paint(out, i, end, STRING);
                i = end;
            } else {
                paint(out, i, end, ATTRIBUTE);
                i = end;
            }
            continue;
        }
        if matches!(c, b'"' | b'\'')
            || (c == b'`' && matches!(lang, "js" | "ts" | "go" | "bash" | "sql" | "ruby" | "perl"))
        {
            let multiline =
                shell || c == b'`' || matches!(lang, "rust" | "php" | "ruby" | "perl" | "sql");
            let escapes = !(c == b'\'' && (shell || power || lang == "sql")
                || c == b'`' && lang == "go"
                || power);
            i = quoted(b, i + 1, &b[i..i + 1], escapes, multiline);
            let key = match lang {
                "json" => b.get(run(b, i, |c| c.is_ascii_whitespace())) == Some(&b':'),
                "toml" | "ini" => b.get(blanks(b, i)) == Some(&b'='),
                _ => false,
            };
            paint(out, start, i, if key { PROPERTY } else { STRING });
            // Variables still show inside an expanding shell string.
            if shell && c == b'"' {
                let mut j = start + 1;
                while j < i {
                    if b[j] == b'\\' {
                        j += 2;
                    } else if b[j] == b'$' {
                        let end = variable(b, j);
                        paint(out, j, end.min(i), PROPERTY);
                        j = end.max(j + 1);
                    } else {
                        j += 1;
                    }
                }
            }
            continue;
        }
        if script && c == b'/' && (last_allows_regex(b, i)) {
            let mut j = i + 1;
            let mut class = false;
            while j < n && b[j] != b'\n' && (class || b[j] != b'/') {
                match b[j] {
                    b'\\' => j += 1,
                    b'[' => class = true,
                    b']' => class = false,
                    _ => {}
                }
                j += 1;
            }
            if b.get(j) == Some(&b'/') {
                i = run(b, j + 1, ident);
                paint(out, start, i, STRING);
                continue;
            }
        }

        // Variables, flags and numbers.
        if dollar && c == b'$' {
            i = variable(b, i);
            paint(out, start, i, PROPERTY);
            continue;
        }
        if (shell || power) && c == b'-' && spaced {
            let end = run(b, i, |c| c == b'-');
            if b.get(end).copied().is_some_and(ident_start) {
                i = run(b, end, |c| ident(c) || c == b'-');
                paint(out, start, i, PROPERTY);
                continue;
            }
        }
        if c.is_ascii_digit()
            || (lang == "json" && c == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            i = number(b, i);
            paint(out, start, i, NUMBER);
            command = shell && was_command;
            continue;
        }

        // Unquoted arguments of a command, and commands given by their path.
        let path = matches!(c, b'/' | b'.' | b'~');
        if lang == "bash"
            && (path
                || (!was_command && (ident_start(c) || matches!(c, b'*' | b'?' | b'%' | b'+'))))
        {
            let end = run(b, i, |c| {
                !c.is_ascii_whitespace() && !b"|;&()<>[]{}$\"'`\\!".contains(&c)
            });
            let word = &b[i..end];
            if !listed(words, word) && !listed(CONSTANTS, word) {
                paint(out, i, end, if was_command { FUNCTION } else { STRING });
                i = end;
                continue;
            }
        }

        // Words.
        if ident_start(c) {
            i = run(b, i, |c| {
                ident(c)
                    || (c == b'-' && (shell || power || config))
                    || (c == b'.' && config)
                    || (c == b'$' && script)
            });
            let word = &b[start..i];
            let next = b.get(i).copied();
            if config && b.get(blanks(b, i)) == Some(&b'=') {
                paint(out, start, i, PROPERTY);
                continue;
            }
            if lang == "makefile" && first {
                let j = blanks(
                    b,
                    run(b, i, |c| ident(c) || matches!(c, b'.' | b'-' | b'/')),
                );
                match b.get(j) {
                    Some(b':') if b.get(j + 1) != Some(&b'=') => {
                        paint(out, start, j, FUNCTION);
                        i = j;
                        continue;
                    }
                    Some(b'=' | b':' | b'?' | b'+') => {
                        paint(out, start, i, PROPERTY);
                        continue;
                    }
                    _ => {}
                }
            }
            let docker = lang == "dockerfile" && first && listed(DOCKER, word);
            let keyword = docker
                || if matches!(lang, "sql" | "powershell") {
                    listed_any_case(words, word)
                } else {
                    listed(words, word)
                };
            let role = if keyword {
                // A command may follow `then`, `do` and the like.
                command = shell && (docker || listed("do then else elif if while until", word));
                KEYWORD
            } else if listed(CONSTANTS, word)
                || (lang == "sql" && listed_any_case("true false null", word))
            {
                NUMBER
            } else if shell {
                match next {
                    Some(b'=') if was_command => {
                        command = true;
                        PROPERTY
                    }
                    _ if was_command => {
                        // Wrappers leave the command still to come.
                        command = listed("sudo env time nohup exec xargs", word);
                        FUNCTION
                    }
                    _ => PLAIN,
                }
            } else if lang == "rust" && next == Some(b'!') && b.get(i + 1) != Some(&b'=') {
                i += 1;
                FUNCTION
            } else if lang == "rust" && next == Some(b'(') && c.is_ascii_uppercase() {
                // A tuple struct or an enum variant.
                TYPE
            } else if next == Some(b'(') || (power && word.contains(&b'-')) {
                FUNCTION
            } else if matches!(lang, "json" | "toml" | "ini" | "sql" | "makefile") {
                PLAIN
            } else if listed(PRIMITIVES, word) || (c.is_ascii_uppercase() && !constant(word)) {
                TYPE
            } else {
                PLAIN
            };
            paint(out, start, i, role);
            continue;
        }

        if c.is_ascii_punctuation() {
            paint(out, i, i + 1, PUNCT);
            if shell && matches!(c, b'|' | b';' | b'&' | b'(' | b'{' | b')' | b'!') {
                command = true;
            }
        }
        i += 1;
    }
}

/// Whether a `/` here can only start a regular expression.
fn last_allows_regex(b: &[u8], i: usize) -> bool {
    // Looking back over blanks only is bounded by the run of blanks before one byte.
    let before = b[..i].trim_ascii_end();
    before.last().is_none_or(|c| b"(,=:[!&|?{};".contains(c)) || before.ends_with(b"return")
}

/// The end of the variable or substitution that starts with `$` at `i`.
fn variable(b: &[u8], i: usize) -> usize {
    match b.get(i + 1) {
        Some(b'{') => quoted(b, i + 2, b"}", false, false),
        Some(&c) if ident_start(c) || c.is_ascii_digit() => run(b, i + 1, ident),
        Some(b'?' | b'@' | b'#' | b'*' | b'!' | b'$') => i + 2,
        _ => i + 1,
    }
}

fn yaml(b: &[u8], out: &mut [u8]) {
    let n = b.len();
    let mut i = 0;
    // The indentation a block scalar's lines must exceed.
    let mut block: Option<usize> = None;
    while i < n {
        let end = line_end(b, i);
        let line = &b[..end];
        let mut p = blanks(line, i);
        let indent = p - i;
        i = end + 1;
        if p == end {
            continue;
        }
        if let Some(outer) = block {
            if indent > outer {
                paint(out, p, end, STRING);
                continue;
            }
            block = None;
        }
        if line[p] == b'#' {
            paint(out, p, end, COMMENT);
            continue;
        }
        if at(line, p, b"---") || at(line, p, b"...") {
            paint(out, p, p + 3, PUNCT);
            p += 3;
        }
        while p < end && line[p] == b'-' && line.get(p + 1).is_none_or(|&c| c == b' ') {
            paint(out, p, p + 1, PUNCT);
            p = blanks(line, p + 1);
        }
        // A key is followed by a colon and a blank or the end of the line.
        let mut j = p;
        if matches!(line.get(p), Some(b'"' | b'\'')) {
            j = quoted(line, p + 1, &line[p..p + 1], line[p] == b'"', false);
        }
        while j < end
            && !(line[j] == b':' && line.get(j + 1).is_none_or(|c| c.is_ascii_whitespace()))
        {
            j += 1;
        }
        if j < end && !matches!(line.get(p), Some(b'{' | b'[' | b'#')) {
            paint(out, p, j, PROPERTY);
            paint(out, j, j + 1, PUNCT);
            p = blanks(line, j + 1);
        }
        while p < end {
            let c = line[p];
            let start = p;
            if c == b' ' || c == b'\t' || c == b'\r' {
                p += 1;
            } else if c == b'#' && line[p - 1].is_ascii_whitespace() {
                paint(out, p, end, COMMENT);
                p = end;
            } else if c == b'"' || c == b'\'' {
                p = quoted(line, p + 1, &line[p..p + 1], c == b'"', false);
                paint(out, start, p, STRING);
            } else if matches!(c, b'|' | b'>')
                && b[p + 1..end].iter().all(|c| b"+- \r0123456789".contains(c))
            {
                paint(out, p, end, PUNCT);
                block = Some(indent);
                p = end;
            } else if matches!(c, b'[' | b']' | b'{' | b'}' | b',') {
                paint(out, p, p + 1, PUNCT);
                p += 1;
            } else if matches!(c, b'&' | b'*' | b'!') {
                p = run(line, p, |c| !c.is_ascii_whitespace());
                paint(out, start, p, ATTRIBUTE);
            } else {
                p = run(line, p + 1, |c| {
                    !c.is_ascii_whitespace() && !matches!(c, b',' | b']' | b'}')
                });
                let word = &line[start..p];
                if c.is_ascii_digit()
                    || (c == b'-' && word.len() > 1)
                    || listed_any_case("true false null yes no on off ~", word)
                {
                    paint(out, start, p, NUMBER);
                }
            }
        }
    }
}

fn markdown(b: &[u8], out: &mut [u8]) {
    let n = b.len();
    let mut i = 0;
    let mut fenced = false;
    while i < n {
        let end = line_end(b, i);
        let line = &b[..end];
        let mut p = blanks(line, i);
        i = end + 1;
        if at(line, p, b"```") || at(line, p, b"~~~") {
            fenced = !fenced;
            paint(out, p, end, PUNCT);
            continue;
        }
        if fenced {
            paint(out, p, end, STRING);
            continue;
        }
        if line.get(p) == Some(&b'#') {
            paint(out, p, end, KEYWORD);
            continue;
        }
        if line.get(p) == Some(&b'>') {
            paint(out, p, end, COMMENT);
            continue;
        }
        if at(line, p, b"- ") || at(line, p, b"* ") || at(line, p, b"+ ") {
            paint(out, p, p + 1, PUNCT);
            p += 2;
        }
        while p < end {
            match line[p] {
                b'`' => {
                    let close = quoted(line, p + 1, b"`", false, false);
                    paint(out, p, close, STRING);
                    p = close;
                }
                b'[' | b']' | b'*' | b'|' => {
                    paint(out, p, p + 1, PUNCT);
                    p += 1;
                }
                b'(' if p > 0 && line[p - 1] == b']' => {
                    let close = quoted(line, p + 1, b")", false, false);
                    paint(out, p, close, PROPERTY);
                    p = close;
                }
                _ => p += 1,
            }
        }
    }
}

fn css(scss: bool, b: &[u8], out: &mut [u8]) {
    let n = b.len();
    let mut i = 0;
    let mut depth = 0usize;
    let mut value = false;
    // The last byte that was neither blank nor part of a comment.
    let mut last = b'{';
    let word = |c: u8| ident(c) || c == b'-';
    while i < n {
        let c = b[i];
        let start = i;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if at(b, i, b"/*") {
            i = through(b, i + 2, b"*/");
            paint(out, start, i, COMMENT);
            continue;
        }
        if scss && at(b, i, b"//") {
            i = line_end(b, i);
            paint(out, start, i, COMMENT);
            continue;
        }
        if c == b'"' || c == b'\'' {
            i = quoted(b, i + 1, &b[i..i + 1], true, false);
            paint(out, start, i, STRING);
        } else if c == b'@' {
            i = run(b, i + 1, word);
            paint(out, start, i, KEYWORD);
        } else if c == b'#' && value {
            i = run(b, i + 1, word);
            paint(out, start, i, NUMBER);
        } else if c.is_ascii_digit()
            || (matches!(c, b'.' | b'-') && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            i = run(b, i + 1, |c| ident(c) || c == b'.' || c == b'%');
            paint(out, start, i, NUMBER);
        } else if word(c) || matches!(c, b'.' | b'#' | b'$') {
            i = run(b, i + 1, word);
            let role = if c == b'$' || at(b, start, b"--") {
                PROPERTY
            } else if b.get(i) == Some(&b'(') {
                FUNCTION
            } else if value {
                PLAIN
            } else if depth > 0 && matches!(last, b'{' | b';' | b'}') && b.get(i) == Some(&b':') {
                PROPERTY
            } else if matches!(c, b'.' | b'#') {
                TYPE
            } else {
                ATTRIBUTE
            };
            paint(out, start, i, role);
        } else {
            match c {
                b'{' => {
                    depth += 1;
                    value = false;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    value = false;
                }
                b';' => value = false,
                b':' if depth > 0 && matches!(last, b'a') => value = true,
                _ => {}
            }
            paint(out, i, i + 1, PUNCT);
            i += 1;
        }
        // `a` stands for "just read a property name".
        last = if out.get(start) == Some(&(NORMAL + PROPERTY)) {
            b'a'
        } else {
            c
        };
    }
}

fn html(b: &[u8], out: &mut [u8]) {
    let n = b.len();
    let mut i = 0;
    while i < n {
        let start = i;
        if at(b, i, b"<!--") {
            i = through(b, i + 4, b"-->");
            paint(out, start, i, COMMENT);
        } else if at(b, i, b"<!") || at(b, i, b"<?") {
            i = through(b, i + 2, b">");
            paint(out, start, i, ATTRIBUTE);
        } else if b[i] == b'<' && b.get(i + 1).is_some_and(|&c| ident_start(c) || c == b'/') {
            let closing = b.get(i + 1) == Some(&b'/');
            let name = i + 1 + usize::from(closing);
            paint(out, i, name, PUNCT);
            let tag = |c: u8| ident(c) || matches!(c, b'-' | b':' | b'.');
            i = run(b, name, tag);
            paint(out, name, i, ATTRIBUTE);
            let element = &b[name..i];
            while i < n && b[i] != b'>' && b[i] != b'<' {
                let at_ = i;
                match b[i] {
                    b'"' | b'\'' => {
                        i = quoted(b, i + 1, &b[i..i + 1], false, true);
                        paint(out, at_, i, STRING);
                    }
                    b'=' | b'/' => {
                        paint(out, i, i + 1, PUNCT);
                        i += 1;
                    }
                    c if c.is_ascii_whitespace() => i += 1,
                    _ => {
                        i = run(b, i + 1, |c| {
                            !c.is_ascii_whitespace() && !matches!(c, b'=' | b'>' | b'/' | b'<')
                        });
                        let value = b[..at_].trim_ascii_end().ends_with(b"=");
                        paint(out, at_, i, if value { STRING } else { PROPERTY });
                    }
                }
            }
            if b.get(i) == Some(&b'>') {
                paint(out, i, i + 1, PUNCT);
                i += 1;
                let embedded = [("script", "js"), ("style", "css")]
                    .into_iter()
                    .find(|(t, _)| !closing && element.eq_ignore_ascii_case(t.as_bytes()));
                if let Some((tag, lang)) = embedded {
                    let mut end = i;
                    while end < n
                        && !(at(b, end, b"</")
                            && b.get(end + 2..end + 2 + tag.len())
                                .is_some_and(|t| t.eq_ignore_ascii_case(tag.as_bytes())))
                    {
                        end += 1;
                    }
                    tokens(lang, &b[i..end], &mut out[i..end]);
                    i = end;
                }
            }
        } else if b[i] == b'&' {
            let end = run(b, i + 1, |c| c.is_ascii_alphanumeric() || c == b'#');
            if b.get(end) == Some(&b';') {
                paint(out, i, end + 1, NUMBER);
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
}

/// Which file a diff header names, without the `a/` or `b/`.
fn header_lang(rest: &str) -> &'static str {
    let path = rest.split('\t').next().unwrap_or("").trim_end();
    lang_for_path(path)
}

/// The lines of one side of a hunk, joined so constructs spanning lines still work.
#[derive(Default)]
struct Side {
    text: Vec<u8>,
    /// Where each line's content goes in the diff, and where it sits in `text`.
    lines: Vec<(usize, usize, usize, u8)>,
}

impl Side {
    fn push(&mut self, content: &[u8], to: usize, bank: u8) {
        self.lines.push((to, self.text.len(), content.len(), bank));
        self.text.extend_from_slice(content);
    }

    fn flush(&mut self, lang: &str, out: &mut [u8]) {
        let mut styles = vec![NORMAL + PLAIN; self.text.len()];
        scan(lang, &self.text, &mut styles);
        for &(to, from, len, bank) in &self.lines {
            // A bank of 0 means the other side paints this line.
            if bank != 0 {
                for (o, s) in out[to..to + len].iter_mut().zip(&styles[from..from + len]) {
                    *o = *s - NORMAL + bank;
                }
            }
        }
        self.text.clear();
        self.lines.clear();
    }
}

fn diff_styles(text: &str, mut lang: &'static str, headers: bool) -> String {
    if text.len() > MAX_HIGHLIGHT {
        return plain(text);
    }
    let mut out = vec![CODE as u8; text.len()];
    let (mut old, mut new) = (Side::default(), Side::default());
    let mut in_hunk = !headers;
    let mut pos = 0;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let end = pos + line.len();
        let header = headers
            && (line.starts_with("@@")
                || line.starts_with("diff ")
                || (line.starts_with("--- ")
                    && (!in_hunk || lines.peek().is_some_and(|l| l.starts_with("+++ "))))
                || (!in_hunk
                    && [
                        "+++ ",
                        "index ",
                        "new file mode",
                        "deleted file mode",
                        "rename ",
                        "similarity ",
                    ]
                    .iter()
                    .any(|p| line.starts_with(p))));
        if header {
            old.flush(lang, &mut out);
            new.flush(lang, &mut out);
            out[pos..end].fill(DIFF_HUNK as u8);
            in_hunk = line.starts_with("@@");
            if let Some(rest) = line.strip_prefix("diff --git ") {
                lang = rest.rsplit_once(" b/").map_or("", |(_, p)| header_lang(p));
            } else if let Some(rest) = line.strip_prefix("--- ") {
                lang = header_lang(rest);
            } else if let Some(rest) = line.strip_prefix("+++ ") {
                if !rest.starts_with("/dev/null") {
                    lang = header_lang(rest);
                }
            }
        } else {
            let marker = match line.as_bytes()[0] {
                // `git show` separates the message from the file list with this.
                b'-' if !in_hunk && line.trim_end() == "---" => b' ',
                b => b,
            };
            let (bank, mark) = match marker {
                b'+' => (ADDED, DIFF_ADD),
                b'-' => (REMOVED, DIFF_DEL),
                _ => (NORMAL, CODE),
            };
            if line == "\n" && !lang.is_empty() {
                // Some tools drop the space from an empty context line.
                out[pos] = NORMAL + PLAIN;
                old.text.push(b'\n');
                new.text.push(b'\n');
            } else if lang.is_empty() || lang == "diff" {
                out[pos..end].fill(mark as u8);
            } else if !matches!(marker, b'+' | b'-' | b' ') {
                // "\ No newline at end of file", hunk separators and the like.
                old.flush(lang, &mut out);
                new.flush(lang, &mut out);
            } else {
                out[pos] = if marker == b' ' {
                    NORMAL + PLAIN
                } else {
                    mark as u8
                };
                let content = &line.as_bytes()[1..];
                match marker {
                    b'+' => new.push(content, pos + 1, bank),
                    b'-' => old.push(content, pos + 1, bank),
                    _ => {
                        old.push(content, pos + 1, 0);
                        new.push(content, pos + 1, bank);
                    }
                }
            }
        }
        pos = end;
    }
    old.flush(lang, &mut out);
    new.flush(lang, &mut out);
    ascii(out)
}

/// The length of a `   12→` or `12<tab>` line number at the start of a line.
fn number_prefix(line: &[u8]) -> usize {
    let digits = blanks(line, 0);
    let end = run(line, digits, |c| c.is_ascii_digit());
    if end == digits {
        0
    } else if at(line, end, "→".as_bytes()) {
        end + "→".len()
    } else if line.get(end) == Some(&b'\t') {
        end + 1
    } else {
        0
    }
}

/// A file listing with line numbers: the code is coloured without them.
fn numbered(lang: &str, text: &str) -> String {
    let mut out = vec![NORMAL + PLAIN; text.len()];
    let mut body = Side::default();
    let mut pos = 0;
    for line in text.as_bytes().split_inclusive(|&c| c == b'\n') {
        let skip = number_prefix(line);
        paint(&mut out, pos, pos + skip, COMMENT);
        body.push(&line[skip..], pos + skip, NORMAL);
        pos += line.len();
    }
    body.flush(lang, &mut out);
    ascii(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANGS: &[&str] = &[
        "rust",
        "js",
        "ts",
        "python",
        "go",
        "c",
        "cpp",
        "java",
        "csharp",
        "swift",
        "kotlin",
        "php",
        "ruby",
        "perl",
        "lua",
        "bash",
        "powershell",
        "sql",
        "json",
        "yaml",
        "toml",
        "ini",
        "makefile",
        "dockerfile",
        "html",
        "xml",
        "svg",
        "css",
        "scss",
        "markdown",
        "diff",
        "code",
        "text",
        "",
    ];

    /// The role of the first byte of `needle`.
    fn role(styles: &str, text: &str, needle: &str) -> u8 {
        let i = text.find(needle).unwrap();
        let s = styles.as_bytes()[i];
        let got = (s - NORMAL) % ROLES.len() as u8;
        assert!(
            styles.as_bytes()[i..i + needle.len()]
                .iter()
                .all(|&x| x == s),
            "{needle} is not one style in {styles}"
        );
        got
    }

    #[test]
    fn every_language_keeps_one_style_per_byte() {
        let samples = [
            "é🐈 漢字 \"unterminated é\n'x /* é 🚀\n`tpl ${é}\n",
            "#[attr(\"é\")] r#\"é\n<<EOF\né\n",
            "<a href='é>\n<script>é \"\n<!-- 🚀",
            "key: |\n  é\n- 'é\n",
            "--- a/é.rs\n+++ b/é.rs\n@@ -1 +1 @@\n-\"é\n+é🚀\n é\n",
            "     1→fn é() {}\n     2→\"é\n… output shortened …\n",
            "\\é $é ${é \"$é\\",
            "'é' 'é '\\",
            ".é { é: #é; }",
            "",
        ];
        for lang in LANGS {
            for s in samples {
                // Also every truncation, to cut constructs short.
                for (end, _) in s.char_indices().chain([(s.len(), ' ')]) {
                    let t = &s[..end];
                    assert_eq!(code(lang, t).len(), t.len(), "{lang} {t:?}");
                    assert_eq!(diff_lang(lang, t).len(), t.len(), "{lang} {t:?}");
                    let path = format!("f.{lang}");
                    assert_eq!(auto(t, Some(&path)).len(), t.len(), "{lang} {t:?}");
                    assert!(code(lang, t).is_ascii());
                }
            }
        }
    }

    #[test]
    fn json_keys_and_values_differ() {
        let t = "{\"name\": \"value\", \"n\": -1.5e+3, \"ok\": true}";
        let s = code("json", t);
        assert_eq!(role(&s, t, "\"name\""), PROPERTY);
        assert_eq!(role(&s, t, "\"value\""), STRING);
        assert_eq!(role(&s, t, "-1.5e+3"), NUMBER);
        assert_eq!(role(&s, t, "true"), NUMBER);
        // Detected without a label.
        assert_eq!(code("code", t), s);
        assert_eq!(auto(t, None), s);
        assert!(!looks_like_json("{not json}"));
        assert!(!looks_like_json("12"));
    }

    #[test]
    fn unknown_text_stays_plain() {
        let t = "for the true return of \"this\" type, use 42 # really";
        for lang in ["code", "text", "", "nonsense"] {
            assert_eq!(code(lang, t), plain(t), "{lang}");
        }
        assert_eq!(auto(t, Some("notes.txt")), plain(t));
    }

    #[test]
    fn rust_tokens_and_lifetimes() {
        let t = "#[derive(Debug)]\nfn f<'a>(x: &'a str) -> Vec<u8> { let c = 'é'; println!(r#\"a \" b\"#); None }";
        let s = code("rust", t);
        assert_eq!(role(&s, t, "#[derive(Debug)]"), ATTRIBUTE);
        assert_eq!(role(&s, t, "fn"), KEYWORD);
        assert_eq!(role(&s, t, "'a"), ATTRIBUTE);
        assert_eq!(role(&s, t, "str"), TYPE);
        assert_eq!(role(&s, t, "Vec"), TYPE);
        assert_eq!(role(&s, t, "let"), KEYWORD);
        assert_eq!(role(&s, t, "'é'"), STRING);
        assert_eq!(role(&s, t, "println!"), FUNCTION);
        assert_eq!(role(&s, t, "r#\"a \" b\"#"), STRING);
        assert_eq!(role(&s, t, "None"), NUMBER);
    }

    #[test]
    fn nested_brackets_take_turns() {
        let t = "fn f(a: [u8; 2]) { g(\"(\", [(1)]); } ) x";
        let s = code("rust", t);
        let at = |i: usize| (s.as_bytes()[i] - NORMAL) as usize;
        let level = |i: usize| at(i) - BRACKET as usize;
        assert_eq!((level(4), level(8), level(14), level(15)), (0, 1, 1, 0));
        let body = t.find('{').unwrap();
        let call = body + 3;
        let list = t.find("[(1").unwrap();
        assert_eq!((level(body), level(call), level(list)), (0, 1, 2));
        // The fourth level starts over.
        assert_eq!((level(list + 1), level(list + 3)), (0, 0));
        assert_eq!((level(list + 4), level(list + 5)), (2, 1));
        assert_eq!(level(t.find('}').unwrap()), 0);
        assert_eq!(at(t.find("\"(").unwrap() + 1), STRING as usize);
        assert_eq!(at(t.rfind(')').unwrap()), PUNCT as usize);
        // An open bracket ends with the pair around it.
        let t = "{ ( } {";
        let s = code("js", t);
        assert_eq!(s.as_bytes()[4], s.as_bytes()[0]);
        assert_eq!(s.as_bytes()[6], s.as_bytes()[0]);
        // Each side of a diff has its own.
        let t = "@@ -1,2 +1,2 @@\n-f(\n+g(\n a)\n";
        let s = diff_lang("js", t);
        assert_eq!(s.as_bytes()[t.find(')').unwrap()], NORMAL + BRACKET);
    }

    #[test]
    fn rust_constants_and_variants() {
        let t = "const MAX_ROWS: T = Some(1);";
        let s = code("rust", t);
        assert_eq!(role(&s, t, "MAX_ROWS"), PLAIN);
        assert_eq!(s.as_bytes()[t.find("T =").unwrap()], NORMAL + TYPE);
        assert_eq!(role(&s, t, "Some"), TYPE);
    }

    #[test]
    fn shell_scripts_js_and_markup() {
        let t = "# note\ngit log --oneline \"$HOME/a#b\" | grep x\ncat <<'EOF' > f\nit's here\nEOF\necho done";
        let s = code("bash", t);
        assert_eq!(role(&s, t, "# note"), COMMENT);
        assert_eq!(role(&s, t, "git"), FUNCTION);
        assert_eq!(role(&s, t, "--oneline"), PROPERTY);
        assert_eq!(role(&s, t, "$HOME"), PROPERTY);
        assert_eq!(role(&s, t, "/a#b\""), STRING);
        assert_eq!(role(&s, t, "grep"), FUNCTION);
        assert_eq!(role(&s, t, "it's here"), STRING);
        assert_eq!(role(&s, t, "echo"), FUNCTION);

        let t = "cd /var/a-b.c && ./x.sh y=1; if [ -f z ]; then :; fi";
        let s = code("bash", t);
        assert_eq!(role(&s, t, "/var/a-b.c"), STRING);
        assert_eq!(role(&s, t, "./x.sh"), FUNCTION);
        assert_eq!(role(&s, t, "y=1"), STRING);
        assert_eq!(role(&s, t, "then"), KEYWORD);

        let t = "const u = \"http://x\"; `a // ${b}`; /[\"]/.test(u) // end";
        let s = code("js", t);
        assert_eq!(role(&s, t, "\"http://x\""), STRING);
        assert_eq!(role(&s, t, "`a // ${b}`"), STRING);
        assert_eq!(role(&s, t, "/[\"]/"), STRING);
        assert_eq!(role(&s, t, "test"), FUNCTION);
        assert_eq!(role(&s, t, "// end"), COMMENT);

        let t = "<div class=\"a\">if &amp;</div><style>p { color: #fff; }</style>";
        let s = code("html", t);
        assert_eq!(role(&s, t, "div"), ATTRIBUTE);
        assert_eq!(role(&s, t, "class"), PROPERTY);
        assert_eq!(role(&s, t, "\"a\""), STRING);
        assert_eq!(role(&s, t, "if"), PLAIN);
        assert_eq!(role(&s, t, "color"), PROPERTY);
        assert_eq!(role(&s, t, "#fff"), NUMBER);

        let t = "a:\n  b: yes # c\n[x]";
        let s = code("yaml", t);
        assert_eq!(role(&s, t, "b"), PROPERTY);
        assert_eq!(role(&s, t, "yes"), NUMBER);
        assert_eq!(role(&s, t, "# c"), COMMENT);
        let t = "[package]\nname = \"x\"";
        let s = code("toml", t);
        assert_eq!(role(&s, t, "[package]"), TYPE);
        assert_eq!(role(&s, t, "name"), PROPERTY);
    }

    #[test]
    fn diffs_use_added_and_removed_banks() {
        let t = "diff --git a/m.rs b/m.rs\n--- a/m.rs\n+++ b/m.rs\n@@ -1,2 +1,2 @@\n-let a = 1;\n+let b = \"é\";\n fn x() {}\n";
        let s = diff(t);
        let byte = |needle: &str| s.as_bytes()[t.find(needle).unwrap()];
        assert_eq!(byte("@@"), DIFF_HUNK as u8);
        assert_eq!(byte("-let"), DIFF_DEL as u8);
        assert_eq!(byte("+let"), DIFF_ADD as u8);
        assert_eq!(byte("let a"), REMOVED + KEYWORD);
        assert_eq!(byte("let b"), ADDED + KEYWORD);
        assert_eq!(byte("\"é\""), ADDED + STRING);
        assert_eq!(byte("fn x"), NORMAL + KEYWORD);
        // The newline carries the tint to the edge.
        assert_eq!(s.as_bytes()[t.find(";\n+").unwrap() + 1], REMOVED + PLAIN);
        // Without a language the whole line keeps the diff colour.
        let t = "@@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(&diff(t)[t.find("-old").unwrap()..], "UUUUUTTTTT");
        // Headerless lines starting with two dashes are content.
        let t = "--- note\n+-- new";
        assert_eq!(diff_lang("sql", t).as_bytes()[1], REMOVED + COMMENT);
    }

    #[test]
    fn numbered_listings_and_paths() {
        let t = "     1→/* a\n     2→b */ fn f() {}";
        let s = auto(t, Some("src/x.rs"));
        assert_eq!(role(&s, t, "b */"), COMMENT);
        assert_eq!(role(&s, t, "fn"), KEYWORD);
        assert_eq!(s.as_bytes()[5], NORMAL + COMMENT);
        for (path, lang) in [
            ("a/b.tsx", "ts"),
            ("Dockerfile", "dockerfile"),
            ("x.yml", "yaml"),
            ("README", ""),
            ("a.d/readme", ""),
        ] {
            assert_eq!(lang_for_path(path), lang, "{path}");
        }
    }

    #[test]
    fn dialog_input_keeps_its_length_when_cut() {
        let input = serde_json::json!({"command": "ls -a"});
        let shown = "{\n  \"command\": \"é… (9 bytes omitted) …";
        let s = tool_input("Bash", &input, shown);
        assert_eq!(s.len(), shown.len());
        assert_eq!(role(&s, shown, "\"command\""), PROPERTY);
        let s = tool_input("shell", &Value::from("ls -a"), "ls -a");
        assert_eq!(role(&s, "ls -a", "ls"), FUNCTION);
        let s = tool_input("x", &Value::from("hello"), "hello");
        assert_eq!(s, plain("hello"));
    }

    #[test]
    fn style_table_covers_every_character() {
        const { assert!(REMOVED as usize + ROLES.len() <= b'~' as usize) };
        let entries = (REMOVED - b'A') as usize + ROLES.len();
        assert!(entries < 127);
    }
}
