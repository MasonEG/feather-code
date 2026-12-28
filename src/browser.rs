//! First-class integration for Blood Browser (`context-dot-dev/blood-browser`):
//! binary discovery, configuration, MCP server entry generation, a lightweight
//! stdio MCP client for OpenAI-compatible API backends, and one-shot page
//! rendering (screenshot + Markdown) for the `/browse` preview dialog.

use crate::backends::{extract_images, find_program, fnv, home, img_cache_dir};
use crate::platform;
use base64::Engine;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SERVER_NAME: &str = "blood-browser";
pub const TOOL_PREFIX: &str = "mcp__blood-browser__";
pub const DEFAULT_VIEWPORT: &str = "1280x720";

/// Common viewport presets offered in the UI.
pub const VIEWPORT_PRESETS: &[(&str, &str)] = &[
    ("1280x720", "Desktop (1280×720)"),
    ("1440x900", "Wide desktop (1440×900)"),
    ("1024x768", "Compact (1024×768)"),
    ("390x844", "Mobile (390×844)"),
];

/// Persisted settings under `cfg["blood_browser"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BloodBrowserConfig {
    /// Whether Blood Browser MCP tools are active for sessions.
    pub enabled: bool,
    /// Explicit binary path override; empty means auto-detect.
    pub path: String,
    /// Allow `localhost` and private network addresses (default `true` for local dev servers).
    pub allow_private_networks: bool,
    /// Viewport dimensions (`WIDTHxHEIGHT`, default `1280x720`).
    pub viewport: String,
    /// Optional comma-separated tool allowlist (`--tools`); empty enables all tools.
    pub tools: String,
    /// Optional comma/whitespace-separated origin allowlist (`--allow-origin`).
    pub allow_origins: String,
    /// Optional download directory (`--download-dir`); empty disables downloads.
    pub download_dir: String,
}

impl Default for BloodBrowserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: String::new(),
            allow_private_networks: true,
            viewport: DEFAULT_VIEWPORT.to_string(),
            tools: String::new(),
            allow_origins: String::new(),
            download_dir: String::new(),
        }
    }
}

