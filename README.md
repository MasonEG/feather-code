<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon.png" />
    <img src="assets/icon-light.png" alt="" width="96" height="96" />
  </picture>
</p>

# feather-code

feather-code is a native desktop app for coding agents, written in Rust with FLTK. You can run Claude Code, Codex, Antigravity and ACP agents in separate tabs, or connect directly to an OpenAI-compatible API.

[Installation](#installation) · [Supported agents](#supported-agents) · [Keyboard shortcuts](#keyboard-shortcuts) · [Themes](#themes) · [Memory usage](#memory-usage) · [Configuration and usage](#configuration-and-usage)

**Status:** [Alpha](#status). Linux is the primary platform. The macOS and Windows builds are experimental.

## Chat layouts

### Chat with both sidebars open

The left sidebar groups saved chats by project folder. The inspector on the right has three tabs: **Status** (session settings, token usage), **Subagents** and **Changes** (Git: diffs, staging, committing and pushing). Press `Ctrl+B` to toggle the sidebar and `Ctrl+Shift+B` to toggle the inspector.

<img src="docs/screenshots/demo/open-dark.png" alt="A gallery project with saved chats on the left, a conversation in the centre and the Status inspector on the right." width="100%" />

<details>
<summary>Show this layout in light mode</summary>

<img src="docs/screenshots/demo/open-light.png" alt="A gallery project with saved chats on the left, a conversation in the centre and the Status inspector on the right." width="100%" />

</details>

### Chat with both sidebars hidden

Drag files into the message box to attach them. On Linux, you can also paste images from the clipboard. Image previews appear above your message. Click a tool call to see its input and output. Failed calls expand automatically. Code blocks include syntax highlighting and a **Copy** button.

<img src="docs/screenshots/demo/focus-dark.png" alt="Two image previews above a user request, collapsed Read and Edit calls, expanded Bash output and a CSS reply." width="100%" />

<details>
<summary>Show this layout in light mode</summary>

<img src="docs/screenshots/demo/focus-light.png" alt="Two image previews above a user request, collapsed Read and Edit calls, expanded Bash output and a CSS reply." width="100%" />

</details>

### Split view

Press `Ctrl+\` or drag a chat to the right edge to show two tabs side by side. In this example, Codex edits the gallery layout while Claude Code checks the photo captions. In a split, ordinary Send goes to the active pane. In a compare group, the button beside Send toggles between **This chat** and **All** with the number of recipients. `Ctrl+Shift+Enter` sends the prompt and attachments to every tab in the active compare group, even when **This chat** is selected and some tabs are off screen. Outside a compare group the shortcut sends to both split panes.

<img src="docs/screenshots/demo/split-dark.png" alt="Codex shows the gallery CSS on the left. Claude Code shows test results and a table of photo credits on the right." width="100%" />

<details>
<summary>Show this layout in light mode</summary>

<img src="docs/screenshots/demo/split-light.png" alt="Codex shows the gallery CSS on the left. Claude Code shows test results and a table of photo credits on the right." width="100%" />

</details>

## First steps

A new chat lists what is left to do:

1. **Connect an agent.** Install Claude Code, Codex or Antigravity and sign in with it, or add an API endpoint in **Menu → Connections…**.
2. **Choose a project folder.** The agent works in this folder. If it is not a Git repository, **Initialize Git** in the inspector’s **Changes** tab makes it one.
3. **Write a message.** Type `/` for commands and `@` to mention a file, as many as you like.

In the inspector’s **Status** tab, click a heading to open or close it. Each chat remembers its own. **Session** looks the same for every agent. The card below it has the name of the chat's connection and shows what depends on it: session ID, process, context, limits and compacting.

## Reviewing approvals

If a background chat or worker needs a decision, click the approval count at the start of the status bar or press `Ctrl+J`. The Status tab shows the request, its source and the available decisions. In narrow windows the sidebar and inspector take turns. The one you ask for stays visible until both fit again. Your saved widths stay the same.

Review the tool input and the scope above the buttons. **Allow once** covers this request. **Always** is available only for a repeat grant. Claude shows the proposed change and where it applies. API connections remember the tool for the running agent, including calls with different arguments. ACP agents can supply their own rule. If Feather remembers a one-time ACP choice locally, the prompt says whether it covers identical input or any arguments to the named MCP tool. **Deny** remains available.

## Continuing an API turn

Under **Menu → Connections…**, each API connection has a **Tool round limit**. Leave it blank for 64 rounds per turn, enter a positive number to change it, or enter `0` for unlimited. All tools requested in one model reply count as one round. The limit applies to new turns, including those started with `/continue`. Unlimited turns can keep using tools and incurring charges until you stop them.

When the last allowed batch finishes, Feather keeps its results and marks the turn **Incomplete**. Send `/continue` in the same live chat to ask the model for its next response. Reopened chats restore text only, so review the transcript and send a new instruction after reopening. Feather sends the existing results without running those calls again. The model can request new actions under the usual permission rules.

Feather also marks incomplete streams, replies cut short by the server, and reasoning without an answer. Review any partial text before continuing. A broken tool batch is rejected as a whole. Tool calls printed as ordinary text never run. The streaming connection times out on a sustained stall, so an active reply can run longer than ten minutes.

## Supported agents

Open **Menu → Connections…** to find installed CLIs, configure executable paths, add API endpoints or test a connection. CLI sessions use the agent’s own sign-in and configuration. Support for tools, hooks, project instructions and MCP servers depends on the agent.

- **Command-line agents** include Claude Code, OpenAI Codex and Antigravity (`agy`).
- **Agent Client Protocol (ACP)** connections support OpenClaw and other ACP-compatible commands.
- **OpenAI-compatible API** connections use a name, base URL, optional key or environment variable, and model. Use **Test** to discover models or enter a model ID yourself.

<details>
<summary><b>Backend commands and permissions</b></summary>

| Backend | Command or protocol | Permission prompts | Notes |
|---|---|---|---|
| **Claude Code** | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` | Yes | Supports subagent lanes, background tasks, MCP config overrides, and saved session replay from `~/.claude/projects` |
| **OpenAI Codex** | `codex app-server` by default, `codex exec --json` for custom arguments and team workers | Sandbox mode | Choose `Read only`, `Workspace write`, or `Full access` from the composer bar |
| **Antigravity (`agy`)** | `agy acp` (Agent Client Protocol over stdio) | Yes | Auto-loads available models, reasoning effort (`thought_level`), and approval modes (`default`, `accept-edits`, `auto`, `plan`) |
| **OpenClaw / Custom ACP** | `openclaw acp` or any JSON-RPC 2.0 ACP agent command | Yes | Configure any ACP-compliant CLI in **Menu → Connections…** |
| **OpenAI-compatible API** | HTTP streaming via `curl` | Yes | Uses `/chat/completions` and optionally `/models`. Supports image attachments, built-in coding tools, local MCP tools and teams. |

**Codex chats stream replies by default.** Leave **Extra args** empty in **Menu → Connections… → Codex**. Custom arguments and team workers use `codex exec`, which displays each message when it finishes. If the server disconnects, check the chat and any file changes before retrying. Feather never automatically resends the prompt.

Choose a connection and model for each agent in **Agents…**. Add agents to a team and choose who they can start in **Teams…**. See [Teams of agents](#teams-of-agents).

If a provider rejects tools, feather-code shows the error. Choose **Chat only** to continue without coding or orchestration tools.

</details>

## Installation

Download the package for your system from [GitHub Releases](https://github.com/MasonEG/feather-code/releases).

| System | Installation |
|---|---|
| Debian 12, Ubuntu 22.04 or newer | `sudo apt install ./feather-code_*_amd64.deb` |
| Fedora | `sudo dnf install ./feather-code-*.x86_64.rpm` |
| Any Linux | `chmod +x feather-code-*.AppImage`, then run it |
| Flatpak | `flatpak install --user ./feather-code-*.flatpak` |
| macOS 11 or newer (experimental) | Open the `.dmg` for Apple silicon (`arm64`) or Intel (`x86_64`) and drag the app to Applications |
| Windows 10 or newer (experimental) | Run the `-setup.exe`, or unpack the `.zip` |

Linux packages are x86_64 and need glibc 2.35 or newer. Each release comes with a `SHA256SUMS` file.

<details>
<summary><b>Platform requirements and limitations</b></summary>

- **Flatpak runs on the host without sandboxing** so it can start agent CLIs, Git and the shell.
- **macOS and Windows builds are unsigned.** On macOS, you may need to allow the app in **System Settings → Privacy & Security**. Windows may show a SmartScreen warning. CI checks that the window opens on Windows and Intel Macs. The Apple silicon build is compiled only. Neither platform has been tested manually.

- **Windows** needs [Git for Windows](https://git-scm.com/download/win), whose shell also runs plugin hooks and the API agents' commands. Stopping an agent ends it at once. Desktop notifications, pasting images, memory figures and the MCP companions are missing.
- **macOS** lacks pasting images and memory figures, and processes that leave their agent's process group are not found when it stops.

</details>

### Build from source

The default build requires Rust 1.91 or newer, a C++ compiler, CMake 3.28 or newer and the development libraries listed below.

```bash
cargo build --release --locked
./target/release/feather-code
```

If CMake is missing or too old, add `--features fltk/fltk-bundled` to use prebuilt FLTK libraries.

<details>
<summary><b>Packages you need on Ubuntu, Debian and Fedora</b></summary>

On Ubuntu / Debian:

```bash
sudo apt install build-essential cmake pkg-config \
  libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev \
  libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev \
  libwayland-dev wayland-protocols libxkbcommon-dev libdbus-1-dev libdecor-0-dev
```

On Fedora:

```bash
sudo dnf install gcc-c++ cmake pkgconf-pkg-config \
  libX11-devel libXext-devel libXft-devel libXinerama-devel libXcursor-devel \
  libXrender-devel libXfixes-devel pango-devel mesa-libGL-devel \
  wayland-devel wayland-protocols-devel libxkbcommon-devel dbus-devel libdecor-devel
```

> **Color emoji note:** `wayland-protocols` (`wayland-protocols-devel` on Fedora) is required for `fltk-sys` to enable its native Wayland backend. If it was missing during an earlier build, CMake silently falls back to X11/XWayland, which cannot render COLRv1-only color emoji fonts (such as Fedora's `Noto-COLRv1.ttf`). After installing it, run `cargo clean -p fltk-sys && cargo build --release --locked`.

</details>

<details>
<summary><b>Build in a container with Podman or Docker</b></summary>

fltk-sys builds FLTK from source with CMake (3.28 or newer). If your system CMake is missing or older, either use the `fltk/fltk-bundled` feature above, or build in a container. The Ubuntu 24.04 package provides CMake 3.28.3:

```bash
podman run --rm -v "$PWD":/src:Z -w /src docker.io/library/ubuntu:24.04 bash -c '
  apt-get update && apt-get install -y build-essential cmake pkg-config curl ca-certificates \
    libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev libxrender-dev \
    libxfixes-dev libpango1.0-dev libgl1-mesa-dev libwayland-dev wayland-protocols \
    libxkbcommon-dev libdbus-1-dev libdecor-0-dev &&
  curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal &&
  . "$HOME/.cargo/env" && cargo build --release --locked'
```

For Docker, replace `podman run` with `docker run`. The build writes the binary to `target/release/feather-code` in your checkout.

</details>

<details>
<summary><b>Optional MCP tools</b></summary>

```bash
cargo build --release --manifest-path mcp/mcp-share/Cargo.toml   # multiplex local MCP servers across sessions
cargo build --release --manifest-path mcp/pdf-mcp/Cargo.toml     # native Rust PDF MCP server (~3 MB vs ~190 MB Node)
```

For the PDF plugin, build the second binary, then use **Plugins… → Add folder…** and select `mcp/pdf-mcp`. Keep the build in that folder. Disable other servers named `pdf` to avoid a name conflict. The app no longer swaps in a different program automatically.
</details>

<details>
<summary><b>Installing your own build</b></summary>

Put the binary, the launcher entry and the icon in `~/.local` (make sure `~/.local/bin` is on your `PATH`):

```bash
install -Dm755 target/release/feather-code ~/.local/bin/feather-code
install -Dm644 packaging/feather-code.desktop ~/.local/share/applications/feather-code.desktop
install -Dm644 assets/icon.png ~/.local/share/icons/hicolor/512x512/apps/feather-code.png
```

Run `update-desktop-database ~/.local/share/applications` if your desktop does not pick up the entry at once.

</details>

## Keyboard shortcuts

Press `Ctrl+K` to search the command palette. It lists every command; the main menu (☰ at the top left, or `F10`) has the most used ones. **Menu → …** in this guide means that button.

| Key | Action |
|---|---|
| `Enter` / `Shift+Enter` | Send message / insert newline (**Settings → Send messages with** can make `Enter` insert a newline, so that only `Ctrl+Enter` sends) |
| `Ctrl+Enter` | Send, or queue while an agent is running |
| `Ctrl+Shift+Enter` | Send to every tab in the compare group, or to both split panes |
| `Esc` | Interrupt running agent |
| `Ctrl+K` or `Ctrl+Shift+P` | Command palette |
| `/` or `@` at the start of a word in a message | List of slash commands, or of files and folders, that follows what you type. `↑`/`↓` choose, `Enter` or `Tab` inserts, `Esc` closes. `Enter` on a command typed in full sends it. An agent's built-in commands run only at the start of a message; those of plugins work anywhere |
| `Backspace` / `Delete` at or in a `/command` or `@file` | Remove all of it. `Ctrl+Z` brings it back |
| `↑` / `↓` (first / last line of composer) | Cycle through previously sent messages |
| `Ctrl+Space` | Open that list again for the `/command` or `@file` at the cursor |
| `Ctrl+Shift+E` | Insert emoji (also completes a `:shortcode` prefix at the cursor) |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+T` | Reopen last closed tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+1`…`Ctrl+9` | Switch to tab N |
| `Ctrl+J` | Jump to a tab that needs you (permission or unread output) |
| `Ctrl+\` / `Ctrl+Shift+M` | Toggle split view / move the tab to the other pane |
| `Ctrl+B` / `Ctrl+Shift+B` / `Ctrl+F` | Toggle sidebar / toggle inspector / filter saved sessions |
| `Ctrl+Shift+F`, `F3` / `Shift+F3` | Find in transcript, next / previous match |
| `Ctrl+Shift+A` / `Ctrl+V` | Attach files / paste clipboard image (`wl-paste` or `xclip`) |
| `Backspace` (empty composer) | Remove last attachment |
| `Ctrl+S` | Export transcript as Markdown to Downloads |
| `Ctrl+Shift+L` | Toggle light / dark appearance |
| `Ctrl+Shift+K` | Choose theme (searchable, live preview) |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Increase / decrease / reset text size |
| `Ctrl+,` | Open Settings and themes |
| `F10` | Open the main menu (the ☰ button at the top left) |
| `Shift+F10` / Menu key | Context menu for active tab or selected sidebar row |
| `Ctrl+Q` | Quit |
| Image preview gallery | `←` `→` switch, scroll zoom, drag pan, `0` fit, `1` 100%, `c` copy path, `o` open externally, `Esc` or a click beside the image closes |

## Themes

Press `Ctrl+Shift+L` to switch between light and dark mode. Open **Menu → View → Choose theme…** (`Ctrl+Shift+K`) to search and preview themes. Press `Enter` to apply the selection or `Esc` to restore the previous theme.

The chat layouts above use Codex Dark and Codex Light with enlarged text. Use `Ctrl+=` and `Ctrl+-` to adjust the size or `Ctrl+0` to reset it.

The same conversation appears below in six built-in themes. Each theme sets the colours for messages, tool calls and syntax highlighting.

<img src="docs/screenshots/demo/themes.png" alt="The same TypeScript edit in Synthwave, Fjord and Phosphor across the top, with Salmon Press, Solarized Light and Catppuccin Latte below." width="100%" />

<details>
<summary><b>Built-in and custom themes</b></summary>

The app includes 60 themes from three sources.

- `Codex Dark`, `Codex Light` and `Claude Dark`.
- All 19 themes from [feather-fm](https://github.com/MasonEG/feather-fm), including `Blender Dark/Light`, `Bloomberg`, `Fjord`, `Phosphor`, `Salmon Press`, `Synthwave` and `Tailwind`.
- 38 themes converted from [gpui-kit](https://github.com/longbridge/gpui-kit) (Apache-2.0), including `Default Dark` (black and white with bright accents), `Ayu`, `Catppuccin`, `Everforest`, `Flexoki`, `Gruvbox`, `Solarized` and `Tokyo Night`.

### Custom themes

- Custom themes live in `~/.config/feather-code/themes/NAME.theme` (and `~/.config/feather-fm/themes` is read automatically so themes work in both apps).
- Theme format documentation: [feather-fm `docs/theming.md`](https://github.com/MasonEG/feather-fm/blob/main/docs/theming.md). `feather-code` uses a theme's colours only: `radius`, `caps`, `mono`, `lines` and `font` are ignored, so every theme has the same controls.
- Syntax colours come from the theme's palette and are adjusted until they are readable. Set your own in a `.theme` file with `syn_keyword`, `syn_string`, `syn_comment` and so on. Nested brackets take `syn_bracket1`, `syn_bracket2` and `syn_bracket3` in turn.
- Run `python3 tools/gen-themes.py` to regenerate `assets/themes.js` from `feather-fm` sources.
- Run `python3 tools/gen-gpui-themes.py [path-to-gpui-kit]` to regenerate `assets/themes-gpui.js` (defaults to `../gpui-kit`).

</details>

## Memory usage

| Front end | Idle memory (PSS) |
|---|---|
| **feather-code** | **~14.5 MiB** |
| Previous WebKitGTK frontend | ~127 MiB |

<sub>Linux, release build, one empty tab, Codex Dark, no agent running, display server not counted. The first row was measured on X11 in December 2026, the second when that version was retired.</sub>

Claude Code normally starts a separate process for each local MCP server in each session. In **Menu → MCP servers…**, you can share a server across sessions. Sessions that share a server also share its state, including any open Blender scene or ComfyUI workflow.

<details>
<summary><b>MCP server memory usage across four sessions</b></summary>

| MCP server | Separate processes | Shared or native server |
|---|---|---|
| PDF server | 4 × 190 MB ≈ **760 MB** | **native `pdf-mcp`**: 4 × ~3 MB · or **shared** Node: ~200 MB |
| `mcp-for-blender` (Python) | ~256 MB | **shared**: ~76 MB |
| `comfy-mcp` (Python) | ~280 MB | **shared**: ~83 MB |

- **Shared** runs a single server behind `mcp-share` (~0.6 MB Rust multiplexer, ~2.4 MB per-session proxy).
- The optional `pdf-mcp` plugin runs a separate Rust server in each chat by default.
- See [`mcp/README.md`](mcp/README.md) for architecture details and caveats.

</details>

## Configuration and usage

<details>
<summary><b>Settings and file locations</b></summary>

- **Settings:** `~/.config/feather-code/config.json` (including `composer_max_width_pct` and `api_endpoints`)
- **API keys:** `~/.config/feather-code/secrets.json` (written `0600` from the first byte; never stored in `config.json`)
- **Session state:** `~/.config/feather-code/native-state.json` (unsent queued messages reopen as drafts)
- **Connections:** **Menu → Connections…** to configure CLI paths, manage OpenAI-compatible endpoints and their default system prompts, test connections live, and auto-load models
- **System prompt:** **Menu → This chat → Context viewer…** (or **View Context** in the inspector's **Status** tab) to view the effective prompt and edit per-session or endpoint-default instructions
- **Appearance & defaults:** **Menu → Settings…** (`Ctrl+,`) to configure themes, UI scale, fonts, default folder, and composer max width (`35%–100%`, default `60%`)
- **MCP servers** are managed under **Menu → MCP servers…**. The inspector shows their status under the connection name.
- **Run records:** `~/.config/feather-code/orchestrator-runs/` holds one private JSON-lines file per session that starts workers. The newest 200 are kept. Turn them off with `"orch_run_records": false` in `config.json`

</details>

<details>
<summary><b>MCP setup and status</b></summary>

**Use saved MCP servers** includes enabled standalone entries. Enabled plugins supply their own servers independently. The checkbox beside each server controls whether Feather offers it. **Strict MCP config for Claude** limits Claude to the supplied configuration when saved MCP configuration is enabled. Changes apply at the next connection start.

| Connection | How MCP tools reach the model |
|---|---|
| Claude Code | Feather passes a private per-session configuration to Claude. |
| Codex | Feather supplies local commands and remote HTTP URLs through CLI configuration. Header values use environment variables. Use distinct server names and environment keys. |
| ACP and Antigravity | Feather sends the list when opening or resuming a session. The agent determines which transports work. |
| API | Check **API** beside a local server. The first turn in a tool-enabled mode starts the selected servers. The model must support function calling. |

Hover over **MCP** in **Status** for server names. API chats show discovery results, tool counts and failures. Other connections show what Feather configured. The CLI may also have servers of its own.

API connections support stdio tools. Use letters, digits, underscores and hyphens for server and tool names. The full function name can have up to 64 characters. Chat only and Plan omit external tools. Other modes ask before a call unless you chose Auto or already approved that tool for the session. Text and structured results go back to the model. Images appear in the transcript and the model receives the cached file path. A timeout or cancellation closes the affected client. Start a new turn to retry. Only enable servers you trust. Their startup commands run locally, and the selected endpoint receives tool descriptions and results.

**Agents… → MCP servers** accepts comma-separated names (`mcpServers` in Markdown). Empty inherits the available servers. A list narrows what Feather supplies. Subagent tool permissions can narrow it further. A whole server uses `mcp__docs` and a single API tool uses `mcp__docs__read`. A CLI can still have independently configured tools.

**Shared** routes local clients through `mcp-share`. It is off by default for new entries. Leave it off for accounts, browser tabs or any state that should stay separate. Existing sharing choices are preserved.

</details>

<details>
<summary><b>Plugins and project trust</b></summary>

For occasional browsing, install a skill that calls a browser CLI. Type `/` to find it. A skill sends instructions to the agent, so the connection needs permission to run commands. For multi-step browsing, use a browser MCP plugin on a connection that supports it. Leave server sharing off to keep tabs and cookies separate between chats.

Projects can define plugins, teams, rules and agents in `.feather-code/plugins`, `.feather-code/teams`, `.feather-code/rules`, `.feather-code/agents` and `.claude/agents`. These files can instruct the agent or run commands.

**Trust this project?** lists new or changed content. Choose **Trust project** to approve the listed versions or **Don't trust** to continue without them. You can review that decision later under **Menu → Plugins…**. The app also shows staged plugin installs and updates before applying them.

Changes require approval again. The app rechecks project hooks before running them, but a trusted plugin can call other project files without further checks. Plugins should write logs and state to `FEATHER_PLUGIN_DATA` because writing to the plugin directory triggers another trust prompt.

</details>

<details>
<summary><b>Rewind</b></summary>

feather-code saves a checkpoint before each turn. To restore the files and transcript, choose `Rewind: …` in the command palette or a turn under **Checkpoints** in the inspector's **Status** tab and click **Rewind**.

- Files that did not exist at that checkpoint go to the Trash. Nothing is deleted outright.
- Files come back byte for byte, line endings included. Files behind Git LFS, git-annex, git-crypt or transcrypt are restored through git's own filters instead.
- The present state is saved first, in git (a private ref) or as a folder copy. **Undo last rewind (files)** in the palette restores it.
- Stop the agent and any other chats working in that folder before rewinding. The message box keeps your draft.
- Branches, commits and the stash are never touched. The home folder and very large folders are not saved, and rewind says so.

</details>

<details>
<summary><b>Context and long chats</b></summary>

The inspector's Status tab and the status bar show how full the agent's context is, for agents that report it: Claude, ACP agents that send usage, Codex, and API connections.

- **Compact** (inspector, **Menu → This chat**, palette) sends the agent's own compact command: `/compact` for Claude, for ACP agents the one they list, and `/compact` for API connections, where feather-code does the work itself. `/compact` followed by a few words says what the summary should focus on. Your unsent text stays in the message box.
- **Continue in a new chat** opens a second chat with the same settings. Your first message there goes out with the first request and the newest messages of the old one, shortened to about 12,000 characters. The old chat stays as it is. Use this for agents that cannot compact from here; **Compact** is greyed out for them.

Chats on API connections, such as a local `llama-server`, also compact by themselves when the context reaches a share of the window. Set both for each connection under **Menu → Connections…**:

- **Context window:** in tokens, such as `65536` or `64k`. Leave it blank to ask the server. llama.cpp is asked at the start of each turn, so a restart with another `-c` is noticed.
- **Auto-compact:** the share at which it happens (75% by default), or **Off**. If the server refuses a request as too long, the chat is compacted and the request sent once more, also when this is off.

Old tool output goes first. If that does not free enough, the model writes a summary of the older messages, and the request it is working on stays word for word. If no summary comes back, the conversation stays as it is. Only after the server has refused the request does a short extract take the summary's place, and the chat says so. The transcript you see always stays complete.

</details>

<a id="agent-definitions"></a>
<details>
<summary><b>Agent definitions: create and edit your own agents</b></summary>

An agent definition is a Markdown file with instructions for a specialist, such as a code reviewer, and settings for it above them. **Menu → Agents…** lists all of them. You can create, edit, duplicate and delete your own there, in a form or with **Edit as text**.

| Kept in | Folder | Used by |
| :--- | :--- | :--- |
| **User** | `~/.config/feather-code/agents` | feather-code, in every project |
| **User, shared with Claude Code** | `~/.claude/agents` | Claude Code too |
| **Project** | `.feather-code/agents` | feather-code, in this project |
| **Project, shared with Claude Code** | `.claude/agents` | Claude Code too |

- If two have the same name, the project's counts more than the user's. The other one is marked **overridden**.
- Those in a project that you have not trusted are marked **untrusted** and are not used.
- Those of plugins can be read, and copied with **Duplicate**.
- Fields that the form does not show, comments and the order of the file are kept when you save. **Delete** moves the file to the Trash.
- **Use in this chat** has a chat that is not running start as that agent.
- **Builds on** (`extends: other-agent`) takes over what this agent does not say itself. Its instructions follow the other's.

These fields matter when the agent works in a [team](#teams-of-agents):

| In the file | What it does |
| :--- | :--- |
| `connection: codex` and `model: gpt-5.4` | Always runs on exactly this. `effort` can be set too |
| `connection: codex` | Runs on this connection; the agent that starts it may choose the model |
| `connection: any` | The agent that starts it may choose any connection that is set up, and any model |
| no `connection` | Runs on the connection of the agent that starts it, which may choose the model. `model` is the default |
| `check: cargo test` | Must succeed before the work counts as done |
| `check_retries: 2` | How often a failed check sends the agent back (default 2, max 5) |
| `isolation: worktree` | Works in a Git worktree of its own, if the folder is in a repository |

A connection is `claude`, `codex`, `antigravity`, `acp`, or the ID or name of an API endpoint. An agent on another connection sends your code to that service.

</details>

<a id="teams-of-agents"></a>
<details>
<summary><b>Teams of agents: who works together and who starts whom</b></summary>

A team is a list of [agent definitions](#agent-definitions) with instructions. Choose one for a chat under **Team** in the inspector's **Status** tab. **None** is the default: the chat then starts no agents.

**Menu → Teams…** creates and edits them. The team is drawn as a tree, with the main chat at the top. **Add agent** puts an agent below the selected one, which may then start it. **At once** says how many of an agent may run at the same time, and **Edit agent…** opens its definition.

A team is also a short Markdown file, in `~/.config/feather-code/teams`, in `.feather-code/teams` of a project, or in the `teams` folder of a plugin:

```markdown
---
name: Ship a feature
agents:
  - planner -> implementer, reviewer
  - implementer x3
  - reviewer
budget: $5
---
Plan first. Give every implementer its own files, then have the result reviewed.
```

- `planner -> implementer, reviewer` means that the planner may start these two. The main chat may start every agent that no other agent starts, here the planner. A line `main -> planner, reviewer` says it exactly.
- `implementer x3` allows three of them at once. Without a number it is one.
- `budget` stops the agents when the chat has cost this much. It needs a connection that reports its cost.
- `chat: all` or `chat: siblings` adds a group chat (see below).
- The text is for the main chat and for every agent that may start others.

Agents see whom they may start with `list_subagent_profiles`, and start one with `spawn_subagent` (`--orch-ctl spawn --slot implementer --model …`). A team can have agents on different connections, for example a Claude chat whose planner runs on Codex: set `connection` in the planner's definition.

An agent with few tools may start one that has more, if the team says so. Its permission mode is never broader than that of the agent that starts it, except for agents that the main chat starts, which use the mode of their definition.

</details>

<details>
<summary><b>Agents at work: messages, group chats, tools and checks</b></summary>

The agents that a chat starts are its subagents. An agent works in the chat's folder, or in a Git worktree of its own if its definition has `isolation: worktree` and the folder is in a repository. The agent that starts it can decide otherwise with `worktree` (`--worktree false`).

- **Messages.** A worker can message its parent, its siblings (workers started by the same parent) and its own subagents, with `send_message` and `read_messages`. Scripts use `--orch-ctl send` and `inbox`. A busy worker gets a message when it reads its messages or when its turn ends. An idle one starts a new turn for it. Messages to the main chat end its `wait_subagents`, show as a note, and go along with your next prompt. Agents can start at most 10 turns of one worker before its parent has to give it work again.
- **Trust.** Messages are marked as coming from an agent, not from you. A worker with fewer permissions can still influence one with more, so keep that in mind.
- **Group chats.** A team can have a shared chat, which is off by default: one for the agents that the same agent started (`chat: siblings`, named `#siblings`), or one for everyone (`chat: all`, named `#global`), which includes the main chat, only within one tab. Agents post with `send_message` to those names and read with `read_messages`. Posts wake nobody: agents see them when they read their messages or with their next turn. An @mention (`@sub-3`, `@main`) notifies that agent and starts a turn if it is idle, within the same limit of 10 turns. Reads give at most the newest 20 unseen posts. The main chat gets only mentions, along with your next prompt. Every agent reads every post, so chats cost more tokens as the number of agents grows.
- **Tools.** `tools` and `disallowedTools` of an agent definition are enforced on Claude and API connections. Codex and ACP agents ignore them, so an agent with such lists and `connection: any` is not offered there. The tools for working with other agents always stay available. Allowing Bash allows everything a shell can do.
- **Checks.** The `check` command of an agent definition runs in the agent's folder with your own rights, outside its sandbox, for up to 10 minutes. If it fails, its output goes back to the agent. When the retries run out, the agent fails.
- **Approvals.** A worker that needs your permission stops until you answer in the inspector's **Status** tab (`Ctrl+J`). The chat says so, and a notification reminds you after 2, 15 and 60 minutes. After 30 seconds without an answer, the agent waiting for the worker is told as well. It cannot answer for you.
- **Auto mode.** Antigravity's Auto mode asks before every tool that changes something, so also before each subagent. feather-code answers that for you, only for its own tools that start and manage subagents and only in Auto mode. **Settings → Subagents in Auto mode** can make it ask again. What a worker does is still subject to its own permissions.
- **Following and continuing workers.** An agent can see what its workers are doing with `read_subagent_log` (`--orch-ctl log --id <id>`), and continue one that failed or was stopped with `message_subagent`. The worker keeps its conversation, except on ACP agents that cannot reopen one. If you stopped it, it goes on only after you write to it or to the main chat.
- **Run records.** Each session that starts workers keeps a record of prompts, tool calls and their results, permission requests and answers, messages, checks, results and cost. Open it with **Show run record** in the Subagents tab. It stays on this computer. It is not tamper-proof: an agent with shell access could change it.
- **Subagents tab.** It shows each worker's cost (where the backend reports it), its check result and its unread messages. You can read the group chats there and post in them with **Group chat**. Posts are in the run record.

</details>

<details>
<summary><b>Kept worktrees</b></summary>

When you close a tab, feather-code removes a worker’s worktree only if Git confirms it is clean. Ignored files count as changes, except for build output such as `target` or `node_modules`. The app lists retained worktrees when it closes. Open **Kept worktrees…** in the command palette to inspect or discard them.

</details>

<details>
<summary><b>Running more than one copy</b></summary>

The first copy holds a lock on `~/.config/feather-code/instance.lock` and keeps the open tabs. A second copy still opens, and warns that its tabs will not be remembered after you quit. Its settings are still saved.

</details>

## Status

feather-code is in alpha. Automated tests cover parts of the interface. Some interactions still require manual testing.

<details>
<summary><b>Test coverage by component</b></summary>

- **Native FLTK-rs app:** Unit tests (`cargo test --locked`) cover Markdown & `:shortcode:` emoji rendering, emoji grapheme clustering, searchable model pickers, composer width layout, sidebar folder labels, transcript folding/clipping, session state/system prompt inheritance, navigation/drag-and-drop, command palette filtering, and connection probes.
- **OpenAI-compatible API endpoints:** Unit tests cover SSE streaming, coding tools and approval modes, native multi-agent orchestration RPCs over `FEATHER_ORCH_SOCK`, multi-endpoint configuration, and trust-gated workspace rule loading with symlink containment.
- **Claude Code:** Tested end-to-end (streaming, tool rows, permission round trips, subagent replay, and results).
- **Antigravity (`agy`):** Live ACP `initialize` + `session/new` handshake, model discovery, reasoning effort (`thought_level`), and approval mode switching verified against `agy acp`.
- **Codex:** Fresh prompts and CLI thread resume tested end-to-end.
- **MCP tools** have automated tests for API tool approval, image results, cancellation and sharing. External CLI support depends on the installed agent.

</details>

See [AGENTS.md](AGENTS.md) for the source layout, build instructions and test commands. [CHANGELOG.md](CHANGELOG.md) lists changes by release.

## License

feather-code is licensed under [GPL-3.0-only](LICENSE). The theme catalogue includes themes from [feather-fm](https://github.com/MasonEG/feather-fm) and [gpui-kit](https://github.com/longbridge/gpui-kit). `mcp/pdf-mcp` embeds MIT-licensed assets. See the [third-party notice](mcp/pdf-mcp/assets/LICENSE-server-pdf) for details.
