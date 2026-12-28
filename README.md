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

Press `Ctrl+\` or drag a chat to the right edge to show two tabs side by side. In this example, Codex edits the gallery layout while Claude Code checks the photo captions. Press `Ctrl+Shift+Enter` to send the same prompt to both panes or to every tab in a compare group.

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

## Supported agents

Open **Menu → Connections…** to find installed CLIs, configure executable paths, add API endpoints or test a connection. CLI sessions use the agent’s own sign-in and configuration. Support for tools, hooks, project instructions and MCP servers depends on the agent.

- **Command-line agents** include Claude Code, OpenAI Codex and Antigravity (`agy`).
- **Agent Client Protocol (ACP)** connections support OpenClaw and other ACP-compatible commands.
- **OpenAI-compatible API** connections include OpenRouter, Hugging Face, OpenAI, Ollama, LM Studio and vLLM. You can save multiple endpoints with separate names and default models.

<details>
<summary><b>Backend commands and permissions</b></summary>

| Backend | Command or protocol | Permission prompts | Notes |
|---|---|---|---|
| **Claude Code** | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` | Yes | Supports subagent lanes, background tasks, MCP config overrides, and saved session replay from `~/.claude/projects` |
| **OpenAI Codex** | `codex exec --json` (`resume <thread>` after turn 1) | Sandbox mode | Choose `Read only`, `Workspace write`, or `Full access` from the composer bar |
| **Antigravity (`agy`)** | `agy acp` (Agent Client Protocol over stdio) | Yes | Auto-loads available models, reasoning effort (`thought_level`), and approval modes (`default`, `accept-edits`, `auto`, `plan`) |
| **OpenClaw / Custom ACP** | `openclaw acp` or any JSON-RPC 2.0 ACP agent command | Yes | Configure any ACP-compliant CLI in **Menu → Connections…** |
| **OpenAI-compatible endpoints** | HTTPS/HTTP SSE (`/chat/completions` & `/models`) via `curl` | Yes | Add multiple named endpoints in **Menu → Connections…** (presets for OpenRouter, Hugging Face, OpenAI, Ollama, LM Studio, or custom `/v1` URLs); API keys stored `0600` in `secrets.json` or read from configurable env vars; supports streaming reasoning/text, image attachments, built-in coding tools (`Ask first`, `Accept edits`, `Auto`, `Plan`, `Chat only`), and native multi-agent orchestration tools |

