//! HTTPS fetching through `curl`, one hop at a time: redirects are followed here so
//! that every hop can be checked and pinned to the addresses that were checked.

use crate::fetch::{HttpResp, CACHE_MAX_PDF_SIZE};
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT_SECS: u64 = 15;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_REDIRECTS: usize = 20;
const MAX_HEADER_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq)]
struct Target {
    https: bool,
    /// lower-case, IPv6 without brackets
    host: String,
    port: u16,
    /// path and query, starting with `/`
    rest: String,
}

impl Target {
    fn origin(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        if self.host.contains(':') {
            format!("{}://[{}]:{}", scheme, self.host, self.port)
        } else {
            format!("{}://{}:{}", scheme, self.host, self.port)
        }
    }
}

/// Strict parser: only what can be re-written unambiguously is accepted, so that curl
/// cannot read a different host out of the URL than the one that was checked.
fn parse_target(url: &str) -> Option<Target> {
    let url = url.trim_matches(|c: char| c <= ' ');
    let url = url.split('#').next()?;
    let (scheme, after) = url.split_once("://")?;
    let https = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let end = after.find(['/', '?']).unwrap_or(after.len());
    let (auth, path) = after.split_at(end);
    let (host, port) = if let Some(r) = auth.strip_prefix('[') {
        let (h, tail) = r.split_once(']')?;
        h.parse::<Ipv6Addr>().ok()?;
        (
            h.to_ascii_lowercase(),
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':')?)
            },
        )
    } else {
        let (h, p) = match auth.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (auth, None),
        };
        let h = h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase();
        if h.is_empty()
            || !h
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        {
            return None;
        }
        // Reject the short, octal and hex spellings of IPv4 addresses.
        let last = h.rsplit('.').next().unwrap_or("");
        if h.parse::<Ipv4Addr>().is_err()
            && (last.starts_with("0x") || last.bytes().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        (h, p)
    };
    let port = match port {
        None | Some("") => {
            if https {
                443
            } else {
                80
            }
        }
        Some(p) if p.bytes().all(|c| c.is_ascii_digit()) => p.parse().ok()?,
        Some(_) => return None,
    };
    let mut rest = String::new();
    if !path.starts_with('/') {
        rest.push('/');
    }
    for b in path.bytes() {
        if b <= 0x20 || b >= 0x7f || matches!(b, b'"' | b'<' | b'>' | b'`') {
            rest.push_str(&format!("%{:02X}", b));
        } else {
            rest.push(b as char);
        }
    }
    Some(Target {
        https,
        host,
        port,
        rest,
    })
}

fn public_v4(a: Ipv4Addr) -> bool {
    let [x, y, z, _] = a.octets();
    !(x == 0
        || x == 10
        || x == 127
        || x >= 224
        || (x == 100 && (64..128).contains(&y))
        || (x == 169 && y == 254)
        || (x == 172 && (16..32).contains(&y))
        || (x == 192 && y == 168)
        || (x == 192 && y == 0 && (z == 0 || z == 2))
        || (x == 198 && (y == 18 || y == 19))
        || (x == 198 && y == 51 && z == 100)
        || (x == 203 && y == 0 && z == 113))
}

/// Globally routable: not loopback, private, link-local or otherwise special.
fn is_public(ip: IpAddr) -> bool {
    let v4 = |a: u16, b: u16| public_v4(Ipv4Addr::from((u32::from(a) << 16) | u32::from(b)));
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => {
            let s = a.segments();
            match s {
                [0, 0, 0, 0, 0, 0xffff, hi, lo] => v4(hi, lo), // v4-mapped
                [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => v4(hi, lo), // NAT64
                [0x2002, hi, lo, ..] => v4(hi, lo),            // 6to4
                [0x2001, 0x0db8, ..] => false,                 // documentation
                _ => s[0] & 0xe000 == 0x2000,                  // global unicast only
            }
        }
    }
}

fn proxy_configured() -> bool {
    ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()))
}

struct Hop {
    addrs: Vec<IpAddr>,
    /// allowed only through PDF_SERVER_ALLOW_LOOPBACK_HTTP
    loopback: bool,
}

