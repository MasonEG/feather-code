//! End to end: the real binary, newline-delimited JSON-RPC on stdio, generated PDFs.
//! Network tests use a throwaway server on 127.0.0.1 (the loopback opt-in).

#[path = "common/pdfgen.rs"]
mod pdfgen;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let d = std::env::temp_dir().join(format!("pdf-mcp-it-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("root")).unwrap();
        std::fs::create_dir_all(d.join("outside")).unwrap();
        Tmp(std::fs::canonicalize(d).unwrap())
    }
    fn p(&self, rel: &str) -> String {
        self.0.join(rel).to_str().unwrap().to_string()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next: i64,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(t: &Tmp, args: &[&str]) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pdf-mcp"))
            .arg("--stdio")
            .args(args)
            .current_dir(&t.0)
            .env("PDF_SERVER_ALLOW_LOOPBACK_HTTP", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines() {
                let Ok(l) = l else { break };
                let _ = tx.send(serde_json::from_str(&l).expect("server wrote invalid JSON"));
            }
        });
        let stdin = child.stdin.take().unwrap();
        let mut s = Server {
            child,
            stdin,
            rx,
            next: 0,
        };
        let r = s.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}),
        );
        assert_eq!(r["result"]["serverInfo"]["name"], "PDF Server");
        s
    }
    fn line(&mut self, l: &str) {
        writeln!(self.stdin, "{l}").unwrap();
        self.stdin.flush().unwrap();
    }
    fn recv(&mut self) -> Value {
        self.rx
            .recv_timeout(Duration::from_secs(30))
            .expect("no reply (server dead or hung)")
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.line(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string());
        loop {
            let v = self.recv();
            if v["id"] == json!(id) {
                return v;
            }
        }
    }
    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))["result"].clone()
    }
}

fn said(r: &Value) -> String {
    r["content"]
        .as_array()
        .map(|c| c.iter().filter_map(|x| x["text"].as_str()).collect())
        .unwrap_or_default()
}
fn failed(r: &Value) -> bool {
    r["isError"] == json!(true)
}
/// Standard base64 of a short string.
const SAVED_B64: &str = "JVBERi1zYXZlZA==";
const SAVED: &[u8] = b"%PDF-saved";

#[test]
fn opens_reads_and_saves() {
    let t = Tmp::new("normal");
    let pdf = pdfgen::form();
    std::fs::write(t.p("root/form.pdf"), &pdf).unwrap();
    std::fs::set_permissions(t.p("root/form.pdf"), std::fs::Permissions::from_mode(0o640)).unwrap();
    let mut s = Server::start(&t, &[&t.p("root")]);

    assert!(said(&s.tool("list_pdfs", json!({}))).contains("form.pdf"));
    let url = t.p("root/form.pdf");
    let r = s.tool("display_pdf", json!({"url": url}));
    assert!(!failed(&r), "{r}");
    assert_eq!(r["structuredContent"]["totalBytes"], json!(pdf.len()));
    assert_eq!(r["structuredContent"]["formFields"][0]["name"], "name");
    assert_eq!(r["_meta"]["writable"], json!(true));
    let r = s.tool("read_pdf_bytes", json!({"url": url}));
    assert_eq!(r["structuredContent"]["byteCount"], json!(pdf.len()), "{r}");
    let r = s.tool("save_pdf", json!({"url": url, "data": SAVED_B64}));
    assert!(!failed(&r), "{r}");
    assert_eq!(std::fs::read(&url).unwrap(), SAVED);
    assert_eq!(
        std::fs::metadata(&url).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        std::fs::read_dir(t.p("root")).unwrap().count(),
        1,
        "no temp file left"
    );
}

#[test]
fn symlinks_cannot_leave_the_root() {
    let t = Tmp::new("links");
    std::fs::write(t.p("outside/secret.pdf"), pdfgen::form()).unwrap();
    symlink(t.p("outside/secret.pdf"), t.p("root/escape.pdf")).unwrap();
    symlink(t.p("outside/created.pdf"), t.p("root/dangling.pdf")).unwrap();
    symlink(t.p("outside"), t.p("root/dir")).unwrap();
    symlink(t.p("root"), t.p("linkroot")).unwrap();
    std::fs::write(t.p("root/ok.pdf"), pdfgen::form()).unwrap();
    let before = std::fs::read(t.p("outside/secret.pdf")).unwrap();
    // the root itself is reached through a link
    let mut s = Server::start(&t, &[&t.p("linkroot")]);

    for bad in [
        "linkroot/escape.pdf",
        "linkroot/dir/secret.pdf",
        "root/escape.pdf",
        "outside/secret.pdf",
    ] {
        for tool in ["display_pdf", "read_pdf_bytes"] {
            let r = s.tool(tool, json!({"url": t.p(bad)}));
            assert!(failed(&r), "{tool} {bad}: {r}");
        }
    }
    for bad in [
        "linkroot/escape.pdf",
        "linkroot/dangling.pdf",
        "linkroot/dir/new.pdf",
    ] {
        let r = s.tool("save_pdf", json!({"url": t.p(bad), "data": SAVED_B64}));
        assert!(failed(&r), "{bad}: {r}");
    }
    assert_eq!(std::fs::read(t.p("outside/secret.pdf")).unwrap(), before);
    assert_eq!(std::fs::read_dir(t.p("outside")).unwrap().count(), 1);

    for good in ["linkroot/ok.pdf", "root/ok.pdf"] {
        assert!(
            !failed(&s.tool("display_pdf", json!({"url": t.p(good)}))),
            "{good}"
        );
    }
    assert!(!failed(&s.tool(
        "save_pdf",
        json!({"url": t.p("linkroot/ok.pdf"), "data": SAVED_B64})
    )));
    assert_eq!(std::fs::read(t.p("root/ok.pdf")).unwrap(), SAVED);
}