impl BloodBrowserConfig {
    /// Reads Blood Browser settings from `cfg["blood_browser"]`.
    /// When `enabled` is not explicitly recorded, non-test builds default to enabled if
    /// `blood-browser` is installed so it works out of the box; test builds default to `false`
    /// so tests never depend on host binaries unless explicitly configured.
    pub fn from_config(cfg: &Value) -> Self {
        let obj = cfg.get("blood_browser").and_then(Value::as_object);
        let str_field = |key: &str| {
            obj.and_then(|m| m.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string()
        };
        let path = str_field("path");
        let explicit_enabled = obj.and_then(|m| m.get("enabled")).and_then(Value::as_bool);
        let enabled = match explicit_enabled {
            Some(v) => v,
            None => !cfg!(test) && detect_binary(&path).is_some(),
        };
        let allow_private_networks = obj
            .and_then(|m| m.get("allow_private_networks"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let raw_vp = str_field("viewport");
        let viewport = if raw_vp.is_empty() {
            DEFAULT_VIEWPORT.to_string()
        } else {
            normalize_viewport(&raw_vp)
        };
        Self {
            enabled,
            path,
            allow_private_networks,
            viewport,
            tools: normalize_list(&str_field("tools"), ','),
            allow_origins: normalize_origins(&str_field("allow_origins")),
            download_dir: str_field("download_dir"),
        }
    }

    pub fn save_to_config(&self, cfg: &mut Value) {
        let vp = normalize_viewport(&self.viewport);
        cfg["blood_browser"] = json!({
            "enabled": self.enabled,
            "path": self.path.trim(),
            "allow_private_networks": self.allow_private_networks,
            "viewport": vp,
            "tools": normalize_list(&self.tools, ','),
            "allow_origins": normalize_origins(&self.allow_origins),
            "download_dir": self.download_dir.trim(),
        });
    }

    /// Resolves the executable path, or `None` if not installed / invalid explicit path.
    pub fn resolved_binary(&self) -> Option<String> {
        detect_binary(&self.path)
    }

    /// Builds command-line arguments for `blood-browser mcp`.
    pub fn mcp_args(&self) -> Vec<String> {
        let mut args = vec!["mcp".to_string()];
        if self.allow_private_networks {
            args.push("--allow-private-networks".to_string());
        }
        let vp = normalize_viewport(&self.viewport);
        if !vp.is_empty() {
            args.push("--window-size".to_string());
            args.push(vp);
        }
        let tools = normalize_list(&self.tools, ',');
        if !tools.is_empty() {
            args.push("--tools".to_string());
            args.push(tools);
        }
        for origin in split_origins(&self.allow_origins) {
            args.push("--allow-origin".to_string());
            args.push(origin);
        }
        let dl = self.download_dir.trim();
        if !dl.is_empty() {
            args.push("--download-dir".to_string());
            args.push(dl.to_string());
        }
        args
    }
}

fn normalize_list(raw: &str, sep: char) -> String {
    raw.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(&sep.to_string())
}

fn split_origins(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn normalize_origins(raw: &str) -> String {
    split_origins(raw).join(", ")
}

/// Validates and normalizes `WIDTHxHEIGHT` (clamped to `200..=3840`), falling back to `1280x720`.
pub fn normalize_viewport(raw: &str) -> String {
    let trimmed = raw.trim();
    let split = trimmed
        .split_once('x')
        .or_else(|| trimmed.split_once('X'))
        .or_else(|| trimmed.split_once('×'));
    if let Some((w, h)) = split {
        if let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
            let w = w.clamp(200, 3840);
            let h = h.clamp(200, 3840);
            return format!("{w}x{h}");
        }
    }
    DEFAULT_VIEWPORT.to_string()
}

/// Normalizes a user-supplied URL for `/browse` preview.
/// Rejects empty strings, control characters, and non-HTTP(S) schemes.
/// Adds `http://` for loopback hosts (`localhost`, `127.0.0.1`, `[::1]`) and `https://` otherwise.
pub fn normalize_url(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Enter a URL to preview (for example https://example.com or localhost:3000)".into());
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL must not contain whitespace or control characters".into());
    }
    if let Some((scheme, _)) = s.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower == "http" || lower == "https" {
            return Ok(s.to_string());
        }
        return Err(format!("Only http:// and https:// URLs are supported (got {scheme}://)"));
    }
    if let Some((before_colon, _)) = s.split_once(':') {
        let lower = before_colon.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "file" | "javascript" | "data" | "vbscript" | "blob" | "about"
        ) {
            return Err(format!("Unsupported URL scheme: {before_colon}:"));
        }
    }
    let lower = s.to_ascii_lowercase();
    let is_local = lower == "localhost"
        || lower.starts_with("localhost:")
        || lower.starts_with("localhost/")
        || lower == "127.0.0.1"
        || lower.starts_with("127.0.0.1:")
        || lower.starts_with("127.0.0.1/")
        || lower.starts_with("[::1]");
    let prefix = if is_local { "http://" } else { "https://" };
    Ok(format!("{prefix}{s}"))
}

/// Detects the `blood-browser` executable: explicit path first (validated), then `$PATH`,
/// then standard user/local install directories.
pub fn detect_binary(explicit: &str) -> Option<String> {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return platform::program_file(Path::new(explicit))
            .map(|p| p.to_string_lossy().into_owned());
    }
    let h = home();
    let mut fallbacks = Vec::new();
    fallbacks.push("/usr/local/bin/blood-browser".to_string());
    fallbacks.push(h.join(".cargo/bin/blood-browser").to_string_lossy().into());
    fallbacks.push(h.join(".local/bin/blood-browser").to_string_lossy().into());
    find_program("", SERVER_NAME, &fallbacks)
}

