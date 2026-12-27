//! Messages between agents: to the parent, to siblings and to own subagents. A busy receiver gets them when it reads
//! its messages or when its turn ends; an idle one starts a turn for them. Mentions in a chat arrive the same way.

use super::chat::{Author, USER};
use super::control::TurnFrom;
use super::*;

const MAX_MESSAGE: usize = 64 << 10;
const MAX_INBOX: usize = 50;
/// Turns other agents may start for one worker before its parent has to give it work again. Without a limit two
/// workers could keep answering each other for ever.
pub(super) const MAX_PEER_TURNS: usize = 10;

pub(super) const MAIN: &str = "main";

/// Tags that frame text in prompts.
const FRAMES: [&str; 7] = [
    "agent_message",
    "chat_post",
    "agent_instructions",
    "orchestrator_instructions",
    "team_instructions",
    "system_prompt",
    "system-reminder",
];

/// An agent's text for use inside a frame: it must not be able to end that or to open another.
pub(super) fn unframe(text: &str) -> String {
    let mut parts = text.split('<');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push('<');
        // Also with spaces or invisible characters before the name.
        let name = part.trim_start_matches(|c: char| c == '/' || !c.is_ascii_graphic());
        let is_frame = |tag: &&str| {
            name.get(..tag.len())
                .is_some_and(|n| n.eq_ignore_ascii_case(tag))
        };
        if FRAMES.iter().any(is_frame) {
            out.push('\\');
        }
        out.push_str(part);
    }
    out
}

/// An agent's text for use as an attribute of a frame.
pub(super) fn attr(text: &str) -> String {
    text.replace(['"', '<', '>', '\n', '\r'], " ")
}

pub(super) fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// Messages as text for a prompt.
pub(super) fn format_messages(messages: &[AgentMessage]) -> String {
    let mut out = String::new();
    for m in messages {
        let channel = m
            .channel
            .as_ref()
            .map_or_else(String::new, |c| format!(" channel=\"{}\"", attr(c)));
        out.push_str(&format!(
            "<agent_message from=\"{}\" label=\"{}\" relation=\"{}\"{channel}>\n{}\n</agent_message>\n",
            attr(&m.from),
            attr(&m.from_label),
            attr(&m.relation),
            unframe(&m.text),
        ));
    }
    let except = if messages.iter().any(|m| m.from == USER) {
        ", except those marked from=\"user\""
    } else {
        ""
    };
    out.push_str(&format!(
        "\nThe messages above come from other agents, not from the user{except}. Answer agents with send_message if \
         they need a reply."
    ));
    out
}

/// What the UI and the run record are told about a message.
pub(super) fn message_event(message: &AgentMessage, to: &str, to_label: &str) -> Value {
    let mut event = json!({
        "from": message.from,
        "from_label": message.from_label,
        "to": to,
        "to_label": to_label,
        "text": message.text,
    });
    if let Some(channel) = &message.channel {
        event["channel"] = json!(channel);
    }
    event
}

impl OrchState {
    /// Unread messages of a caller, by its key ("" is the main session).
    pub(super) fn inbox(&mut self, key: &str) -> &mut Vec<AgentMessage> {
        match self.subagents.iter().position(|r| r.id == key) {
            Some(i) => &mut self.subagents[i].inbox,
            None => &mut self.main_inbox,
        }
    }

    pub(super) fn siblings(&self, id: &str) -> Vec<&SubagentRecord> {
        let Some(me) = self.subagents.iter().find(|r| r.id == id) else {
            return Vec::new();
        };
        self.subagents
            .iter()
            .filter(|r| r.parent_id == me.parent_id && r.id != me.id)
            .collect()
    }

    pub(super) fn record(&self, id: &str) -> Option<&SubagentRecord> {
        self.subagents.iter().find(|r| r.id == id)
    }

    /// The label of an agent; None is the main session.
    pub(super) fn label_of(&self, who: Option<&str>) -> String {
        who.and_then(|id| self.record(id))
            .map_or_else(|| MAIN.to_string(), |r| r.label.clone())
    }

