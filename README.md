# fram

**fram** is a cross-platform (macOS + Windows) terminal multiplexer written in Rust: a single
binary that starts a background server (owning PTYs, shells, terminal emulators and state) and
attaches to it with a ratatui TUI client. It is designed for working with several project folders
at once — each folder becomes a workspace with tabs and split/floating terminal panes — with
mouse-first controls, keyboard basics, English/Russian UI, and fully unified file paths on every
OS.

> Status: **M3** (floating panes: all three creation paths, make-floating / tile-back with the
> shell and its content preserved, drag, resize, z-order on click, title-bar buttons, context
> menus and persisted geometry/z-order). See [Status](#status) below for what is and is not
> implemented yet.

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

Inside the TUI (M3). Keys without a focused pane are dropped; prefix commands still work.

| Keys | Action |
| --- | --- |
| *(anything else)* | sent to the shell in the focused pane (no keys are intercepted except the prefix and the settings keys) |
| `Ctrl+b` | prefix key; press `Esc` after it to cancel |
| `Ctrl+b` `c` | new tab |
| `Ctrl+b` `w` | new workspace dialog (path + optional name) |
| `Ctrl+b` `%` | split focused pane to the right |
| `Ctrl+b` `"` | split focused pane downward |
| `Ctrl+b` `f` | make the focused tiled pane floating; tile the focused floating pane back; create a new floating pane when no pane is focused |
| `Ctrl+b` `x` | close focused pane |
| `Ctrl+b` `←` `→` `↑` `↓` | focus the pane in that direction |
| `Ctrl+b` `[` / `]` | previous / next tab (wraps around) |
| `Ctrl+b` `1`..`9` | select a tab of the active workspace by index |
| `Ctrl+b` `d` | detach (the server and shells keep running when `on_close = "detach"`) |
| `Ctrl+b` `Ctrl+b` | send a literal `Ctrl+b` to the shell |
| `F2` / `Ctrl+,` | open the settings screen |

Settings screen keys: `↑`/`↓` or `Tab`/`Shift+Tab` move between fields (wrapping around),
`←`/`→` switch toggle fields or move the text cursor, `Space` switches toggles (and inserts a
space in text fields), and text fields support typing, paste, `Backspace`/`Delete`, `Home`/`End`
and `Ctrl+U` to clear. `Enter` or **Save** validates the form and sends it to the server; `Esc`
or **Cancel** closes the dialog without changing anything. A validation error stays inside the
dialog on the offending field; a server-side save error shows an error toast and keeps the dialog
open. After a successful save the dialog closes as soon as the server confirms the new
configuration, and the UI language, colors, minimum sizes, sidebar width and prefix key switch
immediately without restarting.

Mouse:

| Action | Effect |
| --- | --- |
| left click pane border or content | focus that pane; clicking content of an unfocused pane focuses it instead of reaching the shell |
| left click floating pane header, border, content or button | focus it and raise it to the top of the floating z-order |
| left drag floating title bar | move the pane inside the workspace (clamped to its bounds); release inside an edge band (1/8 of the shorter workspace side, at least one cell) to tile it at that edge |
| left drag floating border / corners (bottom, left, right, top corners) | resize the pane, respecting `min_pane_width` / `min_pane_height` and the workspace bounds |
| left click floating `[⇱]` button | tile the pane back into the split tree (beside the last tiled pane, or as the root when the tree is empty) |
| left click floating `[×]` button | close the pane (closing the last pane of a tab replaces the tab) |
| left click tab / workspace in the sidebar | select it and clear pane focus |
| left click empty workspace, tab bar or sidebar | clear pane focus |
| left drag split divider | resize the two panes (per-mille ratio, clamped by the minimum pane size) |
| left drag a tab | reorder tabs of the active workspace |
| middle click tab | close that tab |
| left click `+` on the tab bar | open the menu: new tab, new floating pane |
| right click tiled pane border | pane menu: split right, split down, make floating, rename, close |
| right click floating pane header or border | floating pane menu: tile back, rename, close |
| right click tab, sidebar workspace/empty area, empty workspace | open the context menu for that region; the empty-workspace menu creates a split pane or a floating pane at the click point; menus are placed so they never cover pane content (tiled or floating) |
| right click pane content, floating button or split divider | no application menu |
| click a toast | dismiss it |
| left click a settings row | focus that row; toggle rows also switch their value |
| left click **Save** / **Cancel** in a dialog | submit / cancel the dialog |
| mouse wheel inside pane content | scroll the primary screen's scrollback by 3 lines per notch (alternate screen is forwarded only in M4) |

Floating panes are created in three ways: from a tiled pane's menu (**Make floating**) or the
`Ctrl+b` `f` prefix binding (the pane leaves the split tree and keeps its shell process and
content), from the `+` menu or empty tab-bar menu (**New floating pane**, cascaded), and from the
empty-workspace context menu (**New floating pane**, placed at the click point). New floating
panes use a default size (70% of the workspace along each axis, at least the configured minimum
pane size plus borders) and start a fresh shell. A floating pane with at least 9×2 cells shows its
title and the `[⇱]` / `[×]` buttons on the top border; the rightmost corner cell stays a resize
handle. Clicking anywhere on a floating pane raises it above the other floating panes; click
ordering, position, size and the active pane are persisted.

Workspace, tab and pane rename dialogs are opened from the context menus (and the workspace "New…"
dialog from `Ctrl+b` `w`); fields support typing, paste, cursor movement, `Tab` between fields,
`Enter` to submit and `Esc` to cancel. The settings screen is opened with `F2` or `Ctrl+,`.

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
| `~/.config/fram/config.toml` | configuration (optional; read at server start, written atomically by the settings screen preserving comments) |
| `~/.config/fram/state.json` | persisted layout, panes and active selection (atomic debounced writes; restored at server start) |
| `~/.config/fram/state.json.bak` | previous `state.json` saved aside when it was corrupt, unreadable or had an unsupported schema version |
| `~/.config/fram/logs/fram-server.log` | server log |
| `~/.config/fram/logs/fram-client.log` | client log |
| `~/.config/fram/fram.sock` | Unix socket (macOS), permissions `0600` |
| `\\.\pipe\fram-<user>` | named pipe (Windows) |

Environment variables:

* `FRAM_CONFIG_DIR` — overrides the config directory (used by tests and portable setups);
* `FRAM_LOG` — tracing filter for both logs (for example `FRAM_LOG=debug`), default `info`.

The config directory is created with mode `0700` on Unix. One server runs per user: a second
server exits quietly, a second attached client is rejected with `Fatal(AlreadyAttached)`.

## Configuration

`config.toml` is optional; every key is optional and missing keys fall back to the defaults.
The settings screen (`F2` / `Ctrl+,`) edits all of these keys and writes the file atomically
(`config.toml.tmp` in the same directory, synced, then renamed) while keeping existing comments
(header, inline and trailing), key order and unknown keys. Keys missing from an existing file are
appended with their values; if the file is missing or is not valid TOML it is created/replaced
from the built-in commented template. Invalid values are sanitized to the nearest valid value or
the default (for example out-of-range numbers are clamped, invalid colors and chords reset) and the
adjustments are reported in the session view's configuration warning and the server log.

| Key | Values | Default | Meaning |
| --- | --- | --- | --- |
| `language` | `"en"` or `"ru"` | `"en"` | interface language, applied immediately after saving |
| `default_shell` | program string; `""` = platform default | `""` | shell used for new and restored panes |
| `prefix` | prefix chord such as `"C-b"`, `"C-a"`, `"A-Space"` | `"C-b"` | prefix key (`C-`/`Ctrl-`, `A-`/`Alt-`, `S-`/`Shift-` modifiers followed by a key name or character) |
| `min_pane_width` | integer `4..=200` (cells) | `20` | minimum size of a terminal pane |
| `min_pane_height` | integer `2..=100` (cells) | `5` | minimum size of a terminal pane |
| `sidebar_width` | integer `8..=80` (cells) | `24` | width of the workspaces sidebar (hidden below 40 total columns) |
| `show_paths` | `true` / `false` | `true` | show workspace paths in the sidebar |
| `active_border` | color name or `"#RRGGBB"` | `"cyan"` | border color of the focused pane |
| `inactive_border` | color name or `"#RRGGBB"` | `"darkgray"` | border color of unfocused panes |
| `on_close` | `"detach"` or `"quit"` | `"detach"` | what happens to the server when the last client closes or detaches |

Color names are the 16 classic xterm names (`black`, `red`, `green`, `yellow`, `blue`, `magenta`,
`cyan`, `gray`/`grey`, `darkgray`/`darkgrey`, `lightred`, `lightgreen`, `lightyellow`,
`lightblue`, `lightmagenta`, `lightcyan`, `white`), case-insensitive; hex colors are `#rrggbb`
(no short `#rgb` form).

## Persistence and recovery

The server owns all state and keeps it in `state.json` (schema version `1`): workspaces (id, name,
path), tabs (id, title, split tree with per-mille ratios, pane metadata, active pane), per-pane
metadata (saved `cwd`, optional explicit `argv`, title), floating panes (pane id, workspace-relative
`x`/`y`/`w`/`h` and stacking `z`), active workspace, active tab and active pane. Every mutation
marks the state dirty and triggers an atomic write (serialize to a temp file in the same directory,
sync, rename) after a short debounce (~500 ms). Detaching or shutting down flushes the pending state
immediately, and a clean shutdown writes it before terminating the shells.

Lifecycle guarantees:

* **Client closed or connection lost** — the server and shells keep running with the detach policy
  `on_close = "detach"` (the default); a later attach returns everything as it was. With
  `on_close = "quit"`, the server flushes `state.json`, terminates the panes and exits on detach
  or connection loss. `Command::Quit`, `fram kill`, signals and the settings' `on_close` follow
  the same state-saving path.
* **Server killed / computer restarted** — on the next start (for example after `SIGKILL`) the
  state is loaded and each persisted pane gets a fresh shell in its saved `cwd`. If that directory
  no longer exists the workspace directory is used, then the home directory. A pane with an
  explicit `argv` falls back to the default shell (clearing `argv`) if its program cannot start.
  Restored workspaces, tabs, split trees, floating panes (position, size and z-order), titles,
  active workspace/tab/pane and ids match the saved state; old processes are naturally not alive.
* **Corrupt, unreadable or old state** — invalid JSON, a read error or an unsupported
  `schema_version` never crashes the server: the file is moved aside to `state.json.bak`, a clean
  default single-workspace state is started, a warning is logged and a localized warning toast is
  shown on attach. Repairable invariant violations (duplicate/out-of-range ids, invalid active
  selections, missing pane references, empty split nodes, out-of-range floating geometry or
  z-order, empty workspace list) are repaired in place, logged, reported in a localized warning
  toast, and the repaired state is persisted again — no backup is made for repairable states.
* **Working directory tracking** — fram sniffs OSC 7 (`ESC ] 7 ; file://<host>/<path>` terminated
  by BEL or `ESC \`) from pane output, percent-decodes the path, updates the pane's saved `cwd`
  and marks state dirty; the update is written on the next debounce. Prompts should emit OSC 7
  after each command so recovery uses the shell's current directory:

  zsh (`~/.zshrc`):

  ```zsh
  autoload -Uz add-zsh-hook
  _fram_osc7() { printf '\e]7;file://%s%s\a' "${HOST:-localhost}" "$PWD" }
  add-zsh-hook precmd _fram_osc7
  add-zsh-hook chpwd _fram_osc7
  ```

  bash (`~/.bashrc`):

  ```bash
  _fram_osc7() { printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"; }
  PROMPT_COMMAND="_fram_osc7${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
  ```

  PowerShell (`$PROFILE`, Windows):

  ```powershell
  function Set-FramOsc7 {
      $esc = [char]27; $bel = [char]7
      $path = "/" + ($PWD.Path -replace '\\', '/' -replace ' ', '%20')
      [Console]::Write("$esc]7;file://$env:COMPUTERNAME$path$bel")
  }
  $global:__fram_original_prompt = $function:prompt
  function global:prompt { Set-FramOsc7; & $global:__fram_original_prompt }
  ```

  Without shell integration the pane's saved cwd stays at the directory it was started in (or the
  last OSC 7 value reported by a program running in it).

## Status

Implemented through **M3**:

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
  `logs/fram-client.log`, `config.toml` read at server start (invalid values sanitized; warnings
  logged).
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
* **M2 persistence**: `state.json` atomic debounced writes and flushes on detach/shutdown;
  startup restore of workspaces, tabs, split trees, pane metadata, active selections and ids with
  a fresh shell per pane in its saved cwd; OSC 7 cwd tracking; recovery from corrupt/old state via
  `state.json.bak` + warning toast, in-place repair of invariant violations, and missing-cwd /
  failing-argv fallbacks; `on_close` detach/quit behavior for explicit detach and connection loss.
* **M2 settings and localization**: modal settings screen (`F2` / `Ctrl+,`) editing language,
  default shell, prefix, minimum pane width/height, sidebar width, show-paths, active/inactive
  border colors and on-close behavior, with adjacent localized validation errors, mouse and
  keyboard operation; saving writes `config.toml` atomically preserving comments, key order and
  unknown keys (built-in template fallback for missing/invalid files), sanitizes invalid values,
  applies the new configuration immediately (language, theme, prefix, layout) and shows a
  localized confirmation toast; all UI strings go through the `i18n` module with complete,
  key-identical English and Russian tables and live language switching without restart.
* **M3 floating panes**: per-tab floating panes rendered above the tiled grid in ascending z-order
  with an application-owned 1-cell frame, title (custom → OSC → default, `(exited)` suffix),
  active/inactive border colors, `[⇱]` tile-back and `[×]` close buttons and full terminal
  content/cursor; geometry is stored workspace-relative and clamped non-destructively for display
  (minimum pane size, workspace bounds, tiny workspaces). Creation from the tiled pane menu or
  `Ctrl+b` `f` (**Make floating**, preserving the pane's shell process and screen content),
  **New floating pane** in the `+`/tab-bar menus (cascaded) and the empty-workspace menu (at the
  click point, with optional cwd); **Tile back** from the menu, the `[⇱]` button or the `Ctrl+b`
  `f` toggle inserts beside the last tiled leaf (or at a workspace edge when a floating pane is
  dropped on an edge band); closing the last pane of a tab creates a replacement tab. Header drag
  moves the pane, border/corner drag resizes it (minimum outer size and workspace limits), left
  clicks raise it to the top of the z-order and focus it, and right clicks on the header/border open
  the floating pane menu (tile back, rename, close). Geometry, z-order and the active pane are
  persisted in `state.json` and restored after a crash/restart.

Not implemented yet (later milestones):

* **M4** — forwarding mouse events to applications that enabled mouse reporting (with the Alt
  override), selection/copy-paste, alternate-screen wheel handling and polish.
* No status bar, themes, plugins, network or additional languages beyond English/Russian.

## Platform notes

* **macOS**: the first workspace is the server's working directory; default shell is `$SHELL` or
  `/bin/zsh`. The socket is `~/.config/fram/fram.sock` (mode `0600`); a stale socket left by a
  crashed server is detected and removed automatically. Restored shells start in saved pane cwds
  (falling back to the workspace path, then home) with the same shell integration as above.
* **Windows**: local socket is the named pipe `\\.\pipe\fram-<user>`; the single-instance lock is
  the mutex `Local\fram-server-<user>`; PTYs use ConPTY via `portable-pty`. Default shell is
  `pwsh.exe` if found in `PATH`, otherwise `powershell.exe`, otherwise `cmd.exe` (with `-NoLogo`
  for PowerShell). OSC 7 paths `/C:/...` are mapped to `C:\...`. Full ANSI/mouse support requires
  Windows Terminal or a modern console with virtual terminal processing; legacy `conhost` may
  degrade.
* **Linux** is not a supported target.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Tests include unit tests for model operations and state serialization/recovery and repair, atomic
persistence and the debounce scheduler, config loading/sanitizing and comment-preserving saves,
OSC 7 parsing, the layout engine and hit-testing, menu placement and dialogs, settings form
validation and the settings dialog flows, prefix/input routing, protocol framing, terminal
extraction and client state, plus end-to-end smoke tests (`tests/server_smoke.rs`, Unix only)
that drive the real binary through a real PTY and socket: M0 attach, paste/typing, resize,
detach/reattach, status, kill; M1 layout geometry, splits/focus/paste targeting, divider drag,
tabs, workspaces, dialogs' server commands, mouse focus/selection, status and error toasts; M2
state persistence with OSC 7 restore after `SIGKILL`, settings/config saves preserving comments
and applying immediately, `on_close` detach/quit behavior (including abrupt disconnect), and
corrupt/old/repaired state recovery; M3 floating pane creation (make floating / tile back with
the same shell process and content, click-point and cascaded new floating panes with fresh
shells), header drag, edge/corner resize, z-order raises on click, tile-back and close buttons,
header drag to a workspace edge tiling at that edge, closing the only floating pane replacing
the tab, and geometry/z-order/active-pane persistence across a `SIGKILL` restart.