/// Probes `blood-browser version` and returns its trimmed version string.
pub fn probe_version(binary: &str) -> Result<String, String> {
    let out = platform::command(binary)
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Failed to run {binary}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("blood-browser exited with {}", out.status)
        } else {
            err
        });
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        Ok("blood-browser".to_string())
    } else {
        Ok(text)
    }
}

/// Builds the `blood-browser` MCP entry in `merged_servers_for_session` format when enabled and available.
pub fn mcp_server_entry(cfg: &Value) -> Option<(String, Value)> {
    let bb = BloodBrowserConfig::from_config(cfg);
    if !bb.enabled {
        return None;
    }
    let bin = bb.resolved_binary()?;
    let args = bb.mcp_args();
    Some((
        SERVER_NAME.to_string(),
        json!({
            "enabled": true,
            "shared": false,
            "native": false,
            "config": {
                "command": bin,
                "args": args,
            }
        }),
    ))
}

/// Extracts `(command, args)` for the `blood-browser` entry in `StartOpts::mcp_servers`, if present.
pub fn mcp_command_from_servers(servers: &[Value]) -> Option<(String, Vec<String>)> {
    let srv = servers
        .iter()
        .find(|s| s.get("name").and_then(Value::as_str) == Some(SERVER_NAME))?;
    let cmd = srv
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let args = srv
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some((cmd, args))
}

// ---------------------------------------------------------------- lightweight stdio MCP client

#[derive(Clone, Debug)]
pub struct McpToolInfo {
    /// Raw MCP tool name (e.g. `"goto"`, `"screenshot"`).
    pub raw_name: String,
    /// Prefixed OpenAI/Claude-style function name (`"mcp__blood-browser__goto"`).
    pub full_name: String,
    pub description: String,
    pub input_schema: Value,
    /// From MCP `annotations.readOnlyHint` (default `false`).
    pub read_only: bool,
}

#[derive(Clone, Debug)]
pub struct McpCallResult {
    pub text: String,
    /// Cached `{path, mime}` image objects produced by `extract_images`.
    pub images: Vec<Value>,
    pub is_error: bool,
}

/// Persistent stdio JSON-RPC 2.0 client for a single `blood-browser mcp` process.
/// Keeps browser tabs, cookies, and element refs alive across tool calls within a session.
pub struct BrowserMcpClient {
    child: Child,
    pid: u32,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    tools: Vec<McpToolInfo>,
    instructions: String,
    stderr_tail: Arc<Mutex<String>>,
}

