//! Memory of process trees, read straight from /proc (Linux). Totals use PSS (proportional set size): a shared
//! library counts once across the processes that map it, so sums are not inflated the way RSS sums are.

use std::collections::HashMap;

pub struct ProcTable {
    children: HashMap<u32, Vec<u32>>,
    rss_kb: HashMap<u32, u64>,
}

impl ProcTable {
    pub fn read() -> ProcTable {
        let page_kb = 4u64; // x86_64 and aarch64 Linux default
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut rss_kb = HashMap::new();
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
                // Fields after the command name, which is in parentheses and may contain spaces.
                let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else { continue };
                let f: Vec<&str> = rest.split(' ').collect();
                let ppid: u32 = f.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let rss: u64 = f.get(21).and_then(|s| s.parse().ok()).unwrap_or(0);
                children.entry(ppid).or_default().push(pid);
                rss_kb.insert(pid, rss * page_kb);
            }
        }
        ProcTable { children, rss_kb }
    }

    /// Processes whose command line contains both words, children of matching processes excluded.
    pub fn matching(&self, a: &str, b: &str) -> Vec<u32> {
        let mut v = Vec::new();
        for pid in self.rss_kb.keys() {
            if let Ok(c) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                let c = String::from_utf8_lossy(&c);
                if c.contains(a) && c.contains(b) {
                    v.push(*pid);
                }
            }
        }
        let set: std::collections::HashSet<u32> = v.iter().copied().collect();
        v.retain(|p| !self.children.iter().any(|(pp, c)| set.contains(pp) && c.contains(p)));
        v
    }

    pub fn tree_rss_kb(&self, root: u32) -> u64 {
        let mut total = 0;
        let mut stack = vec![root];
        while let Some(p) = stack.pop() {
            total += pss_kb(p).or_else(|| self.rss_kb.get(&p).copied()).unwrap_or(0);
            if let Some(c) = self.children.get(&p) {
                stack.extend(c);
            }
        }
        total
    }
}

/// Proportional set size of one process, if the kernel lets us read it.
fn pss_kb(pid: u32) -> Option<u64> {
    let t = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    t.lines().find(|l| l.starts_with("Pss:"))?.split_whitespace().nth(1)?.parse().ok()
}
