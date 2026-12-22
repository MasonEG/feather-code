> Historical: this describes the retired Tauri app (`app/`), not the current FLTK front end.

# feather-code: one plan for menus/drag, attachments, multi-agent and gaps

I checked the code and the dependencies on this machine:
- **Code read:** app.js (921 lines), tauri.conf.json, capabilities/default.json, Cargo.toml, build.rs, main.rs, backends/mod.rs, claude.rs and history.rs.
- **Tauri source:** the tauri-2.13.1, wry-0.58.2 and tauri-utils-2.11.1 crates.
- **Claude CLI:** version 2.1.353, its `--help` output and the strings inside the binary.

## 0. What I confirmed, and corrections to the four specs

**Confirmed**
- **Tauri APIs exist:** `tauri::ipc::Response::new` (ipc/mod.rs:210), `Request::body()/headers()` and `InvokeBody` (ipc/mod.rs:59, 155, 160), `Window::request_user_attention` (window/mod.rs:2070), and `getCurrentWebview().onDragDropEvent` (in bundle.global.js).
- **File drops:** on drop, Tauri adds the dropped paths to the fs scope (manager/window.rs:243-245). `dragDropEnabled` defaults to true (config.rs:2808).
- **No capability entries are needed for our own commands.** build.rs is a plain `tauri_build::build()` with no AppManifest. `core:default` already covers `onDragDropEvent`.
- **The asset protocol is not needed.** The `protocol-asset` feature is off. Do not turn it on: binary IPC plus `blob:` URLs is enough.
- **Claude CLI 2.1.353:**
  - `--fork-session`, `--agent` and `--forward-subagent-text` all appear in `--help`.
  - `forwardSubagentText`, `agentProgressSummaries` and `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS` are all present in the binary.
  - The image block shape for stream-json input, `{type:"image",source:{type:"base64",media_type,data}}`, matches the shape the API takes. I did not check it against the CLI.
- **Programs on this machine:**
  - `gio`, `zenity`, `gdbus` and `xdg-open` are present.
  - `notify-send`, `kdialog` and `codex` are not.
  - Cargo.lock already has `base64` 0.21.7.
- **CSS:** `.pane` has no `position:relative` (app.css:98).

**Corrections**
1. **Gaps item 12 is wrong to divide the drop position by `devicePixelRatio`.** On Linux, wry reports logical pixels inside a PhysicalPosition. Use one helper: `dropXY(p) = isLinux ? p.position : p.position / devicePixelRatio`.
2. **Cut gaps item 11 ("drag paths out" with HTML5 `draggable` and `text/uri-list`).** WebKitGTK sends uri-list drags through GTK drag-and-drop, and wry's handler swallows them (it returns true). The result is a fake `tauri://drag-drop` event that would attach the app's own file. Keep the clickable relative links from item 11; drop the drag-out part.
3. **Attachments said "HTML5 tab DnD still reaches the page".** That is true only for payloads that are not uri-lists, and it does not matter, because internal drags use pointer events (decision D1 below).
4. **Gaps item 12 and the attachments spec both add a stat command** (`path_kinds` and `stat_paths`). Keep one: `stat_paths`.
5. **Ctrl+Shift+A is claimed twice**: Attach (attachments) and Agents overview (multi-agent B7). Attach gets it; the overview is cut.
6. **The `gdbus` Notify call needs its string arguments written as GVariant literals.** Write a Rust helper `gv(s) = format!("'{}'", s.replace('\\',"\\\\").replace('\'',"\\'"))`. Otherwise a body such as `'x'` or `[1]` is parsed as GVariant text and comes out wrong.
7. **The multi-agent spec writes the context-menu call as `ctxMenu(x, y, items)`.** Use the menus spec signature, `ctxMenu(items, at, {onClose})`.
8. **The `.pane.dropping::after` overlay from attachments needs `position:relative` on `.pane`.** Do not add that. Use the menus spec's single fixed `#dropmark` for every drop indicator, including file drops, with a `data-label` for the "Drop N files" text.
9. **Codex `--image` cannot be checked here** (codex is not installed). Implement it as the attachments spec says (`--image=a,b`), mark it unverified, and fall back to listing the paths as text.

