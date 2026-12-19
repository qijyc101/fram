# fram

**fram** is a cross-platform (macOS + Windows) terminal multiplexer written in Rust: a single
binary that starts a background server (owning PTYs, shells, terminal emulators and state) and
attaches to it with a ratatui TUI client. It is designed for working with several project folders
at once — each folder becomes a workspace with tabs and split/floating terminal panes — with
mouse-first controls, keyboard basics, English/Russian UI, and fully unified file paths on every
OS.

> Status: **M1** (split tree, tabs, workspaces sidebar, mouse/prefix routing and context menus).
> See [Status](#status) below for what is and is not implemented yet.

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

Inside the TUI (M1). Keys without a focused pane are dropped; prefix commands still work.

| Keys | Action |
| --- | --- |
| *(anything else)* | sent to the shell in the focused pane (no keys are intercepted except the prefix) |
| `Ctrl+b` | prefix key; press `Esc` after it to cancel |
| `Ctrl+b` `c` | new tab |
| `Ctrl+b` `w` | new workspace dialog (path + optional name) |
| `Ctrl+b` `%` | split focused pane to the right |
| `Ctrl+b` `"` | split focused pane downward |
| `Ctrl+b` `x` | close focused pane |
| `Ctrl+b` `←` `→` `↑` `↓` | focus the pane in that direction |
| `Ctrl+b` `[` / `]` | previous / next tab (wraps around) |
| `Ctrl+b` `1`..`9` | select a tab of the active workspace by index |
| `Ctrl+b` `d` | detach (the server and the shells keep running) |
| `Ctrl+b` `Ctrl+b` | send a literal `Ctrl+b` to the shell |
| `F2` / `Ctrl+,` | reserved for the settings screen (M2; consumed and ignored in M1) |

Mouse:

| Action | Effect |
| --- | --- |
| left click pane border or content | focus that pane; clicking content of an unfocused pane focuses it instead of reaching the shell |
| left click tab / workspace in the sidebar | select it and clear pane focus |
| left click empty workspace, tab bar or sidebar | clear pane focus |
| left drag split divider | resize the two panes (per-mille ratio, clamped by the minimum pane size) |
| left drag a tab | reorder tabs of the active workspace |
| middle click tab | close that tab |
| left click `+` on the tab bar | open the "new tab" menu |
| right click pane border, tab, sidebar workspace/empty area, empty workspace | open the context menu for that region; menus are placed so they never cover pane content |
| right click pane content or split divider | no application menu |
| click a toast | dismiss it |
| mouse wheel inside pane content | scroll the primary screen's scrollback by 3 lines per notch (alternate screen is forwarded only in M4) |

Workspace, tab and pane rename dialogs are opened from the context menus (and the workspace "New…"
dialog from `Ctrl+b` `w`); fields support typing, paste, cursor movement, `Tab` between fields,
`Enter` to submit and `Esc` to cancel.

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

Implemented through **M1**:

* Cargo project (library + binary), clap CLI (`attach` default, `ls`, `kill`, hidden `__server`).
* Background server (`setsid` on macOS; `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
  CREATE_NO_WINDOW` on Windows) with a single-instance lock, local socket, and graceful shutdown
  on `fram kill`, `Command::Quit`, SIGINT/SIGTERM/SIGHUP (Ctrl+C on Windows) and `on_close = "quit"`.
* NDJSON protocol (`protocol` module) with a versioned `Hello`/`Welcome` handshake, snapshot +
  incremental pane deltas, `SessionView` updates carrying the computed layout, toasts and status
  queries.
* **M0 foundation**: PTY + `alacritty_terminal` 0.26 emulation rendered with ratatui 0.30 /
  crossterm 0.29 (alternate screen, raw mode, bracketed paste, focus events, mouse capture),
  full keyboard/paste I/O, cursor and mode rendering, xterm key encoding, wide-character and
  scrollback display-offset handling, synchronized-update buffering, client resize forwarding to
  the emulated grid and PTY (SIGWINCH on Unix, ConPTY resize on Windows), detach/reattach with
  the shell and screen state preserved, `tracing` logs to `logs/fram-server.log` and
  `logs/fram-client.log`, `config.toml` read at server start (warnings logged; nothing written).
* **M1 layout**: pure layout engine shared by server and client (`layout` module):
  workspace sidebar (hides below 40 columns, shows name + optional path from `show_paths`,
  windowed around the active workspace), tab bar (title or active-pane title, active highlight,
  close glyph, `+` button), split tree of tiled panes with one application-owned cell of frame
  around each terminal content area, per-mille split ratios clamped by `min_pane_width` /
  `min_pane_height`, draggable divider bands, tab item windows and hit-testing.
* **M1 server**: workspaces (add with validated directory, remove, rename, select), tabs (new,
  close, select, rename), panes (split horizontally/vertically, close, rename, focus by
  direction or id); closing the last tab or last pane creates a fresh replacement; removing the
  last workspace creates a default workspace in the home directory; every visible pane's PTY is
  resized to its content rectangle; mouse focus-first clicks, clearing focus on empty chrome
  clicks, divider drag resizing, tab reorder drag, middle-click tab close, primary-screen wheel
  scrollback.
* **M1 client**: renders sidebar, tabs, pane frames (active pane accent border from
  `active_border`, inactive from `inactive_border`), pane titles (custom → OSC title → default;
  `(exited)` suffix after shell exit) and pane content; routes input per region (frame/chrome to
  the app, content to the terminal; application mouse reporting arrives in M4); prefix state
  machine with the bindings above; client-side context menus (pane border, tab, `+`, tab-bar
  empty area, sidebar item, sidebar empty area, empty workspace) placed to avoid pane content;
  modal dialogs for new workspace and workspace/tab/pane rename with validation and mouse button
  support; leveled toasts (info/warn 4 s, error 8 s) clickable to dismiss.
* All UI strings go through the `i18n` module with complete, key-identical English and Russian
  tables (runtime language selection is wired in M2; server/client use the configured language).

Not implemented yet (later milestones):

* **M2** — `state.json` persistence and restore, the settings screen (`F2` / `Ctrl+,`), writing
  `config.toml` while preserving comments, live English/Russian switching from the UI.
* **M3** — floating panes: creation from the pane menu, `+` menu and empty workspace menu; drag,
  resize, z-order, tile-back button and persisted geometry. The model operations and wire/hit
  types already exist, while the floating commands currently answer with a localized "not
  supported yet" warning toast.
* **M4** — forwarding mouse events to applications that enabled mouse reporting (with the Alt
  override), selection/copy-paste, alternate-screen wheel handling and polish.
* No status bar, themes, plugins, network or additional languages beyond English/Russian.

## Platform notes

* **macOS**: the first workspace is the directory the server was started in; default shell is
  `$SHELL` or `/bin/zsh`. The socket is `~/.config/fram/fram.sock` (mode `0600`); a stale socket left by a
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

Tests include unit tests for model operations and state serialization, the layout engine and
hit-testing, menu placement and dialogs, prefix/input routing, config, protocol framing,
terminal extraction and client state, plus end-to-end smoke tests (`tests/server_smoke.rs`,
Unix only) that drive the real binary through a real PTY and socket: M0 attach, paste/typing,
resize, detach/reattach, status, kill; M1 layout geometry, splits/focus/paste targeting, divider
drag, tabs, workspaces, dialogs' server commands, mouse focus/selection, status and error toasts.