/// `may_loopback`: the opt-in is set and this is the first hop or follows a loopback
/// one (a public server must not be able to redirect to a local service).
fn check_hop(t: &Target, may_loopback: bool) -> Result<Hop, String> {
    let addrs: Vec<IpAddr> = match (t.host.as_str(), t.port).to_socket_addrs() {
        Ok(a) => a.map(|a| a.ip()).collect(),
        // Behind a proxy, names may only resolve there.
        Err(_) if t.https && proxy_configured() => {
            return Ok(Hop {
                addrs: Vec::new(),
                loopback: false,
            })
        }
        Err(_) => return Err("fetch failed".into()),
    };
    let local_name = matches!(t.host.as_str(), "localhost" | "127.0.0.1" | "::1");
    if may_loopback
        && !t.https
        && local_name
        && !addrs.is_empty()
        && addrs.iter().all(|a| a.is_loopback())
    {
        return Ok(Hop {
            addrs,
            loopback: true,
        });
    }
    if !t.https {
        return Err(format!(
            "URL blocked: only HTTPS is allowed, not http://{}",
            t.host
        ));
    }
    if addrs.is_empty() || !addrs.iter().all(|a| is_public(*a)) {
        return Err(format!(
            "URL blocked: {} is a private or local address",
            t.host
        ));
    }
    Ok(Hop {
        addrs,
        loopback: false,
    })
}

