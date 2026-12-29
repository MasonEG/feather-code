//! Context window discovery, token accounting, and the pieces of in-place compaction for
//! OpenAI-compatible API backends (including local servers such as `llama.cpp`).
//! `api.rs` decides when to compact and sends the requests.

use crate::handoff::{self, Entry};
use crate::platform;
use serde_json::{json, Value};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::Stdio;

/// Default auto-compaction threshold as a percentage of the endpoint's context window.
/// Leaves ~25% headroom for tool outputs and generation before compacting.
pub const DEFAULT_COMPACT_AT_PCT: u8 = 75;

/// Presets offered in the Connections Manager dropdown.
/// `None` uses [`DEFAULT_COMPACT_AT_PCT`]; `Some(0)` disables automatic compaction.
pub const COMPACT_PCT_CHOICES: &[(Option<u8>, &str)] = &[
    (None, "Auto (75%)"),
    (Some(60), "60%"),
    (Some(70), "70%"),
    (Some(75), "75%"),
    (Some(80), "80%"),
    (Some(85), "85%"),
    (Some(90), "90%"),
    (Some(0), "Off"),
];

const MIN_CONTEXT_WINDOW: u64 = 1024;
const MIN_TOOL_CAP_BYTES: usize = 8 * 1024;
const MIN_BYTES_PER_TOKEN: f64 = 1.8;
const MAX_BYTES_PER_TOKEN: f64 = 4.5;
const DEFAULT_BYTES_PER_TOKEN: f64 = 3.0;
/// Charged for an image until the server has counted it. Its base64 length says nothing about its tokens.
const IMAGE_TOKENS: u64 = 1600;
/// Tool results up to this size stay when old ones are dropped: a stub would save next to nothing.
const PRUNE_MIN_BYTES: usize = 400;
const CONTEXT_OPEN: &str = "<compacted_context>";
const CONTEXT_CLOSE: &str = "</compacted_context>";

/// Parses a user-entered context window value such as `"65536"`, `"65,536"`, `"64k"`, or `"1m"`.
/// Blank or `"auto"` returns `Ok(None)` (auto-detect).
pub fn parse_context_window(raw: &str) -> Result<Option<u64>, String> {
    let cleaned = raw.trim().replace([',', '_'], "");
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    let lower = cleaned.to_ascii_lowercase();
    let (num_str, mult) = if let Some(s) = lower.strip_suffix("ki") {
        (s, 1024.0)
    } else if let Some(s) = lower.strip_suffix('k') {
        (s, 1000.0)
    } else if let Some(s) = lower.strip_suffix("mi") {
        (s, 1024.0 * 1024.0)
    } else if let Some(s) = lower.strip_suffix('m') {
        (s, 1_000_000.0)
    } else {
        (lower.as_str(), 1.0)
    };
    let val: f64 = num_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid context window: '{raw}'"))?;
    if !val.is_finite() || val <= 0.0 {
        return Err("Context window must be a positive number".into());
    }
    let tokens = (val * mult).round() as u64;
    if tokens < MIN_CONTEXT_WINDOW {
        return Err(format!(
            "Context window must be at least {MIN_CONTEXT_WINDOW} tokens"
        ));
    }
    Ok(Some(tokens))
}

/// Computes the token count at which automatic compaction triggers (`0` = disabled).
pub fn compact_threshold(window: u64, compact_at_pct: Option<u8>) -> u64 {
    if window < MIN_CONTEXT_WINDOW * 2 || compact_at_pct == Some(0) {
        return 0;
    }
    let pct = compact_at_pct
        .unwrap_or(DEFAULT_COMPACT_AT_PCT)
        .clamp(30, 95);
    window.saturating_mul(pct as u64) / 100
}

/// Target token budget for verbatim recent messages kept after episodic compaction.
/// Keeping ~25% of the window leaves generous KV-cache prefix runway before compacting again.
pub fn tail_budget_tokens(window: u64, threshold: u64) -> u64 {
    if window == 0 {
        return 12_000;
    }
    let quarter = window / 4;
    let half_thresh = if threshold > 0 {
        threshold / 2
    } else {
        window / 3
    };
    quarter.min(half_thresh).max(2_048)
}

/// Per-tool output byte cap scaled to the endpoint's context window so a single tool call
/// cannot jump over the remaining headroom. Keeps head + tail so errors at the end survive.
pub fn cap_tool_output(s: String, context_window: u64, default_max: usize) -> String {
    let limit = if context_window >= MIN_CONTEXT_WINDOW {
        // ~15% of context window at ~3 bytes/token, clamped between 8 KiB and default_max.
        let scaled = (context_window as usize).saturating_mul(9) / 20;
        scaled.clamp(MIN_TOOL_CAP_BYTES, default_max)
    } else {
        default_max
    };
    truncate_head_tail(s, limit)
}

