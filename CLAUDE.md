# feather-code: notes for coding agents

Start with `HANDOFF.md` for the crates, module map and known gaps. `README.md` is the user guide.

## Build and test

```bash
cargo build --release --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check

cargo test --release --manifest-path mcp/mcp-share/Cargo.toml   # needs python3
cargo test --manifest-path mcp/pdf-mcp/Cargo.toml               # needs curl
```

- FLTK is built from source with CMake 3.28 or newer. If CMake is missing, use `--features fltk/fltk-bundled`
  or the container route in `README.md`.
- `mcp/mcp-share` and `mcp/pdf-mcp` are separate crates with their own `Cargo.lock`. Run clippy and fmt with
  `--manifest-path` too. Do not add a root Cargo workspace.

## Rules that the code and tests enforce

- Dialogs use `crate::modal::channel`, never `fltk::app::channel`. A test in `src/modal.rs` fails on
  `app::channel`, because the global queue drops agent events while a dialog is open.
- Write files through `sys::write_atomic`. Write private data (for example the per-session MCP
  configs in `src/mcp.rs`) through `sys::write_atomic_private`, which creates the file 0600 from the first byte.
- Run git only through `git_ops::git_cmd`. Pass paths literally, never as patterns.
- Tests never touch the real home. `config_dir()` in `src/main.rs` points at a temp folder under `cfg(test)`,
  and `sys::trash` moves into a temp folder in test builds. Use temp folders for any new test state.
- Project content (`.feather-code/plugins`, `.feather-code/schemas`, project agents, `.claude/agents`) reaches a
  session only through the trust gate in `src/trust.rs`. Do not read or load it around that gate.

## Conventions

- Memory is the product: no new dependencies or long-lived timers without a clear reason.
- MSRV is Rust 1.91 (`rust-version` in `Cargo.toml`): `File::try_lock` needs 1.89, `str::floor_char_boundary` 1.91.
- User-facing docs go in `README.md`; design history goes in `docs/design/` (Tauri-era files are marked historical).
- Never put personal paths (home folders, usernames) in code, tests, docs or commit messages.