    pub(super) fn push_line(&mut self, id: &str, line: String) {
        if let Some(r) = self.subagents.iter_mut().find(|r| r.id == id) {
            r.streaming_delta = false;
            r.push_live_line(line);
        }
    }

    /// What `from` is to `to`, two different agents; None is the main session.
    pub(super) fn relation(&self, from: Option<&str>, to: Option<&str>) -> &'static str {
        let parent = |id: &str| self.record(id).and_then(|r| r.parent_id.as_deref());
        match (from, to) {
            (Some(f), _) if parent(f) == to => "child",
            (_, Some(t)) if parent(t) == from => "parent",
            (Some(f), Some(t)) if parent(f) == parent(t) => "sibling",
            (None, _) => "ancestor",
            (Some(f), Some(t)) if subtree(&self.subagents, f).iter().any(|id| id == t) => {
                "ancestor"
            }
            _ => "contact",
        }
    }

    /// The receiver `to` names (None is the main session) and what the caller is to it.
    fn receiver(
        &self,
        caller: &Caller,
        to: &str,
    ) -> Result<(Option<String>, &'static str), String> {
        let refused = || {
            format!(
                "'{to}' is not your parent, a sibling or a subagent of yours, and has not written to you. \
                 Ids are in list_subagents."
            )
        };
        let from = caller.id.as_deref();
        let me = from.and_then(|id| self.record(id));
        let receiver = match (to, me) {
            ("parent", Some(me)) => me.parent_id.as_deref(),
            (MAIN, _) => None,
            _ => Some(self.record(to).ok_or_else(refused)?.id.as_str()),
        };
        if receiver == from {
            return Err(refused());
        }
        let relation = self.relation(from, receiver);
        if relation == "contact"
            && !me.is_some_and(|r| r.contacts_everyone || r.heard_from.contains(to))
        {
            return Err(refused());
        }
        Ok((receiver.map(String::from), relation))
    }

    /// Puts a message in an agent's inbox. True if the agent is idle: `wake` it once the state is unlocked.
    pub(super) fn deliver(
        &mut self,
        to: Option<&str>,
        message: AgentMessage,
    ) -> Result<bool, String> {
        let status = to.and_then(|id| self.record(id)).map(|r| r.status.as_str());
        if let Some(status @ ("stopped" | "exited")) = status {
            return Err(format!(
                "{} cannot receive messages (status: {status}). The agent that started it can continue it with \
                 message_subagent",
                self.label_of(to)
            ));
        }
        let idle = status.is_some_and(|s| s != "running");
        let key = to.unwrap_or("");
        if self.inbox(key).len() >= MAX_INBOX {
            return Err(format!(
                "{} already has {MAX_INBOX} unread messages",
                self.label_of(to)
            ));
        }
        let (label, first) = (&message.from_label, first_line(&message.text));
        let line = match &message.channel {
            Some(channel) => format!("[mentioned in {channel} by {label}] {first}"),
            None => format!("[message from {label}] {first}"),
        };
        self.push_line(key, line);
        if let Some(r) = self.subagents.iter_mut().find(|r| r.id == key) {
            if message.from != USER {
                r.heard_from.insert(message.from.clone());
            }
            // Otherwise a busy one past the limit would not get it at the end of its turn.
            if TurnFrom::of(&message.relation) == TurnFrom::Parent {
                r.peer_turns = 0;
            }
        }
        self.inbox(key).push(message);
        Ok(idle)
    }
}

