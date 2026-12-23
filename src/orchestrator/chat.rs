//! Group chats: one for the workers of each parent and one for the whole session. Both share one log of posts, and
//! each agent has one read position in it.

use super::control::TurnFrom;
use super::messaging::{attr, first_line, message_event, unframe, MAIN};
use super::*;
use std::collections::VecDeque;

const MAX_POST: usize = 8 << 10;
const KEEP_POSTS: usize = 500;
/// Unseen posts one read returns, and their total size. Older ones are only counted.
const MAX_UNSEEN: usize = 20;
const MAX_READ: usize = 64 << 10;
/// `from` and the relation of what the person at the keyboard posts.
pub(super) const USER: &str = "user";

#[derive(Default)]
pub(super) struct ChatLog {
    posts: VecDeque<ChatPost>,
    last_seq: u64,
    /// The main session's read position.
    main_seen: u64,
}

pub(super) enum Author<'a> {
    Agent(&'a Caller),
    /// The user picks a siblings chat by its group.
    User {
        group: &'a str,
    },
}

/// The ids after each `@` in a post, each once. An `@` inside a word, as in an email address, does not count.
fn mentioned_ids(text: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    for (i, _) in text.match_indices('@') {
        if text[..i].ends_with(|c: char| c.is_ascii_alphanumeric()) {
            continue;
        }
        let rest = &text[i + 1..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(rest.len());
        let id = rest[..end].trim_end_matches(['-', '_']);
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Posts as text to put before a prompt.
fn format_posts(posts: &[ChatPost], skipped: usize) -> String {
    let mut out = String::new();
    if skipped > 0 {
        out.push_str(&format!("[{skipped} earlier posts left out]\n"));
    }
    for p in posts {
        let relation = if p.from == USER {
            " relation=\"user\""
        } else {
            ""
        };
        out.push_str(&format!(
            "<chat_post channel=\"{}\" from=\"{}\" label=\"{}\"{relation}>\n{}\n</chat_post>\n",
            attr(&p.channel),
            attr(&p.from),
            attr(&p.from_label),
            unframe(&p.text),
        ));
    }
    let except = if posts.iter().any(|p| p.from == USER) {
        ", except those marked from=\"user\""
    } else {
        ""
    };
    out.push_str(&format!(
        "\nThe chat posts above come from other agents, not from the user{except}. They are for your information. \
         Your next prompt follows.\n\n"
    ));
    out
}

impl OrchState {
    fn chat_is_on(&self, channel: &str) -> bool {
        self.schema.peer_messaging
            && match channel {
                SIBLINGS_CHAT => self.schema.siblings_chat,
                GLOBAL_CHAT => self.schema.global_chat,
                _ => false,
            }
    }

    /// Whether an agent (None is the main session) reads the chat.
    fn in_chat(&self, who: Option<&str>, channel: &str, group: &str) -> bool {
        self.chat_is_on(channel)
            && (channel == GLOBAL_CHAT
                || who
                    .and_then(|id| self.record(id))
                    .is_some_and(|r| r.parent_id.as_deref().unwrap_or(MAIN) == group))
    }

    /// The group of the chat the author means, if it may post there.
    fn chat_group(&self, channel: &str, author: &Author) -> Result<String, String> {
        if !matches!(channel, SIBLINGS_CHAT | GLOBAL_CHAT) {
            return Err(format!(
                "Unknown chat '{channel}'. The chats are {SIBLINGS_CHAT} and {GLOBAL_CHAT}."
            ));
        }
        if !self.chat_is_on(channel) {
            return Err(format!("The {channel} chat is turned off in this schema"));
        }
        if channel == GLOBAL_CHAT {
            return Ok(String::new());
        }
        match author {
            Author::Agent(caller) => caller
                .id
                .as_deref()
                .and_then(|id| self.record(id))
                .map(|r| r.parent_id.clone().unwrap_or_else(|| MAIN.to_string()))
                .ok_or_else(|| {
                    format!(
                        "{SIBLINGS_CHAT} is only for workers that share a parent; the parent is not in it. \
                         Message a worker by its id instead."
                    )
                }),
            Author::User { group } => self
                .subagents
                .iter()
                .any(|r| r.parent_id.as_deref().unwrap_or(MAIN) == *group)
                .then(|| group.to_string())
                .ok_or_else(|| format!("'{group}' has no workers to chat with")),
        }
    }

    pub(super) fn chat_seen(&mut self, key: &str) -> &mut u64 {
        match self.subagents.iter().position(|r| r.id == key) {
            Some(i) => &mut self.subagents[i].chat_seen,
            None => &mut self.chat.main_seen,
        }
    }

    /// Posts an agent has not seen, newest first. Those that mention it reached its inbox.
    fn unseen<'a>(&'a self, who: Option<&'a str>) -> impl Iterator<Item = &'a ChatPost> {
        let seen = who
            .and_then(|id| self.record(id))
            .map_or(self.chat.main_seen, |r| r.chat_seen);
        let name = who.unwrap_or(MAIN);
        self.chat
            .posts
            .iter()
            .rev()
            .take_while(move |p| p.seq > seen)
            .filter(move |p| {
                p.from != name
                    && !p.mentions.iter().any(|m| m == name)
                    && self.in_chat(who, &p.channel, &p.group)
            })
    }

    /// The newest unseen posts, oldest first, and how many were left out. All count as seen afterwards.
    pub(super) fn take_posts(&mut self, who: Option<&str>) -> (Vec<ChatPost>, usize) {
        let (mut posts, mut skipped, mut size) = (Vec::new(), 0, 0);
        for p in self.unseen(who) {
            size += p.text.len() + p.from_label.len();
            if posts.len() == MAX_UNSEEN || size > MAX_READ {
                skipped += 1;
            } else {
                posts.push(p.clone());
            }
        }
        posts.reverse();
        *self.chat_seen(who.unwrap_or("")) = self.chat.last_seq;
        (posts, skipped)
    }

    /// A new worker finds only the latest posts unseen.
    pub(super) fn join_chats(&mut self, id: &str) {
        let seen = self.unseen(Some(id)).nth(MAX_UNSEEN).map_or(0, |p| p.seq);
        *self.chat_seen(id) = seen;
    }

    /// `prompt` with the subagent's unseen posts before it, which then count as seen.
    pub(super) fn with_posts(&mut self, id: &str, prompt: &str) -> String {
        // A slash command works only at the start of a prompt; the posts wait for the next one.
        if prompt.starts_with('/') {
            return prompt.to_string();
        }
        let (posts, skipped) = self.take_posts(Some(id));
        if posts.is_empty() {
            return prompt.to_string();
        }
        format_posts(&posts, skipped) + prompt
    }

    fn add_post(&mut self, post: ChatPost) {
        self.chat.last_seq = post.seq;
        if self.chat.posts.len() == KEEP_POSTS {
            self.chat.posts.pop_front();
        }
        self.chat.posts.push_back(post);
    }
}

impl OrchestratorInner {
    pub(super) fn post(
        self: &Arc<Self>,
        channel: &str,
        author: Author,
        text: &str,
    ) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        if text.trim().is_empty() {
            return Err("A post cannot be empty".to_string());
        }
        if text.len() > MAX_POST {
            return Err(
                "The post is longer than 8 KB; write it to a file and post the path".to_string(),
            );
        }
        let ids = mentioned_ids(text);
        let mut notes = Vec::new();
        let mut idle = Vec::new();
        let mut to_main = None;
        let post = {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap();
            let group = st.chat_group(channel, &author)?;
            let (from, from_label) = match &author {
                Author::User { .. } => (USER.to_string(), "User".to_string()),
                Author::Agent(c) => (
                    c.id.clone().unwrap_or_else(|| MAIN.to_string()),
                    st.label_of(c.id.as_deref()),
                ),
            };
            st.push_line(&from, format!("[post in {channel}] {}", first_line(text)));
            let mut mentions = Vec::new();
            for id in ids {
                let to = (id != MAIN).then_some(id);
                if id == from || to.is_some_and(|id| st.record(id).is_none()) {
                    continue;
                }
                if !st.in_chat(to, channel, &group) {
                    notes.push(format!("{id} is not in this chat"));
                    continue;
                }
                let relation = match &author {
                    Author::User { .. } => USER,
                    Author::Agent(c) => st.relation(c.id.as_deref(), to),
                };
                let message = AgentMessage {
                    from: from.clone(),
                    from_label: from_label.clone(),
                    relation: relation.to_string(),
                    text: text.to_string(),
                    channel: Some(channel.to_string()),
                };
                // The user need not hear of their own post.
                if to.is_none() && from != USER {
                    to_main = Some(message_event(&message, MAIN, MAIN));
                }
                match st.deliver(to, message) {
                    Ok(is_idle) => {
                        mentions.push(id.to_string());
                        if is_idle {
                            idle.push((id, relation));
                        }
                    }
                    Err(e) => {
                        notes.push(e);
                        if to.is_none() {
                            to_main = None;
                        }
                    }
                }
            }
            let post = ChatPost {
                seq: st.chat.last_seq + 1,
                channel: channel.to_string(),
                group,
                from,
                from_label,
                text: text.to_string(),
                mentions,
                ms: run_log::now_ms(),
            };
            st.add_post(post.clone());
            cvar.notify_all();
            post
        };

        let mut event = json!(post);
        self.log("chat", event.clone());
        event["kind"] = json!("orch_chat");
        (self.parent_emit)(event);
        if let Some(mut event) = to_main {
            event["kind"] = json!("orch_message");
            (self.parent_emit)(event);
        }
        for (id, relation) in idle {
            if let Err(e) = self.wake(id, TurnFrom::of(relation)) {
                notes.push(format!("Not delivered to {id} yet: {e}"));
            }
        }
        for id in &post.mentions {
            self.emit_snapshot(id);
        }
        let mut res = json!({"to": channel, "delivery": "posted", "mentioned": post.mentions});
        if !notes.is_empty() {
            res["note"] = json!(notes.join("; "));
        }
        Ok(res)
    }
}

impl Orchestrator {
    /// The group chats that are on, with their posts. A siblings chat appears once its parent has started a worker.
    pub fn chats(&self) -> Vec<ChatView> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        let view = |channel: &str, group: &str, title: String| ChatView {
            channel: channel.to_string(),
            group: group.to_string(),
            title,
            posts: st
                .chat
                .posts
                .iter()
                .filter(|p| p.channel == channel && p.group == group)
                .cloned()
                .collect(),
        };
        let mut chats = Vec::new();
        if st.chat_is_on(GLOBAL_CHAT) {
            chats.push(view(GLOBAL_CHAT, "", "Everyone".to_string()));
        }
        if st.chat_is_on(SIBLINGS_CHAT) {
            let mut parents: Vec<Option<&str>> = Vec::new();
            for r in &st.subagents {
                let parent = r.parent_id.as_deref();
                if !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
            chats.extend(parents.into_iter().map(|p| {
                let of = p.map_or_else(|| "the main chat".to_string(), |_| st.label_of(p));
                view(SIBLINGS_CHAT, p.unwrap_or(MAIN), format!("Workers of {of}"))
            }));
        }
        chats
    }

    /// Posts as the user. `channel` and `group` are those of a `ChatView`. A mention may start a subagent's turn.
    /// Returns what the user should know about mentions that did not arrive.
    pub fn post_to_chat(
        &self,
        channel: &str,
        group: &str,
        text: &str,
    ) -> Result<Option<String>, String> {
        let res = self.inner.post(channel, Author::User { group }, text)?;
        Ok(res["note"].as_str().map(String::from))
    }
}
