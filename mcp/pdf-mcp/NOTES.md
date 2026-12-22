# pdf-mcp

A native Rust port of `@modelcontextprotocol/server-pdf` 2.2.0 (MIT). It covers the
stdio server, `npx @modelcontextprotocol/server-pdf --stdio [paths/urls...]`. To the
client it looks the same: server name "PDF Server" 2.0.0, the same capabilities, the
same 9 tools (names, titles, descriptions, schemas and `_meta` come from the captured
`assets/tools_list.json`), and the same `ui://pdf-viewer/mcp-app.html` resource,
served byte-for-byte from `assets/mcp-app.html`.

Build: `cargo build --release`. Binary: `target/release/pdf-mcp` (5.2 MB, of which
4.3 MB is the embedded viewer HTML).

## What is ported

- JSON-RPC over stdio. This includes protocol-version negotiation, the error codes and
  messages of the SDK (including zod-style validation text for `initialize`,
  `resources/read` and `tools/call`), cancellation (`notifications/cancelled`), string
  ids, ignoring lines that are JSON but not requests, and the SDK's 60 s timeout on server-to-client requests.
- CLI: `--stdio`, `--debug`, `--split-app-tools`, `--writeable-uploads-root`,
  `--enable-interact` / `--use-client-roots` (both implied by stdio), and positional
  files, directories and URLs (arXiv URLs are normalised). The stderr log lines are
  the same.
- Client roots: they are fetched on `initialized` and on `roots/list_changed`, and they
  replace the CLI directories, as in the original.
- URL validation, including the `PDF_SERVER_ALLOW_LOOPBACK_HTTP` env var.
- `list_pdfs`: the same directory walk (sorted by byte order, depth 8, at most 500 files,
  skipping dot files, `node_modules` and symlinks).
- `read_pdf_bytes`: 512 KiB chunks. Local files are read with `pread`. Remote files use
  an HTTP Range request with a full-GET fallback and the same remote cache (10 s
  inactivity, 60 s lifetime, 50 MB per PDF, 256 MB total).
- `display_pdf`:
  - viewUUID, `writable` and the `_debug` metadata.
  - File watching uses inotify with a 150 ms debounce and mtime check, and re-watches
    after rename or atomic replace. It enqueues `file_changed`.
  - Form elicitation (`elicitation/create`, form mode).
  - Server-side form-field probing. This is a Rust re-implementation of the parts of
    pdf.js 5.4.530 that `getFieldObjects()` and `page.getAnnotations()` use. It covers
    xref tables and streams, object streams, the Standard security handler
    (RC4/AES-128/AES-256), and pdf.js's recovery and indexing behaviour.
- `interact`:
  - The command queue and batch semantics, with the exact result and error texts.
  - Annotation validation, including the zod messages and the discriminator error.
  - Image annotation resolution: PNG/JPEG size detection, `imageUrl` from a local file
    or https.
  - `fill_form` checks against the known field names.
  - `get_text` / `get_screenshot` / `get_viewer_state` / `save_as` round trips through
    `poll_pdf_commands` and `submit_*`. These use the 8 s viewer grace period, the
    30 s long poll, the 200 ms batch wait and the 45 s timeouts.
  - The 30 s sweep of views inactive for 60 s.
- `save_pdf`, `--split-app-tools`: the original only injects
  `PDF_APP_CONFIG = { splitAppTools: true }` into the HTML. Its README describes extra
  tools, but the code registers none, and this port does the same.

Design: std threads (one per tool call, a timer thread, an inotify thread), one global
mutex and condvar, and serde_json with a JS-compatible serializer (JS number
formatting, integer-like keys ordered first). The HTML is never copied to the heap. It
is streamed out of the binary's read-only mapping with JSON escaping.

## Deliberate security differences

Where parity and safety conflict, safety wins.

- **Parse errors are answered.** A line that is not JSON gets `-32700` with `id: null`;
  the SDK drops it.
- **Paths are checked with symlinks resolved** (`paths.rs`). A read or write is allowed
  only if the real file is under a real allowed root (or is a file that was listed
  itself), and that real path is what gets opened. Node compares lexical paths, so a
  link inside a root can point anywhere. A root that is itself reached through a link
  still works. Image `imageUrl` values go through the same check, and anything that is
  not a local path is fetched, never opened as a file (`HTTPS:/...` used to be).
- **Writes are atomic**: a new temp file in the same directory, then rename. The mode
  is kept and a read-only file is still refused. Unlike an in-place write, hard links
  are split, the owner becomes the server's user, and the directory must be writable.
- **Remote fetches** (`net.rs`): HTTPS only, at every redirect (up to 20, followed by
  this binary). Every hop's addresses must be public, and curl is pinned to them with
  `--resolve`. `PDF_SERVER_ALLOW_LOOPBACK_HTTP` allows `http://` to loopback, and
  redirects between loopback URLs, but not a redirect from elsewhere to loopback.
  15 s connect and 120 s total timeout; bodies stop at 50 MB. URLs with credentials,
  non-ASCII host names (use punycode) and short or numeric IPv4 spellings are refused.
  `~/.curlrc` is ignored. **With a proxy** the proxy resolves names, so the address
  check is only as good as what resolves locally.
