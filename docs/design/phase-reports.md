> Historical: this describes the retired Tauri app (`app/`), not the current FLTK front end.

# Implementation phase reports (Tauri UI work, Dec 18 2026)


## Phase 0: foundation

Phase 0 (foundation) is done. JS syntax check passes, `cargo check` passes with no warnings, and nothing was committed or reverted. I did not run the app in a window or the browser preview, and I did not send a test desktop notification. So `ctxMenu`, `askText`/`confirmBox` and the `attention` gdbus path are untested beyond syntax and type checks.

**app.js items 1-10**
1. **Errors:** `err(e, t = activeTab())`. `t` is now passed from ensureStarted (mcp_write and start), send (Codex guard and send_message), permission decide, interrupt, and the mode/model `set_option` calls.
2. **`setState`:** rewritten as D6 with `was`. It marks unread only when `(was==='running' && s==='idle') || s==='waiting'` and the tab is not seen. The new helper `tabSeen(t)` means the window has focus and the tab is shown in a pane. The `// queue flush:` hook comment is in place.
   - Also done (D9): `notify(t, msg, urgent)`. When the window is unfocused it calls `invoke('attention')` and falls back to the web Notification only if that fails. An urgent call always marks the tab unread. The permission case passes `urgent=true`.
3. **Dot classes:** `dotClass(t)` (D7) is used in renderTabs and in the sidebar's open-tab rows. Tabs get a `.unread` class.
4. **Placement:**
   - `paneOf(id)`, `otherPane(i)` (index arithmetic with no `1 - focusPane`) and `MAX_PANES = 2`.
   - `placeTab(id, toPane, index=Infinity)`: `toPane === panes.length` opens a split, and empty panes collapse.
   - **For 1a's drop code:** in a same-pane move, `index` counts in the list before the move, so `placeTab` decrements it when the tab came from before that point.
   - `moveTab` is now built on `placeTab`.
   - `openTab` also accepts a pane index one past the end.
5. **History:** `openHistory(item, pane=focusPane, {fork}={})` returns `t`.
   - A fork is always a new tab with `t.fork = true`, `nativeId = ''` and the title `fork: …`. The `--fork-session` part in ensureStarted is still for 1a.
   - `replayInto(t, path)` is extracted.
   - `histTitle(it)` is added (reads `cfg.side_titles?.`), used for creation and the sidebar.
6. **Data attributes:** `data-pane` on `.pane` and the strip. Tabs get `data-tab` and `draggable=false`. Sidebar rows get `data-tab`/`data-sid`/`data-dir` and `draggable=false`; headings get `data-dir`. `sideItems` entries have `menu()`.
7. **Helpers after expand:** `copy`, `toast`, `askText` (a `.pal.ask` box) and `confirmBox` (a `.dialog.confirm`, with `.btn.danger` for danger).
8. **Menus:** `ctxMenu(items, at, {onClose})` covers:
   - positioning with edge flip, for a point or an Element anchor;
   - keyboard: arrows with wrap, Home/End, Enter/Space, letter jump, Esc, and submenus with Right/Left;
   - closing on blur, resize, a wheel over the overlay, or an outside mousedown;
   - a right-click outside the menu closes it and re-dispatches `contextmenu` to the element under the pointer.

   `openMenu` is ported onto it; a missing COMMANDS title now shows as a disabled entry instead of crashing. `overlay()` clears `oncontextmenu`/`onwheel`. CSS added: `.opt.sel` (replaces `:hover`), `.disabled`, `.danger`, `.ck`, `.has-sub` and `.dropdown.ctx`.
9. **index.html:** `#dropmark` and `#toast` added, with CSS. `#dropmark` has `.bar`/`.zone` and a `[data-label]::after` for the "Drop N files" text.
10. **Focus:** a window `focus` listener clears unread on each pane's shown tab.

**Rust**
- **`sys.rs`** (extended, ProcTable kept):
  - `spawn_detached`, `write_atomic(path, bytes)`, `uri_encode` and `file_uri` (both `#[allow(dead_code)]` until reveal_path uses them);
  - `gv()` for GVariant quoting, `mime_of(path)` and `desktop_notify`.
  - `desktop_notify` tries notify-send, then gdbus Notify with GVariant literals. It escapes markup in the body and returns Err only if nothing could be started.
- **`main.rs`:**
  - `open_external`: if the path exists as given it is used whole; otherwise up to two trailing `:digits` parts are stripped (`expand(~)` applied). xdg-open is reaped through `spawn_detached`.
  - New commands: `stat_paths(paths) -> [{path,is_dir,size,mime}]` (missing paths skipped), `find_transcript(native_id)` and `attention(window, title, body)` (request_user_attention Informational, then `desktop_notify`).
  - All three are registered in `generate_handler!`. `write_config` now uses `sys::write_atomic`. The user's window build in `setup()` is untouched.
