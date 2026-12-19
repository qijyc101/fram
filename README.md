# fram

**fram** is a cross-platform (macOS + Windows) terminal multiplexer written in Rust: a single
binary that starts a background server (owning PTYs, shells, terminal emulators and state) and
attaches to it with a ratatui TUI client. It is designed for working with several project folders
at once — each folder becomes a workspace with tabs and split/floating terminal panes — with
mouse-first controls, keyboard basics, English/Russian UI, and fully unified file paths on every
OS.

> Status: **M0** (foundation). See [Status](#status) below for what is and is not implemented yet.

## Build

```sh
cargo build --release
```

Requirements: Rust 1.88+ (edition 2024). The build produces one binary, `target/release/fram`
(`fram.exe` on Windows).

## Run

```sh
cargo run                 # build (debug) and attach; starts the server on first use
./target/release/fram     # attach (starts a detached server if none is running)
```

Inside the TUI (M0):

| Keys | Action |
| --- | --- |
| *(anything)* | sent to the shell in the focused pane |
| `Ctrl+b` | prefix key |
| `Ctrl+b` `d` | detach (the server and the shell keep running) |
| `Ctrl+b` `Ctrl+b` | send a literal `Ctrl+b` to the shell |

## CLI

```sh
fram                 # attach to the running server, starting one if needed (default command)
fram attach          # same as above
fram ls              # show server status: pid, version, uptime, attached client, workspaces, panes
fram kill            # stop the server and its shells
fram --version       # print the version
```

## Files

All user files live under the same relative layout on macOS and Windows:
`~/.config/fram/` (`%USERPROFILE%\.config\fram\` on Windows). No `~/Library/Application Support`,
no `%APPDATA%`.

| Path | Purpose |
| --- | --- |
| `~/.config/fram/config.toml` | configuration (optional; read at server start in M0, written by the settings UI in M2) |
| `~/.config/fram/state.json` | persisted layout state (written from M2 on) |
| `~/.config/fram/logs/fram-server.log` | server log |
| `~/.config/fram/logs/fram-client.log` | client log |
| `~/.config/fram/fram.sock` | Unix socket (macOS), permissions `0600` |
| `\\.\pipe\fram-<user>` | named pipe (Windows) |

Environment variables:

* `FRAM_CONFIG_DIR` — overrides the config directory (used by tests and portable setups);
* `FRAM_LOG` — tracing filter for both logs (for example `FRAM_LOG=debug`), default `info`.

The config directory is created with mode `0700` on Unix. One server runs per user: a second
server exits quietly, a second attached client is rejected with `Fatal(AlreadyAttached)`.

## Status

Implemented in **M0**:

* Cargo project (library + binary), clap CLI (`attach` default, `ls`, `kill`, hidden `__server`).
* Background server (`setsid` on macOS; `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
  CREATE_NO_WINDOW` on Windows) with a single-instance lock, local socket, and graceful shutdown
  on `fram kill`, `Command::Quit`, SIGINT/SIGTERM/SIGHUP (Ctrl+C on Windows) and `on_close = "quit"`.
* NDJSON protocol (`protocol` module) with a versioned `Hello`/`Welcome` handshake, snapshot +
  incremental pane deltas, toasts and status queries.
* One workspace, one tab, one pane: a shell in a PTY emulated with `alacritty_terminal` 0.26 and
  rendered with ratatui 0.30 / crossterm 0.29 (alternate screen, raw mode, bracketed paste,
  focus events, mouse capture enabled for later milestones).
* Full keyboard/paste I/O into the pane, cursor and mode rendering, xterm key encoding,
  wide-character and scrollback display-offset handling, synchronized-update buffering.
* Resize of the client terminal resizes the emulated grid and the PTY (SIGWINCH on Unix, ConPTY
  resize on Windows).
* Detach/reattach: the server and shell survive client exit; a new client receives the current
  screen state.
* `tracing` logs to `logs/fram-server.log` and `logs/fram-client.log`.
* `config.toml` is read (all ten keys parsed, sanitized, warnings logged); nothing is written yet.

Not implemented yet (later milestones):

* **M1** — split tree with frames, focus/highlight, mouse resize, tabs, workspaces sidebar, input
  routing, context menus, prefix commands other than detach.
* **M2** — `state.json` persistence and restore, settings screen, comment-preserving
  `config.toml` writes, live en/ru switching in the UI.
* **M3** — floating panes.
* **M4** — application mouse reporting with Alt override, scrolling/copy-paste, CLI/`StatusInfo`
  polish.
* Mouse input is currently ignored by the client; there is no sidebar, tab bar, status bar or
  settings screen yet.

## Platform notes

* **macOS**: workspace = the directory the server was started in; default shell is `$SHELL` or
  `/bin/zsh`. The socket is `~/.config/fram/fram.sock` (mode `0600`); a stale socket left by a
  crashed server is detected and removed automatically.
* **Windows**: local socket is the named pipe `\\.\pipe\fram-<user>`; the single-instance lock is
  the mutex `Local\fram-server-<user>`; PTYs use ConPTY via `portable-pty`. Default shell is
  `pwsh.exe` if found in `PATH`, otherwise `powershell.exe`, otherwise `cmd.exe` (with `-NoLogo`
  for PowerShell). Full ANSI/mouse support requires Windows Terminal or a modern console with
  virtual terminal processing; legacy `conhost` may degrade.
* **Linux** is not a supported target.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Tests include unit tests for chords/key encoding, config, protocol framing, model serialization,
terminal extraction and client state, plus an end-to-end smoke test (`tests/server_smoke.rs`,
Unix only) that drives the real binary through a real PTY and socket: attach, paste/typing,
resize, detach/reattach, status, kill.
