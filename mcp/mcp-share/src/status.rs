//! `--status` and `--stop`: talk to running daemons over their control line.
use crate::util;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

fn query(sock: &std::path::Path, req: &str) -> Option<Value> {
    let mut s = UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    s.write_all(format!("{{\"mcp_share\":\"{req}\"}}\n").as_bytes())
        .ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

fn sockets() -> Vec<(String, std::path::PathBuf)> {
    let mut v: Vec<_> = std::fs::read_dir(util::runtime_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let name = p.file_name()?.to_str()?.strip_suffix(".sock")?.to_string();
                    Some((name, p))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn mb(kb: u64) -> String {
    format!("{:.1} MB", kb as f64 / 1024.0)
}

pub fn status(as_json: bool) -> i32 {
    let mut all = Vec::new();
    for (key, path) in sockets() {
        match query(&path, "status") {
            Some(v) => all.push(v),
            None => {
                if !as_json {
                    println!("{key}: stale socket (no daemon)");
                }
            }
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&all).unwrap());
        return 0;
    }
    if all.is_empty() {
        println!(
            "no mcp-share daemons running ({})",
            util::runtime_dir().display()
        );
    }
    let (mut tot_d, mut tot_c) = (0u64, 0u64);
    for v in &all {
        let g = |k: &str| v[k].as_u64().unwrap_or(0);
        tot_d += g("rss_kb");
        tot_c += g("child_rss_kb");
        let cmd: Vec<&str> = v["cmd"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        println!(
            "{}  daemon pid {} ({})  server pid {} ({}, {} proc)  up {}s  clients {}{}",
            v["key"].as_str().unwrap_or("?"),
            g("pid"),
            mb(g("rss_kb")),
            g("child_pid"),
            mb(g("child_rss_kb")),
            v["child_tree"].as_array().map(|a| a.len()).unwrap_or(0),
            g("uptime_s"),
            v["clients"].as_array().map(|a| a.len()).unwrap_or(0),
            match v["idle_for_s"].as_u64() {
                Some(s) => format!("  (idle {s}s / {}s)", g("idle_timeout_s")),
                None => String::new(),
            }
        );
        println!("    cmd: {}", cmd.join(" "));
        for c in v["clients"].as_array().into_iter().flatten() {
            println!(
                "    client {} pid {} <- {} {}  inflight {}  idle {}s",
                c["id"],
                c["pid"],
                c["parent_pid"],
                c["parent"].as_str().unwrap_or(""),
                c["inflight"],
                c["idle_s"]
            );
        }
    }
    if !all.is_empty() {
        println!("total: daemons {}, servers {}", mb(tot_d), mb(tot_c));
    }
    0
}

pub fn stop(which: &str) -> i32 {
    let mut n = 0;
    for (key, path) in sockets() {
        let matched = which == "all" || key == which || key.starts_with(&format!("{which}-"));
        if matched && query(&path, "stop").is_some() {
            println!("stopped {key}");
            n += 1;
        }
    }
    if n == 0 {
        eprintln!("mcp-share: no daemon matched {which}");
        return 1;
    }
    0
}