What a worker runs on is set by its role’s **Runs on** (see [Teams of agents](#teams-of-agents)). For one fixed agent on a named API connection, leave the model blank to use the connection’s default. Set **System prompt** separately to use the agent default, inherit the immediate parent’s prompt, supply custom instructions, or append them to the parent’s prompt. Set **May start** to no roles to prevent that worker from spawning more workers.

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
- **macOS** lacks pasting images, memory figures and `pdf-mcp`, and processes that leave their agent's process group are not found when it stops.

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
<summary><b>MCP companion binaries</b></summary>

```bash
cargo build --release --manifest-path mcp/mcp-share/Cargo.toml   # multiplex local MCP servers across sessions
cargo build --release --manifest-path mcp/pdf-mcp/Cargo.toml     # native Rust PDF MCP server (~3 MB vs ~190 MB Node)
```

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

Claude Code normally starts a separate process for each local MCP server in each session. In **Menu → MCP servers…**, you can share a server across sessions or use the native PDF server. Sessions that share a server also share its state, including any open Blender scene or ComfyUI workflow.

<details>
<summary><b>MCP server memory usage across four sessions</b></summary>

| MCP server | Separate processes | Shared or native server |
|---|---|---|
| PDF server | 4 × 190 MB ≈ **760 MB** | **native `pdf-mcp`**: 4 × ~3 MB · or **shared** Node: ~200 MB |
| `mcp-for-blender` (Python) | ~256 MB | **shared**: ~76 MB |
| `comfy-mcp` (Python) | ~280 MB | **shared**: ~83 MB |

- **Shared** runs a single server behind `mcp-share` (~0.6 MB Rust multiplexer, ~2.4 MB per-session proxy).
- **Native** swaps in a Rust rewrite (`pdf-mcp`).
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
- **MCP servers:** **Menu → MCP servers…** to enable/disable, share via `mcp-share`, or use native Rust replacements
- **Run records:** `~/.config/feather-code/orchestrator-runs/` holds one private JSON-lines file per session that starts workers. The newest 200 are kept. Turn them off with `"orch_run_records": false` in `config.json`

</details>

<details>
<summary><b>Plugins and project trust</b></summary>

Projects can define plugins, schemas, rules and agents in `.feather-code/plugins`, `.feather-code/schemas`, `.feather-code/rules`, `.feather-code/agents` and `.claude/agents`. These files can instruct the agent or run commands.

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

The inspector's Status tab and the status bar show how full the agent's context is, for agents that report it: Claude, ACP agents that send usage, and Codex.

- **Compact** (inspector, **Menu → This chat**, palette) sends the agent's own compact command: `/compact` for Claude, and for ACP agents the one they list. Your unsent text stays in the message box.
- **Continue in a new chat** opens a second chat with the same settings. Your first message there goes out with the first request and the newest messages of the old one, shortened to about 12,000 characters. The old chat stays as it is. Use this for agents that cannot compact from here; **Compact** is greyed out for them.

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
- **Use in this chat** has a chat that is not running start as that agent. In the schema editor, **Manage…** next to **Agent definition** opens the same window for a role.

</details>

<a id="teams-of-agents"></a>
<details>
<summary><b>Teams of agents: roles, connections and who starts whom</b></summary>

A multi-agent schema is a team of roles. Edit schemas with **Multi-agent schemas…** in the command palette, or as JSON in `~/.config/feather-code/schemas`.

**Runs on** decides which agents a role can be started as. The agent that starts it (the spawner) chooses within that:

| Runs on | `source` in JSON | What the spawner may choose |
|---|---|---|
| **Same connection as its spawner** (default) | `same_connection` | Any model and effort of its own connection |
| **Choice from a list** | `catalog` | One of the listed agents; the first is the default. An entry without a model allows every model of that connection |
| **Any connection** | `any_connection` | Any connection that is set up on this computer, and any model of it |
| **One fixed agent** | `fixed` | Nothing |
| **Same agent as its spawner** | `same_agent` | Nothing: it gets the spawner's connection, model and effort |

**May start** lists the roles that a role can start, and **Main chat may start** does the same for the chat itself. **Max depth** limits how many levels there can be. A schema with a role that nothing can start cannot be saved.

For example, a Claude chat that starts orchestrators on Codex, which start workers on Antigravity:

```json
{
  "name": "Mixed team",
  "max_depth": 2,
  "main_can_spawn": ["orchestrator"],
  "workers": [
    {
      "id": "orchestrator",
      "source": "catalog",
      "catalog": [{ "backend": "codex" }],
      "can_spawn": ["worker"],
      "purpose": "Plans a part of the work and hands it out."
    },
    {
      "id": "worker",
      "source": "catalog",
      "catalog": [{ "backend": "antigravity" }],
      "can_spawn": [],
      "purpose": "Implements one task."
    }
  ]
}
```

Leaving out `main_can_spawn` or `can_spawn` allows every role. Agents see their choices with `list_subagent_profiles` and pass `connection`, `model` and `effort` to `spawn_subagent` (`--orch-ctl spawn --connection codex --model …`). Roles with tool limits can only run on Claude and API connections, so other connections are not offered for them. A worker on another connection sends your code to that service.

Older schema files keep working: `"inherit_parent": true` means `same_agent`, a `backend` without a `source` means `fixed`, and a role with neither means `same_connection`, where its `model` is now a default that the spawner can change. `"inherit_orchestrator_instructions": false` without a `source` or `can_spawn` means that the role may start no one.

</details>

<details>
<summary><b>Workers: messages, group chats, tools and checks</b></summary>

A chat can start subagents (workers) in separate Git worktrees. Each worker slot can specify tool permissions, messaging rules and a command to check the result.

A worker gets its own worktree if its slot has **Isolate in git worktree**, which fails outside a Git repository. If only the slot's agent definition asks for one (`isolation: worktree`), it gets one inside a repository and works in the chat's folder elsewhere. The agent that starts the worker can decide otherwise with `worktree` (`--worktree false`).

- **Messages.** A worker can message its parent, its siblings (workers started by the same parent) and its own subagents, with `send_message` and `read_messages`. Scripts use `--orch-ctl send` and `inbox`. A busy worker gets a message when it reads its messages or when its turn ends. An idle one starts a new turn for it. Messages to the main chat end its `wait_subagents`, show as a note, and go along with your next prompt. Agents can start at most 10 turns of one worker before its parent has to give it work again.
- **Trust.** Messages are marked as coming from an agent, not from you. A worker with fewer permissions can still influence one with more, so keep that in mind. The schema switch **Workers can message each other and their parent** is on by default.
- **Contacts.** Each worker slot has **Contacts**. The default, **Parent, siblings and own subagents**, is the same as above. **Every agent in the session** also lets the worker message any agent, and `list_subagents` lists everyone under `contacts`. An agent that was messaged can always answer. Wider contacts let a worker with few permissions influence one with more. Needs **Workers can message each other and their parent**.
- **Group chats.** Two schema switches, both off by default, add shared chats. **Group chat for workers of the same parent** (`#siblings`) and **Group chat for all agents** (`#global`, which includes the main chat, only within one tab). Agents post with `send_message` to those names and read with `read_messages`. Posts wake nobody: agents see them when they read their messages or with their next turn. An @mention (`@sub-3`, `@main`) notifies that agent and starts a turn if it is idle, within the same limit of 10 turns. Reads give at most the newest 20 unseen posts. The main chat gets only mentions, along with your next prompt. Every agent reads every post, so chats cost more tokens as the number of agents grows. Needs **Workers can message each other and their parent**.
- **Tools.** Each worker slot has **Allowed tools** and **Blocked tools**. They are enforced for Claude and API workers. Other agents refuse to start with limits set. A worker never gets a tool that the worker which started it lacks. An allowlist also limits MCP servers (`mcp__server`). The orchestrator's own tools always stay available. Allowing Bash allows everything a shell can do.
- **Checks.** Each slot can have a **Check command** and **retries** (default 2, max 5). The check runs in the worker's folder with your own rights, outside the agent's sandbox, for up to 10 minutes. If it fails, its output goes back to the worker. When the retries run out, the worker fails.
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
- **MCP tools:** `mcp-share` integration-tested across concurrent Claude sessions with idle shutdown; `pdf-mcp` validated against the Node PDF server across 920+ scripted/fuzzed calls (HTTP mode not ported).

</details>

See [AGENTS.md](AGENTS.md) for the source layout, build instructions and test commands. [CHANGELOG.md](CHANGELOG.md) lists changes by release.

## License

feather-code is licensed under [GPL-3.0-only](LICENSE). The theme catalogue includes themes from [feather-fm](https://github.com/MasonEG/feather-fm) and [gpui-kit](https://github.com/longbridge/gpui-kit). `mcp/pdf-mcp` embeds MIT-licensed assets. See the [third-party notice](mcp/pdf-mcp/assets/LICENSE-server-pdf) for details.
