# Existing code
Read in full: app/ui/app.js (921 lines, including the uncommitted working-tree changes: reveal() at 192, themes-extra import, .hl heading span), index.html, app.css, md.js, src-tauri/src/main.rs, history.rs, backends/mod.rs, plus the send() code in claude.rs, codex.rs and acp.rs. Versions: tauri 2.13.1, tauri-runtime-wry 2.14.0, wry 0.58.2. The system WebKitGTK is 2.52.6, so the CSS Custom Highlight API and Selection ranges are available.

Already in the app (do not rebuild these):
- ArrowUp in an empty composer brings back the last message only (app.js:161, `t.lastSent`). There is no multi-step history.
- `t.unread` exists (app.js:86). setState sets it at 398. renderTabs shows it by reusing the orange `.dot.waiting` colour (504). The sidebar "Open" rows ignore it (524). render() clears it (493).
- The tab strip scrolls sideways (`.tabs { overflow-x:auto }` with a 0-height scrollbar, app.css). There is no wheel mapping, nothing scrolls the active tab into view, and `.tab` has no min-width.
- Ctrl+F is already taken by the sidebar session filter (app.js:865, README, index.html:26 placeholder).
- Free shortcuts: Ctrl+Shift+T, Ctrl+Shift+F, Ctrl+Shift+C and Ctrl+Shift+E. shiftMap (867) is keyed by lower-case `k`, so 'T' arrives as 't'.
- Codex refuses to send while running, both in the UI (app.js:440) and in Rust (codex.rs:103). ACP queues only before its session is ready (acp.rs:199-201) and has no queue for mid-turn prompts. Claude writes straight to stdin (claude.rs:259). The UI has no message queue.
- Closing a tab (104-122) drops all state: no closed-tab stack. On start, main() opens one new tab (914): no tab restore.
- openHistory (457-472) replays a Claude transcript into a new tab: `load_history`, then a 400 ms setTimeout note. Reuse it, do not duplicate it.
- Commands: COMMANDS (620-647) feeds the palette and MENUS (727-733) feeds the menu bar. "Copy session id" already uses navigator.clipboard.writeText (630).
- Raw Markdown for each agent text block is kept only in the closure object `b.text` (textBlock 260-279), not on the DOM row. User rows keep their text in `.body` textContent.
- md.js emits `<pre><code data-lang>` (md.js fence branch, ~line 30) and links as `<a href data-ext|data-path>`. The global click handler (885-890) passes href to `open_external`. Rust open_external (main.rs) accepts only absolute paths, so a relative `[x](src/a.rs)` link fails with "not opening ...".
- Rust: complete_dir(prefix) lists folders only (main.rs). Config is read and written atomically in config.json (read_config/write_config). Custom commands need no capability entries: build.rs is plain `tauri_build::build()` with no AppManifest, so every command in generate_handler! can be invoked. capabilities/default.json and tauri.conf.json need no changes for anything below.

Covered by other areas, so not repeated here: tab and sidebar context menus, rename, close-others, drag reorder, drag-in attachments and paste, thumbnails and the image viewer, multi-agent.

# Spec
# Other features: prioritized list

Legend: **[cheap+high]** means under about 60 lines and the most user-visible. Line numbers are app.js unless marked otherwise.

---
## 1. Message queueing while the agent runs [cheap+high]
**Problem:** sending to Codex while it runs is an error (440). Claude and ACP get a second write in the middle of a turn, with undefined interleaving.

**Spec:**
- Add `queue: []` to the tab object in newTab (82-87).
- Split `send(t, text)` (437-449):
  - `send` keeps the trim and clears the composer.
  - If `t.sid && (t.state==='running'||t.state==='waiting')`, call `enqueue(t, text)` and return.
  - Otherwise call `dispatch(t, text)`.
- New `function enqueue(t, text)`:
  - Build `r = row(t,'user queued','queued', h('div',{class:'body',text}))`.
  - Append a text button `h('button',{class:'qx',text:'cancel',onclick})`. The handler removes the entry and the row.
  - Push `{text, r}` to `t.queue`, then call `renderTabs()`.
