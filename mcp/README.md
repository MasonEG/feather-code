# feather-code / mcp: low-memory MCP servers

Every Claude Code session starts its own copy of each local stdio MCP server. With a
few sessions open, that adds up to hundreds of MB of near-identical Node and Python
processes. This folder has two tools for that:

| binary | what it does | size |
|---|---|---|
| `mcp-share` | Wraps **any** stdio MCP server. All sessions share one copy of the real server through a small daemon. | 0.6 MB |
| `pdf-mcp` | Native Rust port of `@modelcontextprotocol/server-pdf` 2.2.0. Same tools, schemas and viewer UI, about 3 MB RSS instead of about 190 MB. | 5.2 MB (4.3 MB is the embedded viewer HTML) |

## Build

```sh
cd mcp/mcp-share && cargo build --release   # -> mcp/mcp-share/target/release/mcp-share
cd mcp/pdf-mcp   && cargo build --release   # -> mcp/pdf-mcp/target/release/pdf-mcp
cd mcp/mcp-share && cargo test --release    # integration tests (need python3)
```

Neither binary needs a runtime. `mcp-share` depends only on `serde_json` and `libc`, and
uses plain threads (no async runtime).

## mcp-share

```
mcp-share [--name NAME] [--idle SECS] [--key-env VAR]... [--key-cwd] [--no-reconnect] -- <server cmd...>
mcp-share --status [--json]      # daemons, clients (and the Claude process behind each), pids, RSS
mcp-share --stop  <KEY|all>
```

### How it works

- Claude Code starts `mcp-share` as if it were the server. `mcp-share` is a thin proxy
  (about 2.4 MB). It connects to `$XDG_RUNTIME_DIR/mcp-share/<name>-<hash>.sock`.
- If no daemon is listening, it takes an `flock` on `<key>.lock` and checks again. If
  there is still no daemon, it starts `mcp-share --daemon` (detached with `setsid`). That
  daemon starts the one real server child. Only one daemon ever starts: a test races 6
  clients against each other to check this.
- The key is `<name>-<fnv64>`. The hash covers the full command line, plus any env vars
  named with `--key-env` and the cwd if `--key-cwd` is given. A changed config therefore
  never reuses an old daemon. Sockets have mode 0600 and the directory 0700.
- How the daemon multiplexes newline-delimited JSON-RPC:
  - **Request ids** are remapped per client to unique upstream integers, and mapped back
    on the response. String and number ids both work.
  - **`initialize`** is forwarded only once. The result is cached, and later clients get
    it back with their own id. `notifications/initialized` is forwarded once.
  - **Progress**: `_meta.progressToken` is rewritten to a unique `mcps-<n>`.
    `notifications/progress` goes back only to the client that owns the token, with its
    original token.
  - **Cancellation**: a client's `notifications/cancelled` has its `requestId`
    translated. When a client disconnects, the daemon cancels that client's in-flight
    requests upstream.
  - **Server-to-client requests** (sampling, elicitation and so on) go to the client
    whose request is most recently in flight, or else to the most recently active
    client. Ids are remapped both ways. `ping` from the server is answered by the daemon
    itself.
  - **`roots/list`** is sent to every client that advertised the `roots` capability, and
    the server gets the union of their roots, de-duplicated by uri, with a 5 s deadline.
    When a client joins on a cached `initialize`, the daemon sends
    `notifications/roots/list_changed` upstream so the server asks again. Without this,
    the PDF server would only allow the first session's folders.
  - **Other notifications** (`list_changed`, `resources/updated`, log messages) are
    broadcast to all clients.
  - **Large payloads**: message bodies are kept as raw JSON. Only `id`, `method` and
    `params` are parsed, so base64 PDF chunks pass through without being turned into
    JSON trees (checked: 784 KB read through the proxy, sha256 identical).
- **Lifecycle**:
  - When the last client leaves, the server stays up for `--idle` seconds (default 300),
    then the daemon shuts it down. It closes the child's stdin, waits 2 s, sends SIGTERM
    to the child's process group, and sends SIGKILL after another 2 s.
  - If the server crashes, in-flight requests get JSON-RPC error -32000, and the daemon
    removes its socket and exits.
  - Each proxy then reconnects on its own and starts a fresh daemon. It replays its
    saved `initialize` (with a private id whose answer it swallows) and `initialized`,
    so the Claude session carries on. It gives up after 3 respawns in 60 s.
- The server's stderr and the daemon's own log go to `$XDG_RUNTIME_DIR/mcp-share/<key>.log`
  (truncated once it passes 5 MB).

### Wrapping a server in Claude Code

`--mcp-config` / `.mcp.json` / `~/.claude.json`:

```json
{
  "mcpServers": {
    "pdf": {
      "command": "/home/mgil/Develop/feather-code/mcp/mcp-share/target/release/mcp-share",
      "args": ["--name", "pdf", "--", "node",
               "/home/mgil/.npm/_npx/6583fba12287d067/node_modules/.bin/mcp-pdf-server", "--stdio"]
    },
    "blender": {
      "command": "/home/mgil/Develop/feather-code/mcp/mcp-share/target/release/mcp-share",
      "args": ["--name", "blender", "--", "uvx", "mcp-for-blender"]
    },
    "comfy": {
      "command": "/home/mgil/Develop/feather-code/mcp/mcp-share/target/release/mcp-share",
      "args": ["--name", "comfy", "--key-env", "COMFY_URL", "--",
               "/home/mgil/.local/share/comfyui-openclaw/venv/bin/comfy-mcp"]
    }
  }
}
```

For the PDF server, the better choice is the native port, with no sharing needed:

```json
{ "mcpServers": { "pdf": { "command": "/home/mgil/Develop/feather-code/mcp/pdf-mcp/target/release/pdf-mcp", "args": ["--stdio"] } } }
```

Use `--key-env VAR` for any variable from the config's `"env"` block that changes the
server's behaviour, such as API keys or URLs. Otherwise, sessions with different values
share whichever process started first.

## pdf-mcp

pdf-mcp is a faithful port of server-pdf's stdio mode. It has:

- the same 9 tools (`list_pdfs`, `display_pdf`, `interact`, `read_pdf_bytes`, `save_pdf`,
  and the app-only `poll_pdf_commands`, `submit_page_data`, `submit_save_data` and
  `submit_viewer_state`), with byte-identical `tools/list`;
- the `ui://pdf-viewer/mcp-app.html` resource, embedded byte-for-byte (MIT; the licence
  is in `pdf-mcp/assets/LICENSE-server-pdf`);
- the same roots and writability rules, chunked base64 `read_pdf_bytes`, the interact
  command queue with long-poll, inotify file watching, form elicitation, and a
  server-side form-field probe.

Remote URLs are fetched through `curl`. The details, deviations and verification are in
[`pdf-mcp/NOTES.md`](pdf-mcp/NOTES.md). In short: it matched the Node server on 187/187
scripted scenarios, 52/52 form-probe variants, 535/535 fuzzed tool calls, 12/12 live
remote fetches, and 142 of 150 corrupted PDFs. It does **not** port HTTP mode.

## Measured memory (RSS, this machine, 2026-12-17)

| setup | per-process RSS | 4 sessions total |
|---|---|---|
| node server-pdf, one per session (today) | 189.5 MB | **~760 MB** |
| `mcp-share` + node server-pdf | 4 proxies at 2.4 MB, daemon 2.9 MB, one node at 190 MB | **~202 MB** |
| `mcp-share` + `pdf-mcp` | 4 proxies at 2.4 MB, daemon 2.7 MB, pdf-mcp 2.6 MB | ~15 MB |
| `pdf-mcp`, one per session | 2.8 MB idle (10.8 MB after a heavy sequence, mostly reclaimable binary pages) | **~11 MB** |
| mcp-for-blender, one per session | 64 MB | ~256 MB |
| `mcp-share` + mcp-for-blender | 4 × 2.4 MB + 2.7 MB + 64 MB | **~76 MB** |
| comfy-mcp, one per session | 70 MB | ~280 MB |
| `mcp-share` + comfy-mcp | 4 × 2.4 MB + 3.0 MB + 70 MB | **~83 MB** |

The proxy costs about 2.4 MB per session. That is about the same as `pdf-mcp` itself,
so don't wrap `pdf-mcp` in `mcp-share`; wrap the heavy Node and Python servers. The
Blender and Comfy servers were only smoke-tested through `mcp-share` (two clients each
ran `initialize` + `tools/list` against one shared process: 13 and 44 tools).

## Limits of sharing one server across sessions

- **The server sees one client.** It gets one `initialize`: the first client's
  `clientInfo`, capabilities and protocol version. Later clients receive the cached
  answer even if they asked for a different protocol version. A server that adapts to
  client capabilities adapts to the first session only. The daemon tracks only the
  `roots` capability per client.
- **Server state is global.** Things like the Blender scene connection, a selected
  ComfyUI workflow, `logging/setLevel`, and `resources/subscribe` apply to all sessions.
  Resource-update and log notifications go to every session. A subscription is not
  removed when the session that made it leaves.
- **Roots are merged.** Every session can reach files under any other session's roots
  through the shared server. On one user's machine that is usually fine, but it is
  wider than one server per session.
- **Server-to-client requests that aren't roots** (sampling, elicitation) go to a guessed
  session: the one with the newest in-flight request. With two sessions calling tools
  at the same moment, an elicitation could appear in the wrong window.
- **The environment and cwd come from the session that started the daemon**, unless
  they are part of the key (`--key-env` / `--key-cwd`).
- **Recovering from a crash** takes a short gap: a request written in the roughly 100 ms
  window while the daemon is dying can be lost, and Claude then times out on it. A
  server that crashes on startup is given up on after 3 respawns in 60 s.
- **Batches**: JSON-RPC batch arrays (removed from MCP in 2025-06) are split. Each reply
  comes back as its own line.
- **Not yet tested end-to-end inside a real `claude` session.** Testing so far used
  scripted clients plus the real node, Blender and Comfy servers.