/// The absolute URL a `Location` header points to.
fn join_location(base: &Target, loc: &str) -> String {
    let loc = loc.split('#').next().unwrap_or("");
    let scheme_end = loc.find(':');
    if scheme_end.is_some_and(|i| !loc[..i].contains(['/', '?'])) {
        return loc.to_string();
    }
    if loc.starts_with("//") {
        return format!("{}:{}", if base.https { "https" } else { "http" }, loc);
    }
    let path = base.rest.split('?').next().unwrap_or("/");
    if loc.starts_with('/') {
        format!("{}{}", base.origin(), loc)
    } else if loc.starts_with('?') || loc.is_empty() {
        format!("{}{}{}", base.origin(), path, loc)
    } else {
        let dir = &path[..path.rfind('/').map(|i| i + 1).unwrap_or(0)];
        format!("{}{}{}", base.origin(), dir, loc)
    }
}

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn curl(t: &Target, hop: &Hop, range: Option<&str>, time_left: Duration) -> Command {
    let mut cmd = Command::new("curl");
    // -q must come first: no ~/.curlrc. --globoff: `{}[]` in a URL mean nothing.
    cmd.args([
        "-q",
        "-sS",
        "--globoff",
        "--http1.1",
        "--compressed",
        "-A",
        "node",
        "--proto",
        "=http,https",
    ])
    .args([
        "-H",
        "Accept: */*",
        "-H",
        "Accept-Language: *",
        "-H",
        "Sec-Fetch-Mode: cors",
    ])
    .args(["--suppress-connect-headers", "-D", "-", "-o", "-"])
    .arg("--connect-timeout")
    .arg(CONNECT_TIMEOUT_SECS.to_string())
    .arg("--max-time")
    .arg(time_left.as_secs().max(1).to_string())
    .arg("--max-filesize")
    .arg(CACHE_MAX_PDF_SIZE.to_string());
    if hop.loopback {
        cmd.args(["--noproxy", "*"]);
    }
    if !hop.addrs.is_empty() && t.host.parse::<IpAddr>().is_err() {
        let list: Vec<String> = hop
            .addrs
            .iter()
            .map(|a| match a {
                IpAddr::V4(a) => a.to_string(),
                IpAddr::V6(a) => format!("[{}]", a),
            })
            .collect();
        cmd.arg("--resolve")
            .arg(format!("{}:{}:{}", t.host, t.port, list.join(",")));
    }
    if let Some(r) = range {
        cmd.arg("-H").arg(format!("Range: {}", r));
    }
    cmd.arg("--").arg(format!("{}{}", t.origin(), t.rest));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

/// The header block at the start of curl's output, skipping interim 1xx ones.
fn read_headers(out: &mut BufReader<ChildStdout>) -> Option<HttpResp> {
    let mut budget = MAX_HEADER_BYTES;
    loop {
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            let n = out
                .by_ref()
                .take(budget as u64)
                .read_until(b'\n', &mut line)
                .ok()?;
            if n == 0 || !line.ends_with(b"\n") {
                return None;
            }
            budget -= n;
            let line = String::from_utf8_lossy(&line)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            if line.is_empty() {
                break;
            }
            lines.push(line);
        }
        let mut parts = lines.first()?.strip_prefix("HTTP/")?.splitn(3, ' ');
        let _version = parts.next();
        let status: u16 = parts.next()?.parse().ok()?;
        if status < 200 {
            continue;
        }
        let status_text = parts.next().unwrap_or("").to_string();
        let headers = lines[1..]
            .iter()
            .filter_map(|l| {
                l.split_once(':')
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect();
        return Some(HttpResp {
            status,
            status_text,
            headers,
            body: Vec::new(),
        });
    }
}

fn too_large() -> String {
    format!(
        "PDF too large to cache: the response exceeds {} byte limit",
        CACHE_MAX_PDF_SIZE
    )
}

/// GET `url` (optionally with a Range header). Network errors mirror Node's
/// `TypeError: fetch failed`.
pub fn http_get(url: &str, range: Option<String>) -> Result<HttpResp, String> {
    let fail = || "fetch failed".to_string();
    let opt_in = std::env::var_os("PDF_SERVER_ALLOW_LOOPBACK_HTTP").is_some_and(|v| !v.is_empty());
    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let mut url = url.to_string();
    let mut may_loopback = opt_in;
    for _ in 0..=MAX_REDIRECTS {
        let t =
            parse_target(&url).ok_or_else(|| format!("URL blocked: unsupported URL {}", url))?;
        let hop = check_hop(&t, may_loopback)?;
        may_loopback = opt_in && hop.loopback;
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(fail)?;
        let mut child = Kill(
            curl(&t, &hop, range.as_deref(), left)
                .spawn()
                .map_err(|_| fail())?,
        );
        let mut out = BufReader::new(child.0.stdout.take().ok_or_else(fail)?);
        let Some(mut resp) = read_headers(&mut out) else {
            let code = child.0.wait().ok().and_then(|s| s.code());
            return Err(if code == Some(63) {
                too_large()
            } else {
                fail()
            });
        };
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location") {
                url = join_location(&t, &loc);
                continue;
            }
        }
        out.take(CACHE_MAX_PDF_SIZE as u64 + 1)
            .read_to_end(&mut resp.body)
            .map_err(|_| fail())?;
        if resp.body.len() > CACHE_MAX_PDF_SIZE {
            return Err(too_large());
        }
        let status = child.0.wait().map_err(|_| fail())?;
        if !status.success() {
            return Err(if status.code() == Some(63) {
                too_large()
            } else {
                fail()
            });
        }
        return Ok(resp);
    }
    Err(fail())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(u: &str) -> Target {
        parse_target(u).unwrap_or_else(|| panic!("{u} should parse"))
    }

    #[test]
    fn private_addresses_are_not_public() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:1::1",
            "::127.0.0.1",
        ] {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
        for a in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn urls_that_could_be_read_two_ways_are_rejected() {
        for u in [
            "https://user@host/x",
            "https://a.com\\@127.0.0.1/",
            "https://127.1/x",
            "https://2130706433/",
            "https://0x7f000001/",
            "https://%31%32%37.0.0.1/",
            "https:/etc/passwd",
            "HTTPS:/etc/passwd",
            "ftp://host/x",
            "file:///etc/passwd",
            "https://host:99999/",
            "https://",
        ] {
            assert_eq!(parse_target(u), None, "{u}");
        }
        assert_eq!(
            t("HTTPS://Example.COM./a b?q=1#frag"),
            Target {
                https: true,
                host: "example.com".into(),
                port: 443,
                rest: "/a%20b?q=1".into()
            }
        );
        assert_eq!(t("http://[::1]:8080?x").rest, "/?x");
    }

    #[test]
    fn every_hop_is_checked() {
        for u in [
            "http://1.1.1.1/",
            "https://127.0.0.1/",
            "https://10.0.0.1/",
            "https://[::1]/",
            "https://localhost/",
        ] {
            assert!(check_hop(&t(u), false).is_err(), "{u}");
        }
        assert!(!check_hop(&t("https://1.1.1.1/"), false).unwrap().loopback);
        assert!(check_hop(&t("http://127.0.0.1/"), true).unwrap().loopback);
        // the opt-in covers loopback only
        assert!(check_hop(&t("http://10.0.0.1/"), true).is_err());
        assert!(check_hop(&t("http://1.1.1.1/"), true).is_err());
    }

    #[test]
    fn redirect_targets() {
        let base = t("https://h.test/a/b.pdf?x=1");
        for (loc, want) in [
            ("http://o.test/", "http://o.test/"),
            ("//o.test/p", "https://o.test/p"),
            ("/c", "https://h.test:443/c"),
            ("c.pdf", "https://h.test:443/a/c.pdf"),
            ("?y=2", "https://h.test:443/a/b.pdf?y=2"),
        ] {
            assert_eq!(join_location(&base, loc), want, "{loc}");
        }
    }
}