- New `async function dispatch(t, text, r)`:
  - Contains today's body from `t.lastSent = text` onward.
  - If `r` is given, re-label it instead of adding a row: `r.classList.remove('queued'); r.querySelector('.lbl').textContent='you'; r.querySelector('.qx')?.remove()`.
- In `setState(t,s)` (395), after `t.state = s`: if `s==='idle' && t.queue.length`, shift one entry and run `queueMicrotask(() => dispatch(t, q.text, q.r))`. Send one at a time; the next 'idle' sends the next one.
- `interrupt(t)` (451) and the `exited` branch of onEvent 'state' (384) call new `unqueue(t)`:
  - It moves the queued texts back into the composer: `ta.value = [...queue.map(q=>q.text), ta.value].filter(Boolean).join('\n\n')`.
  - It removes the queued rows, empties the queue and calls `ta.oninput()`.
  - This matches Claude Code's TUI.
- Delete the Codex-only guard at 440; the queue covers it.
- CSS: `.row.user.queued{opacity:.6}`, `.row.user.queued .lbl{color:var(--faint)}`, `.row .qx{border:0;background:none;color:var(--faint);cursor:pointer;font-size:.86em}`, `.row .qx:hover{color:var(--bad)}`.
- Tab strip: when `t.queue.length`, show the count after the title: `h('span',{class:'q',text:String(n)})` in renderTabs (504).

**Edge cases:**
- Permission 'waiting' counts as busy.
- A restarted tab (`restart()`, 717) sets idle, so the queue flushes. That is fine.
- The empty-composer y/a/n handling is unaffected.
- Do not flush when `s==='idle'` comes from `restart` while `t.state==='stopping'`. Check the previous state: `const was=t.state` before assigning, and skip the flush if `was==='stopping'`.

---
## 2. Reopen closed tab, Ctrl+Shift+T [cheap+high]
- Module-level `const closed = []` (max 20).
- New `function snapTab(t)` returns `{backend, cwd, model, mode, resume: t.nativeId||t.resume, title, historyPath, draft: t.ui.ta.value, pane}`.
- In `closeTab` (104), before `tabs.delete`:
  - Find the tab's pane index.
  - If `t.nativeId || t.historyPath || t.ui.ta.value || t.ui.log.querySelector('.row')`, do `closed.push(snapTab(t))` and `closed.length > 20 && closed.shift()`.
- Refactor openHistory (457) into a reusable `async function replayInto(t, path)` (the rid / load_history / setTimeout part, 462-471). openHistory calls it.
- New `async function restoreTab(s, pane = focusPane, {lazy=false} = {})`:
  - `const t = newTab({backend:s.backend,cwd:s.cwd,model:s.model,mode:s.mode,resume:s.resume,title:s.title,historyPath:s.historyPath})`, then `t.ui.ta.value = s.draft||''`.
  - If `s.resume`, set `t.state='saved'`.
  - Work out the replay path: `path = s.historyPath || (s.backend==='claude' && s.resume ? await invoke('find_transcript',{nativeId:s.resume}).catch(()=>null) : null)`.
  - If `lazy`, set `t.pendingReplay = path`. Otherwise, if `path`, call `replayInto(t, path)`.
  - If there is no path but there is a resume id (Codex/ACP), add a note row: `restored: your next message resumes <id>`.
  - `openTab(t, Math.min(pane, panes.length-1))`.
- `reopenClosed()` pops and calls restoreTab. If the stack is empty, it does nothing.
- shiftMap (867): add `t: reopenClosed`.
- COMMANDS: add `{t:'Reopen closed tab',k:'Ctrl+Shift+T',g:'session',run:reopenClosed}` and `{t:'Recently closed tabs…',g:'session',run:()=>palette(closed.slice().reverse().map(s=>({t:s.title||s.cwd,k:s.cwd.replace(home.dir,'~'),g:backendLabel(s.backend),run:()=>{closed.splice(closed.indexOf(s),1);restoreTab(s);}})))}`.
- MENUS.session: add both after 'Close tab'.

