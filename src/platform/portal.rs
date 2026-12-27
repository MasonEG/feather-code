//! The desktop's own file dialog on Linux, through the XDG portal (`org.freedesktop.portal.FileChooser`).
//!
//! The portal closes a dialog as soon as the program that asked for it leaves the bus, so `gdbus call` cannot be
//! used here. This speaks just enough D-Bus over the session socket to ask once and wait for the answer.

use super::{geteuid, OsStrExt, UnixStream};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const BUS: &str = "org.freedesktop.DBus";

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub title: String,
    pub folder: bool,
    pub multiple: bool,
    /// The suggested name; also makes it a save dialog.
    pub save_as: Option<String>,
    pub start: Option<PathBuf>,
}

/// The chosen paths, none if the user cancelled. An error means that there is no usable portal.
pub fn choose(req: &Request) -> Result<Vec<PathBuf>, String> {
    let mut bus = Bus::connect()?;
    if req.folder && bus.chooser_version()? < 3 {
        return Err("the portal cannot choose folders".into());
    }
    let me = bus.name.trim_start_matches(':').replace('.', "_");
    let token = "feather_code";
    let expected = format!("{PORTAL_PATH}/request/{me}/{token}");
    let mut rule = Body::default();
    rule.string(&format!(
        "type='signal',sender='{PORTAL}',interface='org.freedesktop.portal.Request',member='Response'"
    ));
    bus.call(BUS, "/org/freedesktop/DBus", BUS, "AddMatch", "s", &rule)?;

    let mut b = Body::default();
    b.string("");
    b.string(&req.title);
    let options = b.begin_array(8);
    b.option("handle_token", "s", |b| b.string(token));
    if let Some(dir) = &req.start {
        b.option("current_folder", "ay", |b| {
            let bytes = dir.as_os_str().as_bytes();
            b.u32(bytes.len() as u32 + 1);
            b.0.extend_from_slice(bytes);
            b.0.push(0);
        });
    }
    let method = if let Some(name) = &req.save_as {
        b.option("current_name", "s", |b| b.string(name));
        "SaveFile"
    } else {
        b.option("multiple", "b", |b| b.u32(req.multiple.into()));
        b.option("directory", "b", |b| b.u32(req.folder.into()));
        "OpenFile"
    };
    b.end_array(options);
    let reply = bus.call(PORTAL, PORTAL_PATH, CHOOSER, method, "ssa{sv}", &b)?;
    let handle = Reader::new(&reply.body).string()?;

    // The user may take any time over it.
    bus.stream
        .set_read_timeout(None)
        .map_err(|e| e.to_string())?;
    loop {
        let msg = match bus.early.pop() {
            Some(m) => m,
            None => bus.read()?,
        };
        if msg.kind == SIGNAL
            && msg.member == "Response"
            && (msg.path == handle || msg.path == expected)
        {
            return response(&msg.body);
        }
    }
}

/// `(ua{sv})`: how it ended, and the results with `uris` among them.
fn response(body: &[u8]) -> Result<Vec<PathBuf>, String> {
    let mut r = Reader::new(body);
    match r.u32()? {
        0 => {}
        1 => return Ok(Vec::new()),
        _ => return Err("the file dialog failed".into()),
    }
    let len = r.u32()? as usize;
    r.align(8)?;
    let end = r.at + len;
    while r.at < end {
        r.align(8)?;
        let key = r.string()?;
        let sig = r.signature()?;
        if key == "uris" && sig == "as" {
            let len = r.u32()? as usize;
            let end = r.at + len;
            let mut paths = Vec::new();
            while r.at < end {
                paths.extend(path_of_uri(&r.string()?));
            }
            return Ok(paths);
        }
        r.skip(sig.as_bytes())?;
    }
    Ok(Vec::new())
}

fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?.as_bytes();
    // A host may come before the path.
    let rest = &rest[rest.iter().position(|b| *b == b'/')?..];
    let mut out = Vec::with_capacity(rest.len());
    let mut i = 0;
    while i < rest.len() {
        let hex = (rest[i] == b'%')
            .then(|| rest.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(rest[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    Some(Path::new(OsStr::from_bytes(&out)).to_path_buf())
}

const CALL: u8 = 1;
const REPLY: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

struct Message {
    kind: u8,
    reply_to: u32,
    path: String,
    member: String,
    error: String,
    body: Vec<u8>,
}

struct Bus {
    stream: UnixStream,
    serial: u32,
    name: String,
    /// Signals that came while waiting for a reply.
    early: Vec<Message>,
}

impl Bus {
    fn connect() -> Result<Self, String> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
        let mut stream = open_socket(&address)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| e.to_string())?;
        let uid: String = geteuid()
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        let io = |e: std::io::Error| format!("session bus: {e}");
        stream
            .write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())
            .map_err(io)?;
        let mut line = Vec::new();
        let mut byte = [0];
        while !line.ends_with(b"\r\n") && line.len() < 512 {
            stream.read_exact(&mut byte).map_err(io)?;
            line.push(byte[0]);
        }
        if !line.starts_with(b"OK ") {
            return Err("the session bus refused the connection".into());
        }
        stream.write_all(b"BEGIN\r\n").map_err(io)?;
        let mut bus = Self {
            stream,
            serial: 0,
            name: String::new(),
            early: Vec::new(),
        };
        let hello = bus.call(
            BUS,
            "/org/freedesktop/DBus",
            BUS,
            "Hello",
            "",
            &Body::default(),
        )?;
        bus.name = Reader::new(&hello.body).string()?;
        Ok(bus)
    }

    fn chooser_version(&mut self) -> Result<u32, String> {
        let mut b = Body::default();
        b.string(CHOOSER);
        b.string("version");
        let reply = self.call(
            PORTAL,
            PORTAL_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &b,
        )?;
        let mut r = Reader::new(&reply.body);
        match r.signature()?.as_str() {
            "u" => r.u32(),
            _ => Err("the portal has no version".into()),
        }
    }

    fn call(
        &mut self,
        dest: &str,
        path: &str,
        interface: &str,
        member: &str,
        sig: &str,
        body: &Body,
    ) -> Result<Message, String> {
        self.serial += 1;
        let msg = encode_call(self.serial, dest, path, interface, member, sig, body);
        self.stream.write_all(&msg).map_err(|e| e.to_string())?;
        loop {
            let msg = self.read()?;
            match msg.kind {
                REPLY if msg.reply_to == self.serial => return Ok(msg),
                ERROR if msg.reply_to == self.serial => {
                    return Err(format!("{member}: {}", msg.error))
                }
                SIGNAL => self.early.push(msg),
                _ => {}
            }
        }
    }

    fn read(&mut self) -> Result<Message, String> {
        let mut head = [0; 16];
        self.stream
            .read_exact(&mut head)
            .map_err(|e| format!("session bus: {e}"))?;
        if head[0] != b'l' {
            return Err("unexpected byte order on the session bus".into());
        }
        let word =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (body_len, fields_len) = (word(4) as usize, word(12) as usize);
        // The protocol's own limits.
        if fields_len > 1 << 26 || body_len > 1 << 27 {
            return Err("oversized message on the session bus".into());
        }
        let mut rest = vec![0; fields_len.next_multiple_of(8) + body_len];
        self.stream
            .read_exact(&mut rest)
            .map_err(|e| format!("session bus: {e}"))?;
        let body = rest.split_off(fields_len.next_multiple_of(8));
        rest.truncate(fields_len);
        let mut msg = Message {
            kind: head[1],
            reply_to: 0,
            path: String::new(),
            member: String::new(),
            error: String::new(),
            body,
        };
        // The fields begin 16 bytes in, so their alignment is unchanged.
        let mut r = Reader::new(&rest);
        while r.at < rest.len() {
            r.align(8)?;
            let code = r.u8()?;
            let sig = r.signature()?;
            match (code, sig.as_str()) {
                (1, "o") => msg.path = r.string()?,
                (3, "s") => msg.member = r.string()?,
                (4, "s") => msg.error = r.string()?,
                (5, "u") => msg.reply_to = r.u32()?,
                _ => r.skip(sig.as_bytes())?,
            }
        }
        Ok(msg)
    }
}

