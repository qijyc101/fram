# AGENTS.md

## Architecture

- Single Rust crate (edition 2024, MSRV 1.88). All logic is in the library (`src/lib.rs`);
  `src/main.rs` only calls `fram::cli::run()`.
- Runtime is a TUI client plus a background server daemon (`fram __server`). The server owns
  layout state, PTYs and terminal emulators; the client talks to it over newline-delimited JSON
  frames (`src/protocol/`) via a Unix socket on macOS or a named pipe on Windows.
- `ServerState` is owned by one actor loop in `src/server/core.rs`; pane threads and client
  connections communicate with it only through the bounded `ServerEvent` channel. Do not add
  shared locks around server state.
- Pure layout/state transformations live in `src/model/` (`ops.rs` repair logic, `persist.rs`
  atomic persistence). OS-specific behavior is behind `cfg(unix)` / `cfg(windows)` adapters,
  mainly in `src/platform/`; Linux is not a supported release target.
- `vendor/alacritty_terminal` is patched via `[patch.crates-io]` in `Cargo.toml` with
  `Term::input_cluster` for grapheme-cluster input widths (a cluster's `unicode-width` clamped
  to at most 2 cells). Windows ConPTY output is parsed through `src/terminal/grapheme.rs`
  (pending grapheme buffer and `Handler` forwarding); stock per-character `Handler::input`
  is kept for other callers and non-Windows targets.
- `vendor/conpty/win-x64` bundles modern Windows Terminal ConPTY (`conpty.dll`,
  `OpenConsole.exe`); `build.rs` copies them flat next to `fram.exe` for Windows x86_64 and
  `tools/package.ps1` includes them plus `vendor/conpty/LICENSE` (as `CONPTY-LICENSE.txt`) in
  the Windows release zip. Keep `Cargo.lock` committed and use `--locked` in verification.

## Checks

Run from the repository root before finishing:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo build --release --locked

# macOS local cross-check (target must be installed)
cargo clippy --target x86_64-pc-windows-msvc --all-targets --locked -- -D warnings
```

- Unit tests are colocated in `#[cfg(test)]` modules; protocol tests are in `tests/protocol.rs`;
  `tests/server_smoke.rs` and `tests/net_security.rs` are Unix-only and spawn the real server,
  PTY and socket using isolated temp config directories.
- Windows runtime behavior is not tested on macOS; keep Windows code compiling under the
  cross-target check. Release builds are made for Windows x86_64 and macOS arm64/x86_64.

## Repository invariants

- `src/lib.rs` and `src/main.rs` deny `clippy::unwrap_used`, `clippy::expect_used` and
  `clippy::panic` outside tests. Handle untrusted config/state/protocol input with `Result`/
  validation or localized warnings, never panics or `unwrap`/`expect`.
- `state.json` has schema version `1` and must stay backward-compatible: add optional persisted
  fields with serde defaults and omit unset/zero values to preserve older files and wire shapes.
  Protocol commands/views are also additive; keep existing JSON field names and legacy decoding
  intact. Hand-edited invalid state is repaired in `src/model/ops.rs` without echoing command
  text in logs/warnings.
- Every UI string lives in both `EN` and `RU` dictionaries in `src/i18n.rs`, sorted by key
  (lookups are binary search) with matching key sets. Never hard-code user-visible TUI text.
- UI colors come from derived `Theme` tokens in `src/theme.rs`, not hard-coded colors; dialogs
  must fit 80×24 and keep layout/render tests updated when fields change.
- `config.toml` saves from the settings screen must preserve comments (via `toml_edit`) and
  sanitize values. State writes are debounced atomic writes with Unix `0700`/`0600` permissions;
  tests must use temp dirs / `FRAM_CONFIG_DIR`, not the real `~/.config/fram`.
- `README.md` is the detailed user-facing behavior and test specification. Update it when
  changing commands, config, protocol, persistence or TUI behavior.
- Release packaging: `bash tools/package-macos.sh <version>` (requires matching `Cargo.toml`
  version and a release build) creates `dist/fram-v<version>-macos-<arch>.tar.gz` plus its
  `.sha256`; Windows uses `tools/package.ps1`. Do not hand-edit generated package manifests
  `bucket/fram.json` and `Formula/fram.rb`; they are refreshed by `tools/update-packages.ps1`
  and the tag-triggered release workflow.
