//! Group chats: one for the workers of each parent and one for the whole session. Both share one log of posts, and
//! each agent has one read position in it.

use super::*;

impl Orchestrator {
    /// The group chats that are on, with their posts. A siblings chat appears once its parent has started a worker.
    pub fn chats(&self) -> Vec<ChatView> {
        Vec::new()
    }

    /// Posts as the user. `channel` and `group` are those of a `ChatView`.
    pub fn post_to_chat(&self, _channel: &str, _group: &str, _text: &str) -> Result<(), String> {
        Err("Not implemented".to_string())
    }
}
