//! `strays.rs` for systems without /proc: only what stays in the agent's process group is found.

/// Set on Linux to find what left the group; kept so that agents get the same environment everywhere.
pub const VAR: &str = "FEATHER_AGENT_RUN";

pub fn new_mark() -> String {
    std::process::id().to_string()
}

pub struct Stray {
    pub pgid: u32,
}

impl Stray {
    pub fn signal(&self, _sig: i32) {}
}

#[derive(Default)]
pub struct Found {
    pub in_group: bool,
    pub strays: Vec<Stray>,
}

impl Found {
    pub fn any(&self) -> bool {
        self.in_group
    }
}

/// `leader` may have exited but is not reaped yet. macOS leaves such a process out when it looks for the members of a
/// group, and says "not permitted" if there is no other.
#[cfg(unix)]
pub fn find(leader: u32, _mark: &str) -> Found {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    Found {
        in_group: leader > 1 && unsafe { kill(-(leader as i32), 0) } == 0,
        strays: Vec::new(),
    }
}

#[cfg(windows)]
pub fn find(leader: u32, _mark: &str) -> Found {
    Found {
        in_group: crate::platform::group_exists(leader),
        strays: Vec::new(),
    }
}