- **Hostile files**: decoded streams are limited to 64 MB each and 256 MB per document,
  the recovery scan to 256 MB files, object loading to 32 levels, and the form probe to
  20,000 annotations and 200,000 options. Past a limit the object, or the whole form
  listing, is skipped.

## Deviations / not ported

- **HTTP transport is not ported.** Without `--stdio`, the original starts a Streamable
  HTTP server on `PORT` (3001). This binary prints a message and exits with status 2.
- **Remote fetching shells out to `curl`** (stricter than Node, see above). I chose this over ureq+rustls to keep the
  binary small and avoid a TLS stack. It is called as
  `curl -q -sS --http1.1 --compressed -A node`, once per redirect hop. So
  differences from Node's `fetch`:
  - `curl` must be on `PATH`.
  - curl honours `http(s)_proxy` env vars, which Node's fetch ignores.
  - Network failures report Node's generic `fetch failed`; refusals say
    `URL blocked: ...`.
  - The reason phrase in `Failed to fetch PDF: <status> <text>` comes from the HTTP/1.1
    status line.
- **The form probe is a re-implementation, not pdf.js itself.** Known gaps:
  - Only these stream filters are decoded: Flate (with PNG/TIFF predictors), ASCIIHex
    and ASCII85. A form whose object or xref streams use LZW or RunLength yields no
    fields here.
  - Copying pdf.js's behaviour on corrupted files is a best effort; see the numbers
    below.
  - XFA content is never interpreted. Neither does the original, apart from
    `xfaDatasets` values, which are not used for anything the server reports.
  - Field order follows document order. pdf.js's order comes from promise resolution,
    and the two matched on every test file.
- **stderr detail**: `Failed to list roots` does not include the zod issue JSON, and
  `Form elicitation failed` has no JS stack trace. The `[interact] ... failed after Nms`
  timings naturally differ.
- **After stdin EOF**, output is dropped, like the SDK's closed transport. Pending
  long-polls still keep the process alive until they time out, as Node's timers do.

## Verification

`cargo test` covers the parser limits (including 4,000 mutated files), path
confinement, fetch checks and a stdio open/read/save run. The numbers below come from
the original side-by-side comparison with Node, made before the security changes; it
has not been repeated.

The harness is in the scratchpad (`harness/diff.py`, `probe_cmp.py`, `jfuzz.py`,
`remote.py`, `rss.py`). It runs the Node server and this binary side by side with the
same requests and diffs the JSON, after normalising UUIDs, `ht_*` ids and mtimes.

- Scenario suite, **187/187 checks identical**:
  - initialize, including bad params and version negotiation;
  - tools/list (raw bytes identical);
  - resources/list and resources/read (sha256 of the text and of the whole raw response
    line identical, also with `--split-app-tools`);
  - unknown methods, ping and garbage lines;
  - list_pdfs (CLI dirs, roots, a root that is a file, a failing roots/list);
  - display_pdf on 13 local PDFs plus 10 bad URLs and argument errors;
  - read_pdf_bytes on a 784 KB file, reassembled with a matching sha256, plus 11 edge
    cases;
  - 36 interact validation cases, followed by a poll;
  - viewer round trips via simulated poll/submit: get_text, get_screenshot,
    get_viewer_state, save_as (new file, existing file, overwrite with error), and a
    batch;
  - save_pdf (writable, non-writable, uploads root);
  - file_changed after a write, an atomic rename-over, and a write after the rename;
  - elicitation accept / decline / cancel / invalid action;
  - `--debug`.
- Form probe on 52 structural variants, **52/52 identical**. The variants are object
  streams on/off, RC4 and AES encryption, user-password, ghostscript-rewritten,
  wrong startxref, shifted offsets and truncation. They were generated from cups test
  forms, pdf-lib generated forms and IRS fw9/f1040, the largest with 207 fields.
- 150 randomly corrupted PDFs (byte flips, deletions, insertions, digit and delimiter
  mutations): **142/150 identical**. No crashes.
- 535 random tool calls with garbage argument values: **535/535 identical**.
- Remote (live network): display_pdf and read_pdf_bytes on arXiv (abs→pdf
  normalisation), a 404, an unresolvable host and IRS fw9 (23 fields, probed over
  ranged reads): **12/12 identical**. Full chunked reassembly of fw9 matched.

Not tested: AES-256 (R5/R6) decryption, the real viewer iframe in a real client (the viewer side was simulated), a
real client's elicitation UI, `imageUrl` over https, and Node's HTTP mode (not ported).

## Memory (RSS, `/proc/PID/status`)

Both servers were run with the same sequence: initialize, tools/list, resources/read,
list_pdfs, 6 display_pdf calls (including the 207-field f1040), a full 784 KB
read_pdf_bytes, and interact plus poll on 5 views.

|                  | node 2.2.0 | pdf-mcp |
|------------------|-----------:|--------:|
| idle after init  | 189 MB     | 2.8 MB  |
| after sequence   | 301 MB     | 10.8 MB |

For pdf-mcp, the 10.8 MB is 3.9 MB anonymous memory plus 6.9 MB of pages mapped from
the binary itself, mostly the HTML touched by resources/read; the kernel can reclaim
those. It runs 3 threads, against Node's 23. Probing f1040 took 10 ms, against 80 ms for
Node.