## 1. Decisions that settle the conflicts

| # | Decision |
|---|---|
| D1 | **Internal drags** (tabs, sidebar rows, folder headings) use pointer events with listeners on `window`. Add the `dragstart` preventDefault guard for `.tab, .item, .heading, .thumb, .viewer img`, and `-webkit-user-drag:none`. **OS file drops** come only through `onDragDropEvent`. The DOM `drop` fallback runs only when `dataTransfer.types` includes `'Files'` (images dragged in from a browser). |
| D2 | **At most 2 panes.** Cut multi-agent B3 (the 3–4 pane grid) and B4 (compare/broadcast presets). Write `placeTab` without the `1 - focusPane` arithmetic, so a grid can be added later. |
| D3 | **One menu component.** `ctxMenu(items, at, {onClose})` drives the menubar `openMenu`, the tab menu, the sidebar menus, and lane/task menus (the multi-agent `laneMenuItems` / `taskMenuItems` just return item lists). |
| D4 | **`send()` has one final shape:** `send(t, text)` gathers `t.atts`. If `t.sid` is set and the state is running or waiting, it calls `enqueue(t, {text, atts})`. Otherwise it calls `dispatch(t, text, atts, queuedRow?)`. `dispatch` draws `userRow`, then calls `invoke('send_message', {id, text, attachments})`. If the send fails, the attachments go back into the composer. The Codex-only guard at app.js:440 goes away. Broadcast is cut. |
| D5 | **Rust signature:** `send_message(st, id, text, attachments: Option<Vec<Attachment>>)`; the trait becomes `fn send(&self, text:&str, atts:&[Attachment])`; `probe()` passes `&[]`. Only the attachments work changes this. |
| D6 | **`setState(t, s)` is written once** (phase 0). It keeps `was = t.state`, and does the following:<br>- Unread only when `(was==='running' && s==='idle') \|\| s==='waiting'`, and only when the tab is not visible (`!panes.some(p => p.active===t.id) \|\| !document.hasFocus()`).<br>- Queue flush: when `s==='idle' && was!=='stopping' && t.queue.length`, take one entry and send it in a microtask.<br>- Then the renders. |
| D7 | **Dot classes:** `dot ${t.perms.size ? 'waiting' : t.state}${t.unread ? ' unread' : ''}`, used in both the tab strip and the sidebar. `.dot.unread` gets an accent ring, and `.tab.unread .t` is bold. Unread no longer borrows the waiting colour. This covers multi-agent B2 and gaps item 7. |
| D8 | **`err(e, t = activeTab())`.** Pass `t` from ensureStarted, send, dispatch and the queue. |
| D9 | **`notify(t, msg, urgent)`.** When the window is not focused, call the Rust `attention` command (request_user_attention, then `gdbus` Notify with GVariant quoting, falling back to `notify-send` if it exists). Then call the web Notification only if that fails. Also add a window `focus` listener that clears unread on visible tabs. |
| D10 | **File-system helpers in Rust go in `sys.rs`** (new): `spawn_detached`, `write_atomic`, and `uri_encode` (shared by reveal_path, the .trashinfo writer if kept, and file:// links). Fix `open_external`: try `Path::exists(target)` before splitting `:line`, reap the child with `spawn_detached`, and resolve relative links in JS against the tab's cwd (gaps item 11). |
| D11 | **Trash:** `gio trash` only, with the Rust path validation from the menus spec. Cut the hand-written freedesktop Trash fallback; `gio` ships with glib, which WebKitGTK already needs. If `gio` fails, return an error. Never delete outright. |
| D12 | **File chooser:** `pick_files` runs `zenity --file-selection --multiple --separator=\n --filename=<cwd>/` (and kdialog if it is there) on a blocking thread, returning `[]` on cancel. Do not add tauri-plugin-dialog: it needs network and pulls in rfd. Drag-in and paste are the main paths. |
| D13 | **Thumbnails:** canvas JPEG thumbnails of at most 160 px, made lazily by one IntersectionObserver, at most 2 decoding at once. Object URLs are revoked when the tab closes. Cut the 400-thumb eviction and the `img ×N` work-bubble chip. |
| D14 | **Images from transcripts** are decoded in Rust into `~/.cache/feather-code/img/<hash>.<ext>`, and events carry only paths. Delete cache files older than 14 days on startup. |
| D15 | **Shortcuts.**<br>- Ctrl+F stays the sidebar filter; it is documented. Find in session is **Ctrl+Shift+F**, and moving it to Ctrl+F is a question for the user.<br>- New keys: Ctrl+Shift+A attach, Ctrl+Shift+T reopen closed tab, Ctrl+Shift+C copy last reply, Ctrl+J jump to the tab that needs you, Shift+F10 / Menu key context menu, F3 / Shift+F10-free find next/prev.<br>- Already taken: shiftMap has p, y, l, m; map has k, t, w, b, o, comma, backslash, =, +, -, f. |
| D16 | **Agent definitions (multi-agent A5/B6).** Keep `agents.rs` small: scan `~/.claude/agents` and `<cwd…>/.claude/agents`, reading only `name` and the first `description` line from the frontmatter. Merge that with `cfg.agent_cache`, learned from the init `agents` list. No block-scalar YAML parsing beyond the first line. |
| D17 | **Subagent transcript replay (multi-agent A6)** is lazy. Add a `load_subagents(path, sid)` command that runs only when a replayed lane is expanded. History opens with no extra cost. |
| D18 | **Cut, or defer to NICE:**<br>- Multi-agent B7: the Elsewhere polling, `claude_sessions` and the Agents overview.<br>- The menus spec's `rename_session` transcript append, and `side_more`.<br>- Gaps item 10 (@-mention popup): deferred to the last phase.<br>- Multi-agent `note` (system notification), the `tool_progress` seconds display (keep it if cheap), and the "Ask a subagent…" palette.<br>- Folder pinning: keep session pins and folder drag order (the user asked for organizer dragging); folder pins are optional. |

## 2. Implementation order

Ownership rule: only one agent edits app.js at a time. Rust files can be worked on alongside, as long as each file has one owner.

### Phase 0: foundation (one agent; small, everything else depends on it)

**app.js**
1. Change `err` to `err(e, t)` (D8).
2. Rewrite `setState` (D6), without the queue flush yet; keep a `// queue flush` hook comment.
3. Add the dot classes (D7) in renderTabs (:504) and renderSide (:524).
4. Add `paneOf(id)` and `placeTab(id, toPane, index=Infinity)`, and rewrite `moveTab` on top of placeTab.
5. Change openHistory to `openHistory(item, pane=focusPane, {fork}={})`, returning `t`. Extract `replayInto(t, path)` from lines 462-471.
6. In `render()`, add `data-pane` on `.pane` and on the strip. In renderTabs, add `data-tab` and `draggable=false` on tabs. In renderSide, add `data-tab` / `data-sid` / `data-dir` on rows, and `menu()` in `sideItems`.
7. Add the helpers after escH: `copy`, `toast`, `askText`, `confirmBox`.
8. Add `ctxMenu()` and port `openMenu` onto it (D3), plus the CSS `.dropdown .opt.sel`, `.disabled`, `.danger` and `.dropdown.ctx`.
9. In index.html, add `#dropmark` and `#toast`.
10. Add the window `focus` handler that clears unread.

**Rust**
- New `sys.rs` (D10) and the `open_external` fix.
- Commands:
  - `stat_paths(paths) -> [{path,is_dir,size,mime}]`
  - `find_transcript(native_id) -> Option<String>`, implemented in history.rs as `find(id)`; reject ids containing `/` or `..`
  - `attention(window, title, body)` (D9)
- Register all of them in `generate_handler!` (main.rs:302-305).
- Keep the user's uncommitted window build in `setup()` as it is.

### Phase 1a: context menus and drag (UI agent A; owns app.js)

Follow the menus spec sections 2, 4–7 and 9 as written, with these changes:
- Folder pins are optional (D18). Drop `side_more`.
- Rename and pin config: `side_titles`, `side_pins` and `dir_order` in DEFAULTS, guarded with `||=`.
- Fork: in `ensureStarted`, append `--fork-session` to `extra_args` when `t.fork`.
- Rust (main.rs): `reveal_path` (gdbus `FileManager1.ShowItems`, falling back to xdg-open on the parent; GVariant-quote the URI array) and `trash_session` (D11).
- Plan `dropTarget(x, y, kind)` and `showMark(tgt)` to accept `kind='file'` from the start; phase 2 uses them.

### Phase 1b: Rust back end for images and agents (Rust agent B; runs alongside 1a, owns backends/*, history.rs and agents.rs)

One owner for `claude.rs::Mapper::line` resolves the image/agent overlap in the `user` and `tool_result` code.

**mod.rs**
- Add the `Attachment` type, `b64` (the `base64 = "0.21"` dependency, already in the lockfile), `mime_of`, `img_cache_dir` and `extract_images`.
- Change the trait: `send(text, atts)` and `task(action, arg)`.
- Add `agent` to `StartOpts`.
- Update the doc table.

**claude.rs**
- `send` builds image blocks: png/jpeg/gif/webp up to 3.75 MB raw; anything else becomes an `@path` text line.
- `cur_msg` becomes a HashMap keyed by parent.
- Handle the `system` subtypes `task_*`, `background_tasks_changed` and `session_state_changed`.
- The `tool_result` event gains `images` and `meta` (agent_meta).
- Replay merges a user message into one event carrying `images`. Skip user text whose parent is not null.
- `permission` gains `tool_use_id`, `agent_id`, `title` and `description`.
- Initialize with `forwardSubagentText` and `agentProgressSummaries`, retrying as `fc-init2` without them if the CLI returns an error.
- Set the env `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`.
- Pass `--agent` when set.
- `task()` sends `stop_task` and `background_tasks`.

**codex.rs:** `--image=` (unverified, see correction 9), plus `images` on `mcp_tool_call`.

**acp.rs:** `prompt_image` capability, the queue as `(String, Vec<Attachment>)`, `resource_link` for files, and `images` in `finish_tool` and user chunks.

**main.rs** (after phase 0 lands, or coordinate this one file):
- `send_message` gains `attachments` (D5).
- New commands: `read_image` (Response), `save_image` (raw Request with an `x-ext` header), `pick_files` (D12), `task_action`, `list_agents`, and `load_subagents` (D17).
- Startup cache cleanup thread (D14).

**tauri.conf.json:** CSP `img-src 'self' data: blob:`, and set `"dragDropEnabled": true` explicitly on the main window. The window is built from this config entry in setup(), so it applies.

Check with `feather-code --probe claude` (text only), then probe with an image attachment and with "use the Explore agent…".

### Phase 2: attachments UI (UI agent A again, after 1a and 1b)

Follow the attachments spec's JS and CSS, with these changes:
- `send` is replaced by the D4 shape, which also gets the queue stub `enqueue` (filled in phase 4).
- `userRow(t, text, images, files)` replaces the user rows at :306 and :443.
- File drops use `dropTarget(x, y, 'file')` and `#dropmark` (correction 8), with `dropXY` (correction 1).
- Paths that do not start with `/` are ignored.
- Ignore drops while an overlay other than the viewer is open.
- Folder drop (gaps item 12): one folder dropped on an unstarted tab sets its cwd; on a started tab it attaches the folder (`@dir/`); on the sidebar or a `+` button it opens a new tab in that folder.
- The viewer gets its own focused keydown handler with stopPropagation. Change the global keydown at :848 to close on `.dialog, .viewer` for Esc safety.
- In `closeTab`, run in this order: snapshot (phase 4) → `releaseTab(t)` → delete.
- Class names: `.att` chips (`.chip` is taken), `.thumbs`, `.thumb` and `.viewer`.

### Phase 3: multi-agent UI (UI agent A)

Follow multi-agent B1, B2, B5 and B6. Order of edits:
- `row()` checks for a lane before the WORK test.
- The `tool_result` case: if the result belongs to a lane, finish the lane (thumbnails from `ev.images` go inside the lane too). Otherwise use the generic output path plus thumbnails, as phase 2 left it.
- Handle the `task`, `tasks` and `state:'idle'` (auto-turn) events.
- Live tasks appear as sidebar sub-items, and their menu comes from `ctxMenu`.
- Add `#st-tabs` to the status bar.
- Add `jumpAttention` on Ctrl+J.
- Add the agent `<select>` and `refreshAgents`.
- Change `settleWork` so it skips live background lanes.
- On restart or exit, clear `t.bg` and mark live lanes stopped.
- The lane timer runs only while live lanes exist.

### Phase 4: smaller features (UI agent A; in this order)

1. Queue (gaps item 1). Fill in `enqueue`, `unqueue` and the setState flush hook. Queue entries carry `atts`. The "cancel" button on a queued row puts its attachments back.
2. Closed-tab stack and Ctrl+Shift+T, using `snapTab`, `restoreTab` and `find_transcript`.
3. Copy buttons:
   - md.js: a `.cp` button inside `<pre>`.
   - `r._raw`.
   - A delegated listener registered before the `a[href]` listener.
   - The copy-last-reply command.
4. Tab-strip overflow: `revealX`, a wheel handler, `min-width`, and a sticky `+`. Keep the `more` button optional.
5. Prompt history (`t.sent`).
6. Session restore: `read_state` / `write_state` through `write_atomic`, lazy `pendingReplay`, and `restore_tabs:'yes'`.
7. Find bar (Ctrl+Shift+F, using the Highlight API). Recompute hits on next/prev.
8. Markdown export, with the `save_text` command.
9. The @-mention popup, last of all (NICE).

### Phase 5: README and probe pass

Shortcuts table, the "What's in it" bullets, and checking every new COMMANDS title against MENUS. openMenu looks commands up by exact title and crashes on a mismatch.

## 3. Shared edge cases to keep in mind

- **Re-renders destroy DOM.** renderTabs and renderSide run on every state event, and render() runs on a mousedown in an unfocused pane. So:
  - drags store ids, never elements;
  - the drop mark and ghost stay outside the rebuilt containers;
  - the rename input is protected by a `renaming` guard;
  - lane DOM sits inside the log, which is never rebuilt.
- **One `#overlay` at a time.** Menus, askText, confirmBox, the viewer and the palette all use it. A menu entry closes the menu before it runs. `closeOverlay()` refocuses the textarea, so the viewer and rename set focus after it.
- **Closing many tabs:** iterate over a copy of the ids, confirm when any of them is running, and note that closeTab may collapse a pane.
- **Trash:** validated in Rust; refused while a live tab has that session; warns when the transcript changed in the last 60 seconds.
- **Older CLIs:** retry initialize without the new fields; pass `--agent` only when one is chosen; only Claude tabs get Fork.
- **Memory:** no base64 crosses IPC, thumbnails are about 15 KB each, the full image exists only while the viewer shows it, and the lane timer is lazy.

Files the work touches:
- `/home/mgil/Develop/feather-code/app/ui/app.js`, `app.css`, `index.html` and `md.js` (all in `/home/mgil/Develop/feather-code/app/ui/`)
- `/home/mgil/Develop/feather-code/app/src-tauri/src/main.rs`
- `/home/mgil/Develop/feather-code/app/src-tauri/src/sys.rs` (new) and `agents.rs` (new)
- `/home/mgil/Develop/feather-code/app/src-tauri/src/history.rs`
- `/home/mgil/Develop/feather-code/app/src-tauri/src/backends/mod.rs`, `claude.rs`, `codex.rs` and `acp.rs`
- `/home/mgil/Develop/feather-code/app/src-tauri/tauri.conf.json`
- `/home/mgil/Develop/feather-code/app/src-tauri/Cargo.toml` (adds `base64 = "0.21"`)
- `/home/mgil/Develop/feather-code/README.md`

`capabilities/default.json` needs no change.