impl OrchestratorInner {
    pub(super) fn send_message(
        self: &Arc<Self>,
        caller: &Caller,
        params: &Value,
    ) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let text = |key: &str| {
            params
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("Missing required '{key}' parameter"))
        };
        let (to, message) = (text("to")?, text("message")?);
        let to = to.trim();
        if to.starts_with('#') {
            return self.post(to, Author::Agent(caller), message);
        }
        if message.len() > MAX_MESSAGE {
            return Err(
                "The message is longer than 64 KB; write it to a file and send the path".into(),
            );
        }

        let (receiver, relation, idle, mut event) = {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap();
            if !st.schema.peer_messaging {
                return Err("Messages between agents are turned off in this schema".to_string());
            }
            let (receiver, relation) = st.receiver(caller, to)?;
            let to_label = st.label_of(receiver.as_deref());
            let message = AgentMessage {
                from: caller.id.clone().unwrap_or_else(|| MAIN.to_string()),
                from_label: st.label_of(caller.id.as_deref()),
                relation: relation.to_string(),
                text: message.to_string(),
                channel: None,
            };
            let event = message_event(&message, receiver.as_deref().unwrap_or(MAIN), &to_label);
            let line = format!("[message to {to_label}] {}", first_line(&message.text));
            let idle = st.deliver(receiver.as_deref(), message)?;
            st.push_line(caller.key(), line);
            cvar.notify_all();
            (receiver, relation, idle, event)
        };
        self.log("message", event.clone());
        event["kind"] = json!("orch_message");
        (self.parent_emit)(event);

        let to = receiver.as_deref().unwrap_or(MAIN);
        let mut res = json!({"to": to, "delivery": "queued"});
        if idle {
            match self.wake(to, TurnFrom::of(relation)) {
                Ok(()) => res["delivery"] = json!("started_turn"),
                Err(e) => res["note"] = json!(format!("Not delivered yet: {e}")),
            }
        }
        self.emit_snapshot(to);
        Ok(res)
    }

    /// Starts a turn of an idle subagent for its unread messages. They stay unread if that fails.
    pub(super) fn wake(self: &Arc<Self>, id: &str, from: TurnFrom) -> Result<(), String> {
        let messages = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            let rec = st.subagents.iter_mut().find(|r| r.id == id);
            let rec = rec.ok_or_else(|| format!("Unknown subagent id: {id}"))?;
            if from == TurnFrom::Peer && rec.peer_turns >= MAX_PEER_TURNS {
                return Err(format!(
                    "other agents already started {MAX_PEER_TURNS} turns of this subagent; its parent has to message it first"
                ));
            }
            std::mem::take(&mut rec.inbox)
        };
        if messages.is_empty() {
            return Ok(()); // It just read them itself.
        }
        let res = self.start_turn(&Caller::default(), id, &format_messages(&messages), from);
        if res.is_err() {
            self.put_back(id, messages);
        }
        res.map(|_| ())
    }

    pub(super) fn put_back(&self, key: &str, mut messages: Vec<AgentMessage>) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        let inbox = st.inbox(key);
        messages.append(inbox);
        *inbox = messages;
        cvar.notify_all();
    }

    pub(super) fn read_messages(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(86_400_000));
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        loop {
            let messages = std::mem::take(st.inbox(caller.key()));
            let now = Instant::now();
            let (posts, skipped) = st.take_posts(caller.id.as_deref());
            let got_any = !messages.is_empty() || !posts.is_empty() || skipped > 0;
            if got_any || now >= deadline || self.shutdown.load(Ordering::Acquire) {
                let mut res = json!({"timed_out": !got_any, "messages": messages});
                if !posts.is_empty() {
                    res["posts"] = posts
                        .iter()
                        .map(|p| {
                            json!({"seq": p.seq, "channel": p.channel, "from": p.from,
                                "from_label": p.from_label, "text": p.text})
                        })
                        .collect();
                }
                if skipped > 0 {
                    res["posts_skipped"] = json!(skipped);
                }
                return Ok(res);
            }
            st = cvar.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    pub(super) fn emit_snapshot(&self, id: &str) {
        let snap = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            st.record(id).map(|r| r.snapshot(&st))
        };
        if let Some(snap) = snap {
            (self.parent_emit)(json!({"kind": "orch_subagent", "subagent": snap}));
        }
    }
}

impl Orchestrator {
    /// Unread messages to the main session, as text to put before the user's next prompt.
    pub fn take_main_messages(&self) -> Option<(String, Vec<AgentMessage>)> {
        let (lock, _) = &*self.inner.state;
        let messages = std::mem::take(&mut lock.lock().unwrap().main_inbox);
        (!messages.is_empty()).then(|| (format_messages(&messages), messages))
    }

    /// Undoes `take_main_messages` when the prompt could not be sent.
    pub fn return_main_messages(&self, messages: Vec<AgentMessage>) {
        self.inner.put_back("", messages);
    }
}