pub fn truncate_head_tail(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    if max_bytes < 128 {
        let cut = s.floor_char_boundary(max_bytes);
        return s[..cut].to_string();
    }
    let head_budget = max_bytes * 7 / 10;
    let tail_budget = max_bytes - head_budget;
    let head_end = s.floor_char_boundary(head_budget);
    let tail_start = s.ceil_char_boundary(s.len().saturating_sub(tail_budget));
    if tail_start <= head_end {
        return s;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n… [truncated {omitted} bytes] …\n{}",
        &s[..head_end],
        &s[tail_start..]
    )
}

/// Text bytes and image count of a message list. Image data is left out of the bytes.
fn measure(messages: &[Value]) -> (usize, u64) {
    let mut bytes = 0;
    let mut images = 0;
    for msg in messages {
        bytes += serde_json::to_vec(msg).map_or(0, |v| v.len());
        for part in msg["content"].as_array().into_iter().flatten() {
            if let Some(url) = part["image_url"]["url"].as_str() {
                bytes = bytes.saturating_sub(url.len());
                images += 1;
            }
        }
    }
    (bytes, images)
}

/// Size of the messages without image data.
pub fn text_bytes(messages: &[Value]) -> usize {
    measure(messages).0
}

pub fn has_images(messages: &[Value]) -> bool {
    measure(messages).1 > 0
}

/// What the server counted for the newest accepted request.
#[derive(Clone, Debug)]
struct Counted {
    model: String,
    /// Prompt and reply.
    tokens: u64,
    /// Leading messages of the history that `tokens` covers.
    messages: usize,
    overhead_bytes: usize,
}

/// Knows how many tokens a chat takes: the server's own count for what it has seen, and an
/// estimate for what was added since. The estimate learns its bytes per token from the server.
#[derive(Clone, Debug)]
pub struct TokenMeter {
    bytes_per_token: f64,
    counted: Option<Counted>,
    /// No automatic compaction below this, after one that could not free enough.
    hold_until: u64,
}

impl Default for TokenMeter {
    fn default() -> Self {
        Self {
            bytes_per_token: DEFAULT_BYTES_PER_TOKEN,
            counted: None,
            hold_until: 0,
        }
    }
}

impl TokenMeter {
    /// Learns from a request of `request_bytes` that the server counted as `prompt_tokens`.
    pub fn observe(&mut self, request_bytes: usize, prompt_tokens: u64) {
        if prompt_tokens < 256 || request_bytes < 512 {
            return;
        }
        let observed = (request_bytes as f64 / prompt_tokens as f64)
            .clamp(MIN_BYTES_PER_TOKEN, MAX_BYTES_PER_TOKEN);
        self.bytes_per_token = self.bytes_per_token * 0.35 + observed * 0.65;
    }

    /// Records the server's count for the first `messages` of the history and its reply to them.
    pub fn record(&mut self, model: &str, tokens: u64, messages: usize, overhead_bytes: usize) {
        self.counted = Some(Counted {
            model: model.into(),
            tokens,
            messages,
            overhead_bytes,
        });
    }

    /// The history changed other than by growing.
    pub fn forget_count(&mut self) {
        self.counted = None;
    }

    /// The server refused a request over `window`, so an estimate below that was too low.
    pub fn refused(&mut self, estimate: u64, window: u64) {
        self.counted = None;
        if window > 0 && estimate <= window {
            let ratio = estimate.max(1) as f64 / (window + 1) as f64;
            self.bytes_per_token = (self.bytes_per_token * ratio).max(1.0);
        }
    }

    pub fn hold_until(&self) -> u64 {
        self.hold_until
    }

    pub fn set_hold(&mut self, tokens: u64) {
        self.hold_until = tokens;
    }

    pub fn estimate_bytes(&self, bytes: usize) -> u64 {
        ((bytes as f64) / self.bytes_per_token).ceil() as u64
    }

    pub fn bytes_for_tokens(&self, tokens: u64) -> usize {
        ((tokens as f64) * self.bytes_per_token).floor() as usize
    }

    pub fn estimate_messages(&self, messages: &[Value]) -> u64 {
        let (bytes, images) = measure(messages);
        self.estimate_bytes(bytes) + images * IMAGE_TOKENS
    }

    /// Tokens of a request with this history. `overhead_bytes` is the system prompt and tool schemas.
    pub fn estimate(&self, model: &str, messages: &[Value], overhead_bytes: usize) -> u64 {
        if let Some(c) = &self.counted {
            // The reply follows the messages that were counted.
            let known = c.messages + 1;
            if c.model == model && known <= messages.len() {
                return (c.tokens
                    + self.estimate_bytes(overhead_bytes)
                    + self.estimate_messages(&messages[known..]))
                .saturating_sub(self.estimate_bytes(c.overhead_bytes));
            }
        }
        self.estimate_bytes(overhead_bytes + 256) + self.estimate_messages(messages)
    }
}

/// The context window of the model in use, from the settings, the server and its refusals.
#[derive(Clone, Debug, Default)]
pub struct WindowState {
    configured: Option<u64>,
    detected: Option<(String, u64)>,
    /// From an overflow error. It caps the others until one of them changes.
    learned: Option<(String, u64)>,
}

