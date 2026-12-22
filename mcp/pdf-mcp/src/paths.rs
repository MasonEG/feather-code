//! Which files may be read or written. Everything is decided on the path with all
//! symlinks resolved, and that resolved path is the one opened, so a link inside an
//! allowed root cannot reach outside it. (The Node server compares lexical paths.)

use crate::server::State;
use crate::util::{basename, random_base36_6};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};

/// Resolve every symlink in an absolute path, including dangling ones. Components
/// that do not exist are kept as written. `None` for a symlink loop.
pub fn resolve_links(path: &str) -> Option<PathBuf> {
    let parts = |p: &Path| -> Vec<OsString> {
        p.components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_os_string()),
                Component::ParentDir => Some("..".into()),
                _ => None,
            })
            .collect()
    };
    let mut todo: VecDeque<OsString> = parts(Path::new(path)).into();
    let mut out = PathBuf::from("/");
    let mut hops = 0;
    while let Some(c) = todo.pop_front() {
        if c == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&c);
        match fs::read_link(&next) {
            Ok(target) => {
                hops += 1;
                if hops > 40 {
                    return None;
                }
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                for t in parts(&target).into_iter().rev() {
                    todo.push_front(t);
                }
            }
            Err(_) => out = next, // not a link (or missing)
        }
    }
    Some(out)
}

fn strictly_under(dir: &Path, file: &Path) -> bool {
    file != dir && file.starts_with(dir)
}

/// The real file behind `resolved` (absolute, `.`/`..` removed), if it may be read.
pub fn read_target(s: &State, resolved: &str) -> Option<PathBuf> {
    let real = resolve_links(resolved)?;
    let listed = s
        .allowed_files
        .iter()
        .any(|f| f == resolved || resolve_links(f).as_ref() == Some(&real));
    let under = || {
        s.allowed_dirs
            .iter()
            .any(|d| resolve_links(d).is_some_and(|d| strictly_under(&d, &real)))
    };
    (listed || under()).then_some(real)
}

/// The real file a write to `resolved` would replace, if writing it is allowed.
pub fn write_target(s: &State, resolved: &str) -> Option<PathBuf> {
    let real = resolve_links(resolved)?;
    if s.cli_files.iter().any(|f| f == resolved) {
        return Some(real);
    }
    // Files that are roots themselves are read-only, under any name.
    let is = |f: &String| f == resolved || resolve_links(f).as_ref() == Some(&real);
    if s.allowed_files.iter().any(is) && !s.cli_files.iter().any(is) {
        return None;
    }
    let ok = s.allowed_dirs.iter().any(|dir| {
        let Some(real_dir) = resolve_links(dir) else {
            return false;
        };
        let named_under = strictly_under(Path::new(dir), Path::new(resolved))
            || strictly_under(&real_dir, Path::new(resolved));
        let uploads =
            basename(dir) == "uploads" || real_dir.file_name().is_some_and(|n| n == "uploads");
        named_under && strictly_under(&real_dir, &real) && (s.allow_uploads_root || !uploads)
    });
    ok.then_some(real)
}

/// Fails if the opened file is not the one that was checked (a directory on the way
/// was swapped for a link in between).
fn verify_fd(f: &File, expected: &Path) -> io::Result<()> {
    if fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))? != expected {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }
    Ok(())
}

/// Open a path returned by `read_target`. Only regular files.
pub fn open_real(real: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(real)?;
    verify_fd(&f, real)?;
    let md = f.metadata()?;
    if !md.is_file() {
        let code = if md.is_dir() {
            libc::EISDIR
        } else {
            libc::EINVAL
        };
        return Err(io::Error::from_raw_os_error(code));
    }
    Ok(f)
}

