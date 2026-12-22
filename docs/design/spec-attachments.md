> Historical: this describes the retired Tauri app (`app/`), not the current FLTK front end.

# Existing code
None of this area exists yet, so nothing gets rebuilt. Here is what the work builds on (line numbers are from the current working tree, with the user's uncommitted changes in it):

- Send path. JS `send(t, text)` (app/ui/app.js:437-449) trims the text, echoes a `user` row (line 443) and calls `invoke('send_message', {id, text})`. In Rust, `send_message(st, id, text)` (main.rs:58-61) calls `Backend::send(&self, text: &str)` (backends/mod.rs:31-41). Each back end then builds text only:
  - Claude, claude.rs:256-262: `content: [{type:'text', text}]`
  - Codex, codex.rs:103-158: prompt written to stdin, argument `-`; `resume <thread>` goes after the flags
  - ACP, acp.rs:44-49 (`prompt()`): `prompt: [{type:'text', text}]`. It also queues plain strings in `St.queued: Vec<String>` (acp.rs:24, used 151-157 and 216-219).
  - `probe()` calls `b.send(&text)` (main.rs:257).
- Images are dropped everywhere today:
  - `flatten_text` (backends/mod.rs:174) turns `{type:'image'}` into the literal `"[image]"`.
  - `Mapper::line` "user" branch (claude.rs:131-155) replays only `text` blocks. It sends one `user` event per text block and ignores `image` blocks. `tool_result` uses `flatten_text`, so Read-of-a-png and MCP screenshot results become "[image]".
  - Codex `mcp_tool_call` (codex.rs:73-82) and ACP `finish_tool` (acp.rs:203-212) also go through `flatten_text`.
  - history.rs `replay()` (90-106) and `peek()` (51-88) reuse `Mapper`, so history loses images the same way.
- UI pieces to reuse:
  - The `h()` element helper (app.js:10).
  - `row(t, cls, label, body, parent)` (app.js:203); user rows are `row(t,'user','you', h('div',{class:'body',text}))` at lines 306 and 443.
  - `overlay(el, dim)` / `closeOverlay()` (581-588), using the single `#overlay` element (index.html).
  - The global keydown handler (845-872) returns early while the overlay is open and closes it on Esc only if `#overlay .dialog` exists (line 848).
  - `open_external` (main.rs:206-214) already xdg-opens an existing absolute path. That is the "open in system viewer" action; caveat: it splits on ':'.
  - `closeTab(id)` (104-122) is where per-tab resources get released.
  - The tab object is built in `newTab()` (80-91), its view in `buildView(t)` (127-165); the composer is `h('div',{class:'composer'}, ta, opts)` at line 139.
  - `COMMANDS` (620-647) is the palette list.
  - `T.event.listen('agent', …)` is in `main()` (912).
  - CSS: `.composer` (app.css:184), `.row.user .body` (119), `#overlay` / `#overlay.dim` (198-199), `.dialog` (215). The class name `.chip` is already taken inside `.bubble` (153-158), so new attachment chips must not use `.chip`.
- Config and dependencies:
  - CSP (tauri.conf.json): `img-src 'self' data:`, no `blob:`.
  - The window is built from config in `setup` (main.rs:290-299). `dragDropEnabled` is left at its default (true).
  - capabilities/default.json has `core:default`, which includes `core:event:default` and `core:webview:default`, so `getCurrentWebview().onDragDropEvent` needs no new permission.
  - Cargo.toml has only tauri, serde and serde_json. Cargo.lock has base64 0.21.7 and 0.23.1 (transitive); there is no `image` crate and no dialog plugin.
  - Versions: tauri 2.13.1, tauri-runtime-wry 2.14.0, wry 0.58.2, webkit2gtk 3.1.0.
- Tauri facts checked in the crate source:
  - wry-0.58.2/src/webkitgtk/drag_drop.rs fires the handler only for uri-list drags (`info == 2`), turning `file://` URIs into paths. It does not strip other schemes, so a browser URL drag gives a bogus path.
  - tauri-runtime-wry lib.rs:4572-4603: the handler returns `true`, so the DOM never sees an OS file drop. Drags inside the page (HTML5 DnD of tabs or sidebar rows) are not uri-lists and still reach the page.
  - tauri manager/window.rs:239-262: on Drop, tauri already calls `scopes.allow_file / allow_directory` for each path, then emits `tauri://drag-drop` with `{paths, position}`. The JS global bundle has `getCurrentWebview().onDragDropEvent(cb)` with payload `{type:'enter'|'over'|'drop'|'leave', paths, position}`. On Linux the position is GTK widget coordinates (logical, the same as CSS px) even though it is wrapped as `PhysicalPosition`.
  - `tauri::ipc::Response::new(Vec<u8>)` (ipc/mod.rs:198-210) gives JS a raw ArrayBuffer. `tauri::ipc::Request` (ipc/mod.rs:148-163) exposes `body() -> &InvokeBody` (`Json` | `Raw(Vec<u8>)`) and `headers()`.
  - `PathResolver::app_cache_dir()` and `temp_dir()` exist (path/desktop.rs:278 and 313).
  - Asset protocol: `Manager::asset_protocol_scope()` exists (lib.rs:791), but the tauri `protocol-asset` feature is not turned on, and the spec does not need it.

# Spec
# Images and files in the composer: attach, thumbnails, viewer

## Main choice: no asset protocol, binary IPC, blob: URLs
- Image bytes go between Rust and JS as raw IPC bodies: `tauri::ipc::Response` to JS, raw `Request` body from JS. JSON and base64 are never used across the webview boundary.
- JS makes small canvas thumbnails (at most 160 px, JPEG, about 10–20 KB each). The full-size blob exists only while the viewer shows that image.
- Images found in transcripts or tool results are decoded in Rust and written once to a disk cache. Events then carry only paths, not base64, so replaying a long history full of screenshots does not grow memory.
- Config changes:
  - tauri.conf.json CSP: `img-src 'self' data: blob:`. Nothing else changes.
  - No `protocol-asset` feature, no `assetProtocol` scope, no capability change: `core:default` already covers `onDragDropEvent`.
  - Keep `dragDropEnabled` at its default (true). Add `"dragDropEnabled": true` explicitly to the main window config so nobody turns it off by accident.

## Rust

### backends/mod.rs
1. Add a new shared type:
```rust
#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Attachment { pub path: String, #[serde(default)] pub mime: String, #[serde(default)] pub name: String }
// mime empty or not image/* => treated as a plain file reference
impl Attachment { pub fn is_image(&self) -> bool { self.mime.starts_with("image/") } }
```
2. Change the trait: `fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String>;`. Update all three back ends, and `probe()` at main.rs:257 to call `b.send(&text, &[])`.
3. Add `pub fn b64(bytes:&[u8]) -> String`. Either write a small standard-alphabet encoder by hand (about 20 lines, no new dependency) or add `base64 = "0.21"` to Cargo.toml, which reuses the 0.21.7 already in Cargo.lock: no download, no new compiled crate.
4. Add `pub fn mime_of(path:&Path) -> &'static str`, by extension: png, jpg/jpeg, gif, webp, bmp, svg (`image/svg+xml`). Anything else is `""`.
5. Add an image cache and extractor:
```rust
pub fn img_cache_dir() -> PathBuf  // $XDG_CACHE_HOME/feather-code/img (default ~/.cache/feather-code/img), created on demand
/// Finds image blocks in any content shape, writes each one once to the cache (name = 16-hex FNV/DefaultHasher of the bytes + ext), returns the paths.
pub fn extract_images(v: &Value) -> Vec<Value>  // [{path, mime}]
```
   It recurses into arrays, into `content` fields and into ACP `{type:'content', content:{…}}`. It accepts:
   - Anthropic shape: `{type:'image', source:{type:'base64', media_type, data}}`
   - MCP/ACP shape: `{type:'image', data, mimeType}`
   - `{type:'image', source:{type:'url'}}` and other non-base64 sources: skipped.

   It decodes base64 with a hand-written decoder or `base64` 0.21. If a file with that hash already exists it does not write it again. It writes `name.tmp` then renames.
6. Leave `flatten_text` as it is: "[image]" stays as the text placeholder.

### backends/claude.rs
- `send` (lines 256-262) builds `content: Vec<Value>`:
  - For each image attachment:
    - Read the file with `std::fs::read`.
    - If it is at most 3.75 MB raw (so at most 5 MB base64, the API's per-image limit) and the mime is png, jpeg, gif or webp: push `{type:'image', source:{type:'base64', media_type: mime, data: b64(bytes)}}`.
    - Otherwise (too large, svg or bmp): fall back to a path mention.
  - Non-image files and fallbacks go into one text line placed before the user's text: `@<path>` for each, separated by spaces, with paths containing spaces quoted as `@"<path>"`. Claude Code's `@` file mention reads them.
  - Then push `{type:'text', text}`. If the text is empty but there are attachments, use the text `"(see attached)"`, since Claude rejects empty text blocks. Better: omit the text block when text is empty and at least one image block exists.
  - Read errors become `Err(format!("{path}: {e}"))`.
- `Mapper::line` "user" branch (lines 131-155):
  - For `tool_result`, add the field `"images": extract_images(&b["content"])`, but only if it is non-empty. This covers both live and replayed sessions, and Read of a png and MCP screenshots.
  - Replay only (`!live`, string or array content): merge the message's blocks into one `user` event with the text blocks joined by "\n" and `"images": extract_images(c)`. Emit it when either part is non-empty; keep the `is_meta_text` / `isMeta` filters. This also fixes the current one-event-per-text-block split.
  - Live user echoes stay suppressed: the UI drew the row itself.
- Note: `history.rs` `peek()` already finds the first text block, so it needs no change.

### backends/codex.rs
- `send` (lines 103-158):
  - Collect the image attachment paths. If there are any, add a single argument `cmd.arg(format!("--image={}", paths.join(",")))` before `extra_args` and before `resume`.
  - Use the joined `=` form on purpose: codex exec declares `-i/--image <FILE>...` with `num_args=1..` and `value_delimiter=','`. Separate arguments would swallow the following `resume <id>` or `-`. Commas in a path break this; in that case send the path as text instead.
  - Put non-image files (and images whose path has a comma) in the prompt as text: `Attached files:\n<path>\n…\n\n<text>`.
  - Codex was never tested against a real install, so mark this "verify with `--probe codex`". Whether `codex exec … resume <id>` accepts `--image` placed before `resume` is not confirmed: if it fails, retry the turn without images, passing their paths as text.
- `map` `mcp_tool_call` done (lines 73-82): add `"images": extract_images(&item["result"]["content"])`.

### backends/acp.rs
- In `St`:
  - Add `prompt_image: bool`. Set it in the `initialize` result: `r["agentCapabilities"]["promptCapabilities"]["image"].as_bool().unwrap_or(false)`.
  - Change `queued: Vec<String>` to `Vec<(String, Vec<Attachment>)>`.
- `prompt(proc, st, text, atts)` builds the blocks:
  - If `prompt_image` and the image is at most 5 MB: `{type:'image', mimeType, data: b64}`.
  - Otherwise, files and fallback images: `{type:'resource_link', uri: format!("file://{}", percent-encode spaces, # and %), name: basename}`. `resource_link` must be supported by every ACP agent.
  - Then `{type:'text', text}`, left out if the text is empty.
- `finish_tool` (lines 203-212): add `"images": extract_images(&u["content"])`.
- `session/update` `user_message_chunk` (line 189): add `images` too.

### main.rs
1. Change `send_message(st, id, text, attachments: Option<Vec<Attachment>>)` and call `.send(&text, &attachments.unwrap_or_default())`. JS invokes with `{id, text, attachments}`, which is camelCase-safe.
2. New command:
```rust
/// Raw bytes of an image file for thumbnails and the viewer. Refuses non-images and files over `max` (default 40 MB).
#[tauri::command]
fn read_image(path: String, max: Option<u64>) -> Result<tauri::ipc::Response, String>
```
   It checks `mime_of(path)` is an image, the path is absolute and a file, and the metadata length is at most max. It returns `Response::new(std::fs::read(&path)?)`. In JS the result is an ArrayBuffer.
3. New command:
```rust
/// A pasted or dragged-in image (bytes from the page). Raw body; header `x-ext` = png|jpeg|gif|webp. Returns the cache path.
#[tauri::command]
fn save_image(request: tauri::ipc::Request) -> Result<String, String>
```
   - Match `InvokeBody::Raw(bytes)`; anything else is an error.
   - Cap: 40 MB.
   - Allow only these extensions: png, jpg, jpeg, gif, webp.
   - Write to `img_cache_dir()/paste-<hash>.<ext>`.
   - JS call: `invoke('save_image', u8array, {headers:{'x-ext':'png'}})`.
4. New command:
```rust
/// stat for dropped paths: [{path, is_dir, size, mime}] (missing paths skipped).
#[tauri::command]
fn stat_paths(paths: Vec<String>) -> Vec<Value>
```
5. New command:
```rust
#[tauri::command]
fn pick_files(app, cwd: String) -> Result<Vec<String>, String>
```
   It is the attach action's file chooser. Two options:
   - (a) Preferred: add `tauri-plugin-dialog = "2"`. The crate is not in the registry yet, so this needs network. Register `.plugin(tauri_plugin_dialog::init())` and call `app.dialog().file().set_directory(cwd).blocking_pick_files()` from Rust. No JS capability is needed because the plugin is only used from Rust.
   - (b) Zero-dependency option: `std::process::Command::new("zenity").args(["--file-selection","--multiple","--separator=\n", "--filename", cwd+"/"])`, falling back to `kdialog --getopenfilename cwd --multiple --separate-output`. Returns `[]` if both are missing or the user cancels; the JS side then falls back to a hidden `<input type=file multiple>` read as bytes and passed to `save_image` (images only).

   Pick (a) unless adding a dependency is unacceptable. Make it `async fn` (or `spawn_blocking`) so the main thread is never blocked.
6. Startup cleanup in `setup`: in a spawned thread, delete files in `img_cache_dir()` older than 14 days, so pastes and extracted images cannot pile up.
7. Register `read_image, save_image, stat_paths, pick_files` in `generate_handler!` (lines 302-305).
8. `open_external`: so `/path/with:colon.png` opens correctly, try `Path::new(&target).exists()` before the `split(':')` path:line form.

## JS (app/ui/app.js)

### Tab state, in newTab() (lines 80-91)
- `atts: []`: pending attachments `{path, name, mime, isDir, size, thumb}`.
- `imgs: []`: every image shown in this tab's log, in order, `{path, name, mime, thumb, el}`. The viewer browses these.
- `urls: new Set()`: every object URL made for the tab.

### New image helpers (new section `// ---- images`)
```js
const IMG_EXT = /\.(png|jpe?g|gif|webp|bmp|svg)$/i;
const mimeOf = (p) => ({png:'image/png',jpg:'image/jpeg',jpeg:'image/jpeg',gif:'image/gif',webp:'image/webp',bmp:'image/bmp',svg:'image/svg+xml'})[p.split('.').pop().toLowerCase()] || '';
async function imageBlob(path, mime) { const buf = await invoke('read_image', { path }); return new Blob([buf], { type: mime || mimeOf(path) }); }
// Downscale to <=max px on a canvas; returns an object URL of a small JPEG (background filled with --bg for transparency).
async function makeThumb(t, blob, max = 160) -> string
function thumbEl(t, img /*{path,mime,name}*/, list /* array the viewer browses */) -> HTMLElement
// <button class="thumb" title=name> with an <img> filled lazily
async function addFiles(t, paths) // stat_paths -> push to t.atts (dedupe by path), render chips
async function addBlobs(t, files /*File[]*/) // paste/DOM drop: images -> save_image -> addFiles; non-images ignored with an err() note
function renderAtts(t) // rebuild t.ui.atts chips
function dropAtt(t, i) // revoke chip thumb, splice, renderAtts
function releaseTab(t) // revoke every url in t.urls; t.imgs.length = 0; observer.unobserve
```
- `makeThumb`:
  - `const u = URL.createObjectURL(blob)`, load it into a `new Image()` and `await img.decode()`.
  - Scale = `min(1, max/w, max/h)`. Use canvas size `w*s*devicePixelRatio`, capped at 2× for sharpness.
  - Fill with `--bg`, draw, then `canvas.toBlob(cb,'image/jpeg',.82)`.
  - Revoke `u` straight away, add the thumb URL to `t.urls` and return it.
  - SVG: `drawImage` works for SVG blobs on WebKit. If it throws, show a text tile with the extension instead.
- Thumbnails are made lazily: one `IntersectionObserver` (with `rootMargin:'200px'`) for all logs. `thumbEl` registers the element, and the thumb is generated when the element comes into view. History with 300 screenshots then makes only the visible thumbs.
- Hard cap of 400 thumbs per tab: when it is exceeded, revoke the oldest offscreen thumb and clear its `src`; it regenerates if it is scrolled to again.
- Each read goes through a small queue that runs at most 2 at a time, so a big replay does not decode 50 images at once.

### Composer, in buildView() (line 139)
- Insert `atts = h('div', {class:'atts', hidden:true})` before `ta`.
- Add a button `h('button', {class:'btn att-add', text:'Attach', title:'Attach files (Ctrl+Shift+A)'})` to `.opts`, after `hint`. It runs `pickFiles(t)`: `invoke('pick_files', {cwd:t.cwd})` then `addFiles`.
- Store both in `t.ui` (`t.ui.atts`, `t.ui.attBtn`).
- Each chip:
```
div.att [title=full path]
  (image) img.thumb-s (32px tall)
  (else) span.ext ("dir" or the extension)
  span.n (basename)
  button.x "×"
```
  Clicking the image opens the viewer on `t.atts`' images. Clicking ×, or Backspace on an empty textarea, removes the last chip.
- Paste: add `ta.onpaste = (e) => { const fs = [...e.clipboardData.files].filter(f=>f.type.startsWith('image/')); if (fs.length) { e.preventDefault(); addBlobs(t, fs); } }`. Text paste is left alone. If WebKitGTK gives no `files`, also go through `clipboardData.items` with `kind==='file'` and `getAsFile()`.
- Keyboard: `Ctrl+Shift+A` attaches files (add it to `shiftMap` at about line 864). Add `{t:'Attach files…', k:'Ctrl+Shift+A', g:'session', run:()=>pickFiles(activeTab())}` and `{t:'Clear attachments', g:'session', …}` to `COMMANDS`.

### Drag and drop
In `main()` after line 912, add `if (T) T.webview.getCurrentWebview().onDragDropEvent((e) => onDrag(e.payload))`.

`onDrag(p)` does this:
- Position: `x = p.position.x`, `y = p.position.y`. On Linux these are already CSS px. On other platforms divide by `devicePixelRatio`. Detect: `if (!/Linux/.test(navigator.userAgent)) { x/=dpr; y/=dpr }`.
- `enter`: keep `dragPaths = p.paths.filter(path => path.startsWith('/'))`. That drops browser `http…` pseudo-paths; wry only strips `file://`.
- `over`: find the pane with `document.elementFromPoint(x,y)?.closest('.pane')` and give it the `dropping` class (remove it from the others). Inside the pane's `::after` overlay show `Drop N file(s) to attach`: set `data-n` on the pane and use `content: attr(data-n)`.
- `drop`: the target is the pane under the point, or the focus pane. Take that pane's active tab `t`, set `focusPane`, then `addFiles(t, p.paths.filter(abs))` and focus the textarea. Clear `dropping`.
- `leave`: clear `dropping`.

DOM fallback for drags that are not uri-lists (an image dragged from a browser, or bytes from some apps):
- On `#panes` add `dragover` with `preventDefault()`, but only when `e.dataTransfer.types.includes('Files')`.
- Add `drop`: if it has `files`, call `addBlobs(activeTabOfPane, files)`.
- This must not interfere with the sibling agent's HTML5 DnD for tabs and sidebar rows: only react when `types` includes `'Files'`, and check `e.dataTransfer.types` rather than calling `preventDefault` on every dragover.

### Sending, send(t, text) (lines 437-449)
- `const atts = t.atts.splice(0)`. Return early only if `!text && !atts.length`.
- The user row is `userRow(t, text, atts.filter(a=>!a.isDir && a.mime.startsWith('image/')).map(a=>({path:a.path,mime:a.mime,name:a.name})), atts.filter(non-images))`.
- `invoke('send_message', {id:t.sid, text, attachments: atts.map(({path,mime,name})=>({path,mime,name}))})`.
- If the send fails: put the attachments back in `t.atts` and render the chips again.
- Drop the composer chips' thumb URLs, except those reused in the row: move the URL from the chip to the row instead of revoking it.
- `t.lastSent` stays text only.
- Codex is busy (line 440): keep the attachments in the composer.

### New function: userRow
```js
function userRow(t, text, images = [], files = []) // replaces the two user-row call sites (306, 443)
```
It renders `div.body` (the text, if any), then `div.thumbs` of `thumbEl` for each image (pushed into `t.imgs`), then `div.files` holding a `span.att` per file (`basename`, `title=path`, click opens it with `open_external`).

In `onEvent`:
- `case 'user'` (line 305): `userRow(t, ev.text, (ev.images||[]).map(...))`. Keep the title logic.
- `case 'tool_result'` (line 321): if `ev.images?.length`, append a `div.thumbs` under the tool's `head` (between head and out, inside `x.r`). It is visible even when the tool row is folded, so screenshots show up. Also add a `img` chip in the work bubble: `updWork` shows `🖼`-free text `img ×N` through the existing chips array; count `.row.tool .thumb` there.
- `case 'tool'`: if the tool name is `Read`, `ev.input.file_path` matches `IMG_EXT` and the path exists, nothing extra is needed: the tool_result `images` already gives the cached copy. Do not render twice.

### Image viewer
```js
function viewImage(t, list, index) // list: [{path,mime,name}], usually t.imgs, or the atts list
```
- DOM: `overlay(h('div',{class:'viewer', tabindex:'-1'}, stage(img), bar), true)`. The bar shows `name · W×H · zoom% · i/N`, plus the buttons `Fit`, `100%`, `Open` (calls `invoke('open_external',{target:path})`), `Copy path` and `×`.
- Loading: `imageBlob(path)`, then `URL.createObjectURL`. Revoke the previous URL when moving to another image and when the viewer closes (wrap `closeOverlay` or keep `viewer.cleanup`). Keep at most the current full image plus a prefetch of the next one.
- State: `{scale, fit:true, x, y}`. Apply it as `transform: translate(x,y) scale(scale)` on an absolutely positioned img with `transform-origin:0 0`.
- Fit scale is `min(1, stageW/w, stageH/h)`.
- Wheel (no modifier needed): zoom about the cursor, factor `1.15^(-deltaY/100)`, clamped 0.05 to 32. Wheel turns `fit` off.
- Drag pans: pointerdown/move/up with `setPointerCapture`. Double-click toggles between fit and 100%.
- Keys, handled on the viewer's own `onkeydown` with `stopPropagation`:
  - `Esc` closes; `←`/`→` or `PageUp`/`PageDown` go to the previous/next image, wrapping round.
  - `0` / `f` is fit, `1` is 100%, `+` / `-` zoom.
  - `o` opens in the system viewer; `c` copies the path.
- Global handler change, line 848: the Esc branch must also close the viewer. Either use `$('#overlay .dialog, #overlay .viewer')`, or rely on the viewer's own listener and leave 848 alone. Recommendation: give the viewer element its own keydown and focus it after overlay(). The global handler returns early whenever the overlay is open, so there is no conflict.
- Clicking the dim backdrop outside the image closes the viewer, via the `#overlay` mousedown handler that already exists.
- A read error, such as a deleted file, shows text in the stage: "cannot open: …".

### Freeing memory
- `closeTab(id)` (line 104): call `releaseTab(t)` before `tabs.delete(id)`.
- `restart(t)` (line 717) and any log-clearing path: if the log is rebuilt, call `releaseTab` first.

## CSS (app/ui/app.css)
- `.composer .atts { display:flex; flex-wrap:wrap; gap:4px; margin-bottom:4px; }`
- `.att`:
  - `display:inline-flex; align-items:center; gap:4px; height:calc(var(--fs)*2.2); padding:0 2px 0 4px; border:1px solid var(--outline); border-radius:var(--radius); background:var(--field); color:var(--field_fg); font-size:.9em; max-width:240px;`
  - `.att .n { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }`
  - `.att .ext { font-family:var(--mono); color:var(--faint); text-transform:uppercase; font-size:.8em; }`
  - `.att img { height:calc(var(--fs)*1.8); width:auto; max-width:48px; object-fit:cover; border-radius:calc(var(--radius)/2); cursor:zoom-in; }`
  - `.att .x { …same look as .tab .x… }`
- `.thumbs { display:flex; flex-wrap:wrap; gap:6px; margin:3px 0; }`
- `.thumb { padding:0; border:1px solid var(--outline); background:var(--panel); border-radius:var(--radius); height:96px; min-width:48px; cursor:zoom-in; overflow:hidden; }`
  - `.thumb img { height:100%; width:auto; max-width:200px; object-fit:contain; display:block; }`
  - `.thumb:hover, .thumb:focus { border-color:var(--accent); }`
  - `.row.tool .thumbs .thumb { height:72px; }`
- `.row.user .files { display:flex; gap:4px; flex-wrap:wrap; }`
- `.pane.dropping { outline:2px dashed var(--accent); outline-offset:-4px; }`
- `.pane.dropping::after { content:attr(data-drop); position:absolute; inset:auto 0 50% 0; text-align:center; color:var(--accent); pointer-events:none; }`
  - `.pane` needs `position:relative`; check that it already has it.
- `.viewer { position:absolute; inset:24px; display:flex; flex-direction:column; background:var(--bg); border:1px solid var(--grid); border-radius:var(--radius); }`
  - `.viewer .stage { flex:1; position:relative; overflow:hidden; cursor:grab; background:repeating-conic-gradient(var(--panel) 0 25%, var(--bg) 0 50%) 0 0/16px 16px; }`
  - `.viewer .stage.panning { cursor:grabbing; }`
  - `.viewer .stage img { position:absolute; left:0; top:0; transform-origin:0 0; image-rendering:auto; user-select:none; -webkit-user-drag:none; }`
  - `.viewer .vbar { display:flex; gap:6px; align-items:center; padding:3px 8px; background:var(--bar); border-top:1px solid var(--grid); font-size:.92em; color:var(--dim); }`
  - `.viewer .vbar .grow { flex:1; }`
- Everything uses the theme variables, so all themes work with no extra rules.

## index.html
No change. The viewer is built with `h()` inside `#overlay`.

## README
- Add these rows to the Shortcuts table:
  - `Ctrl+Shift+A` attach
  - paste an image or drop files into a pane: attach
  - in the viewer: `←` / `→`, wheel, `0`, `1`, `o`, `Esc`
- Add one bullet under "What's in it" about attachments and the viewer.

## Edge cases
- Dropping a folder: the chip shows "dir". Claude gets `@dir/`; Codex and ACP get the path as text or a resource_link.
- Dropping onto the sidebar or menubar: attach to the focus pane's active tab.
- Dropping while the settings dialog or palette is open: ignore it (`!$('#overlay').hidden` and not the viewer).
- Duplicate paths: dedupe them.
- More than 20 attachments: refuse the extras with a note.
- Dropping onto a tab that has not started yet (no sid): this is fine, because attachments only travel at send time.
- Pasted images live in the cache folder, not the project, so Claude's `@`-mention of a non-image fallback can fall outside its allowed dirs. Images go as base64 blocks anyway, so this only affects images over 3.75 MB: Claude needs permission to Read `~/.cache/...`. Alternatively write oversized pastes into the cwd's temp folder. Recommendation: for oversized pastes, have JS downscale to at most 2000 px JPEG before `save_image`.
- HEIC and TIFF: no mime, so they are treated as files (path text).
- SVG to Claude: not a supported image type, so send it as `@path`.
- Animated GIF thumbnails show the first frame; the viewer shows it animated.
- Viewer navigation list: `t.imgs` in log order. For a list built from the composer chips, use only the chips.
- When a replayed session is opened twice, `extract_images` writes nothing new, because files are named by hash.
- A replayed message that is a `tool_result` carrying images but whose tool row is missing (`t.tools` has no id): skip it.
- `open_external` with a path containing ':' needs the main.rs fix above.
- `read_image` must not follow a symlink to a non-image. Checking the extension of the canonicalized path is enough.
- Large binary IPC: 40 MB cap. `Response` is zero-copy into an ArrayBuffer; drop the references after the Blob is made.

# Files
/home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/mod.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/claude.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/codex.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/acp.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/history.rs
/home/mgil/Develop/feather-code/app/src-tauri/tauri.conf.json
/home/mgil/Develop/feather-code/app/src-tauri/Cargo.toml
/home/mgil/Develop/feather-code/app/ui/app.js
/home/mgil/Develop/feather-code/app/ui/app.css
/home/mgil/Develop/feather-code/README.md

# Risks
- Codex `--image` has not been checked against a real codex install, and its position next to `exec … resume <id>` is a guess. Use the single `--image=a,b` form to avoid the `num_args=1..` greediness, test with `--probe codex`, and if it fails send the paths as text.
- File chooser: tauri-plugin-dialog is not in the local cargo registry, so it needs network and adds rfd. The zero-dependency fallback (zenity/kdialog, then `<input type=file>`) is uneven across desktops.
- Drop position: on Linux, wry reports GTK logical coordinates even though Tauri labels them PhysicalPosition. Other platforms need a divide by `devicePixelRatio`; this was confirmed from the wry 0.58.2 source for Linux only.
- WebKitGTK paste: whether `clipboardData.files` carries image data depends on the compositor and clipboard source, and Wayland apps vary. A Rust clipboard fallback would need a new crate (arboard), which is out of scope.
- Claude image blocks must be at most 5 MB base64 and of type png, jpeg, gif or webp. Larger images fall back to `@path`, and when the image sits in the cache dir the agent may need a permission to Read it.
- `extract_images` writes cache files for every replayed or live image. Cleanup is age-based only (14 days); there is no size cap.
- Coordination with the sibling task (tab and sidebar dragging): OS file drops never reach the DOM because Tauri's handler returns true, and dragging inside the page still works on Linux. The DOM `dragover`/`drop` fallback must only act when `dataTransfer.types` includes `'Files'`, or it will break HTML5 tab dragging.
- Both tasks touch the same functions (`buildView`, `send`, `onEvent` user/tool_result, `closeTab`, the global keydown at about line 848, and `COMMANDS`), so merge conflicts are likely if both are implemented in parallel.
- The `.chip` class is already used inside `.bubble`. Attachment chips must use `.att`.