impl WindowState {
    pub fn new(configured: Option<u64>, model: &str, detected: Option<u64>) -> Self {
        let mut state = Self::default();
        state.configure(configured);
        if let Some(n) = detected {
            state.detect(model, n);
        }
        state
    }

    fn of(slot: &Option<(String, u64)>, model: &str) -> Option<u64> {
        slot.as_ref().filter(|(m, _)| m == model).map(|(_, n)| *n)
    }

    /// The window for `model`, or 0 if it is not known.
    pub fn tokens(&self, model: &str) -> u64 {
        let stated = self.configured.or_else(|| Self::of(&self.detected, model));
        match (stated, Self::of(&self.learned, model)) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b).unwrap_or(0),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.configured.is_some()
    }

    pub fn is_detected(&self, model: &str) -> bool {
        Self::of(&self.detected, model).is_some()
    }

    pub fn configure(&mut self, tokens: Option<u64>) {
        let tokens = tokens.filter(|&n| n >= MIN_CONTEXT_WINDOW);
        if tokens != self.configured {
            self.configured = tokens;
            // Clearing the field says nothing new about the server.
            if tokens.is_some() {
                self.learned = None;
            }
        }
    }

    pub fn detect(&mut self, model: &str, tokens: u64) {
        if tokens < MIN_CONTEXT_WINDOW {
            return;
        }
        let new = Some((model.to_string(), tokens));
        if self.detected != new {
            // A server that restarted with another window makes an old refusal moot.
            if self.is_detected(model) {
                self.learned = None;
            }
            self.detected = new;
        }
    }

    pub fn learn(&mut self, model: &str, tokens: u64) {
        let known = self.tokens(model);
        if tokens >= MIN_CONTEXT_WINDOW && (known == 0 || tokens < known) {
            self.learned = Some((model.to_string(), tokens));
        }
    }
}

// ---------------------------------------------------------------- context window discovery