#[test]
fn image_urls_are_not_a_way_to_read_files() {
    let t = Tmp::new("image");
    std::fs::write(t.p("outside/secret.png"), b"secret").unwrap();
    symlink(t.p("outside/secret.png"), t.p("root/link.png")).unwrap();
    let mut s = Server::start(&t, &[&t.p("root")]);
    let slashes = "/..".repeat(20);
    for url in [
        format!("https:{slashes}{}", t.p("outside/secret.png")),
        format!("HTTPS:{slashes}{}", t.p("outside/secret.png")),
        t.p("root/link.png"),
        t.p("outside/secret.png"),
    ] {
        let r = s.tool(
            "interact",
            json!({"viewUUID":"v","action":"add_annotations","annotations":[{"id":"i","type":"image","page":1,"imageUrl":url}]}),
        );
        assert!(said(&r).contains("ERROR") || failed(&r), "{url}: {r}");
    }
}

#[test]
fn unparseable_input_gets_a_parse_error() {
    let t = Tmp::new("parse");
    let mut s = Server::start(&t, &[&t.p("root")]);
    s.line("{not json");
    let r = s.recv();
    assert_eq!(r["error"]["code"], -32700, "{r}");
    assert_eq!(r["id"], Value::Null);
    assert!(s.request("ping", json!({}))["result"].is_object());
}

#[test]
fn hostile_pdfs_do_not_kill_the_server() {
    let t = Tmp::new("hostile");
    let files = pdfgen::hostile();
    for (name, data) in &files {
        std::fs::write(t.p(&format!("root/{name}.pdf")), data).unwrap();
    }
    let mut s = Server::start(&t, &[&t.p("root")]);
    for (name, _) in &files {
        let r = s.tool(
            "display_pdf",
            json!({"url": t.p(&format!("root/{name}.pdf"))}),
        );
        assert!(r.is_object(), "{name}");
    }
    assert!(s.request("ping", json!({}))["result"].is_object());
}

/// Serves `respond(path) -> raw HTTP response` until the test ends.
fn http(respond: impl Fn(&str) -> Vec<u8> + Send + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { break };
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match c.read(&mut buf) {
                    Ok(n) if n > 0 => req.extend(&buf[..n]),
                    _ => break,
                }
            }
            let req = String::from_utf8_lossy(&req);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            let _ = c.write_all(&respond(path));
        }
    });
    base
}

fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    r.extend(body);
    r
}

#[test]
fn remote_fetches_are_checked_at_every_hop() {
    let t = Tmp::new("remote");
    let base = http(|path| match path {
        "/form.pdf" => {
            let b = pdfgen::form();
            reply("200 OK", &format!("Content-Length: {}\r\n", b.len()), &b)
        }
        "/moved" => reply("302 Found", "Location: form.pdf\r\n", b""),
        "/private" => reply("302 Found", "Location: http://10.255.255.1/x.pdf\r\n", b""),
        "/private-tls" => reply("302 Found", "Location: https://192.168.0.1/x.pdf\r\n", b""),
        "/plain" => reply("302 Found", "Location: http://192.0.2.1/x.pdf\r\n", b""),
        "/local-tls" => reply("302 Found", "Location: ftp://127.0.0.1/x\r\n", b""),
        "/declared" => reply("200 OK", "Content-Length: 999999999999\r\n", b"%PDF"),
        "/endless" => reply("200 OK", "", &vec![0u8; 51 << 20]),
        // claims a size that must not be allocated for the recovery scan
        "/liar" => reply(
            "206 Partial Content",
            "Content-Range: bytes 0-0/900000000000000\r\n",
            b"%",
        ),
        _ => reply("404 Not Found", "Content-Length: 0\r\n", b""),
    });
    let mut s = Server::start(&t, &[&t.p("root")]);
    let read = |s: &mut Server, path: &str| {
        s.tool("read_pdf_bytes", json!({"url": format!("{base}{path}")}))
    };

    let want = pdfgen::form().len();
    for path in ["/form.pdf", "/moved"] {
        let r = read(&mut s, path);
        assert_eq!(
            r["structuredContent"]["totalBytes"],
            json!(want),
            "{path}: {r}"
        );
    }
    // a host name, so curl is pinned with --resolve to the addresses that were checked
    let by_name = base.replace("127.0.0.1", "localhost");
    let r = s.tool(
        "read_pdf_bytes",
        json!({"url": format!("{by_name}/form.pdf")}),
    );
    assert_eq!(r["structuredContent"]["totalBytes"], json!(want), "{r}");
    for (path, why) in [
        ("/private", "URL blocked"),
        ("/private-tls", "URL blocked"),
        ("/plain", "URL blocked"),
        ("/local-tls", "URL blocked"),
        ("/declared", "too large"),
        ("/endless", "too large"),
        ("/nothing", "404 Not Found"),
    ] {
        let r = read(&mut s, path);
        assert!(failed(&r) && said(&r).contains(why), "{path}: {r}");
    }
    for url in [
        "https://10.0.0.1/a.pdf",
        "https://[::1]/a.pdf",
        "https://169.254.169.254/latest",
    ] {
        let r = s.tool("read_pdf_bytes", json!({"url": url}));
        assert!(said(&r).contains("URL blocked"), "{url}: {r}");
    }
    let r = s.tool("display_pdf", json!({"url": format!("{base}/liar")}));
    assert!(r.is_object());
    assert!(s.request("ping", json!({}))["result"].is_object());
}