impl BrowserMcpClient {
    /// Spawns `blood-browser mcp`, performs the MCP handshake, and fetches `tools/list`.
    pub fn start(command: &str, args: &[String]) -> Result<Self, String> {
        let mut cmd = platform::command(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        platform::own_group(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start blood-browser MCP ({command}): {e}"))?;
        platform::adopt_group(&child);
        let pid = child.id();

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "blood-browser MCP stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "blood-browser MCP stdout unavailable".to_string())?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut err_pipe) = stderr {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                while let Ok(n) = err_pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    let mut lock = tail.lock().unwrap();
                    lock.push_str(&chunk);
                    if lock.len() > 8192 {
                        let cut = lock.floor_char_boundary(lock.len() - 4096);
                        lock.drain(..cut);
                    }
                }
            });
        }

        let mut client = Self {
            child,
            pid,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            tools: Vec::new(),
            instructions: String::new(),
            stderr_tail,
        };

        let init = client.rpc(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "feather-code",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
            None,
        )?;
        client.instructions = init
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        client.notify("notifications/initialized", json!({}))?;

        let list = client.rpc("tools/list", json!({}), None)?;
        if let Some(arr) = list.get("tools").and_then(Value::as_array) {
            for t in arr {
                let Some(raw_name) = t.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if raw_name.is_empty() {
                    continue;
                }
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut input_schema = t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                // Strip the `browser` parameter that only applies to HTTP mode so API models stay focused.
                if let Some(props) = input_schema
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                {
                    props.remove("browser");
                }
                let read_only = t
                    .get("annotations")
                    .and_then(|a| a.get("readOnlyHint"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                client.tools.push(McpToolInfo {
                    raw_name: raw_name.to_string(),
                    full_name: format!("{TOOL_PREFIX}{raw_name}"),
                    description,
                    input_schema,
                    read_only,
                });
            }
        }

        Ok(client)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn tools(&self) -> &[McpToolInfo] {
        &self.tools
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn is_read_only_tool(&self, full_name: &str) -> bool {
        self.tools
            .iter()
            .find(|t| t.full_name == full_name)
            .is_some_and(|t| t.read_only)
    }

    /// Converts discovered tools into OpenAI-compatible function tool definitions.
    /// When `read_only_only` is true (e.g. `plan` mode), omits mutating/navigation tools.
    pub fn openai_tool_definitions(&self, read_only_only: bool) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|t| !read_only_only || t.read_only)
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.full_name,
                        "description": format!("[Blood Browser] {}", t.description),
                        "parameters": t.input_schema
                    }
                })
            })
            .collect()
    }

    /// Executes a `mcp__blood-browser__<tool>` call over the persistent MCP stdio connection.
    pub fn call_tool(
        &mut self,
        full_name: &str,
        arguments: &Value,
        cancelled: Option<&AtomicBool>,
    ) -> Result<McpCallResult, String> {
        let raw_name = full_name.strip_prefix(TOOL_PREFIX).unwrap_or(full_name);
        let args = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        let result = self.rpc(
            "tools/call",
            json!({
                "name": raw_name,
                "arguments": args
            }),
            cancelled,
        )?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let content = result.get("content").unwrap_or(&Value::Null);
        let images = extract_images(content);

        let mut texts = Vec::new();
        if let Some(arr) = content.as_array() {
            for item in arr {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                texts.push(t.to_string());
                            }
                        }
                    }
                    Some("image") => {
                        let mime = item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        texts.push(format!("[image captured: {mime}]"));
                    }
                    _ => {}
                }
            }
        } else if let Some(s) = content.as_str() {
            texts.push(s.to_string());
        }

        for img in &images {
            if let Some(p) = img.get("path").and_then(Value::as_str) {
                texts.push(format!("Saved screenshot: {p}"));
            }
        }

        let text = if texts.is_empty() {
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string())
        } else {
            texts.join("\n")
        };

        Ok(McpCallResult {
            text,
            images,
            is_error,
        })
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("Failed writing to blood-browser MCP: {e}"))
    }

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("Failed sending {method} to blood-browser MCP: {e}"))?;

        let mut buf = String::new();
        loop {
            if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err("Interrupted".into());
            }
            buf.clear();
            let n = self
                .stdout
                .read_line(&mut buf)
                .map_err(|e| format!("Error reading blood-browser MCP response: {e}"))?;
            if n == 0 {
                let err = self.stderr_tail.lock().unwrap().trim().to_string();
                return Err(if err.is_empty() {
                    "blood-browser MCP process closed unexpectedly".into()
                } else {
                    format!("blood-browser MCP closed: {err}")
                });
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP error");
                return Err(format!("blood-browser MCP error: {msg}"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn shutdown(&mut self) {
        platform::signal_group(self.pid, 15);
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                _ => {
                    platform::signal_group(self.pid, 9);
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        platform::release_group(self.pid);
    }
}

impl Drop for BrowserMcpClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------- one-shot preview renderer

#[derive(Clone, Debug)]
pub struct PreviewRequest {
    pub binary: String,
    pub url: String,
    pub viewport: String,
    pub full_page: bool,
    pub dark: bool,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug)]
pub struct PreviewResult {
    pub url: String,
    pub screenshot_path: PathBuf,
    pub markdown: String,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
}

/// Renders a single URL via `blood-browser render --outputs screenshot,markdown`,
/// caching the PNG into `img_cache_dir()` so the preview dialog and chat attachments
/// can display it directly.
pub fn capture_preview(req: &PreviewRequest) -> Result<PreviewResult, String> {
    let url = normalize_url(&req.url)?;
    let vp = normalize_viewport(&req.viewport);
    let started = Instant::now();

    let mut cmd = platform::command(&req.binary);
    cmd.args([
        "render",
        "--outputs",
        "screenshot,markdown",
        "--viewport",
        &vp,
        "--timeout-ms",
        &req.timeout_ms.clamp(2_000, 120_000).to_string(),
    ]);
    if req.full_page {
        cmd.arg("--full-page");
    }
    if req.dark {
        cmd.arg("--dark");
    }
    cmd.arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| format!("Failed to run blood-browser: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("blood-browser exited with {}", out.status)
        };
        return Err(detail);
    }

    let parsed: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Invalid JSON from blood-browser render: {e}"))?;
    let shot = &parsed["screenshot"];
    let b64 = shot["base64"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "blood-browser did not return screenshot data".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("Invalid screenshot base64: {e}"))?;

    let path = img_cache_dir().join(format!("bb-{:016x}.png", fnv(&bytes)));
    if !path.is_file() {
        crate::sys::write_atomic(&path, &bytes)?;
    } else {
        crate::sys::touch(&path);
    }

    let width = shot["width"].as_u64().unwrap_or(0) as u32;
    let height = shot["height"].as_u64().unwrap_or(0) as u32;
    let markdown = parsed["markdown"].as_str().unwrap_or("").to_string();

    Ok(PreviewResult {
        url,
        screenshot_path: path,
        markdown,
        width,
        height,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Parses a `/browse ...` user input. Returns `Some(url_arg)` when the prompt is a `/browse`
/// command (with empty string when invoked with no URL).
pub fn parse_browse_command(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("/browse")?;
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_mcp_args() {
        let mut cfg = json!({});
        // Under cfg(test), unset blood_browser defaults to disabled so tests stay isolated.
        let def = BloodBrowserConfig::from_config(&cfg);
        assert!(!def.enabled);
        assert!(def.allow_private_networks);
        assert_eq!(def.viewport, "1280x720");

        let custom = BloodBrowserConfig {
            enabled: true,
            path: "/tmp/fake-bb".into(),
            allow_private_networks: true,
            viewport: "1440×900".into(),
            tools: "goto, markdown, screenshot".into(),
            allow_origins: "https://example.com, http://localhost:3000".into(),
            download_dir: "/tmp/downloads".into(),
        };
        custom.save_to_config(&mut cfg);
        let loaded = BloodBrowserConfig::from_config(&cfg);
        assert!(loaded.enabled);
        assert_eq!(loaded.path, "/tmp/fake-bb");
        assert!(loaded.allow_private_networks);
        assert_eq!(loaded.viewport, "1440x900");
        assert_eq!(loaded.tools, "goto,markdown,screenshot");
        assert_eq!(
            loaded.allow_origins,
            "https://example.com, http://localhost:3000"
        );
        assert_eq!(loaded.download_dir, "/tmp/downloads");

        let args = loaded.mcp_args();
        assert_eq!(
            args,
            vec![
                "mcp",
                "--allow-private-networks",
                "--window-size",
                "1440x900",
                "--tools",
                "goto,markdown,screenshot",
                "--allow-origin",
                "https://example.com",
                "--allow-origin",
                "http://localhost:3000",
                "--download-dir",
                "/tmp/downloads",
            ]
        );
    }

    #[test]
    fn viewport_and_url_normalization() {
        assert_eq!(normalize_viewport("800x600"), "800x600");
        assert_eq!(normalize_viewport("1920X1080"), "1920x1080");
        assert_eq!(normalize_viewport("10x10"), "200x200");
        assert_eq!(normalize_viewport("9999x9999"), "3840x3840");
        assert_eq!(normalize_viewport("bad"), "1280x720");

        assert_eq!(
            normalize_url("example.com/docs").unwrap(),
            "https://example.com/docs"
        );
        assert_eq!(
            normalize_url("localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_url("127.0.0.1:8080/api").unwrap(),
            "http://127.0.0.1:8080/api"
        );
        assert_eq!(
            normalize_url("https://github.com/context-dot-dev/blood-browser").unwrap(),
            "https://github.com/context-dot-dev/blood-browser"
        );
        assert!(normalize_url("").is_err());
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("javascript:alert(1)").is_err());
        assert!(normalize_url("http://a b.com").is_err());
    }

    #[test]
    fn parse_browse_slash_command() {
        assert_eq!(parse_browse_command("/browse"), Some(""));
        assert_eq!(parse_browse_command("  /browse  "), Some(""));
        assert_eq!(
            parse_browse_command("/browse localhost:3000"),
            Some("localhost:3000")
        );
        assert_eq!(parse_browse_command("/browser foo"), None);
        assert_eq!(parse_browse_command("please /browse foo"), None);
    }

    #[test]
    fn mcp_stdio_client_works_against_mock_server() {
        // Tiny python mock stdio MCP server that implements initialize, tools/list, and tools/call.
        let dir = crate::util::temp_dir("bb-mcp-mock");
        let script = dir.join("mock_bb.py");
        let py = r#"import sys, json, base64
# 1x1 transparent PNG
PNG_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    m = req.get("method")
    if "id" not in req:
        continue
    rid = req["id"]
    if m == "initialize":
        res = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "blood-browser", "version": "0.1.12"}, "instructions": "Use goto first."}
    elif m == "tools/list":
        res = {"tools": [
            {"name": "goto", "description": "Open URL", "inputSchema": {"type": "object", "properties": {"browser": {"type": "string"}, "url": {"type": "string"}}, "required": ["url"]}, "annotations": {"readOnlyHint": False}},
            {"name": "screenshot", "description": "Take PNG", "inputSchema": {"type": "object", "properties": {"browser": {"type": "string"}}}, "annotations": {"readOnlyHint": True}}
        ]}
    elif m == "tools/call":
        name = req["params"]["name"]
        if name == "screenshot":
            res = {"content": [{"type": "text", "text": "Viewport"}, {"type": "image", "mimeType": "image/png", "data": PNG_B64}], "isError": False}
        else:
            url = req["params"]["arguments"].get("url", "")
            res = {"content": [{"type": "text", "text": f"Navigated to {url}"}], "isError": False}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}) + "\n")
    sys.stdout.flush()
"#;
        std::fs::write(&script, py).unwrap();

        let mut client =
            BrowserMcpClient::start("python3", &[script.to_string_lossy().into_owned()]).unwrap();
        assert_eq!(client.instructions(), "Use goto first.");
        assert_eq!(client.tools().len(), 2);
        assert!(!client.is_read_only_tool("mcp__blood-browser__goto"));
        assert!(client.is_read_only_tool("mcp__blood-browser__screenshot"));

        // `browser` HTTP-only arg should be stripped from OpenAI schemas.
        let defs = client.openai_tool_definitions(false);
        assert_eq!(defs.len(), 2);
        assert!(defs[0]["function"]["parameters"]["properties"]
            .get("browser")
            .is_none());
        let ro_defs = client.openai_tool_definitions(true);
        assert_eq!(ro_defs.len(), 1);
        assert_eq!(
            ro_defs[0]["function"]["name"],
            "mcp__blood-browser__screenshot"
        );

        let nav = client
            .call_tool(
                "mcp__blood-browser__goto",
                &json!({"url": "http://localhost:3000"}),
                None,
            )
            .unwrap();
        assert!(!nav.is_error);
        assert!(nav.text.contains("Navigated to http://localhost:3000"));
        assert!(nav.images.is_empty());

        let shot = client
            .call_tool("mcp__blood-browser__screenshot", &json!({}), None)
            .unwrap();
        assert!(!shot.is_error);
        assert_eq!(shot.images.len(), 1);
        assert_eq!(shot.images[0]["mime"], "image/png");
        assert!(Path::new(shot.images[0]["path"].as_str().unwrap()).is_file());

        client.shutdown();
    }
}