**New Rust command** (main.rs): `#[tauri::command] fn find_transcript(native_id: String) -> Option<String>`.
- Reject ids containing `/` or `..`.
- For each dir in `~/.claude/projects/*`, check `dir.join(format!("{native_id}.jsonl")).is_file()` and return the first match.
- Put it in history.rs as `pub fn find(id:&str)->Option<PathBuf>` and register it in generate_handler! (main.rs ~298).
- Tabs started fresh in the app get their transcript this way; historyPath is empty for them.

**Edge cases:**
- If the reopened session is already open elsewhere (openHistory's nativeId check at 458), focus that tab instead. Put the same check at the top of restoreTab.
- Closing the last tab auto-opens a new one (120). That is fine.

---
## 3. Session restore on app restart [high, medium cost]
- **State file, not config.** Add Rust `read_state() -> String` and `write_state(text: String) -> Result<(),String>` next to read_config/write_config (main.rs). They use the same atomic tmp+rename on `config_dir().join("state.json")`; factor out `fn write_atomic(name:&str, text:&str)`. This keeps user-editable config.json free of churn.
- JS:
  - `function snapshot()` returns `JSON.stringify({v:1, focus:focusPane, panes: panes.map(p=>({active:p.tabs.indexOf(p.active), tabs:p.tabs.map(id=>snapTab(tabs.get(id)))})), closed})`.
  - `let lastState=''`.
  - `function saveState(now=false)` returns if `snapshot()===lastState`. Otherwise it updates lastState and writes either directly (`now`) or on a 500 ms debounce: `invoke('write_state',{text})`.
  - Call saveState from render() (end of 475-494), from onEvent 'init' when nativeId changes (295), from the composer `ta.oninput` (debounced, for drafts) and from closeTab (with `now=true`).
- Startup (main(), 914): replace `openTab(newTab())` with `await restoreSession() || openTab(newTab())`. restoreSession:
  - Reads state when `cfg.restore_tabs !== false`.
  - For each saved pane, ensures `panes[i]` exists and calls `restoreTab(s, i, {lazy:true})` in order.
  - Sets each pane's active tab and focusPane, restores `closed`, and returns true if any tab was restored.
- **Lazy replay:** in render(), after `const t = activeTab()` (492), if `t?.pendingReplay`, do `const p=t.pendingReplay; t.pendingReplay=null; replayInto(t,p)`. Tabs that are never viewed cost no replay.
- Settings (Look or Agents section, 764-781): `sel('On start','restore_tabs', [[true,'reopen the last tabs'],[false,'one new tab']])`. Values must be strings: use 'yes'/'no' and compare `cfg.restore_tabs !== 'no'`. Add `restore_tabs:'yes'` to DEFAULTS (24-29).

**Edge cases:**
- No process starts on restore (tabs are lazy already).
- A missing cwd gets the normal 'no such folder' on first send.
- Unstarted tabs with nothing typed: skip them in the snapshot. Keep at least one tab.
- A tab whose transcript was deleted: find_transcript returns null, so add a note row.
- Snapshot ordering must use `p.tabs`, which item 6 (drag reorder, another area) will mutate. That is compatible.

---
## 4. Copy buttons: code blocks, messages, last reply [cheap+high]
- md.js fence branch: emit `<pre><button class="cp" data-cp>copy</button><code …>…</code></pre>`. Text label, no icon. Re-rendering on each frame recreates it, which is harmless.
- textBlock (260): after creating the row, set `r._raw = () => b.text` (the row is `body.parentElement`) so a copy gets the Markdown source.
- `row()` (203): for cls `user` or `text`, append `h('button',{class:'cp rowcp',text:'copy'})` to the row.
- One delegated listener, next to the click handler at 885:
  - `document.addEventListener('click', e => { const b=e.target.closest('.cp'); if(!b) return; e.stopPropagation(); ... })`.
  - Text: `pre code` gives textContent. A row gives `r._raw?.() ?? r.querySelector('.body').textContent`.
  - Run `navigator.clipboard.writeText(txt)`, then `b.textContent='copied'`, then reset it after 1200 ms.
  - Register it before the `a[href]` handler, or check `.cp` first.
- CSS:
  - `.md pre{position:relative}`
  - `.cp{position:absolute;top:2px;right:4px;opacity:0;border:1px solid var(--outline);background:var(--panel);color:var(--dim);border-radius:var(--radius);font-size:.82em;padding:0 5px;cursor:pointer}`
  - `.md pre:hover .cp,.row:hover > .rowcp{opacity:1}`
  - `.row{position:relative}`, `.rowcp{top:1px;right:8px}`
  - The button must not take part in the two-column grid: absolute positioning removes it from grid flow.
- COMMANDS:
  - `Copy last reply` (k 'Ctrl+Shift+C'): the last `.row.text` in the active log, via `_raw`.
  - `Copy last code block`.
  - Add `c: copyLastReply` to shiftMap.
- `Edit last message` (fills the composer with t.lastSent and focuses it) extends what ArrowUp already does. Add it as a palette command only. A true rewind/fork is out of scope (it needs CLI support).

**Edge cases:**
- Text the user selects inside a pre must not include "copy": add `user-select:none` on `.cp`.
- The transcript export (item 9) uses `_raw`, not textContent, so the button text never leaks into it.

---
## 5. Find in the session log [high, medium cost]
**Key decision:** Ctrl+F is the documented sidebar filter. Recommended: Ctrl+F opens find-in-session (the standard binding) and the sidebar filter moves to Ctrl+Shift+F. Update README, the index.html:26 placeholder, refreshEmpty and the keymap. If the user would rather not move it, bind find to Ctrl+Shift+F instead. This needs a user decision; flag it in the summary.

- buildView (127-165): add a hidden find bar above the log: `t.ui.find = h('div',{class:'findbar',hidden:true}, input, countSpan, h('button',{class:'btn',text:'prev'}), h('button',{class:'btn',text:'next'}))`. Insert it as `view`'s first child.
- `function openFind(t)` unhides the bar, selects the input and runs `doFind(t)`.
- `doFind(t, dir=0)`:
  - Walk text nodes under `t.ui.log` with `document.createTreeWalker(log, NodeFilter.SHOW_TEXT)`. Skip `.lbl`, `.cp`, `.qx`.
  - Case-insensitive indexOf builds `t.findHits = [Range]`.
  - Highlight with the CSS Custom Highlight API (WebKitGTK 2.52 supports it): `CSS.highlights.set('fc-find', new Highlight(...hits))` and `CSS.highlights.set('fc-cur', new Highlight(hits[i]))`.
  - Fallback when `!window.Highlight`: `getSelection().removeAllRanges(); addRange(hits[i])`.
  - Count shown as `3/17`.
- Revealing a hit: open its collapsed ancestors: `node.parentElement.closest('.bubble')?.classList.add('open')`, `closest('.row.tool, .row.thinking')?.classList.add('open')`. Then scroll the log only, not ancestors (same reason as reveal()): `log.scrollTop += rect.top - logRect.top - log.clientHeight/3`.
- Keys in the input:
  - Enter: next. Shift+Enter: prev.
  - Esc: hide, `CSS.highlights.delete('fc-find')`, focus the composer.
  - Global F3 / Shift+F3 when the bar is open.
- Hits stay stale while text streams. Recompute on input, or on next/prev when `log` has mutated; a cheap check is to compare `log.childElementCount` and keep the last count.
- CSS: `.findbar{display:flex;gap:6px;padding:3px 8px;background:var(--panel);border-bottom:1px solid var(--grid)}`, `::highlight(fc-find){background:color-mix(in srgb,var(--doc) 45%,transparent)}`, `::highlight(fc-cur){background:var(--accent_bg);color:var(--accent_fg)}`.
- Command `Find in session` (k 'Ctrl+F'), added to the View menu.
- Global keydown: note the overlay check at 848 returns early for overlays only. The find bar is not an overlay, so a hit on `k==='f'` just calls openFind.

---
## 6. Tab strip overflow [cheap+high]
- renderTabs (496): after replaceChildren, reveal the active tab horizontally:
  - `const a=p.strip.querySelector('.tab.active'); if(a){ if(a.offsetLeft<p.strip.scrollLeft) p.strip.scrollLeft=a.offsetLeft; else if(a.offsetLeft+a.offsetWidth>p.strip.scrollLeft+p.strip.clientWidth) p.strip.scrollLeft=a.offsetLeft+a.offsetWidth-p.strip.clientWidth; }`
  - The existing reveal() is vertical only. Add `revealX(el)` beside it.
- Wheel: in render() where the strip is created (481), add `strip.addEventListener('wheel', e => { if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) { strip.scrollLeft += e.deltaY; e.preventDefault(); } }, {passive:false})`.
- When `strip.scrollWidth > strip.clientWidth`, show a `more` text button. Clicking it opens `palette(p.tabs.map(...))` listing that pane's tabs.
  - Put it as a sibling after the strip in a wrapper `.tabbar{display:flex}`, so it does not scroll away.
  - Recompute after render in requestAnimationFrame.
- CSS:
  - `.tab{flex:0 1 auto;min-width:calc(var(--fs)*6)}` so tabs shrink before scrolling.
  - `.tabs .new{flex:none}`
  - Make the `+` button sticky: `position:sticky;right:0;background:var(--bar)`.

---
## 7. Unread indicators that work in split view [cheap]
- Bug at 398: `t !== activeTab()` marks the visible active tab of the other pane unread.
  - Use `const visible = panes.some(p => p.active === t.id)`.
  - Mark unread only if `!visible || !document.hasFocus()`. When focus returns, clear it: add `window.addEventListener('focus', () => { for (const p of panes) { const x=tabs.get(p.active); if(x) x.unread=false; } renderTabs(); renderSide(); })`.
- Give unread its own style instead of reusing `.dot.waiting` (504):
  - Class `dot ${t.state}${t.unread?' unread':''}`.
  - CSS `.dot.unread{box-shadow:0 0 0 2px color-mix(in srgb,var(--accent) 55%,transparent)}`, and make the tab title bold: `.tab.unread .t{color:var(--text);font-weight:600}`.
  - A permission wait keeps its orange dot.
- Sidebar Open rows (524): use the same dot classes. Show the heading count as `Open 5 · 2 new`.
- Window title (567): prefix `(n) ` with the count of unread tabs.
- Set unread only on 'idle' after 'running' and on 'waiting'. The current code also flags replayed or restored tabs, because setState is called during restore paths; guard with `was==='running'||s==='waiting'`.

---
## 8. Prompt history and drafts [cheap]
- Replace `t.lastSent` (161, 442) with `t.sent=[]`, capped at 100. Seed it from replayed `user` events: onEvent 'user' (305) pushes `ev.text`.
- ta.onkeydown:
  - ArrowUp when the caret is on the first line (`ta.selectionStart===0` or no '\n' before the caret) and `t.hix>0` loads the older entry. Stash the current draft the first time.
  - ArrowDown on the last line goes newer, then back to the stash.
  - Reset `t.hix=t.sent.length` on send.
- Keep the empty-composer y/a/n permission shortcut working: it is checked first in the global handler (852), which is unaffected.
- Drafts survive tab close/reopen and restart through snapTab.draft (items 2 and 3).

---
## 9. Export transcript to Markdown [medium]
- `function transcriptMd(t)` walks `t.ui.log.querySelectorAll(':scope > .row, .bubble .row')` in document order:
  - user → `**you:**\n\n` + text
  - text → `r._raw()`
  - work → collapsed to a list: `- \`Name\` arg` per `.row.tool` (from `.name` / `.arg`), plus ` (failed)` on `.err`
  - thinking → `> _thought_`, optional
  - result → `_done · 3.1 s · $0.01_`
  - err → a fenced block
  - Skip queued rows and notes.
  - Header: `# ${tabTitle(t)}`, then backend, cwd and native id.
- Commands, both in the Session menu:
  - `Copy transcript as Markdown`: clipboard.
  - `Save transcript as Markdown`: `invoke('save_text',{name:`${slug(tabTitle(t))}.md`, text})`, then a note row whose body is a link `<a href="${path}">` to the saved file. The existing click handler opens it with xdg-open.
- **New Rust command** `fn save_text(name: String, text: String) -> Result<String,String>`:
  - Sanitize name to `[A-Za-z0-9._-]`, max 80 chars.
  - Directory: `XDG_DOWNLOAD_DIR` from env, else parse `~/.config/user-dirs.dirs` for `XDG_DOWNLOAD_DIR="$HOME/..."`, else `~/Downloads` if it is a dir, else home.
  - If the file exists, add `-2`, `-3` and so on.
  - Write it and return the absolute path.
  - Register it in generate_handler!.
- No dialog plugin: this keeps Cargo.toml unchanged. If a save-as dialog is wanted later, add `tauri-plugin-dialog = "2"`, `.plugin(tauri_plugin_dialog::init())` and the `dialog:allow-save` capability.

---
## 10. @-file mentions in the composer [medium]
Claude Code and Codex both understand `@path` in prompt text.
- Extend Rust `complete_dir` into `complete_path(prefix: String, cwd: String, files: bool) -> Vec<String>`:
  - Relative prefixes resolve against cwd.
  - Results are returned relative when the input was relative.
  - Directories end in `/`, max 50, dotfiles hidden unless the stem starts with '.'.
  - Keep complete_dir as a thin wrapper so the path field (148) is unchanged.
- ta.oninput / onkeydown: when the token before the caret matches `/(^|\s)@([^\s]*)$/`, show a small popup list. Reuse `.dropdown` styling, positioned above the composer and not using #overlay, so typing continues.
  - Up/Down choose, Tab/Enter accept: replace the token with `@path`, and a trailing space for files.
  - Esc closes it.
- While the popup is open, Enter must not send: check `t.mention?.open` first in ta.onkeydown (159).
- Debounce invokes to 80 ms. Run only when `t.cwd` is a real folder.

---
## 11. Paths in the log: clickable and draggable [cheap]
- Fix relative links. The global click handler (885) passes the raw href. In md.js links carry `data-path`. In the handler, if `a.dataset.path` and the href does not start with `/` or `~`, resolve it against the owning tab: `const t=[...tabs.values()].find(x=>x.ui.log.contains(a))` and `target = t.cwd.replace(/\/$/,'') + '/' + href`. Also expand `~`.
  - open_external already strips a `:line` suffix.
- Tool head args: in onEvent 'tool' (314), when the input has `file_path` or `path` (string, absolute or cwd-relative), give the `.arg` span `class:'arg path'`, `draggable:'true'`, `data-path: abs`.
  - Ctrl+click or middle-click opens it via open_external. A plain click keeps today's fold toggle.
  - If the image-viewer area adds a viewer, route image extensions there instead; coordinate with that area.
- Drag out: a delegated `dragstart` on `.arg.path` sets `e.dataTransfer.setData('text/plain', abs)` and `setData('text/uri-list', 'file://' + encodeURI(abs))`.
  - This lets paths be dropped into a terminal or an editor.
  - It must not be captured by the app's own drop handler (attachments area). That handler should ignore drags that start inside the window: set a module flag `internalDrag=true` on dragstart and clear it on dragend.
- CSS: `.row.tool .arg.path:hover{text-decoration:underline;cursor:alias}`.

---
## 12. Drop a folder to set the tab's folder [cheap, depends on the attachments area]
- The attachments area will listen to `getCurrentWebview().onDragDropEvent` (Tauri 2: event `tauri://drag-drop` with payload `{type:'drop', paths, position}`; window option `dragDropEnabled` defaults to true). That handler is the hook point.
  - Before attaching, call a Rust helper `path_kinds(paths: Vec<String>) -> Vec<(String,bool)>` (is_dir). Share it with the attachments area if it adds one; do not add two.
  - If exactly one path is a directory and the target tab has `!t.sid` (cwd is still editable; `path.disabled` is set at 430), set `t.cwd = dir`, `t.ui.path.value = dir.replace(home.dir,'~')`, `render()`, and show the note `folder set to …`.
  - If the tab already runs, insert ` @dir/` into the composer instead (pairs with item 10).
  - Dropping a folder on the sidebar or on the tab-strip `+` opens a new tab in that folder: `openTab(newTab({cwd:dir}))`.
  - Pick the target pane from `position` with `document.elementFromPoint(x/devicePixelRatio, y/devicePixelRatio)` → `.pane`. The Tauri position is physical pixels.

---
## Summary of changes outside app.js
- **main.rs/history.rs, new commands:** find_transcript, read_state, write_state, save_text, complete_path (with complete_dir kept as a wrapper), path_kinds (shared with the attachments area). Add all of them to `generate_handler!` (main.rs ~297-299).
- **md.js:** copy button inside `<pre>`.
- **app.css:** `.row.user.queued`, `.qx`, `.tab .q`, `.cp`/`.rowcp`, `.findbar`, `::highlight(fc-find|fc-cur)`, `.dot.unread`, `.tab.unread`, `.tabbar`/`.more`, `.tab` min-width, sticky `.new`, `.mention` popup, `.arg.path`.
- **index.html:** only the filter placeholder text, if Ctrl+F moves.
- **README Shortcuts table:** Ctrl+Shift+T, Ctrl+F/Ctrl+Shift+F, F3, Ctrl+Shift+C, @ completion.
- **No changes** to tauri.conf.json, capabilities/default.json or Cargo.toml. The CSP needs no change: no new resource types, clipboard is a web API.

## Suggested order
1 → 2 → 4 → 6 → 7 (all cheap), then 3 (builds on 2's snapTab and restoreTab), then 5, 8, 9, 11, 10, and 12 last, after the attachments area lands.

# Files
/home/mgil/Develop/feather-code/app/ui/app.js
/home/mgil/Develop/feather-code/app/ui/md.js
/home/mgil/Develop/feather-code/app/ui/app.css
/home/mgil/Develop/feather-code/app/ui/index.html
/home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/history.rs
/home/mgil/Develop/feather-code/README.md

# Risks
Risks to settle before or during implementation:

1. **Ctrl+F is taken.** It is the documented sidebar filter shortcut. Moving it to Ctrl+Shift+F, so Ctrl+F finds in the session, is a behaviour change. Confirm with the user, or bind find to Ctrl+Shift+F instead.

2. **Re-entrancy in setState.** The queue flush (item 1) changes setState. It must skip the flush after restart(), whose state is 'stopping'. It must also not double-send: send one message per 'idle' event.

3. **Claude's native mid-turn queueing.** Claude Code may support interleaving messages during a turn. A UI queue gives that up for uniform behaviour across back ends. This is the intended choice.

4. **Session restore on a deleted transcript.** If a restored Claude tab's transcript was deleted, `--resume` fails on first send. find_transcript returning null should add a note row.

5. **Codex and ACP restore.** These tabs restore with only a resume id and no replayed log.

6. **State save timing.** The debounced write_state can lose the last change if the app closes within 500 ms. closeTab saves immediately, which covers most of it.

7. **Find hits go stale while text streams.** textBlock re-renders innerHTML on every frame, so stored Ranges detach. Recompute them on next/prev.

8. **Copy buttons inside md.**
   - md.js output is innerHTML, so the copy button is recreated on each frame. Use event delegation only.
   - Give the buttons `user-select:none` so selections do not pick them up.
   - Transcript export must use the raw Markdown (`r._raw`), not textContent.

9. **Overlap with other areas.**
   - Items 11 and 12 depend on the attachments area's drag-drop listener. Internal drags (dragging a path out of the log) must not be taken as attachments.
   - Share one `path_kinds` helper; do not create two.
   - Coordinate with the image-viewer area so image paths in tool args open the viewer, not xdg-open.

10. **Tab order.** Tab reorder (context menus and drag area) mutates `p.tabs`. snapshot() reads that order, so restore preserves it. Keep `p.tabs` the single source of truth.

11. **Hard-coded label in openMenu.** openMenu looks commands up by exact title (`COMMANDS.find(x => x.t === name)`). Any renamed or added command title must match its MENUS entry exactly, or the menu crashes on `c.run`.

12. **Mention popup and Enter.** The @-mention popup must take Enter before send() runs, or Enter sends a half-typed path.