/// Replace `target` (from `write_target`) via a new temp file in the same directory,
/// keeping its mode. Never writes through a link.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let err = io::Error::from_raw_os_error;
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(err(libc::EISDIR));
    };
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    verify_fd(&dir, parent)?;
    let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let dest = base.join(name);
    let old = fs::symlink_metadata(&dest).ok().filter(|m| m.is_file());
    if old.is_some() {
        // A rename would replace a read-only file; refuse as a plain write would.
        let c = std::ffi::CString::new(dest.as_os_str().as_encoded_bytes())
            .map_err(|_| err(libc::EINVAL))?;
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return Err(io::Error::last_os_error());
        }
    } else if dest.is_dir() {
        return Err(err(libc::EISDIR));
    }
    let tmp = base.join(format!(
        ".pdf-mcp-{}{}.tmp",
        random_base36_6(),
        random_base36_6()
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o666)
        .open(&tmp)?;
    let done = f
        .write_all(bytes)
        .and_then(|_| match &old {
            Some(m) => {
                f.set_permissions(fs::Permissions::from_mode(m.permissions().mode() & 0o7777))
            }
            None => Ok(()),
        })
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(&tmp, &dest));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A fresh temp dir (real path), removed on drop.
    pub struct Tmp(pub PathBuf);
    impl Tmp {
        pub fn new(tag: &str) -> Tmp {
            let d = std::env::temp_dir().join(format!("pdf-mcp-ut-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Tmp(fs::canonicalize(d).unwrap())
        }
        pub fn p(&self, rel: &str) -> String {
            self.0.join(rel).to_str().unwrap().to_string()
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup(tag: &str) -> (Tmp, State) {
        let t = Tmp::new(tag);
        fs::create_dir_all(t.p("root/sub")).unwrap();
        fs::create_dir_all(t.p("outside")).unwrap();
        fs::write(t.p("root/a.pdf"), b"a").unwrap();
        fs::write(t.p("outside/secret"), b"s").unwrap();
        symlink(t.p("outside/secret"), t.p("root/escape.pdf")).unwrap();
        symlink(t.p("outside/new"), t.p("root/dangling.pdf")).unwrap();
        symlink("../outside", t.p("root/outdir")).unwrap();
        symlink("a.pdf", t.p("root/alias.pdf")).unwrap();
        symlink(t.p("root"), t.p("linkroot")).unwrap();
        let mut s = State::default();
        s.allowed_dirs = vec![t.p("root")];
        (t, s)
    }

    #[test]
    fn links_cannot_leave_a_root() {
        let (t, s) = setup("escape");
        for bad in [
            "root/escape.pdf",
            "root/dangling.pdf",
            "root/outdir/secret",
            "root/outdir/x.pdf",
            "outside/secret",
            "root",
        ] {
            assert_eq!(read_target(&s, &t.p(bad)), None, "read {bad}");
            assert_eq!(write_target(&s, &t.p(bad)), None, "write {bad}");
        }
        for good in [
            "root/a.pdf",
            "root/alias.pdf",
            "root/sub/new.pdf",
            "linkroot/a.pdf",
        ] {
            assert!(read_target(&s, &t.p(good)).is_some(), "read {good}");
        }
        assert_eq!(
            write_target(&s, &t.p("root/alias.pdf")),
            Some(t.0.join("root/a.pdf"))
        );
    }

    #[test]
    fn a_root_reached_through_a_link_still_works() {
        let (t, mut s) = setup("linkroot");
        s.allowed_dirs = vec![t.p("linkroot")];
        for good in ["linkroot/a.pdf", "root/a.pdf", "linkroot/sub/new.pdf"] {
            assert!(read_target(&s, &t.p(good)).is_some(), "read {good}");
            assert!(write_target(&s, &t.p(good)).is_some(), "write {good}");
        }
        assert_eq!(read_target(&s, &t.p("linkroot/escape.pdf")), None);
    }

    #[test]
    fn explicit_files_and_uploads() {
        let (t, mut s) = setup("files");
        // a link named on the command line is the user's own choice
        s.allowed_files = vec![t.p("root/escape.pdf")];
        s.cli_files = s.allowed_files.clone();
        assert_eq!(
            write_target(&s, &t.p("root/escape.pdf")),
            Some(t.0.join("outside/secret"))
        );
        // a file given as a client root is read-only, also via another name
        s.cli_files.clear();
        s.allowed_files = vec![t.p("root/a.pdf")];
        assert_eq!(write_target(&s, &t.p("root/alias.pdf")), None);
        assert!(read_target(&s, &t.p("root/alias.pdf")).is_some());
        fs::create_dir_all(t.p("uploads")).unwrap();
        s.allowed_dirs = vec![t.p("uploads")];
        assert_eq!(write_target(&s, &t.p("uploads/x.pdf")), None);
        s.allow_uploads_root = true;
        assert!(write_target(&s, &t.p("uploads/x.pdf")).is_some());
    }

    #[test]
    fn atomic_write_keeps_mode_and_does_not_follow_links() {
        let (t, _) = setup("write");
        let a = t.0.join("root/a.pdf");
        fs::set_permissions(&a, fs::Permissions::from_mode(0o640)).unwrap();
        atomic_write(&a, b"new").unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o640
        );
        // a link that appears after the check is replaced, not written through
        atomic_write(&t.0.join("root/escape.pdf"), b"x").unwrap();
        assert_eq!(fs::read(t.p("outside/secret")).unwrap(), b"s");
        // a parent swapped for a link is refused
        assert!(atomic_write(&t.0.join("root/outdir/secret"), b"x").is_err());
        assert!(open_real(&t.0.join("root/outdir/secret")).is_err());
        assert!(atomic_write(&t.0.join("root/sub"), b"x").is_err());
        assert_eq!(fs::read_dir(t.p("root/sub")).unwrap().count(), 0);
        assert!(fs::read_dir(t.p("root")).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        if unsafe { libc::geteuid() } != 0 {
            fs::set_permissions(&a, fs::Permissions::from_mode(0o400)).unwrap();
            assert!(atomic_write(&a, b"z").is_err());
        }
    }
}
