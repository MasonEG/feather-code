//! `git status` porcelain parsing and size-capped reading of git output.

use std::{
    io::Read,
    process::{Command, Stdio},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedStatusLine {
    pub status_code: String,
    pub rel_path: String,
    pub old_path: Option<String>,
    pub is_untracked: bool,
}

fn unquote_git_c_string(s: &str) -> String {
    if !(s.starts_with('"') && s.ends_with('"') && s.len() >= 2) {
        return s.to_string();
    }
    let inner = &s[1..s.len() - 1];
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            match next {
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                b'0'..=b'7' if i + 3 < bytes.len()
                    && (b'0'..=b'7').contains(&bytes[i + 2])
                    && (b'0'..=b'7').contains(&bytes[i + 3]) =>
                {
                    let val = ((next - b'0') << 6)
                        | ((bytes[i + 2] - b'0') << 3)
                        | (bytes[i + 3] - b'0');
                    out.push(val);
                    i += 4;
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `git -c core.quotePath=false status --porcelain=v1 -uall` output.
pub fn parse_git_status_porcelain(output: &str) -> Vec<ParsedStatusLine> {
    let mut entries = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if line.len() < 4 || line.as_bytes()[2] != b' ' {
            continue;
        }
        let status_code = line[0..2].to_string();
        if status_code == "!!" {
            continue;
        }
        let is_untracked = status_code == "??";
        let rest = &line[3..];
        let (rel_path, old_path) = if status_code.starts_with('R') || status_code.starts_with('C') {
            if let Some((old, new)) = rest.rsplit_once(" -> ") {
                (
                    unquote_git_c_string(new),
                    Some(unquote_git_c_string(old)),
                )
            } else {
                (unquote_git_c_string(rest), None)
            }
        } else {
            (unquote_git_c_string(rest), None)
        };
        if rel_path.is_empty() {
            continue;
        }
        entries.push(ParsedStatusLine {
            status_code,
            rel_path,
            old_path,
            is_untracked,
        });
    }
    entries
}

pub(super) fn cap_text(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut cut = max_bytes;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let omitted = s.len() - cut;
    s.truncate(cut);
    s.push_str(&format!("\n\n… ({omitted} bytes omitted) …\n"));
    s
}

/// Run `cmd` keeping at most `max` bytes of stdout; a child that writes more is killed.
/// Returns the output, its exit code (`None` when cut off) and whether it was cut off.
pub(super) fn bounded_stdout(mut cmd: Command, max: usize) -> std::io::Result<(Vec<u8>, Option<i32>, bool)> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut out = Vec::new();
    let read = match child.stdout.take() {
        Some(pipe) => pipe.take(max as u64 + 1).read_to_end(&mut out),
        None => Ok(0),
    };
    let cut = out.len() > max;
    if cut || read.is_err() {
        out.truncate(max);
        let _ = child.kill();
    }
    let status = child.wait()?;
    read?;
    Ok((out, if cut { None } else { status.code() }, cut))
}

pub(super) fn lossy_capped(bytes: Vec<u8>, cut: bool, note: &str) -> String {
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        text.push_str(note);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::parse_git_status_porcelain;

    #[test]
    fn porcelain_v1_parses_spaces_utf8_staged_new_and_renames() {
        let raw = concat!(
            " M src/main.rs\n",
            "M  src/lib.rs\n",
            "A  docs/new file (draft).md\n",
            "AM src/café.txt\n",
            "?? untracked/with spaces & unicode — α.rs\n",
            "R  old/foo.rs -> new/bar baz.rs\n",
            "!! ignored.log\n",
        );
        let parsed = parse_git_status_porcelain(raw);
        assert_eq!(parsed.len(), 6);

        assert_eq!(parsed[0].status_code, " M");
        assert_eq!(parsed[0].rel_path, "src/main.rs");
        assert!(!parsed[0].is_untracked);

        assert_eq!(parsed[1].status_code, "M ");
        assert_eq!(parsed[1].rel_path, "src/lib.rs");

        assert_eq!(parsed[2].status_code, "A ");
        assert_eq!(parsed[2].rel_path, "docs/new file (draft).md");
        assert!(!parsed[2].is_untracked);

        assert_eq!(parsed[3].status_code, "AM");
        assert_eq!(parsed[3].rel_path, "src/café.txt");

        assert_eq!(parsed[4].status_code, "??");
        assert_eq!(
            parsed[4].rel_path,
            "untracked/with spaces & unicode — α.rs"
        );
        assert!(parsed[4].is_untracked);

        assert_eq!(parsed[5].status_code, "R ");
        assert_eq!(parsed[5].rel_path, "new/bar baz.rs");
        assert_eq!(parsed[5].old_path.as_deref(), Some("old/foo.rs"));
    }
}
