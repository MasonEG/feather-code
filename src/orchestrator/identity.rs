//! Caller tokens: generation, constant-time comparison and authentication.

use super::*;

pub(super) fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| format!("Cannot create an orchestrator token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compares without stopping at the first difference, so timing does not reveal a token.
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && std::hint::black_box(
            a.bytes()
                .zip(b.bytes())
                .fold(0u8, |acc, (x, y)| acc | (x ^ y)),
        ) == 0
}

impl OrchestratorInner {
    /// Finds the caller by its token. A subagent's token works only while its process is loaded.
    pub(super) fn authenticate(&self, token: &str) -> Result<Caller, String> {
        let mut found = token_eq(token, &self.token).then(Caller::default);
        let (lock, _) = &*self.state;
        for r in &lock.lock().unwrap().subagents {
            if token_eq(token, &r.token) && r.live.is_some() {
                found = Some(Caller {
                    id: Some(r.id.clone()),
                    depth: r.depth,
                });
            }
        }
        found.ok_or_else(|| {
            "Orchestrator token is missing or no longer valid; restart the agent session"
                .to_string()
        })
    }
}