/// Strips a trailing `/v1` or `/api/v1` suffix to derive the server root for `llama.cpp` endpoints
/// like `/props`.
pub fn server_root_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some(root) = trimmed.strip_suffix("/api/v1") {
        root.to_string()
    } else if let Some(root) = trimmed.strip_suffix("/v1") {
        root.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extracts a live runtime context window from a `/v1/models` JSON payload, preferring
/// `preferred_model` when present.
pub fn extract_models_context_window(models_json: &Value, preferred_model: &str) -> Option<u64> {
    let arr = models_json["data"]
        .as_array()
        .or_else(|| models_json.as_array())?;
    let candidate = if !preferred_model.trim().is_empty() {
        arr.iter()
            .find(|m| {
                m["id"].as_str() == Some(preferred_model.trim())
                    || m["name"].as_str() == Some(preferred_model.trim())
            })
            .or_else(|| (arr.len() == 1).then(|| &arr[0]))
    } else {
        arr.first()
    }?;
    extract_context_from_model_obj(candidate)
}

/// Whether a `/v1/models` payload comes from `llama.cpp`, which can say its window at any time.
pub fn is_llama_cpp(models_json: &Value) -> bool {
    models_json["data"][0]["owned_by"] == "llamacpp"
}

fn extract_context_from_model_obj(m: &Value) -> Option<u64> {
    if m["owned_by"] == "llamacpp" {
        // Its `context_length` and `n_ctx_train` are what the model was trained for, not what `-c` allows.
        return m["meta"]["n_ctx"]
            .as_u64()
            .filter(|&n| n >= MIN_CONTEXT_WINDOW);
    }
    let direct = m["n_ctx"]
        .as_u64()
        .or_else(|| m["context_length"].as_u64())
        .or_else(|| m["max_model_len"].as_u64())
        .or_else(|| m["context_window"].as_u64())
        .or_else(|| m["max_context_length"].as_u64())
        .or_else(|| m["top_provider"]["context_length"].as_u64());
    direct.filter(|&n| n >= MIN_CONTEXT_WINDOW)
}

/// Extracts `n_ctx` from a `llama.cpp` `/props` JSON response.
pub fn extract_llama_props_context(props_json: &Value) -> Option<u64> {
    props_json["default_generation_settings"]["n_ctx"]
        .as_u64()
        .or_else(|| props_json["n_ctx"].as_u64())
        .filter(|&n| n >= MIN_CONTEXT_WINDOW)
}

fn query_escape(s: &str) -> String {
    s.bytes().fold(String::new(), |mut out, b| {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
        out
    })
}

/// Probes `llama.cpp`'s `/props` endpoint (with a short timeout) to read the live configured `n_ctx`.
/// A server with several models answers for `model`, without loading it for this.
pub fn probe_llama_props_context(
    curl: &str,
    base_url: &str,
    model: &str,
    cfg_file_path: &Path,
) -> Option<u64> {
    let root = server_root_url(base_url);
    if root.is_empty() {
        return None;
    }
    let mut url = format!("{root}/props");
    if !model.is_empty() {
        url.push_str(&format!("?model={}&autoload=false", query_escape(model)));
    }
    let mut cmd = platform::command(curl);
    cmd.args([
        "-q",
        "-sS",
        "--globoff",
        "--proto",
        "=http,https",
        "--suppress-connect-headers",
        "-D",
        "-",
        "-o",
        "-",
        "--connect-timeout",
        "2",
        "--max-time",
        "4",
        "-K",
    ])
    .arg(cfg_file_path)
    .arg("--")
    .arg(&url)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    let output = cmd.output().ok()?;
    let mut reader = BufReader::new(output.stdout.as_slice());
    let status = super::api::read_http_status(&mut reader)?;
    if !(200..300).contains(&status) {
        return None;
    }
    let mut body = String::new();
    let _ = reader.take(256 * 1024).read_to_string(&mut body);
    let v: Value = serde_json::from_str(&body).ok()?;
    extract_llama_props_context(&v)
}

// ---------------------------------------------------------------- HTTP 400 overflow detection

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextOverflow {
    /// Context limit reported by the server in the error message, when parseable.
    pub limit: Option<u64>,
}

/// Detects whether an API error response indicates the request exceeded the model's context window.
pub fn parse_context_overflow(status: u16, body: &str) -> Option<ContextOverflow> {
    if !matches!(status, 400 | 413 | 422) && status != 0 {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let is_overflow = lower.contains("exceeds the available context size")
        || lower.contains("exceed_context_size")
        || lower.contains("maximum context length")
        || lower.contains("context_length_exceeded")
        || lower.contains("prompt is too long")
        || lower.contains("input is too long")
        || lower.contains("too many tokens")
        // Not just "context": Go servers report a timeout as "context deadline exceeded".
        || ([
            "context length",
            "context window",
            "context size",
            "context limit",
        ]
        .iter()
        .any(|s| lower.contains(s))
            && (lower.contains("exceed")
                || lower.contains("too long")
                || lower.contains("too large")
                || lower.contains("overflow")));
    if !is_overflow {
        return None;
    }
    Some(ContextOverflow {
        limit: extract_limit_from_error(&lower),
    })
}

fn extract_limit_from_error(lower: &str) -> Option<u64> {
    // Anchors that immediately precede the *available/maximum* context size (avoiding the
    // *request* token count, e.g. `request (66634 tokens) exceeds the available context size (65536 tokens)`).
    const ANCHORS: &[&str] = &[
        "available context size",
        "maximum context length is",
        "maximum context length of",
        "maximum context length",
        "context window of",
        "context window is",
        "context length of",
        "context size of",
        "context size is",
        "max_context_length",
        "n_ctx",
        "limit of",
        "limit is",
    ];
    for anchor in ANCHORS {
        if let Some(pos) = lower.find(anchor) {
            let tail = &lower[pos + anchor.len()..];
            if let Some(n) = first_number_in(tail, 32) {
                if n >= MIN_CONTEXT_WINDOW {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn first_number_in(s: &str, max_scan: usize) -> Option<u64> {
    let bytes = s.as_bytes();
    let limit = bytes.len().min(max_scan);
    let mut i = 0;
    while i < limit && !bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i >= limit {
        return None;
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b',') {
        i += 1;
    }
    let digits: String = s[start..i].chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

// ---------------------------------------------------------------- safe splitting & compaction

/// Splits `messages` into `(older, recent_tail)` along atomic boundaries so an `assistant`
/// message with `tool_calls` is never separated from its matching `role: "tool"` responses.
pub fn split_for_compaction(
    messages: &[Value],
    tail_budget_bytes: usize,
    keep_at_least_one_group: bool,
) -> (Vec<Value>, Vec<Value>) {
    if messages.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // Group messages into atomic slices (start..end).
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < messages.len() {
        let start = i;
        let is_tool_batch = messages[i]["role"] == "assistant"
            && messages[i]["tool_calls"]
                .as_array()
                .is_some_and(|a| !a.is_empty());
        i += 1;
        if is_tool_batch {
            while i < messages.len() && messages[i]["role"] == "tool" {
                i += 1;
            }
        }
        groups.push((start, i));
    }

    if groups.len() == 1 && keep_at_least_one_group {
        return (Vec::new(), messages.to_vec());
    }

    let mut split_idx = messages.len();
    let mut kept_bytes = 0usize;
    let mut kept_groups = 0usize;

    for &(start, end) in groups.iter().rev() {
        let group_bytes: usize = messages[start..end]
            .iter()
            .map(|m| serde_json::to_vec(m).map_or(0, |v| v.len()))
            .sum();
        if kept_groups == 0 && keep_at_least_one_group {
            kept_bytes += group_bytes;
            kept_groups += 1;
            split_idx = start;
            continue;
        }
        if kept_bytes + group_bytes > tail_budget_bytes {
            break;
        }
        // Leave at least one older group so compaction actually has something to summarize.
        if start == 0 {
            break;
        }
        kept_bytes += group_bytes;
        kept_groups += 1;
        split_idx = start;
    }

    (
        messages[..split_idx].to_vec(),
        messages[split_idx..].to_vec(),
    )
}

/// Shrinks oversized `role: "tool"` contents in-place so even a single huge tool round can
/// recover from a context-overflow error. Returns the number of tool messages trimmed.
pub fn shrink_oversized_tool_results(messages: &mut [Value], max_per_tool_bytes: usize) -> usize {
    let cap = max_per_tool_bytes.max(512);
    let mut trimmed = 0;
    for msg in messages.iter_mut() {
        if msg["role"] != "tool" {
            continue;
        }
        if let Some(content) = msg["content"].as_str() {
            if content.len() > cap {
                let shortened = truncate_head_tail(content.to_string(), cap);
                msg["content"] = json!(shortened);
                trimmed += 1;
            }
        }
    }
    trimmed
}

fn message_text_excerpt(msg: &Value, max_tool_bytes: usize) -> String {
    let role = msg["role"].as_str().unwrap_or("unknown");
    match role {
        "user" => {
            if let Some(s) = msg["content"].as_str() {
                format!("User: {}", s.trim())
            } else if let Some(parts) = msg["content"].as_array() {
                let texts: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
                let img_count = parts.iter().filter(|p| p["type"] == "image_url").count();
                let mut out = String::from("User: ");
                if img_count > 0 {
                    out.push_str(&format!("[{img_count} image(s)] "));
                }
                out.push_str(texts.join("\n").trim());
                out
            } else {
                String::new()
            }
        }
        "assistant" => {
            let mut lines = Vec::new();
            if let Some(s) = msg["content"].as_str().filter(|s| !s.trim().is_empty()) {
                lines.push(format!("Assistant: {}", s.trim()));
            }
            if let Some(calls) = msg["tool_calls"].as_array() {
                for tc in calls {
                    let name = tc["function"]["name"].as_str().unwrap_or("tool");
                    let args = tc["function"]["arguments"].as_str().unwrap_or("{}");
                    let short_args = truncate_head_tail(args.to_string(), 300);
                    lines.push(format!("Tool call {name}({short_args})"));
                }
            }
            lines.join("\n")
        }
        "tool" => {
            let content = msg["content"].as_str().unwrap_or("").trim();
            let short = truncate_head_tail(content.to_string(), max_tool_bytes);
            format!("Tool result: {short}")
        }
        _ => String::new(),
    }
}

/// Replaces older tool results by a stub, without touching the newest `keep_from..` messages.
/// Returns how many were dropped.
pub fn prune_old_tool_results(messages: &mut [Value], keep_from: usize) -> usize {
    let mut dropped = 0;
    for msg in messages.iter_mut().take(keep_from) {
        if msg["role"] != "tool" {
            continue;
        }
        let Some(len) = msg["content"].as_str().map(str::len) else {
            continue;
        };
        if len > PRUNE_MIN_BYTES {
            msg["content"] = json!(format!(
                "[Old output of {len} bytes removed to save context. Run the tool again if you need it.]"
            ));
            dropped += 1;
        }
    }
    dropped
}

/// Shortens tool results step by step until the history `fits`.
/// Returns how many are shorter than before.
pub fn fit_tool_results(messages: &mut [Value], fits: impl Fn(&[Value]) -> bool) -> usize {
    let mut shortened = 0;
    for cap in [16, 8, 4, 2, 1].map(|kib| kib * 1024) {
        if fits(messages) {
            break;
        }
        shortened = shortened.max(shrink_oversized_tool_results(messages, cap));
    }
    shortened
}

/// The request a message makes, without the summary that an earlier compaction put before it.
fn without_summary(content: &Value) -> Option<Value> {
    let after = |s: &str| match s.starts_with(CONTEXT_OPEN) {
        true => s
            .find(CONTEXT_CLOSE)
            .map_or("", |i| s[i + CONTEXT_CLOSE.len()..].trim_start())
            .to_string(),
        false => s.to_string(),
    };
    if let Some(s) = content.as_str() {
        let rest = after(s);
        return (!rest.trim().is_empty()).then(|| json!(rest));
    }
    let mut parts = content.as_array()?.clone();
    if parts
        .first()
        .and_then(|p| p["text"].as_str())
        .is_some_and(|t| t.starts_with(CONTEXT_OPEN))
    {
        parts.remove(0);
    }
    (!parts.is_empty()).then_some(Value::Array(parts))
}

/// The newest request of the user in `older`, to be kept word for word.
pub fn pinned_request(older: &[Value]) -> Option<Value> {
    without_summary(&older.iter().rfind(|m| m["role"] == "user")?["content"])
}

const SUMMARY_CONTENTS: &str = "Include:\n\
    1. The user's overarching goal and constraints\n\
    2. Concrete progress made, files inspected or edited, and commands or tests run\n\
    3. Key technical decisions, findings, and exact identifiers, paths and errors needed to continue\n\
    4. Open tasks and immediate next steps\n\
    Stay under 800 words and write no preamble.";

fn focus_line(focus: &str) -> String {
    match focus.trim() {
        "" => String::new(),
        focus => format!("\nPreserve details about this in particular: {focus}\n"),
    }
}

/// The message that asks for a summary at the end of the running conversation. Everything before
/// it stays as the server saw it, so its prompt cache still applies.
pub fn summary_request(focus: &str) -> Value {
    json!({"role": "user", "content": format!(
        "The conversation is about to be shortened to save context. Do not continue the task and do not call tools. \
         Reply only with a summary of the whole conversation so far, from which you can carry on the work. \
         {SUMMARY_CONTENTS}{}", focus_line(focus)
    )})
}

/// A separate request that summarizes excerpts of `older`, for when the whole conversation does
/// not fit into the window any more. `max_input_bytes` caps the excerpts.
pub fn build_summary_messages(older: &[Value], focus: &str, max_input_bytes: usize) -> Vec<Value> {
    let parts: Vec<String> = older
        .iter()
        .map(|msg| message_text_excerpt(msg, 1200))
        .filter(|s| !s.trim().is_empty())
        .collect();
    let transcript = truncate_head_tail(parts.join("\n\n"), max_input_bytes.max(2048));
    vec![
        json!({"role": "system", "content": format!(
            "You are compacting an ongoing coding conversation so it fits within a smaller context window. \
             Produce a concise, information-dense working summary. {SUMMARY_CONTENTS}"
        )}),
        json!({"role": "user", "content": format!(
            "Summarize the earlier conversation below so the assistant can seamlessly continue the work.{}\n\
             <conversation_to_compact>\n{transcript}\n</conversation_to_compact>", focus_line(focus)
        )}),
    ]
}

/// An extract without a model, for when the server refuses the conversation and cannot summarize it.
pub fn deterministic_summary(older: &[Value], max_chars: usize) -> String {
    let entries: Vec<Entry> = older
        .iter()
        .filter_map(|msg| {
            let role = msg["role"].as_str()?;
            match role {
                "user" => {
                    let text = if let Some(s) = msg["content"].as_str() {
                        s.to_string()
                    } else {
                        msg["content"]
                            .as_array()
                            .map(|parts| {
                                parts
                                    .iter()
                                    .filter_map(|p| p["text"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default()
                    };
                    Some(Entry {
                        who: "User".into(),
                        text,
                        detail: false,
                    })
                }
                "assistant" => {
                    let text = msg["content"].as_str().unwrap_or("").to_string();
                    if text.trim().is_empty() {
                        let calls: Vec<&str> = msg["tool_calls"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c["function"]["name"].as_str())
                            .collect();
                        if calls.is_empty() {
                            return None;
                        }
                        return Some(Entry {
                            who: "Tools".into(),
                            text: calls.join(", "),
                            detail: true,
                        });
                    }
                    Some(Entry {
                        who: "Assistant".into(),
                        text,
                        detail: false,
                    })
                }
                "tool" => Some(Entry {
                    who: "Tool".into(),
                    text: msg["content"].as_str().unwrap_or("").to_string(),
                    detail: true,
                }),
                _ => None,
            }
        })
        .collect();
    let out = handoff::summary(&entries, max_chars.max(500));
    if out.trim().is_empty() {
        "Earlier conversation was compacted to fit the model's context window.".into()
    } else {
        out
    }
}

/// Reassembles the compacted history while preserving strict `user`/`assistant` role alternation
/// required by strict Jinja chat templates (Mistral, Llama, Gemma, Qwen, DeepSeek).
/// `request` is the user's running request if it is not in `tail`.
pub fn assemble_compacted_messages(
    summary: &str,
    request: Option<Value>,
    tail: Vec<Value>,
) -> Vec<Value> {
    // The summary may quote the markers, which must stay unique for `without_summary`.
    let summary = summary.replace(CONTEXT_OPEN, "").replace(CONTEXT_CLOSE, "");
    let block = format!("{CONTEXT_OPEN}\n{}\n{CONTEXT_CLOSE}", summary.trim());
    let content = match request {
        None => json!(block),
        Some(Value::Array(parts)) => {
            let mut all = vec![json!({"type": "text", "text": block})];
            all.extend(parts);
            Value::Array(all)
        }
        Some(text) => json!(format!("{block}\n\n{}", text.as_str().unwrap_or_default())),
    };
    let mut out = Vec::with_capacity(tail.len() + 2);
    out.push(json!({"role": "user", "content": content}));
    if tail.first().is_none_or(|m| m["role"] != "assistant") {
        // Never emit two consecutive `user` messages.
        out.push(json!({
            "role": "assistant",
            "content": "Understood. I will continue from the compacted context above."
        }));
    }
    out.extend(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_context_window_inputs() {
        assert_eq!(parse_context_window("").unwrap(), None);
        assert_eq!(parse_context_window("auto").unwrap(), None);
        assert_eq!(parse_context_window("65536").unwrap(), Some(65536));
        assert_eq!(parse_context_window("65,536").unwrap(), Some(65536));
        assert_eq!(parse_context_window("64k").unwrap(), Some(64_000));
        assert_eq!(parse_context_window("64Ki").unwrap(), Some(65_536));
        assert_eq!(parse_context_window("1.5m").unwrap(), Some(1_500_000));
        assert!(parse_context_window("500").is_err());
        assert!(parse_context_window("abc").is_err());
    }

    #[test]
    fn threshold_and_tail_math_behave_sensibly() {
        assert_eq!(compact_threshold(65_536, None), 49_152);
        assert_eq!(compact_threshold(65_536, Some(80)), 52_428);
        assert_eq!(compact_threshold(65_536, Some(0)), 0);
        assert_eq!(compact_threshold(0, None), 0);
        assert_eq!(tail_budget_tokens(65_536, 49_152), 16_384);
    }

    #[test]
    fn detects_llama_cpp_and_openai_context_overflows() {
        let llama = r#"{"error":{"code":400,"message":"request (66634 tokens) exceeds the available context size (65536 tokens), try increasing it","type":"exceed_context_size_error"}}"#;
        assert_eq!(
            parse_context_overflow(400, llama),
            Some(ContextOverflow { limit: Some(65536) })
        );

        let openai = r#"{"error":{"message":"This model's maximum context length is 32768 tokens. However, your messages resulted in 35100 tokens.","code":"context_length_exceeded"}}"#;
        assert_eq!(
            parse_context_overflow(400, openai),
            Some(ContextOverflow { limit: Some(32768) })
        );

        let generic = r#"{"error":{"message":"Prompt is too long for this model"}}"#;
        assert_eq!(
            parse_context_overflow(400, generic),
            Some(ContextOverflow { limit: None })
        );

        assert_eq!(
            parse_context_overflow(400, r#"{"error":{"message":"Invalid JSON"}}"#),
            None
        );
        assert_eq!(parse_context_overflow(401, llama), None);
    }

    #[test]
    fn extracts_context_window_from_models_and_props() {
        let props = json!({
            "default_generation_settings": { "n_ctx": 65536 }
        });
        assert_eq!(extract_llama_props_context(&props), Some(65536));

        let models = json!({
            "data": [
                {"id": "other", "context_length": 32768},
                {"id": "qwen-coder", "context_length": 131072}
            ]
        });
        assert_eq!(
            extract_models_context_window(&models, "qwen-coder"),
            Some(131072)
        );
        let router = json!({"data": [
            {"id": "q", "owned_by": "llamacpp", "context_length": 1_048_576}
        ]});
        assert!(is_llama_cpp(&router));
        assert_eq!(extract_models_context_window(&router, "q"), None);
        let single = json!({"data": [{"id": "q", "owned_by": "llamacpp",
            "meta": {"n_ctx": 16384, "n_ctx_train": 1_048_576}}]});
        assert_eq!(extract_models_context_window(&single, "q"), Some(16384));
        assert_eq!(query_escape("a/b:Q4 K"), "a%2Fb%3AQ4%20K");
        // llama.cpp meta.n_ctx_train is ignored so we don't mistake training ctx for slot -c limit.
        let llama_models = json!({
            "data": [{"id": "local.gguf", "meta": {"n_ctx_train": 262144}}]
        });
        assert_eq!(
            extract_models_context_window(&llama_models, "local.gguf"),
            None
        );
        assert_eq!(
            server_root_url("http://127.0.0.1:8080/v1"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            server_root_url("https://host.local/api/v1/"),
            "https://host.local"
        );
    }

    #[test]
    fn meter_uses_the_servers_count_and_estimates_only_what_was_added() {
        let mut meter = TokenMeter::default();
        meter.observe(40_000, 10_000); // 4 bytes per token
        meter.observe(40_000, 10_000);
        assert!(meter.bytes_per_token > 3.8);

        let mut msgs = vec![
            json!({"role": "user", "content": "x".repeat(90_000)}),
            json!({"role": "assistant", "content": "ok"}),
        ];
        // The server says far less than the bytes suggest.
        meter.record("m", 5_000, 1, 1_000);
        assert_eq!(meter.estimate("m", &msgs, 1_000), 5_000);
        msgs.push(json!({"role": "tool", "content": "y".repeat(3_800)}));
        let est = meter.estimate("m", &msgs, 1_000);
        assert!((5_900..6_200).contains(&est), "{est}");
        // Another model or a shorter history makes the count useless.
        assert!(meter.estimate("other", &msgs, 1_000) > 20_000);
        assert!(meter.estimate("m", &msgs[..1], 1_000) > 20_000);

        let before = meter.estimate("other", &msgs, 0);
        meter.refused(before, before * 2);
        assert!(meter.estimate("m", &msgs, 0) + 5 >= before * 2);
    }

    #[test]
    fn an_image_costs_a_fixed_number_of_tokens() {
        let msgs = [json!({"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(1_400_000))}},
            {"type": "text", "text": "What is wrong here?"}
        ]})];
        let est = TokenMeter::default().estimate("m", &msgs, 0);
        assert!((IMAGE_TOKENS..IMAGE_TOKENS + 300).contains(&est), "{est}");
        assert!(has_images(&msgs));
    }

    #[test]
    fn a_learned_limit_survives_a_save_until_the_window_really_changes() {
        let mut w = WindowState::new(None, "a", None);
        assert_eq!(w.tokens("a"), 0);
        w.learn("a", 32_768);
        w.configure(None);
        assert_eq!(w.tokens("a"), 32_768);
        assert_eq!(w.tokens("b"), 0);
        // A detected value that was already wrong does not raise it.
        w.detect("a", 131_072);
        assert_eq!(w.tokens("a"), 32_768);
        // The server was restarted with another window.
        w.detect("a", 65_536);
        assert_eq!(w.tokens("a"), 65_536);
        w.configure(Some(100_000));
        w.learn("a", 65_536);
        w.configure(Some(100_000));
        assert_eq!(w.tokens("a"), 65_536);
        w.configure(Some(80_000));
        assert_eq!(w.tokens("a"), 80_000);
    }

    #[test]
    fn a_timeout_is_not_an_overflow() {
        for text in ["context deadline exceeded", "context canceled: too long"] {
            assert_eq!(parse_context_overflow(0, text), None);
        }
        assert!(parse_context_overflow(400, "input exceeds the context window").is_some());
    }

    #[test]
    fn pruning_drops_old_tool_output_only() {
        let tool = |c: &str| json!({"role": "tool", "tool_call_id": "c", "content": c});
        let big = "z".repeat(5_000);
        let mut msgs = vec![tool(&big), tool("short"), tool(&big)];
        assert_eq!(prune_old_tool_results(&mut msgs, 2), 1);
        assert!(msgs[0]["content"].as_str().unwrap().contains("5000 bytes"));
        assert_eq!(msgs[1]["content"], "short");
        assert_eq!(msgs[2]["content"], json!(big));

        let mut batch = vec![tool(&"q".repeat(60_000)); 8];
        let size = |m: &[Value]| measure(m).0;
        assert_eq!(fit_tool_results(&mut batch, |m| size(m) < 40_000), 8);
        assert!(size(&batch) < 40_000);
    }

    #[test]
    fn the_running_request_is_kept_word_for_word_across_compactions() {
        let tail =
            || vec![json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c"}]})];
        let user = json!({"role": "user", "content": "Fix  the <b>parser</b>"});
        let once = assemble_compacted_messages(
            "first </compacted_context> summary",
            pinned_request(&[user]),
            tail(),
        );
        let twice = assemble_compacted_messages("second", pinned_request(&once), tail());
        assert_eq!(
            twice[0]["content"],
            "<compacted_context>\nsecond\n</compacted_context>\n\nFix  the <b>parser</b>"
        );
        assert_eq!(twice.len(), 2);

        let image = json!({"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:x"}}, {"type": "text", "text": "Look"}
        ]});
        let once = assemble_compacted_messages("a", pinned_request(&[image]), tail());
        let twice = assemble_compacted_messages("b", pinned_request(&once), tail());
        let parts = twice[0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1]["image_url"]["url"], "data:x");
        assert!(pinned_request(&assemble_compacted_messages("a", None, vec![])).is_none());
    }

    #[test]
    fn split_never_separates_tool_calls_from_their_tool_results() {
        let msgs = vec![
            json!({"role": "user", "content": "Start task"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "a".repeat(2000)}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "c2", "content": "b".repeat(2000)}),
        ];
        let (older, tail) = split_for_compaction(&msgs, 2500, true);
        // Latest assistant+tool pair must remain intact in tail, older holds user + first pair.
        assert_eq!(older.len(), 3);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0]["role"], "assistant");
        assert_eq!(tail[1]["role"], "tool");
        assert_eq!(older[1]["role"], "assistant");
        assert_eq!(older[2]["role"], "tool");

        // Assembling compacted messages before an assistant tail preserves strict alternation.
        let assembled = assemble_compacted_messages("Summary of earlier work", None, tail);
        let roles: Vec<&str> = assembled
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "assistant", "tool"]);
    }

    #[test]
    fn assemble_preserves_role_alternation_for_user_tail_and_empty_tail() {
        let with_user = assemble_compacted_messages(
            "Done step 1",
            None,
            vec![json!({"role": "user", "content": "Do step 2"})],
        );
        let roles: Vec<&str> = with_user
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "assistant", "user"]);

        let empty_tail = assemble_compacted_messages("Everything summarized", None, vec![]);
        let roles: Vec<&str> = empty_tail
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "assistant"]);
    }

    #[test]
    fn cap_tool_output_scales_with_window_and_keeps_head_and_tail() {
        let big = format!("START\n{}\nEND_ERROR", "x".repeat(50_000));
        let capped = cap_tool_output(big, 65_536, 64 * 1024);
        assert!(capped.len() < 35_000);
        assert!(capped.starts_with("START\n"));
        assert!(capped.ends_with("END_ERROR"));
        assert!(capped.contains("[truncated"));
    }
}
