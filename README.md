# feather-code

A dense, low-memory desktop front end for coding-agent CLIs: **Claude Code**, **OpenAI Codex**, and **OpenClaw**
(or any other agent that speaks the Agent Client Protocol). Same ideas as [feather-fm](https://github.com/MasonEG/feather-fm):
tight rows, keyboard first, and its 19 themes in the same `.theme` format.

It is a wrapper, not a re-implementation: every feature of the CLI underneath (tools, skills, hooks, MCP, CLAUDE.md,
compaction, your subscription sign-in) keeps working, because the real CLI does the work.

## Native Linux app (FLTK-rs)

For the low-memory build, use Rust, CMake 3.28 or later, a C++ compiler and the FLTK
Wayland/X11 development dependencies. On Ubuntu 24.04 the relevant packages include
`build-essential cmake pkg-config libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev libwayland-dev wayland-protocols libxkbcommon-dev libdbus-1-dev libdecor-0-dev`.

```bash
cargo build --release --locked --manifest-path app/native/Cargo.toml
app/native/target/release/feather-code
```

The native app shares the Rust agent backends, CLI sign-ins, theme files and `config.json` with the Tauri app.
It imports existing tabs on first launch, combines panes into one tab strip and saves subsequent sessions
to `~/.config/feather-code/native-state.json`. Unsent queued messages reopen as drafts.

Use **Agent → Settings and themes** (`Ctrl+,`) for defaults. The top bar sets the working folder.
The bottom row selects the backend, model, reasoning effort and permissions. Enter sends, Shift+Enter adds a line, and Stop interrupts. Use `Ctrl+T` for a new
tab, `Ctrl+Tab` to cycle, `Ctrl+B` for the sidebar, `Ctrl+F` to filter saved Claude sessions, and
`Ctrl+Shift+F` to search the current transcript. `Ctrl+S` exports the displayed transcript to Downloads.

Right-click a tab, chat, heading or empty tab strip for actions. Middle-click an open chat to close it
and double-click its tab to rename it. Drag tabs or open chats to reorder them. Drag saved chats to
**Pinned** or into the tab strip. Drag folder headings to reorder groups and the sidebar edge to resize it.

Drop a chat on the right side of a transcript to split the view, or press `Ctrl+\`. Both panes share
the tab strip and composer. Click a transcript to target it and press `Ctrl+Shift+M` to swap sides.
Drop files onto a tab, transcript or composer to attach them. Drop a folder on **+** or the sidebar to
start a tab there, or on a fresh chat to set its working folder.

Assistant replies render Markdown as they arrive. Select visible text to copy it, use **Copy code**
above a fenced block, or use **Session → Copy transcript** or `Ctrl+S` to keep the original Markdown.
Click a tool or thinking row to expand it. Failed tools open automatically. Search expands matching
rows. Long tool inputs and results retain the first 6 KiB and last 2 KiB, including in exports.

Web links ask before opening. File links reveal local files, and PNG, JPEG, GIF and BMP links open
a native preview. Scroll to zoom, drag to pan, and double-click to fit. Images load on demand.
Use the Tauri build for inline thumbnails, subagent lanes, the command palette and per-server MCP configuration.

In a local Linux release-build comparison with Xvfb, one empty tab, the same Codex Dark theme and no agent
running, the native app used 8.6 MiB PSS and the Tauri process tree used 127.4 MiB PSS five seconds after launch.
The display server is excluded. Desktop sessions and loaded chats can give different results.

The effort picker is also available in the Tauri composer. Codex and Claude Code save the selection with the tab. ACP agents show their own effort choices once the session connects.

## Tauri app features

- **Tabs and split view.** Each tab is one agent session. A tab starts no process until you send its first message,
  so open tabs cost nothing. Drag tabs to reorder them, to the other pane, or to the right edge to split; double-click
  to rename, middle-click to close. A long tab strip scrolls with the mouse wheel and keeps the shown tab in view.
- **Context menus everywhere** (right-click, `Shift+F10` or the Menu key): rename, duplicate, fork a Claude
  conversation, close others / to the right, copy the session id or folder, reveal the folder or transcript,
  pin or rename a saved session, move it to the Trash (`gio trash`; never deleted outright).
- **Your tabs come back.** On start the last run's tabs reopen (each replays its transcript only when you first look
  at it), drafts included; `Ctrl+Shift+T` reopens a closed tab. Settings → On start turns it off. Kept in
  `~/.config/feather-code/state.json`, apart from `config.json`.
- **Messages queue while the agent works.** Send as often as you like: the extra messages wait at the bottom of the
  log and go one per finished turn; `cancel` (or `Esc`) puts them back in the message box. `↑` / `↓` on the first /
  last line walk back through what you sent.
- **Attachments.** Drop files or folders on a tab (a folder on a fresh tab sets its folder instead), paste an image,
  or use Attach (`Ctrl+Shift+A`). Images go to the agent as images (Claude, ACP; Codex with `--image`), other files as
  paths. Thumbnails in the log open a viewer: wheel zoom, drag to pan, `←` `→` through the tab's images.
- **Subagents in lanes.** Each Agent/Task call is a foldable lane holding what that subagent did, with live tool
  count, tokens and time; transcripts of finished subagents load when you unfold one. Background agents and tasks
  show in the sidebar under their tab and in the status bar; stop them or send running work to the background from
  their menu. A session can start as one of your agents (`claude --agent`, the picker beside the permission mode).
- **Never miss a question.** A tab waiting on a permission (a subagent's included, labelled with its type) pulses,
  the status bar sums running / waiting / unread tabs, and `Ctrl+J` goes to the one that needs you. A desktop
  notification comes when the window is in the background.
- **Saved sessions.** The sidebar lists Claude Code's own transcripts (`~/.claude/projects`), grouped by folder and
  filtered as you type. Opening one replays it, and your next message resumes it with `--resume`.
- **Permission prompts inline.** Allow, Always allow or Deny each tool call, or press `y` / `a` / `n`.
- **Streaming Markdown**, plans, cost, context size and rate-limit use. Each turn's thinking and tool calls fold into
  one "work" line that says what is running, or what ran (`Read ×3  Bash  1 failed`); click it for the steps and
  their output.
- **Its own title bar** by default, drag to move, double-click to maximize; Settings → Title bar puts the system's back.
- **Command palette** (`Ctrl+K`), which also lists the session's slash commands.
- **Find in the session** (`Ctrl+Shift+F`, then `Enter` / `F3`), unfolding whatever hides a match.
- **Copy and export.** Code blocks and messages have a `copy` button (messages copy their Markdown source);
  `Ctrl+Shift+C` copies the last reply. Session → Save transcript as Markdown writes it to your Downloads folder.
- **Memory in the status bar**: the app, the agents, and shared MCP servers, as proportional memory (PSS).
- **Shared MCP servers** (Claude Code): see [`mcp/`](mcp/README.md).

| Back end | How it is driven | Permission prompts |
|---|---|---|
| Claude Code | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` | yes |
| Codex | `codex exec --json`, one process per turn, `codex exec … resume <thread>` after the first | no: Codex `exec` never asks; choose its sandbox instead |
| OpenClaw / ACP | `openclaw acp` (JSON-RPC Agent Client Protocol over stdio), or any ACP agent command | yes |

## Shortcuts

| Key | Does |
|---|---|
| `Enter` / `Shift+Enter` | send / new line |
| `Esc` | interrupt the agent |
| `y` `a` `n` | answer a permission prompt (message box empty) |
| `Ctrl+K` or `Ctrl+Shift+P` | command palette; `/` in an empty message box lists slash commands |
| `↑` / `↓` (first / last line of the message box) | earlier / later sent messages |
| `Backspace` in an empty message box | remove the last attachment |
| `Ctrl+T` / `Ctrl+W` | new / close tab |
| `Ctrl+Shift+T` | reopen the last closed tab |
| `Ctrl+Tab`, `Ctrl+1`…`9` | switch tabs |
| `Ctrl+\` / `Ctrl+Shift+M` | split view / move tab to the other pane |
| `Shift+F10` or the Menu key | context menu of the shown tab (or of the selected sidebar row) |
| `Ctrl+Shift+F10` | tab actions, searchable |
| `Ctrl+J` | go to the tab that needs you (a permission prompt, else unread) |
| `Ctrl+Shift+A` | attach files |
| `Ctrl+Shift+F`, `F3` / `Shift+F3` | find in the session, next / previous |
| `Ctrl+Shift+C` | copy the agent's last reply |
| `Ctrl+O` | open a saved session |
| `Ctrl+B` / `Ctrl+F` | sidebar / filter sessions |
| `Ctrl+Shift+Y` / `Ctrl+Shift+L` | theme (arrows preview, Esc restores) / light-dark |
| `Ctrl+=` / `Ctrl+-` | text size |
| `Ctrl+,` | settings (program paths, defaults, MCP servers) |
| `Tab` in the folder field | complete the path |
| In the image viewer | `←` `→` images, `0` fit, `1` 100%, `+` `-` zoom, `o` open, `c` copy path, `Esc` close |

## Themes

Choose **Codex Light** and **Codex Dark** in Settings → Look to follow the system appearance, or preview themes with `Ctrl+Shift+Y`.
The built-in themes also include Claude Dark and all of feather-fm's themes (`tools/gen-themes.py` regenerates `app/ui/themes.js` from feather-fm's source).
Your own: `~/.config/feather-code/themes/NAME.theme`; feather-fm's `~/.config/feather-fm/themes` is read too, so a theme
written for one works in both. Format: [feather-fm docs/theming.md](https://github.com/MasonEG/feather-fm/blob/main/docs/theming.md).

## Memory

Measured on Pop!_OS 24.04 (COSMIC, Wayland), release build, idle window:

| | proportional (PSS) | resident (RSS) |
|---|---|---|
| feather-code (UI process) | 77 MB | 176 MB |
| WebKit web process | 88 MB | 180 MB |
| WebKit network process | 17 MB | 47 MB |
| **total** | **~180 MB** | ~400 MB |

The webview is most of it, and is as small as WebKitGTK gets: feather-code turns off WebKit's GPU compositing by
default (it saved ~65 MB RSS here; set `WEBKIT_DISABLE_COMPOSITING_MODE=0` to have it back). Each Claude Code CLI
process adds about 150–250 MB RSS whatever front end drives it, and each local MCP server it starts adds its own,
which is what `mcp/` is for.

### MCP servers

Claude Code starts a private copy of every local MCP server for every session. On this machine, with a dozen
desktop sessions open, that was 12 copies of the Node PDF server at ~190 MB RSS each. Settings → MCP offers two fixes per
server, both applied through the `--mcp-config` file feather-code writes for its Claude sessions:

| | 4 sessions, stock | 4 sessions, fixed |
|---|---|---|
| PDF server | 4 × 190 MB ≈ 760 MB | **native** `pdf-mcp`: 4 × ~3 MB · or **shared** Node copy: ~200 MB |
| mcp-for-blender (Python) | ~256 MB | shared: ~76 MB |
| comfy-mcp (Python) | ~280 MB | shared: ~83 MB |

**Shared** runs one copy behind `mcp-share` (a 0.6 MB Rust multiplexer, about 2.4 MB per session for its proxy).
**Native** swaps in a Rust rewrite where one exists, so far only `pdf-mcp`. Remote (URL) servers cost no memory on your machine.
Details and caveats (one shared server means shared state and merged roots): [`mcp/README.md`](mcp/README.md).

## Tauri build

Needs Rust and the WebKitGTK 4.1 / GTK 3 development files (`libwebkit2gtk-4.1-dev` and friends on Debian/Ubuntu).

```bash
cargo build --release --manifest-path app/src-tauri/Cargo.toml
cargo build --release --manifest-path mcp/mcp-share/Cargo.toml   # optional: shared MCP servers
cargo build --release --manifest-path mcp/pdf-mcp/Cargo.toml     # optional: native PDF server
```

Without root, unpack the `-dev` packages into `~/.cache/feather-code-build/sysroot` (`apt-get download`, then
`dpkg-deb -x`, and point each `.pc` file's `prefix=` there) and `. tools/devenv.sh` first.

The binary is `app/src-tauri/target/release/feather-code`. Packages (`.deb`, AppImage) come from the Tauri CLI:
`cargo install tauri-cli && cargo tauri build` in `app/`.

`feather-code --probe claude|codex|acp "prompt" [folder]` drives one back end without a window and prints the events
the UI would get, allowing every permission request: handy for checking an adapter against a new CLI release.

## Status

- MCP: two real Claude Code sessions run together, each calling the shared Node PDF server and native `pdf-mcp`. Both
  got answers; there was one Node process between them, and it exited after its idle timeout. `mcp-share` has
  integration tests (`cargo test --release` in `mcp/mcp-share`). `pdf-mcp` matched the Node server on 920+
  scripted, fuzzed and form-field calls, and 142 of 150 corrupt files; HTTP mode is not ported.

- Claude Code: tested end to end against CLI 2.1.347 (streaming, tools, a permission round trip, results).
- ACP: tested against a protocol-faithful fake agent. Real OpenClaw was not reachable: its gateway rejected the bridge
  with `Device pairing read publication was replaced` (every `openclaw` gateway command fails the same way here).
- Codex: tested a fresh feather-code prompt and a CLI resume of the same thread with Codex CLI 0.179.0-alpha.5.1.

Licence: GPL-3.0-only (the themes come from feather-fm). `mcp/pdf-mcp` embeds MIT-licensed files, see its notice.