/// An address is a list of `kind:key=value,…`; the first that can be opened counts.
fn open_socket(address: &str) -> Result<UnixStream, String> {
    let fallback = format!("unix:path=/run/user/{}/bus", geteuid());
    let address = if address.is_empty() {
        &fallback
    } else {
        address
    };
    for one in address.split(';') {
        let Some(keys) = one.strip_prefix("unix:") else {
            continue;
        };
        for (key, value) in keys.split(',').filter_map(|p| p.split_once('=')) {
            let opened = match key {
                "path" => UnixStream::connect(value),
                #[cfg(target_os = "linux")]
                "abstract" => {
                    use std::os::linux::net::SocketAddrExt;
                    std::os::unix::net::SocketAddr::from_abstract_name(value)
                        .and_then(|a| UnixStream::connect_addr(&a))
                }
                _ => continue,
            };
            if let Ok(s) = opened {
                return Ok(s);
            }
        }
    }
    Err("no session bus".into())
}

fn encode_call(
    serial: u32,
    dest: &str,
    path: &str,
    interface: &str,
    member: &str,
    sig: &str,
    body: &Body,
) -> Vec<u8> {
    let mut m = Body(vec![b'l', CALL, 0, 1]);
    m.u32(body.0.len() as u32);
    m.u32(serial);
    let fields = m.begin_array(8);
    for (code, kind, value) in [
        (1u8, "o", path),
        (2, "s", interface),
        (3, "s", member),
        (6, "s", dest),
        (8, "g", sig),
    ] {
        if value.is_empty() {
            continue;
        }
        m.align(8);
        m.0.push(code);
        m.signature(kind);
        if kind == "g" {
            m.signature(value);
        } else {
            m.string(value);
        }
    }
    m.end_array(fields);
    m.align(8);
    m.0.extend_from_slice(&body.0);
    m.0
}