- **`history.rs`:** `pub fn find(id) -> Option<PathBuf>`. It rejects empty ids and ids containing `/`, `\`, `..` or NUL.

**Small additions not on the list (cheap)**
- The D1 `dragstart` guard for `.tab, .item, .heading, .thumb, .viewer img`, plus `-webkit-user-drag:none`.
- **Relative links:** the link click handler resolves them against the owning tab's cwd and expands `~` (the JS part of D10).
- A minimal `sideMenu({tab}|{item})` with Open, Open in the other pane, Copy folder path, Copy session id and Close tab. A delegated `contextmenu` listener opens it on sidebar rows only. 1a should replace and extend both.
- "Copy session id" now goes through `copy()`.
- `.tab .dot` now has a size. Before, tab dots were 0×0 and so invisible, which would make D7 pointless in the strip.

**Deliberately left for later phases**
- Tab menu, folder menus, Shift+F10/Menu key, inline rename, the `--fork-session` argument and the drag engine (1a).
- `reveal_path`, `trash_session` and `pick_files` (1a/1b).
- Queue flush (phase 4).
- `mime_of` lives in `sys.rs` so 1b can use `crate::sys::mime_of` and not write a second one in `backends/mod.rs`.

**Verification output**
- `node --input-type=module --check < app/ui/app.js`: OK.
- `cargo check` (after `source tools/devenv.sh`; without it pkg-config cannot find gdk-3.0 on this machine): `Finished dev profile`, 0 warnings, 0 errors.

**Files changed**
- /home/mgil/Develop/feather-code/app/ui/app.js
- /home/mgil/Develop/feather-code/app/ui/app.css
- /home/mgil/Develop/feather-code/app/ui/index.html
- /home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/sys.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/history.rs

## Phase 1b: Rust back end

Phase 1b (Rust back end) is done. `cargo check` passes with 0 warnings: I touched main.rs so it really recompiled, using `. tools/devenv.sh` for the GTK sysroot. Two live probes against Claude CLI 2.1.353 passed. I did not edit `app/ui/*`, and nothing is committed.

## Verification
- **`cargo check`:** passes, 0 warnings.
- **`cargo build`:** OK.
- **Text probe** (`feather-code --probe claude`): initialize with the new fields was accepted, with no error. The `commands` event now carries an `agents` list. The turn ended with `result` and then a single `idle` (deduplicated correctly).
- **Image probe** (`PROBE_ATTACH=<16px red png>`): the model answered "Red", so the image block shape works.
- **Replay** (a temporary cargo test, now removed) on a real feather-fm transcript:
  - 22 events with `images`; the cache files are valid PNGs.
  - 4 events with `meta`, e.g. `{agentId, status:"async_launched", outputFile, resolvedModel}`.
  - `replay_subagents` gave 425 lines and 209 events across 4 parents, with 0 user rows (subagent prompts are suppressed as intended).
  - `agents::scan` returned 0 entries; no agent folders exist on this machine.
- **No JS changed,** so I did not run `node --check`.

## What I implemented
- **Cargo.toml:** `base64 = "0.21"`. It was already in the lock file; Cargo.lock gained only that one dependency line.
- **backends/mod.rs:**
  - `Attachment {path, mime, name}` with `is_image()`.
  - Trait: `send(text, atts)`, plus a default `task(action, arg)`.
  - `StartOpts.agent`.
  - New helpers: `b64`, `fnv` (stable FNV-1a), `img_cache_dir()` (`$XDG_CACHE_HOME`/`~/.cache` + `feather-code/img`), `extract_images()` and `at_mentions()`.
  - `extract_images()` accepts the Anthropic and MCP/ACP image shapes. Files are named by a hash of the base64 text, so an image already cached is never decoded again.
  - Doc table updated.
- **claude.rs:**
  - Image blocks for png/jpeg/gif/webp up to 3.75 MB raw. Anything else becomes a leading `@path` / `@"path with space"` line. The text block is left out when it is empty and an image exists.
  - `cur_msg` is now a HashMap keyed by parent.
  - New `task_*`, `background_tasks_changed`, `session_state_changed` and `tool_progress` mapping.
  - `tool_result` gains `images` and `meta`.
  - Replayed user messages are merged into one event carrying `images`; user text is skipped when it has a parent.
  - `permission` gains new fields.
  - Initialize sends `forwardSubagentText` and `agentProgressSummaries`. If the reply is an error, it retries as `fc-init2` without them, and `fc-init2` is handled the same way.
  - Sets env `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, and passes `--agent` when one is set.
  - `task()` sends `stop_task` and `background_tasks`.
  - Running/idle state is deduplicated in the Mapper (`set_state`), so `result` and session-state events never emit a second `idle`.
- **codex.rs:** `--image=a,b` as one argument. Non-image files, and images with a comma in the path, go in the prompt as `Attached files:\n…`. `mcp_tool_call` results get `images`. Not verified: codex is not installed.
- **acp.rs:**
  - `prompt_image` capability; the queue is now `(String, Vec<Attachment>)`.
  - Image blocks (≤ 5 MB, only when the agent supports them), otherwise `resource_link` with a `file://` URI and a name.
  - `images` on `finish_tool` results and on `user_message_chunk`.
- **history.rs:** `replay_subagents(path, tool_use_id: Option<&str>, emit)`. It reads `<session>/subagents/agent-*.jsonl` plus `.meta.json`, sets `parent_tool_use_id` to the meta `toolUseId`, and uses a fresh Mapper per file.
- **agents.rs (new):** `scan(cwd)` reads `~/.claude/agents` and `.claude/agents` in the cwd and each parent up to (not including) $HOME. It reads `*.md` one level deep plus one subfolder level, and only `name`, `description` (first line; for a `>`/`|` block, its first indented line) and `model`. Project agents beat user agents with the same name, and the list is sorted by name.
- **sys.rs** (extended): `prune_old`, `pick_files` (zenity, else kdialog; a cancel returns `[]`), `reveal`, and `trash` (`gio trash --`).
- **main.rs:** new commands, all registered. The cache cleanup thread runs in `setup()` after the window build, which I left untouched. The probe gains env `PROBE_ATTACH=a,b` and `PROBE_AGENT`.
- **tauri.conf.json:** CSP now `img-src 'self' data: blob:`, and `"dragDropEnabled": true` on the main window.

## What the UI must consume (exact names)

**Commands** (JS args are camelCase):
- `send_message({id, text, attachments?: [{path, mime, name}]})`
- `task_action({id, action: 'stop'|'background', taskId})`
  - `stop` takes a task_id.
  - `background` takes a tool_use_id, or `''` for everything running.
  - Non-Claude back ends return the error "not supported by this back end".
- `list_agents({cwd}) -> [{name, description, model, source: 'user'|'project', path}]`
- `load_subagents({path, sid, toolUseId?}) -> number`
  - Emits normal `agent` events with `sid`, `replay: true` and `parent = <Agent tool_use id>`.
  - Without `toolUseId` it replays all subagents of the session.
- `read_image({path, max?}) -> ArrayBuffer`
  - Absolute path only; the extension of the resolved (symlink-followed) path must be an image type; 40 MB default cap.
- `save_image(u8array, {headers: {'x-ext': 'png'|'jpg'|'jpeg'|'gif'|'webp'}}) -> cache path string` (cap 40 MB)
- `pick_files({cwd}) -> string[]` (async; `[]` on cancel or when no chooser exists)
- `reveal_path({path}) -> ()`
  - A folder is opened with xdg-open.
  - A file is selected with FileManager1.ShowItems over gdbus, on a thread. If that fails, its parent folder is opened with xdg-open.
  - Errors if the path does not exist.
- `trash_session({path}) -> ()`
  - Only accepts a canonical `.jsonl` directly inside `~/.claude/projects/<proj>/`.
  - Also trashes the sibling `<id>/` folder.
  - Uses `gio trash` only, and errors on failure.
  - The UI must refuse when a live tab has that session, and warn when the mtime is under 60 s old; Rust cannot see this.
- Already present from phase 0: `stat_paths({paths}) -> [{path, is_dir, size, mime}]`, `find_transcript({nativeId})`, `attention({title, body})`.

**Event changes** (on the `agent` channel):
- **`user`:** `{text, images?}`. Replayed messages are now merged into one event per message. User text from subagents is never emitted.
- **`tool_result`:** `{id, content, is_error, parent, images?: [{path, mime}], meta?}`
  - `meta` is `{agentId, agentType, status, totalTokens, totalToolUseCount, totalDurationMs, resolvedModel, outputFile}`.
  - Only the keys that are present are included. `status: 'async_launched'` means a background agent.
- **`permission`:** adds `tool_use_id`, `agent_id`, `title` and `description` (each may be null).
- **`commands`:** adds `agents: [{name, description, model}]`.
- **`task`**, by `op`:
  - **`start`:** `{task_id, tool_use_id, description, subagent_type, task_type, background, depth, parent_task, workflow, ambient, parent}`
  - **`progress`:** `{task_id, tool_use_id, description, tokens, tools, ms, last_tool, summary, parent}`
  - **`update`:** `{task_id, patch, parent}`
  - **`end`:** `{task_id, tool_use_id, status, summary, output_file, tokens, tools, ms, parent}`
- **`tasks`:** `{tasks: [{task_id, task_type, subagent_type, description, parent_task_id, ambient}]}`. It replaces the whole set each time.
- **`tool_progress`:** `{id, secs, parent, task_id}` (live only).
- **`state`:** `running` / `idle` can now also arrive from the CLI's own turns (auto-turns after background work). Duplicates are suppressed in Rust, but the UI's queue flush should still use `was !== 'idle'` as a guard.
- **`StartOpts`** accepts `agent: string` (Claude only).

## Deliberately skipped
- The hand-written Trash fallback and `rename_session` (D11/D18).
- The `note` event for system notifications (D18).
- `claude_sessions` / the Elsewhere view (B7).
- A codex retry without images, because it cannot be verified here.
- Image cache files are pruned by mtime only (14 days, no size cap); a cache hit does not refresh a file's mtime.
- No probe with `PROBE_AGENT` or an Explore subagent, to keep probe cost down. Live `task_*` and `session_state_changed` shapes are mapped from the SDK typings and are unverified against a live run.

Files changed:
- /home/mgil/Develop/feather-code/app/src-tauri/Cargo.toml (and Cargo.lock)
- /home/mgil/Develop/feather-code/app/src-tauri/tauri.conf.json
- /home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/sys.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/history.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/agents.rs (new)
- /home/mgil/Develop/feather-code/app/src-tauri/src/backends/mod.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/backends/claude.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/backends/codex.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/backends/acp.rs

## Phase 1a: menus and drag

Phase 1a is in place: context menus and pointer drag for tabs, sidebar sessions and folder headings. I only edited `app/ui/app.js` and `app/ui/app.css`; `index.html` already had `#dropmark` and `#toast` from phase 0. No Rust was touched and nothing was committed. `node --input-type=module --check < app/ui/app.js` passes. I also drove the UI in a browser against a stub Tauri layer, and the main drag, menu, rename, trash and fork paths behaved correctly; details under Verification.

**What I implemented (app.js)**
- **Config:** DEFAULTS gains `side_titles`, `side_pins` and `dir_order`. `main()` resets them to `{}` / `[]` if the saved config holds the wrong type. `histById` is rebuilt in `loadHistory`.
- **Fork:** `ensureStarted` adds `--fork-session` when `t.fork && backend==='claude' && t.resume`, then clears `t.fork`.
- **`openHistory(item, pane, {fork, index})`:** can place the tab at an index in a pane, including a new split pane. If there is no transcript path it skips the replay and adds a note instead.
- **Tab menu `tabMenu(t)`:** Rename…, Duplicate, Fork conversation (Claude tabs only; disabled until the tab has a session id), Split right / Move to the other pane, Interrupt, Restart the agent, Copy session id, Copy folder path, Reveal folder, Reveal transcript, Close, Close others, Close to the right.
  - Closing several tabs asks first if any agent is running or waiting.
  - Rename is inline. While the text box is open, the strip holding it is not rebuilt, and `render()` commits the rename first.
  - Double-click a tab to rename it; double-click the empty strip for a new tab.
- **Tab-strip menu (empty area or `+`):** New tab, New tab in this folder, Split view / Unsplit, Close all in this pane.
- **Open-tab sidebar row menu:** Open, Open in a split / in the other pane, then the tab menu. Middle-click closes the tab.
- **Saved-session menu:** Open, Open in the other pane, Fork, Rename…, Pin / Unpin, Copy session id, Copy folder path, Copy resume command, Reveal transcript, Move to Trash….
  - Rename uses `askText` and also updates an open tab of that session.
  - Move to Trash asks first and warns if the transcript changed in the last 60 s. It calls `invoke('trash_session', {path})`, then removes the session from history, pins and custom titles.
  - Trash is disabled while a tab with that session is running, and for Codex/ACP sessions.
- **Folder heading menu:** New session here, New session here in the other pane, Open the latest session, Collapse all / Expand all folders, Move up / Move down, Reset folder order, Copy folder path, Reveal folder.
- **Heading menus:** "Open" has New tab and Close all tabs; "Pinned" has Unpin all.
- **Reveal:** calls `invoke('reveal_path', {path})`. For folders it falls back to `open_external` if that fails. "Reveal transcript" on a tab uses the path it was opened from, then the sidebar list, then `find_transcript`.
- **Sidebar:** a Pinned section at the top (pinned sessions also stay in their folder). Folders follow `cfg.dir_order`, then the rest newest first. The filter also matches custom titles.
- **Pointer drag:**
  - Listeners are on `window`, drags hold ids not elements, and there is a 5 px threshold before a drag starts.
  - The ghost element and the single fixed `#dropmark` sit outside the rebuilt DOM, and the click after a drop is swallowed.
  - Esc, pointercancel, window blur, or releasing outside the window all cancel.
  - The sidebar list and tab strips scroll when the pointer is held near their edge.
- **What a drop does:**
  - Tabs: reorder within a strip, move to the other strip, drop on a pane body to move there, drop on the right 35% of a single pane to split.
  - Sidebar rows (open or saved) dropped on a strip, pane or split open the session there; an open row dropped on its own pane just shows it.
  - Folder headings reorder and persist to `cfg.dir_order`.
  - Saved sessions dropped in the Pinned block reorder pins, or pin the session at that spot.
- **`dropTarget(x, y, kind)` / `showMark(tgt)`:**
  - Kinds are tab, live, hist, pin, dir and file.
  - For `'file'` it returns `{type:'pane', pane, side:'center'}` over a pane or strip and `{type:'side'}` over the sidebar, each with a zone mark. Targets can carry a `label`, which shows through `#dropmark[data-label]`, so phase 2 can reuse them.
- **Keys:**
  - Shift+F10 or the Menu key opens the shown tab's menu, anchored under the tab.
  - In the filter box with a row selected, it opens that row's menu.
  - It is skipped in a text field that has text, so the native menu stays.
  - Ctrl+Shift+F10 opens "Tab actions…" as a searchable palette.
- **New commands, also in the Session menu:** Copy folder path, Reveal folder, Rename tab…, Duplicate tab, Fork conversation, Close other tabs, Close tabs to the right, Tab actions….

**app.css:** `user-select:none` on tabs and rows, `body.dragging`, `.dragghost`, `.dragsrc`, `.tabedit`, and dimmed shortcut text on disabled menu entries.

**Deliberately skipped**
- Folder pins (`dir_pins`), `side_more` and the `rename_session` transcript append were cut or optional in the plan (D18).
- A left-edge split: at most 2 panes, right split only.
- The `.ctx` highlight on a right-clicked row: the sidebar is rebuilt often and it would be lost.
- README rows are left for phase 5.
- `reveal_path` and `trash_session` are not registered in `main.rs` yet (the other agent is adding them). Until then the UI shows the error in a toast; Reveal folder still works through `open_external`.

**Verification**
- `node --input-type=module --check < app/ui/app.js` gives JS-OK, and `node --check md.js themes-extra.js` passes.
- No Rust was touched, so I did not run `cargo check`.
- Browser test, served on localhost with a stubbed `__TAURI__` and fake history; the temporary servers and test files are removed:
  - Tab reorder, move between panes, drop on a pane body, the split drop zone, and the empty pane collapsing all worked.
  - Esc cancel worked.
  - Inline rename survived a `setState` re-render.
  - The Shift+F10 menu worked with arrow keys and Enter (Duplicate).
  - The menubar menu opened.
  - Folder drag updated `dir_order` without toggling the folder.
  - Pin and reorder by drag worked.
  - A saved session dropped on the split zone or at strip index 0 opened there.
  - Trash asked first, then called `trash_session` with the path.
  - Rename via `askText` updated the open tab.
  - Shift+F10 from the filter opened the selected row's menu.
  - Fork, then send, called `start_session` with `resume:"s8"` and `extra_args:["--fork-session"]`.
  - The console showed no errors.

## Phase 2: attachments

Phase 2 (attachments UI) is in place. I only edited `app/ui/app.js` and `app/ui/app.css`. No Rust was touched, so I did not run `cargo check`, and nothing is committed. `node --input-type=module --check < app/ui/app.js` passes, as do `md.js` and `themes-extra.js`. I also drove the UI in the browser pane against a stubbed `__TAURI__` (enter/over/drop/leave events, `read_image` returning real PNG bytes); everything listed under Verification behaved correctly.

**What I implemented (app.js; new section "attachments, thumbnails, image viewer", placed before `render`)**
- **Tab state** (in `newTab`):
  - `atts` holds `{path, name, mime, isDir, size}`.
  - `urls` is a Set of every object URL made for the tab.
  - `thumbs` maps an image path to `Promise<{url, w, h}>`, so a chip and its sent row share one thumbnail.
- **Thumbnails** (D13):
  - `makeThumb` draws a canvas JPEG of at most 160 CSS px (DPR capped at 2), filled with `--bg` behind transparency.
  - `thumbFor` makes each thumbnail once; a failed one is retried next time.
  - A queue decodes at most 2 images at once.
  - One `IntersectionObserver` (rootMargin 200px) fills `.thumb` buttons lazily, so images in folded bubbles or hidden tabs are not decoded until shown.
  - `imageBlob` uses `read_image` and accepts an ArrayBuffer or an array.
- **Composer:**
  - An `.atts` chip row above the textarea. Each `.att` chip has an image thumb or an `.ext` label (`DIR`, `TXT`…), the name, and a `×`.
  - Backspace in an empty textarea removes the last chip.
  - An `Attach` button sits first in `.opts` and reads `Attach · N` when chips exist. It calls `pickFiles(t)`, which runs `pick_files({cwd})` then `addFiles`.
  - `addFiles` uses `stat_paths`, keeps absolute paths only, dedupes, caps at 20 with a toast, and toasts how many paths were not found.
  - `dropAtt` frees a thumbnail that nothing shows any more (`forgetThumb`).
  - `giveBack` puts attachments back after a failed or refused send.
- **Paste:** `ta.onpaste` takes image files from `clipboardData.files`, falling back to `items` with `getAsFile`. `addBlobs` sends them to `save_image` with an `x-ext` header. Non-png/jpeg/gif/webp images, and any over 3.75 MB, are first redrawn as a JPEG of at most 2000 px. Text paste is untouched.
- **Native file drop:**
  - `getCurrentWebview().onDragDropEvent` goes to `onFileDrag` (registered in `main()`).
  - Positions go through `dropXY` (correction 1). Paths not starting with `/` are dropped. `stat_paths` runs on enter to learn which paths are folders.
  - Targets reuse `dropTarget(x, y, 'file')` and `#dropmark`, with labels: "Attach N files", "Attach the folder", "Use this folder", "New tab in this folder", "… to the current tab".
  - Drops are ignored during an internal pointer drag and while any overlay other than the viewer is open (the viewer is closed first).
- **Folders** (gaps item 12):
  - One folder dropped on a fresh tab (no sid, no resume, state `new`) sets its cwd and path field, with a toast.
  - On a started or saved tab it attaches the folder, sent as `path/` with an empty mime.
  - On the sidebar or a strip's `+` it opens a new tab in that folder.
- **DOM fallback:** `dragover`/`drop` act only when `dataTransfer.types` includes `'Files'`, and then go to `addBlobs`. `.att` was added to the `dragstart` guard.
- **`send()` reshaped per D4:**
  - `send(t, text)` takes `t.atts`. If `t.sid` is set and the tab is busy it calls `enqueue(t, {text, atts})`; otherwise `dispatch(t, text, atts, queuedRow?)`.
  - `dispatch` draws `userRow`, calls `ensureStarted`, then `send_message({id, text, attachments:[{path, mime, name}]})`. If either fails, `giveBack` restores the attachments.
  - **`enqueue` is a stub:** Claude/ACP still send immediately as before. Codex shows the old "still working" error and puts the text and attachments back in the composer. The old Codex guard is gone.
- **`userRow(t, text, images, files)`:** text, then `.thumbs`, then `.files` chips (a click calls `open_external`). It is used by `dispatch` and by the `user` event (`ev.images` arrive through `imgList`).
- **`tool_result`:** `ev.images` puts a `.thumbs` block between the tool head and its output.
- **Viewer** (`viewImage(t, list, i)`, inside `#overlay` with dim):
  - The image fits on open; wheel zooms about the cursor (0.05–32); drag pans with pointer capture; double-click toggles fit and 100%.
  - The bar shows `name · W×H · zoom% · i/N` with the buttons Fit / 100% / Open / Copy path / Close.
  - `‹` `›` buttons over the stage step through the list.
  - Keys:
    - ← → PgUp PgDn Space Home End move through the images.
    - 0/f fit, 1 toggles 100%, +/- zoom.
    - o opens in the system viewer (`open_external`), c or Ctrl+C copies the path, Esc closes.
  - A missing file shows "cannot open …".
  - The list is every `.thumb` in the tab's log in DOM order; chips browse only the chip images.
  - It refits on resize.
- **Overlay cleanup hook:** `overlay()` and `closeOverlay()` now run `overlayCleanup`, which revokes the full-size blob URL and removes the resize listener. The global Esc branch also closes `.viewer`.
- **Freeing memory:** `releaseTab(t)` runs in `closeTab` before `tabs.delete`, with a comment marking where the phase-4 snapshot goes. It closes the viewer if it belongs to that tab, unobserves the thumbnails, and revokes every URL in `t.urls`. A thumbnail finished after the close is revoked at once.
- **Commands and menus:**
  - Ctrl+Shift+A is in `shiftMap`.
  - `COMMANDS` gains "Attach files…", "Clear attachments" and "View images in this tab".
  - The Session menu gains "Attach files…" and "Clear attachments"; the View menu gains "View images in this tab". I checked that these titles match COMMANDS.
  - The tab context menu has "Attach files…".

**app.css:** `.composer .atts`, `.opts .btn`, `.att` (and its `.n`, `.ext`, `img`, `.x`), `.row.user .ubody` and `.files`, `.thumbs`, `.thumb` (plus `.broken` and a 72px size in tool rows), and `.viewer` with `.stage`, `.panning`, `.vmsg`, `.vnav`, `.vbar` and `.vinfo`. Everything uses theme variables; there are no icons.

**Deliberately skipped**
- **The real queue:** it is a stub until phase 4, which owns `enqueue`, `unqueue` and the setState flush. `dispatch` already accepts `queuedRow`.
- **The hidden `<input type=file>` fallback when `pick_files` returns `[]`:** Rust cannot tell a cancel from a missing chooser, and zenity is installed here.
- **Prefetching the next image in the viewer:** left out for memory.
- **Paste outside the textarea:** pasting only works in the message box.
- **README rows:** left for phase 5.
- **Thumbnails inside lanes:** phase 3.

**Verification**
- `node --input-type=module --check < app/ui/app.js` prints JS-OK; `node --check md.js themes-extra.js` passes.
- Browser run against the stub (temporary files and server removed):
  - **File drop:** dropping 3 files plus an `http://` pseudo-path gave the label "Attach 3 files" and 3 chips with blob thumbnails.
  - **Send:** called `send_message` with `attachments` `[{path:'/x/red.png', mime:'image/png', name:'red.png'}, …, {path:'/x/notes.txt', mime:'', name:'notes.txt'}]`. The user row showed the text, 2 lazy thumbnails and a file chip.
  - **Tool result and replay:** a `tool_result` with images and a replayed `user` event with images both rendered.
  - **Viewer:** it went red (800×500, 100%, 1/4) → blue (77%, fit) → wheel zoom to 117% → missing.png ("cannot open …: no such file"). Mouse drag panned, Esc closed it and focus went back to the textarea.
  - **Folders:** a folder dropped on a fresh tab gave "Use this folder" and the path `~/proj`. On the sidebar it gave "New tab in this folder" and a new tab with `~/other`. On a started tab it gave "Attach the folder" and a `dir` chip.
  - **Keys and paste:** Backspace removed the chip. Pasting a PNG called `save_image` with 179 bytes and `x-ext: png`, and added a chip. Ctrl+Shift+A called `pick_files` and added chips.
  - **Close and menus:** Ctrl+W closed the tab. The Session and View menus show the new entries enabled.
  - **Console:** the only errors were the expected 404s for missing.png.

Files changed:
- /home/mgil/Develop/feather-code/app/ui/app.js
- /home/mgil/Develop/feather-code/app/ui/app.css

## Phase 3: multi-agent

Phase 3 (multi-agent UI) is in place, covering B1, B2, B5 and B6. I only edited `app/ui/app.js`, `app/ui/app.css` and `app/ui/index.html`, and nothing is committed. `node --input-type=module --check < app.js` prints JS-OK, and `md.js` and `themes-extra.js` also pass `node --check`. I did not touch Rust, so I did not run `cargo check`.

I also drove the UI in the browser pane against a stubbed `__TAURI__` with fed-in `agent` events; everything under Verification behaved correctly. The stub server and its temporary files are removed.

## What I implemented (`app.js`)
New section "subagents: lanes, background tasks, attention", placed before the attachments section.

**Lanes (B1)**
- **What a lane is:** an `Agent`/`Task` call (`isAgentTool`) becomes `agentLane`, a `row(t,'tool agent pending','agent',…)` holding `div.lane[data-lane]`. Its head line `.lh` shows Agent, the type, the description, a spinner, a live line and stats; under it are the prompt (3 lines, click to expand), `.kids` and `.res`.
- **Routing:** `row()` checks for a lane before the WORK test, so a subagent's rows go into its lane and nested agents nest. `sub` is kept only when the parent has no lane. `textBlock` labels a subagent's text with the lane's type.
- **The work bubble:** its live line uses `laneLine` for a running lane, and its chips read `Agent ×2`.
- **Counts:** the tool count goes up live and is raised to `max()` by progress and meta. The 1 s timer runs only while live lanes, or sidebar task rows with a start time, exist. Closing a tab (`releaseTab`) drops its lanes from the timer's set.
- **The Agent call's `tool_result`:**
  - `async_launched` puts the lane in `bg` and keeps it live. In a replay it is shown as done, "ran in the background".
  - Otherwise the result is rendered as Markdown in `.res` (cut at 60000 characters), with `ev.images` thumbnails, and tokens, tools and ms are taken from `meta`.
- **Other events:**
  - `task` events (`onTask`/`endTask`): start / progress / update / end. The start links the lane by `tool_use_id`. A background lane ends here. A task with no lane (e.g. `local_bash`) gets a `bg` note row in the log with an `output` link.
  - `tasks` (`onTasks`) replaces the whole set. If a background lane drops out of it and no end event arrives within 3 s, the lane is marked done.
  - `tool_progress` shows elapsed seconds after the tool's argument (`.arg[data-secs]`).
- **`settleWork`:** leaves background lanes and their steps alone, and marks foreground lanes still running as stopped.
- **`resetLive`:** runs on `exited`, in `restart` and in `ensureStarted`. It clears `t.bg` and marks live lanes stopped.
- **Auto-turn fallback:** output from the main thread (`delta`/`block`/`tool`, not replayed, no parent) while the tab is idle sets it to running. Subagent output is excluded, because a background agent keeps talking after the turn ends.
- **Lazy replay (D17):** expanding a lane that came from a saved transcript calls `load_subagents({path, sid:'a<tabid>', toolUseId})` once.
- **Lane menu** (right-click the head line, via `menuAt`): Fold/Unfold, Stop this agent, Send to the background, Copy result, Copy prompt, Open output file.
- **Expand/Collapse all tool output** now include lanes.

**Sidebar, tab strip and status bar (B2)**
- `liveTasks(t)` merges `t.bg` and live lanes, deduplicated by task id. If no `task_started` linked a task to its lane, it is matched by description and type.
- Each open tab gets one `.item.task` row per live task (type, description, elapsed time). These rows can be selected from the filter, are not draggable, and a click goes to the lane (`goTask`, which unfolds the bubble and any outer lanes, scrolls there and briefly highlights it). Their menu (`taskMenuItems`) has Go to, Stop, Send to the background, Copy result and Open output file.
- The tab's sidebar row reads `claude · N bg`, and the tab strip shows a `.n` count.
- The status bar gains `agent NAME`, `agents N` and `bg M`. The new `#st-tabs` span (added to `index.html`) sums every tab: `N running · N waiting · N unread · N bg · $x all tabs`. It turns the waiting colour when a tab waits, and a click jumps there.

**Attention (B5)**
- A permission request from a subagent is prefixed `[type]` (or `[subagent]`), the label's tooltip says which agent asked, and `ev.title`/`description` go into the tooltip.
- For a tab that is not on screen: `notify(..., true)` (desktop notification while the window is in the background), `#st-tabs` flashes for 3 s, and a toast "… · Ctrl+J goes there" appears if the window has focus.
- `jumpAttention` (Ctrl+J, the command "Go to the tab that needs you", or a click on `#st-tabs`) cycles to the next tab with a pending permission, else the next unread one, and scrolls to the open permission row.
- A finished background task notifies too (only while the window is in the background).

**Agent picker (B6)**
- A `select.agent` sits after the permission mode. It is shown only for Claude tabs that have choices, and is disabled once the session starts.
- `refreshAgents` runs `list_agents` on build (except resumed tabs), on a folder change, a backend change and when the select gets focus.
- `fillAgents` merges `cfg.agent_cache` (new DEFAULTS key, type-checked in `main()`; learned from the `commands` event's `agents`, capped at 200, saved only when it changes). It rebuilds the options only when the list changed.
- `ensureStarted` passes `agent`.
- New command "New tab with agent…" opens a palette of agents.

**Other new commands:** "Go to a running agent or task…" and "Send running work to the background" (`task_action background ''`). Both are in the Agent menu, and the titles match COMMANDS.

## `app.css`
- Lane styles; `.item.task`; `.tab .n`; a pulse on `.dot.waiting`; `#st-tabs`, `.need` and `.flash`; `.row.bgnote`.
- I narrowed three tool-row rules to child selectors (`.row.tool.pending > div > .head > .name::after`, `.row.tool.err > div > .head > .name`, `.row.tool.open > div > .out`). Otherwise a pending, failed or expanded Agent row would restyle every tool row nested inside it.

## Deliberately skipped
- B3, B4 and B7 were cut by the plan (D2, D18), and so was the "Ask a subagent…" palette.
- No Stop shortcut key: Stop is in the menus only.
- The README is phase 5. The new command titles are "New tab with agent…", "Go to the tab that needs you", "Go to a running agent or task…" and "Send running work to the background".
- No check against a live CLI here: the live `task_*` / `tasks` shapes are untested, as the phase 1b report also says.

## Verification (stub run in the browser pane)
- Two parallel lanes: the bubble read "Agent ×2", a child Glob and the Explore text went inside the lane, and the result rendered as Markdown with "3 tools · 15.0k tok · 5 s".
- The background lane survived `idle`, and its pending child stayed pending.
- The sidebar showed the task rows and `claude · 2 bg`; the status bar showed `agents 2 · bg 2`.
- Stop from the lane menu called `task_action {id:'s1', action:'stop', taskId:'k2'}`.
- A bash task's end added a `bg` note with an output link. The background lane's end filled in its result, and the sidebar emptied.
- The subagent permission rows read `[reviewer] Bash ls -la` with the tooltip "asked by the reviewer agent: bg review".
- Ctrl+J moved from tab "two" to "one".
- The lazy lane expand called `load_subagents {path:'/p/x.jsonl', sid:'at1', toolUseId:'r1'}` and the steps showed up.
- `exited` marked the background lane stopped and cleared the sidebar.
- The picker sent `agent:'reviewer'` to `start_session`.
- The menubar menus have no disabled or mismatched entries.
- The console showed no errors.

Files changed: `/home/mgil/Develop/feather-code/app/ui/app.js`, `/home/mgil/Develop/feather-code/app/ui/app.css`, `/home/mgil/Develop/feather-code/app/ui/index.html`

## Phase 4-5: extras and README

Phases 4 and 5 are in place: items 1–8 of phase 4, the README update, and the COMMANDS/MENUS check. `cargo check` passes with 0 warnings, `node --check` passes on the three JS files, and a browser run against a stubbed Tauri layer showed queue, history, find, export, close/reopen and restore working. Nothing is committed.

**Verification**
- `node --input-type=module --check < app/ui/app.js` prints JS-OK; `node --check md.js themes-extra.js` passes.
- `cd app/src-tauri && . ../../tools/devenv.sh && cargo check` finishes with 0 warnings.
- **Menus:** a script compared every MENUS entry with the COMMANDS titles: 49 commands, 45 menu entries, none missing.
- **Browser run:** I served the UI on 127.0.0.1 with a stubbed `__TAURI__` (temporary files and server now removed). Results:
  - Queue: two queued rows and a `+2` on the tab. On `idle` the first queued message was sent and moved to the end of the log. `Esc` put "third" back in the message box ahead of the draft.
  - History: ↑↑ then ↓↓ walked through what was sent and back to the draft.
  - Find: `Ctrl+Shift+F` counted 1/5 → 2/5 → 1/5, unfolded the work bubble, and `Esc` cleared the highlights.
  - Export: "Save transcript as Markdown" called `save_text` with `first.md` and the expected Markdown, and added a note row with a link.
  - Restore: on reload, two panes came back with their active tabs and draft. A tab not on show only replayed (`load_history`) when clicked. Codex and missing transcripts got the note row.
  - Close and reopen: `Ctrl+W` then `Ctrl+Shift+T` brought the tab back, and state.json was updated after the debounce.
  - Tab strip: with many tabs the strip scrolled to the shown tab and the `+` stayed at the right edge.
  - The row copy button shows on hover.

**What I implemented**

*Rust*
- `sys.rs`: `download_dir()` (`$XDG_DOWNLOAD_DIR`, then `user-dirs.dirs`, then `~/Downloads`, then home) and `save_text()`, which cleans the name to `[A-Za-z0-9._-]` (max 80) and never overwrites (`name-2.md`…).
- `main.rs`: three new registered commands. `read_state` / `write_state` keep `state.json` in the config dir; the write is atomic and refuses invalid JSON. `save_text({name, text}) -> path`.

*app.js*
1. **Queue:**
   - `enqueue`, `unqueue`, `backToComposer` and `logTail`.
   - Queued rows stay at the bottom of the log: `row()` and `workGroup` insert above the first queued row.
   - A queued row has a text "cancel" that puts its text and attachments back in the message box.
   - The flush is in `setState`: on `idle`, if the previous state was neither `idle` nor `stopping` and the tab has a session, one entry is sent in a microtask.
   - `dispatch` reuses the queued row and moves it to the end. If a queued send fails, it and the rest of the queue go back to the message box.
   - `unqueue` runs on interrupt, `exited` and restart. The tab strip shows a `+N` count.
2. **Closed tabs:**
   - `keepable`, `snapTab` (it carries the draft, agent and unsent fork), `tabFromSnap`, `replaySnap` (uses `find_transcript`, otherwise a note row), `restoreTab` (shows the session if it is already open), `reopenClosed` and `closedPalette`.
   - At most 20 closed tabs are kept. Snapshots are taken in `closeTab` before `releaseTab`.
3. **Copy:**
   - md.js puts a `.cp` button inside each `<pre>`, and `row()` adds a `.rowcp` button to user and text rows.
   - Text rows get `r._raw`; user rows get `_raw` and `_files`.
   - One click listener is registered before the link handler.
   - New commands: Copy last reply (`Ctrl+Shift+C`), Copy last code block, Edit last message.
4. **Tab strip overflow:** the mouse wheel scrolls the strip sideways, tabs have a min-width, and `+` is sticky. `revealX` only scrolls when the shown tab changes, so it does not undo the user's own scrolling.
5. **Prompt history:** `t.sent` (capped at 100) is seeded from replayed `user` events. ↑ works on the first line and ↓ on the last line, with the draft stashed. This replaces `t.lastSent`.
6. **Session restore:**
   - `snapshot` and `saveState` (500 ms debounce; `closeTab` saves at once). Saving is off until restore has finished, so it cannot overwrite the last run's state.
   - `restoreSession` brings tabs back lazily via `pendingReplay`. `render()` replays only tabs that are on show, in every pane.
   - Saves also happen on `beforeunload`, on state changes, on a new session id and while typing.
   - DEFAULTS gains `restore_tabs: 'yes'`, with a Settings → Look → "On start" choice.
7. **Find bar** (`Ctrl+Shift+F`, `F3` / `Shift+F3`, `Enter` / `Shift+Enter`, `Esc`):
   - Uses the CSS Highlight API, falling back to the text selection.
   - Matches are recomputed on every next/prev and keep their place.
   - It skips labels and buttons, and unfolds bubbles, tool rows, thoughts, prompts and lanes (through `openLane`).
8. **Markdown export:**
   - `transcriptMd`: user and agent messages use their Markdown source, tools are one list line each, Agent calls show their result as a quote, plus results, errors and plans.
   - Rows inside lanes, queued rows, notes and permission rows are skipped.
   - "Copy transcript as Markdown" and "Save transcript as Markdown" (the latter calls `save_text` and adds a note row with a link).

*Menus, CSS and README*
- **COMMANDS and MENUS:** the new commands are in the Session menu, and "Find in session" is in the View menu.
- **app.css:** queued rows and `.qx`, `.tab .q`, `.cp` / `.rowcp`, tab min-width and sticky `+`, `.findbar`, and `::highlight(fc-find | fc-cur)`. All use theme variables; there are no icons.
- **README.md (phase 5):** new "What's in it" bullets for menus and drag, restore, queue and history, attachments, subagent lanes, attention, find, and copy/export. The shortcuts table adds ↑/↓, Backspace, `Ctrl+Shift+T`, `Shift+F10` / Menu key, `Ctrl+Shift+F10`, `Ctrl+J`, `Ctrl+Shift+A`, `Ctrl+Shift+F` / `F3`, `Ctrl+Shift+C` and the image viewer keys.

**Deliberately skipped**
- **Item 9, the @-mention popup:** not trivial; it needs a `complete_path` command and caret handling.
- **The tab strip's "more" button:** optional in the plan; `Ctrl+K` already lists tabs.
- **Ctrl+F:** it stays the sidebar filter and find is `Ctrl+Shift+F`. Moving find to `Ctrl+F` is still a question for the user (D15).
- **Two behaviour notes:**
  - A message that was queued and then cancelled still counts in ↑ history.
  - A closed tab from the second pane reopens in pane 0 if that pane has since collapsed.

Files changed:
- /home/mgil/Develop/feather-code/app/ui/app.js
- /home/mgil/Develop/feather-code/app/ui/app.css
- /home/mgil/Develop/feather-code/app/ui/md.js
- /home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
- /home/mgil/Develop/feather-code/app/src-tauri/src/sys.rs
- /home/mgil/Develop/feather-code/README.md

## Review: Rust back end (unverified findings)

```json
{
 "findings": [
  {
   "file": "app/src-tauri/src/backends/acp.rs",
   "line": 51,
   "severity": "medium",
   "summary": "ACP (and Codex) send any image/* attachment inline, SVG and BMP included. The Claude path only inlines png/jpeg/gif/webp.",
   "scenario": "Drop a .svg or .bmp (under 5 MB) onto an OpenClaw tab whose agent advertises promptCapabilities.image. stat_paths/mime_of reports image/svg+xml or image/bmp, so blocks() sends {type:image, mimeType:'image/svg+xml', data}. The model API rejects those media types, so session/prompt fails and the user's whole message is lost. codex.rs has the same problem: is_image() sends the .svg/.bmp as --image, which codex cannot decode, and the turn fails.",
   "fix": "Use the same allow-list as claude.rs::content_blocks (image/png, image/jpeg, image/gif, image/webp) in acp::blocks and in the codex partition. Send any other image as resource_link (ACP) or list it in the prompt (Codex). Consider sharing one helper such as Attachment::is_api_image()."
  },
  {
   "file": "app/src-tauri/src/main.rs",
   "line": 303,
   "severity": "medium",
   "summary": "Heavy new commands are synchronous #[tauri::command] fns. In Tauri v2 those run on the main (GTK) thread and freeze the UI while they work: read_image, load_subagents, send_message, trash_session.",
   "scenario": "read_image reads up to 40 MB per call, and thumbnails call it for every image in a long history. load_subagents reads whole subagent transcripts and base64-decodes and writes every image into the cache. send_message reads and base64-encodes image attachments of up to 3.75 MB (Claude) or 5 MB (ACP), then writes them to the child's pipe. trash_session waits on gio. While any of these runs, the window stops repainting and does not take input. Events emitted during load_subagents also sit queued until the command returns, so the lane fills all at once after a freeze. pick_files is already done correctly (async + spawn_blocking).",
   "fix": "Make these commands async fns and run their bodies in tauri::async_runtime::spawn_blocking, or mark them #[tauri::command(async)]. Do the same for load_history and save_image, which hash and write up to 40 MB."
  },
  {
   "file": "app/src-tauri/src/backends/acp.rs",
   "line": 157,
   "severity": "low",
   "summary": "A queued ACP prompt that fails when the session becomes ready only emits an 'error' event, never 'idle', so the tab stays 'running'.",
   "scenario": "Attach an image, then send before session/new returns: send() queues the message and emits state running. If the image cannot be read when the queue is flushed (file removed, or permission denied), prompt() returns Err. on_message emits an error but no result or idle event, so the tab spins forever and the queued composer text is not given back. The old code could not fail here, so this path is new.",
   "fix": "On Err in the queued loop, also emit {kind:'result', is_error:true} and {kind:'state', state:'idle'}, as the session/prompt error branch does."
  },
  {
   "file": "app/src-tauri/src/sys.rs",
   "line": 578,
   "severity": "low",
   "summary": "write_atomic's temporary name is only path + '.<pid>.tmp'. Two threads writing the same cache file at once collide, and one write fails.",
   "scenario": "Two sessions, or a live reader thread and a replay, cache the same image in the same instant: cache_b64 is keyed by content hash, so both write to <hash>.png.<pid>.tmp. One rename succeeds. The other's rename (or write) fails with ENOENT, cache_b64 returns None, and that event arrives with no thumbnail. The same can happen with state.json if two saves overlap.",
   "fix": "Add a per-call counter or random suffix to the temporary name (for example a static AtomicU64), or treat a failed rename as success when the destination already exists."
  },
  {
   "file": "app/src-tauri/src/main.rs",
   "line": 335,
   "severity": "low",
   "summary": "The image cache prune goes by mtime, but save_image and cache_b64 skip the write when the file already exists. Reusing an image never updates its mtime, so prune_old can delete an image that is still in use.",
   "scenario": "Paste an image on day 0, then paste the same image again on day 13 into a draft or queued message, which session restore brings back. On the next start after day 14, prune_old deletes paste-<hash>.png because its mtime is still day 0. The restored attachment then fails: read_image errors, and send_message cannot read it.",
   "fix": "When the cached file already exists, update its mtime (filetime crate, or File::options().append(true).open(..).set_modified(SystemTime::now())). Or prune by atime or by a last-used index."
  }
 ]
}
```