/// D-Bus values, little-endian, each aligned to its size.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn u32(&mut self, v: u32) {
        self.align(4);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn string(&mut self, s: &str) {
        // A string cannot hold a zero byte.
        let s = s.replace('\0', "");
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, s: &str) {
        self.0.push(s.len() as u8);
        self.0.extend_from_slice(s.as_bytes());
        self.0.push(0);
    }

    fn option(&mut self, key: &str, sig: &str, value: impl FnOnce(&mut Self)) {
        self.align(8);
        self.string(key);
        self.signature(sig);
        value(self);
    }

    /// Returns where the length goes and where the items start: the padding before them does not count.
    fn begin_array(&mut self, item_align: usize) -> (usize, usize) {
        self.u32(0);
        let len_at = self.0.len() - 4;
        self.align(item_align);
        (len_at, self.0.len())
    }

    fn end_array(&mut self, (len_at, start): (usize, usize)) {
        let len = (self.0.len() - start) as u32;
        self.0[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let part = self
            .at
            .checked_add(n)
            .and_then(|end| self.data.get(self.at..end))
            .ok_or("a message on the session bus is cut short")?;
        self.at += n;
        Ok(part)
    }

    fn align(&mut self, to: usize) -> Result<(), String> {
        self.take(self.at.next_multiple_of(to) - self.at).map(drop)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.align(4)?;
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn text(&mut self, len: usize) -> Result<String, String> {
        let s = String::from_utf8_lossy(self.take(len)?).into_owned();
        self.take(1)?;
        Ok(s)
    }

    fn string(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        self.text(len)
    }

    fn signature(&mut self) -> Result<String, String> {
        let len = self.u8()? as usize;
        self.text(len)
    }

    /// Passes over values of these types.
    fn skip(&mut self, mut sig: &[u8]) -> Result<(), String> {
        while !sig.is_empty() {
            let one = type_len(sig)?;
            match sig[0] {
                b'y' => drop(self.take(1)?),
                b'n' | b'q' => {
                    self.align(2)?;
                    self.take(2)?;
                }
                b'b' | b'i' | b'u' | b'h' => drop(self.u32()?),
                b'x' | b't' | b'd' => {
                    self.align(8)?;
                    self.take(8)?;
                }
                b's' | b'o' => drop(self.string()?),
                b'g' => drop(self.signature()?),
                b'v' => {
                    let inner = self.signature()?;
                    self.skip(inner.as_bytes())?;
                }
                b'a' => {
                    let len = self.u32()? as usize;
                    self.align(match sig[1] {
                        b'x' | b't' | b'd' | b'(' | b'{' => 8,
                        b'n' | b'q' => 2,
                        b'y' | b'g' | b'v' => 1,
                        _ => 4,
                    })?;
                    self.take(len)?;
                }
                _ => {
                    self.align(8)?;
                    self.skip(&sig[1..one - 1])?;
                }
            }
            sig = &sig[one..];
        }
        Ok(())
    }
}

/// How many characters the first complete type in a signature takes.
fn type_len(sig: &[u8]) -> Result<usize, String> {
    let bad = || "bad signature on the session bus".to_string();
    match sig.first().ok_or_else(bad)? {
        b'a' => Ok(1 + type_len(&sig[1..])?),
        b'(' | b'{' => {
            let mut depth = 0;
            for (i, c) in sig.iter().enumerate() {
                match c {
                    b'(' | b'{' => depth += 1,
                    b')' | b'}' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    return Ok(i + 1);
                }
            }
            Err(bad())
        }
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b'h' | b's' | b'o'
        | b'g' | b'v' => Ok(1),
        _ => Err(bad()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_become_paths() {
        assert_eq!(
            path_of_uri("file:///tmp/a%20b%C3%A9%2.txt"),
            Some("/tmp/a bé%2.txt".into())
        );
        assert_eq!(path_of_uri("file://host/x"), Some("/x".into()));
        assert_eq!(path_of_uri("https://a/b"), None);
    }

    #[test]
    fn the_answer_is_found_among_other_results() {
        let mut b = Body::default();
        b.u32(0);
        let all = b.begin_array(8);
        // `(sa(us))`, which GTK sends for the filter in use.
        b.option("current_filter", "(sa(us))", |b| {
            b.align(8);
            b.string("All");
            let list = b.begin_array(8);
            b.u32(0);
            b.string("*");
            b.end_array(list);
        });
        b.option("writable", "b", |b| b.u32(1));
        b.option("uris", "as", |b| {
            let list = b.begin_array(4);
            b.string("file:///one");
            b.string("file:///t%77o");
            b.end_array(list);
        });
        b.end_array(all);
        assert_eq!(
            response(&b.0),
            Ok(vec![PathBuf::from("/one"), PathBuf::from("/two")])
        );
        assert!(response(&b.0[..b.0.len() - 6]).is_err());

        let mut cancelled = Body::default();
        cancelled.u32(1);
        assert_eq!(response(&cancelled.0), Ok(Vec::new()));
        let mut failed = Body::default();
        failed.u32(2);
        assert!(response(&failed.0).is_err());
    }

    #[test]
    fn a_call_is_laid_out_as_the_protocol_says() {
        let mut b = Body::default();
        b.string("x");
        let m = encode_call(7, "a.b", "/p", "i.f", "M", "s", &b);
        assert_eq!(&m[..4], b"l\x01\0\x01");
        assert_eq!(m[4..8], (b.0.len() as u32).to_le_bytes());
        assert_eq!(m[8..12], 7u32.to_le_bytes());
        assert_eq!((m.len() - b.0.len()) % 8, 0);
        assert!(m.ends_with(b"\x01\0\0\0x\0"));
    }
}
