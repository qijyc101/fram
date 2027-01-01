# fram

**fram** is a cross-platform (Windows + macOS) terminal multiplexer written in Rust. It runs a
background server that owns shells, terminal emulators, layout and persisted state, and connects
to it with a TUI client. Organize work by project folders: each folder is a workspace with tabs,
split panes and floating panes. The interface is designed for mouse-first use with keyboard
basics and is available in English and Russian.

## Table of contents

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
  - [Scoop (Windows)](#scoop-windows)
  - [Homebrew (macOS)](#homebrew-macos)
  - [Build from source](#build-from-source)
- [CLI](#cli)
- [Using fram](#using-fram)
  - [Keyboard](#keyboard)
  - [Mouse](#mouse)
  - [Workspaces, tabs, panes and floating panes](#workspaces-tabs-panes-and-floating-panes)
  - [Context menus](#context-menus)
  - [Dialogs and settings](#dialogs-and-settings)
  - [Help and hint bar](#help-and-hint-bar)
  - [Terminal features](#terminal-features)
- [Configuration](#configuration)
- [Files and paths](#files-and-paths)
- [Persistence and recovery](#persistence-and-recovery)
  - [Startup commands](#startup-commands)
  - [Working-directory tracking (OSC 7)](#working-directory-tracking-osc-7)
- [Platform notes](#platform-notes)
- [Development](#development)
- [Contributing](#contributing)
- [License](#license)

## Features

* **Workspaces** — one per project folder, added from the sidebar menu or `Ctrl+b w`, with
  rename, remove, reorder (menu or drag) and a running-session indicator dot. **Stop all
  sessions** unloads a workspace's shells while keeping its saved layout (it restores fresh on a
  later visit). The sidebar can be resized by dragging its right edge and collapsed/expanded
  with the `‹`/`›` button at the left of the tab bar.
* **Tabs** — multiple tabs per workspace, createable from `+` or `Ctrl+b c`, reorderable within
  the workspace, closeable with the `✕` button, middle click or context menu. Tabs never move
  between workspaces.
* **Panes and splits** — split right (`Ctrl+b %`) or down (`Ctrl+b "`), resize with draggable
  dividers, zoom a pane to fill the workspace, and rename panes. Each tab holds up to eight
  panes, including floating and minimized ones.
* **Floating panes** — detach a tiled pane into a floating pane, or create a new floating pane
  from a menu. Move by dragging the title text, resize from any side or corner, dock by
  Ctrl-dragging the title, and minimize to a chip in the bottom bar.
* **Mouse-first controls** — click, drag, resize, reorder, context menus at the pointer and
  wheel scrolling/selection inside panes.
* **Context menus everywhere** — panes, floating panes, minimized chips, tabs, sidebar
  workspaces and empty workspace.
* **Settings screen and `config.toml`** — edit language, shell, prefix key, layout, colors,
  cursor style and border style from the UI or directly in `config.toml`.
* **Theme from three base colors** — `text_color`, `border_color` and `accent_color`; every
  other color is derived from them, and backgrounds stay transparent.
* **Localization** — complete English and Russian UI, switchable live from settings.
* **Persistence** — layout, floating geometry, titles, working directories and optional
  startup commands survive detach and server restart.

## Requirements

* **Rust 1.88+** (edition 2024) only when building from source.
* **macOS** — Unix domain sockets, `$SHELL` or `/bin/zsh`.
* **Windows 10/11** with ConPTY — the Windows release bundles modern ConPTY (`conpty.dll`,
  `OpenConsole.exe`) next to `fram.exe`; if absent, fram falls back to inbox ConPTY.
  **Windows Terminal** is strongly recommended; legacy `conhost` may degrade.
* A modern terminal emulator with SGR mouse reporting and focus events (Windows Terminal,
  iTerm2, Ghostty, Kitty, WezTerm, etc.). Kitty keyboard protocol support is needed to
  distinguish `Shift+Enter` and deliver lone Ctrl press/release events for live menu labels and
  docking previews.

## Installation

### Scoop (Windows)

```powershell
scoop bucket add fram https://github.com/qijyc101/fram
scoop install fram
```

Or install directly from the manifest:

```powershell
scoop install https://raw.githubusercontent.com/qijyc101/fram/main/bucket/fram.json
```

Update or uninstall with `scoop update fram` / `scoop uninstall fram`. Releases publish
`fram-v<version>-windows-amd64.zip` with a matching `.sha256` on the
[Releases](https://github.com/qijyc101/fram/releases) page.

### Homebrew (macOS)

```sh
brew tap qijyc101/fram https://github.com/qijyc101/fram
brew install qijyc101/fram/fram
```

If Homebrew asks for explicit formula trust, approve it with
`brew trust --formula qijyc101/fram/fram`. Update or uninstall with
`brew upgrade qijyc101/fram/fram` / `brew uninstall qijyc101/fram/fram`. Releases publish
macOS arm64 and x86_64 archives with matching `.sha256` checksums.

### Build from source

```sh
cargo build --release --locked
./target/release/fram          # attach; starts the detached server on first use
# or, for a debug build:
cargo run
```

The build produces one binary (`fram` / `fram.exe`). `fram` with no subcommand (or
`fram attach`) connects to the server and opens the TUI, starting a detached server if none is
running.

## CLI

| Command | Description |
| --- | --- |
| `fram` | Attach to the running server, starting one if needed (same as `fram attach`). |
| `fram attach` | Attach explicitly. |
| `fram ls` | Print server status: pid, version, protocol, uptime, attached client, workspaces, tabs and panes. Exits with status 1 when no server is running. |
| `fram kill` | Stop the server and terminate its shells. |
| `fram --version` | Print the version. |
| `fram __server` | Hidden: run the server in the foreground. |

CLI output is English; all TUI text is localized.

## Using fram

### Keyboard

All keys are forwarded to the focused pane except the configured prefix chord (default
`Ctrl+b`). Press the prefix once, then a command key; press the prefix twice to send it literally
to the pane; press `Esc` after the prefix to cancel. Unknown prefix keys show an info toast.
With no focused pane, keys are dropped but prefix commands still work. Clicking a pane, tab,
workspace or empty area updates focus; an inactive pane's first left click focuses it and is
consumed.

| Keys | Action |
| --- | --- |
| *(any other key)* | Sent to the focused pane (Ctrl+C, Ctrl+W, Tab, Alt+… are never intercepted). |
| `Ctrl+b` | Prefix key (configurable); `Esc` cancels a pending prefix. |
| `Ctrl+b` `c` | New tab in the active workspace. |
| `Ctrl+b` `w` | New workspace dialog (path + optional name). |
| `Ctrl+b` `%` | Split the focused pane to the right. |
| `Ctrl+b` `"` | Split the focused pane downward. |
| `Ctrl+b` `f` | Make the focused tiled pane floating / tile back a focused floating pane / create a floating pane when no pane is focused. |
| `Ctrl+b` `m` | Minimize the focused floating pane to a bottom-bar chip, or restore it (no-op for tiled panes or no focus). |
| `Ctrl+b` `z` | Toggle zoom for the focused tiled or floating pane. |
| `Ctrl+b` `x` | Close the focused pane (asks for confirmation when configured). |
| `Ctrl+b` `←` `→` `↑` `↓` | Focus the pane in that direction. |
| `Ctrl+b` `[` / `]` | Previous / next tab (wraps around). |
| `Ctrl+b` `1`…`9` | Select a tab of the active workspace by index. |
| `Ctrl+b` `d` | Detach (server and shells keep running when `on_close = "detach"`). |
| `Ctrl+b` `s` | Open the settings screen. |
| `Ctrl+b` `Ctrl+b` | Send the prefix chord literally to the pane. |

Keys following the prefix ignore Ctrl/Alt/Super; Shift is ignored for character keys so `%`,
`"` and uppercase letters work on any layout.

With `translate_hotkeys = true`, Ctrl/Alt/Super chords typed in a non-Latin layout are
translated from the Russian (ЙЦУКЕН) layout to the Latin keys on the same physical keys (for
example `Ctrl+ч` → `Ctrl+x`). Plain Cyrillic typing and Shift-only input are never translated.
This is off by default.

When the inner application enables kitty keyboard disambiguation, `Shift+Enter`, `Alt+Enter`
and `Ctrl+Enter` are forwarded as `CSI u` sequences; otherwise classic `CR`/`ESC CR` encodings
are used. On Windows, `Escape` is forwarded as `CSI u` in applications using virtual terminal
input, and legacy console `Ctrl+V`/`Ctrl+Shift+V` paste is handled for bracketed-paste panes.

Bracketed paste is negotiated with the outer terminal and forwarded to the focused pane; while
a dialog with an active text field is open, pasted text is inserted into that field as a
single line (control characters are dropped). Paste is ignored while a context menu is open.

### Mouse

| Action | Effect |
| --- | --- |
| Left click a pane's content, border or title, a floating border/content, or a visible clipped cell | Focus and raise the pane. On an inactive pane, a non-title click only focuses it and consumes the gesture; a floating title press raises/focuses it and starts moving immediately. |
| Hover an interactive pane boundary, divider or title glyph cells | Highlights only the exact interactive edge/corner or shared divider bands; inactive outer workspace edges never highlight. |
| Left drag a tiled pane's title text by at least 2 cells | Detach it into a floating pane (same pane, shell and content) when the tab has another tiled pane; a plain click only focuses. The last tiled pane cannot be detached. |
| Left drag a shared divider or internal divider junction | Focus the pane under the pointer and resize adjacent panes with minimum pane sizes enforced. Junctions resize all incident splits together. |
| Left drag a floating pane's title text | Move the pane freely, including partially or fully outside the workspace. Releasing a fully offscreen pane auto-minimizes it to a bottom-bar chip. |
| Hold `Ctrl` while dragging a moved floating title | Enable docking: existing tiled panes reflow live and a dashed preview marks the destination. Workspace edges resolve first in the outer 1-cell strip; otherwise a pane-relative split is chosen. Release with `Ctrl` held to dock, or release `Ctrl` to cancel the preview. |
| Left drag a floating pane's border or corner | Resize from any side or corner within minimum pane size and workspace bounds; a partially offscreen pane snaps inside on first resize. Suppressed while zoomed. |
| Double-click a tiled or floating pane title | Toggle zoom (filled workspace with a ` ZOOM ` badge; other panes hidden). Switching tabs/workspaces or changing layout restores the prior layout. Single-pane tabs and minimized chips cannot zoom. |
| Left click a minimized `[title]` chip in the bottom bar | Restore and focus the pane, clamping offscreen geometry inside the workspace near the nearest edge. Right-click opens its menu with **Restore**. |
| Middle click a tab, or click its `✕` button | Close that tab, with the same confirmation rules as the tab menu. The last tab of a workspace cannot be closed. |
| Left click a tab / sidebar workspace | Select it; left drag reorders tabs within the active workspace or workspaces in the sidebar. |
| Left drag the sidebar's rightmost column | Resize the sidebar live and save to `config.toml` on release; drag near the left edge or click `‹` to collapse it. `›` expands it to the default width `24`. |
| Left click `+` on the tab bar | Menu: new tab, new floating pane. |
| Left click `?` at the right of the tab bar | Open the Help dialog. |
| Left click a toast | Dismiss it. |
| Right click a pane border, floating pane title/border/chip, tab, workspace or empty area | Open that item's context menu (see below). Right-clicking an inactive pane opens its menu without focusing it. |
| Right click focused pane content | Forwarded to the application when mouse reporting is enabled and `Alt` is not held; otherwise nothing happens. |
| Hover with `auto_focus = true` | Moving the pointer into a different pane focuses it. |
| Hover a settings row / context-menu item / dropdown option | Immediately highlights the row in the pointer's hover style; hovering never changes server state. |

Context menus open with their top-left corner at the click point, flip or clamp at screen edges,
and can overlap pane content. Keyboard navigation uses `↑`/`↓`, `Enter`/`Space` and `Esc`;
clicking outside or right-clicking closes a menu. Holding `Ctrl` while a menu is open live-updates
**Restart shell** / **Restart all** to **Restart shell without command** / **Restart all without
command**, and **Exit** to **Exit and stop server**.

#### Mouse routing inside pane content

Fram owns pane frames, dividers, titles, tabs, sidebar and empty workspace; the terminal
application owns pane content, but only when the pane is focused.

* **Mouse reporting** — when the application enables `DECSET 1000` (click), `1002` (drag) or
  `1003` (motion), fram forwards presses, releases, drags, motion and wheel events using SGR
  `1006` (preferred), UTF-8 `1005` or legacy X10 encoding. `Shift`/`Alt`/`Ctrl` modifiers are
  included.
* **Alt override** — holding `Alt` while clicking, dragging, moving or right-clicking inside
  pane content keeps the event local (never forwarded). Wheel events are the exception when
  mouse reporting is enabled: `Alt+wheel` is still reported to the application. On macOS
  Terminal.app, Option may not be reported.
* **Wheel** — in the primary screen, scrolls scrollback by 3 lines per notch. In the alternate
  screen, if the application enabled alternate scroll (`DECSET 1007`), sends up/down arrow keys
  per notch; otherwise ignored unless mouse reporting forwards the wheel.
* **Selection** — dragging inside a pane highlights a simple linear selection visually across
  visible content and scrollback; a plain click clears it, and typing clears it. Nothing is
  copied by fram, and there are no copy shortcuts or word/line/block selection modes.
* **Right click** — in focused content, forwarded only when mouse reporting is enabled and
  `Alt` is not held; otherwise does nothing. On an inactive pane, opens that pane's menu.
* **Focus events** — when the application enables `DECSET 1004`, focus gained/lost sends
  `ESC [ I` / `ESC [ O` to the focused pane.

### Workspaces, tabs, panes and floating panes

* **Workspaces** represent project folders. Add one from the sidebar empty-area menu or
  `Ctrl+b w`; rename, remove, reorder or **Stop all sessions** from its item menu. Dragging
  workspaces reorders them. Dots for running shells pulse in sync over 30 frames (3.2 seconds).
  They share the same minimum brightness; only the active workspace uses the full range.
  Other running workspaces use the lower half of that range. Non-running
  workspaces show a static dim dot. Removing the last workspace creates a default workspace in
  the home directory. **Stop all sessions** asks for confirmation, terminates every shell in all
  tabs/panes of that workspace, and leaves the workspace dormant; its saved layout restores
  fresh when you later visit it or reattach. New tabs or panes created in a dormant workspace
  start immediately without reviving the stopped ones.
* **Tabs** belong to a workspace. Create with `+` → **New tab** or `Ctrl+b c`; rename, reorder
  with **Move left** / **Move right** or by dragging, and close with the menu, `✕` button or
  middle click. Closing the last tab of a workspace is rejected with an error toast. Tabs never
  move between workspaces.
* **Panes** split right or down from the pane menu, empty-workspace menu, or `Ctrl+b %` / `"`.
  Drag shared dividers to resize; ratios and minimum sizes are respected. Each tab can hold up
  to eight panes including floating and minimized ones. The last tiled pane of a tab cannot be
  closed or made floating.
* **Floating panes** are created by **Make floating** / `Ctrl+b f` from a tiled pane, from the
  tab `+` menu, from the empty-workspace menu, or by dragging a tiled pane's title text. They
  sit above tiled panes in z-order, move only by dragging their title text, and resize from any
  side or corner within the workspace and minimum pane size. Title drags are not clamped: panes
  may extend partially or fully outside the workspace and are clipped to the visible workspace.
  A fully offscreen pane auto-minimizes on release or when a layout/resize/attach leaves it
  outside; restoring clamps it inside the workspace near the nearest edge. Zoomed floating
  panes suppress resizing and docking previews.
* **Minimized floating panes** appear as compact `[title]` chips on the right side of the
  bottom bar (one-cell gaps, titles capped at 28 cells). Click a chip, choose **Restore**, or
  press `Ctrl+b m` to restore and focus it; right-click opens its menu.
* **Zoom** fills the workspace with the focused tiled or floating pane, marked by a bold
  ` ZOOM ` / ` ЗУМ ` badge, and hides all other panes, dividers and minimized chips. Toggle by
  double-clicking the title, the pane menu, or `Ctrl+b z`. Switching tabs/workspaces or any
  structural layout change restores the prior layout. Zoom is transient and never persisted.
* **Confirmation dialogs** guard irreversible actions: closing a configured pane (startup
  command, non-zero delay, explicit `argv` or custom title), closing a tab with a custom title,
  multiple panes or configured pane metadata, removing any workspace, and stopping all sessions.
  A default single pane and a single-pane tab with default title close directly. Dialogs use
  **Yes** / **No** with **No** selected by default; `←`/`→`, `Tab`/`Shift+Tab`, `↑`/`↓` switch
  the choice, `Enter` confirms, and `Esc` or a backdrop click cancels.

### Context menus

Every menu has a localized title in its top border, semantic separators, a **Settings** item
(`prefix s`) and an **Exit** item. Plain **Exit** detaches only the client while the server and
shells keep running (even with `on_close = "quit"`); activating it with `Ctrl` held sends
`Command::Quit` and stops the server too, like `fram kill`. Shortcut hints appear for actions
available in that context.

* **Tiled pane menu** — split right, split down, make floating, zoom/unzoom, rename, set
  startup command, restart shell, close pane.
* **Floating pane menu** — tile back, minimize/restore, zoom/unzoom, rename, set startup
  command, restart shell, close pane.
* **Minimized chip menu** — floating pane menu with **Restore**.
* **Tab menu** — rename tab, move left, move right, restart all, close tab. Move items are
  disabled at the first/last tab.
* **Workspace item menu** — rename workspace, move up, move down, stop all sessions, remove
  workspace. Move items are disabled at the first/last workspace; stop all sessions is disabled
  when no shell is running in that workspace.
* **Tabs `+` menu** — new tab, new floating pane.
* **Sidebar empty-area menu** — add workspace.
* **Empty-workspace menu** — new pane split right, new pane split down, new floating pane.
* **Restart shell** / **Restart all** take effect immediately. With `Ctrl` held they skip
  configured startup commands once for that restart.

### Dialogs and settings

Text dialogs include new workspace (path and optional name), rename tab/pane/workspace, and
startup command. They support typing, cursor movement with `←`/`→`/`Home`/`End`, `Ctrl+←`/`Ctrl+→`
by word, selection with `Shift+←`/`Shift+→`/`Shift+Home`/`Shift+End` (and `Ctrl+Shift+←/→` by
word), `Ctrl+A` select all, `Ctrl+C`/`Ctrl+X`/`Ctrl+V` copy/cut/paste, `Ctrl+Z` undo and
`Ctrl+Y` or `Ctrl+Shift+Z` redo, `Backspace`/`Delete` (with `Ctrl` to delete a word) and `Ctrl+U`
to clear a field. `Tab` switches fields, `Enter` saves and `Esc` cancels. The rename dialogs start empty with the current name shown as a dim placeholder; saving
an empty value is a no-op. The startup-command dialog has a command field and a delay field;
commands must be a single line of at most 4096 bytes without control characters, and the delay
must be an integer from `0` to `60000` milliseconds. Invalid input shows an inline error and
keeps the dialog open. Clicking the dimmed backdrop outside any dialog cancels it.

The **Settings** screen (`Ctrl+b s` or **Settings** in any menu) groups fields into **General**,
**Layout** and **Appearance**. `↑`/`↓` or `Tab`/`Shift+Tab` move between fields; `Space` or
`Alt+Down` opens a select list; `↑`/`↓` move in the list; `Enter` or `Space` confirms; `Esc`
closes a list or cancels the dialog. Text fields in settings use the same selection, clipboard,
undo/redo, word and cursor shortcuts as dialog inputs. The description of the active setting is shown inside the
dialog above the footer. **Save** / `Enter` validates and applies changes immediately; **Cancel**
or `Esc` discards them. Select lists mark the current value with `✓` and show color swatches or
cursor previews where applicable.

| Group | Field | Default | Values |
| --- | --- | --- | --- |
| General | Interface language | `en` | English / Русский |
| General | Default shell | platform default | Program path or name; empty uses the platform default. Arguments are not supported. |
| General | Prefix key | `C-b` | Any chord such as `C-a`, `A-Space`. |
| General | On close | Detach | Detach or Quit server. |
| Layout | Min pane width | `20` | Integer `4..=200` cells. |
| Layout | Min pane height | `5` | Integer `2..=100` cells. |
| Layout | Sidebar width | `24` | Integer `8..=80` cells. |
| Layout | Floating width | off | Optional positive integer cells; empty or `0` disables. |
| Layout | Floating height | off | Optional positive integer cells; empty or `0` disables. |
| Layout | Show workspace paths | Yes | Yes / No. |
| Layout | Auto-focus on hover | No | Yes / No. |
| Layout | Translate shortcuts RU to EN | No | Yes / No (`translate_hotkeys`). |
| Appearance | Text color | `white` | Palette name or custom `#rrggbb`. |
| Appearance | Border color | `gray` | Palette name or custom `#rrggbb`. |
| Appearance | Accent color | `cyan` | Palette name or custom `#rrggbb`. |
| Appearance | Cursor style | `block` | Block, Block (blinking), Underline, Underline (blinking), Beam, Beam (blinking). |
| Appearance | Border style | `rounded` | Rounded / Square corners for all UI boxes. |

### Help and hint bar

A `?` button at the right end of the tab bar opens the scrollable **Help** dialog with tabs
**General**, **Workspaces**, **Tabs**, **Panes**, **Mouse**, **Dialogs** and **Menus**. Switch
tabs by clicking or `Tab`/`Shift+Tab`/`←`/`→`; scroll with `↑`/`↓`, `PageUp`/`PageDown`,
`Home`/`End`, the wheel or the scrollbar. When space permits, a blank row separates the
scrollable content and scrollbar from the footer. `Esc`, `Enter`, **Close** or a backdrop
click closes it.

The bottom row of the screen is a contextual hint bar showing localized keyboard shortcuts for
the current focus context (pane, sidebar, tab bar, workspace or menu). When hints overflow, an
`…` indicator (or wheel over the row) pages through them. While a dialog is open, the bottom
bar is empty and the dialog's own hints appear directly under its border.

### Terminal features

* **Emulation** — `alacritty_terminal` 0.26 grid per pane with alternate screen, 10,000 lines
  of scrollback, wide characters and grapheme clusters. Terminal default backgrounds stay
  transparent, showing your terminal's background.
* **Titles and cwd** — tracks OSC window titles and OSC 7 working directories. Custom pane
  titles override the shell title; exited shells show an `(exited)` label.
* **Cursor styles** — `block`, `underline` and `beam`, each static or blinking (`block_blink`,
  `underline_blink`, `beam_blink`; 500 ms half-period). The style applies to panes and dialog
  inputs.
* **Synchronized updates** — DEC 2026 output is buffered until the update completes or a short
  timeout.
* **Clipboard** - bracketed paste is negotiated and forwarded to the focused pane, and pasted
  text goes into the active dialog field when one is open. On Windows and macOS, pane
  applications copy via OSC 52 stores, which fram writes to the system clipboard, and dialog
  inputs support `Ctrl+C`/`Ctrl+X`/`Ctrl+V`; on Windows legacy console `Ctrl+V`/`Ctrl+Shift+V`
  paste reads the clipboard when the focused pane enables bracketed paste. OSC 52 loads are
  ignored everywhere. Clipboard text is never logged.
* **Mouse protocols** — reports clicks/drags/motion/wheel to applications requesting
  `DECSET 1000`/`1002`/`1003`, with SGR `1006`, UTF-8 `1005`, or legacy X10 encoding. `1015`
  (urxvt) is not parsed; applications requesting only `1015` receive X10. Drags outside the
  terminal grid are interpreted as signed coordinates for floating-pane moves and docking.
* **Window title** — the outer terminal's tab/window title follows the active workspace name.
* **Screen limits** — attached client dimensions are clamped to at most 1024 columns × 512
  rows.

## Configuration

`config.toml` is optional; every key is optional and missing keys use defaults. The settings
screen writes the file atomically while preserving comments, key order and unknown keys, and
appends missing keys. Invalid TOML, non-UTF-8 files and valid TOML that Fram cannot load
(for example, a table where a number is required) are backed up to `config.toml.bak` before
replacement; read/backup errors abort the save. Invalid values are sanitized (numbers clamped,
invalid colors/chords/prefix reset to defaults, shells with control characters reset to the
platform default) with warnings shown once as a toast. Configuration is read at server start;
changes from the settings screen apply live and persist.

```toml
# Interface language: "en" or "ru"
# language = "en"

# Default shell program. An empty string uses the platform default shell.
# default_shell = ""

# Prefix key chord, for example "C-b" (Ctrl+b), "C-a", "A-Space".
# prefix = "C-b"

# Minimum size of a terminal pane (in cells).
# min_pane_width = 20
# min_pane_height = 5

# Width of the workspaces sidebar (in cells).
# sidebar_width = 24

# Standard floating pane size (in cells) for new floating panes and detached panes.
# Each axis is optional; omit, comment out or set to 0 to disable.
# floating_width = 60
# floating_height = 20

# Show workspace paths in the sidebar.
# show_paths = true

# Focus panes on mouse hover; when disabled, clicks focus panes.
# auto_focus = false

# Translate shortcut chords from the Russian keyboard layout to Latin keys.
# translate_hotkeys = false

# Three base UI colors (name or "#RRGGBB"); all other colors are derived from them.
# text_color = "white"
# border_color = "gray"
# accent_color = "cyan"

# What happens when the client closes: "detach" keeps the server running, "quit" stops it.
# on_close = "detach"

# Cursor style: "block", "block_blink", "underline", "underline_blink", "beam" or "beam_blink".
# cursor_style = "block"

# Border corners: "rounded" or "square".
# border_style = "rounded"
```

| Key | Values | Default | Meaning |
| --- | --- | --- | --- |
| `language` | `"en"` or `"ru"` | `"en"` | Interface language; applied after saving. |
| `default_shell` | Program string; `""` = platform default | `""` | Shell for new and restored panes. |
| `prefix` | Chord, e.g. `"C-b"`, `"C-a"`, `"A-Space"` | `"C-b"` | Prefix key. |
| `min_pane_width` | Integer `4..=200` cells | `20` | Minimum pane width. |
| `min_pane_height` | Integer `2..=100` cells | `5` | Minimum pane height. |
| `sidebar_width` | Integer `8..=80` cells | `24` | Sidebar width; updated live while dragging and saved on release. |
| `floating_width` | Positive integer cells; omit or `0` disables | unset | Standard width for new/made-floating panes and title-detach; fallback is 70% of workspace or current width. |
| `floating_height` | Positive integer cells; omit or `0` disables | unset | Standard height for the same; fallback is 70% of workspace or current height. |
| `show_paths` | `true` / `false` | `true` | Show workspace paths in the sidebar. |
| `auto_focus` | `true` / `false` | `false` | Focus panes when the mouse hovers over them. |
| `translate_hotkeys` | `true` / `false` | `false` | Translate Russian-layout shortcut chords to Latin equivalents. |
| `text_color` | Color name or `"#rrggbb"` | `"white"` | Base text color (labels, hints, shortcut chords, menu text). |
| `border_color` | Color name or `"#rrggbb"` | `"gray"` | Base border color (menus, dialogs, inactive tabs and pane borders). |
| `accent_color` | Color name or `"#rrggbb"` | `"cyan"` | Base accent color (focused pane, active tab, cursor, selection, errors, highlights). |
| `on_close` | `"detach"` or `"quit"` | `"detach"` | Whether the server keeps running when the client closes or detaches. |
| `cursor_style` | `"block"`, `"block_blink"`, `"underline"`, `"underline_blink"`, `"beam"`, `"beam_blink"` | `"block"` | Cursor shape and blink style. |
| `border_style` | `"rounded"` or `"square"` | `"rounded"` | Corner style for all boxes. |

**Chord syntax**: zero or more modifiers `C`/`Ctrl`, `A`/`Alt`, `S`/`Shift` (case-insensitive)
separated by `-`, followed by one character (`b`, `,`, `%`, …) or a key name: `Space`, `Tab`,
`BackTab`, `Enter`/`Return`, `Esc`/`Escape`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `Home`,
`End`, `PageUp`, `PageDown`, `Insert`, `Delete`, `F1`…`F12`.

**Color names** (case-insensitive): `black`, `red`, `green`, `yellow`, `blue`, `magenta`,
`cyan`, `gray`/`grey`, `darkgray`/`darkgrey`, `lightred`, `lightgreen`, `lightyellow`,
`lightblue`, `lightmagenta`, `lightcyan`, `white`. Hex colors use `#rrggbb` (no short `#rgb`
form).

**Theme and transparency**: all colors are derived from the three base colors (`text_color`,
`border_color`, `accent_color`), and backgrounds are transparent so your terminal's background
shows through. A modal backdrop dims explicit/ANSI colors behind open dialogs while leaving
transparent backgrounds transparent.

## Files and paths

All user files live in the same relative layout on both platforms:

* **macOS**: `~/.config/fram/`
* **Windows**: `%USERPROFILE%\.config\fram\`

| Path | Purpose |
| --- | --- |
| `~/.config/fram/config.toml` | Configuration (optional; comment-preserving atomic saves; mode `0600` on Unix). |
| `~/.config/fram/config.toml.bak` | Backup of configuration data Fram could not load before replacement. |
| `~/.config/fram/state.json` | Persisted layout, panes (including optional startup commands and delays), floating geometry/z-order, minimized flags, sidebar state and active selections; schema version `1`. |
| `~/.config/fram/state.json.bak` | Backup of corrupt or older-schema state before replacement. |
| `~/.config/fram/logs/fram-server.log` | Server log. |
| `~/.config/fram/logs/fram-client.log` | Client log. |
| `~/.config/fram/fram.sock` | Unix socket (macOS), mode `0600`. |
| `~/.config/fram/fram.lock` | Unix instance lock file, mode `0600`. |
| `\\.\pipe\fram-<user>` | Named pipe (Windows). |

On Unix, config/log directories use mode `0700` and files fram writes use mode `0600`. One
server runs per user (Unix uses an exclusive `flock` on `fram.lock`; Windows uses a mutex), and
only one client can be attached at a time; a second `fram attach` reports that another client is
already attached.

Environment variables:

* `FRAM_CONFIG_DIR` — overrides the config directory.
* `FRAM_LOG` — tracing filter for both logs (e.g. `FRAM_LOG=debug`), default `info`.

If a log file cannot be opened, the client or server warns on stderr and continues without
file logging. The configuration and logs directories must still be accessible.

## Persistence and recovery

The server serializes state to `state.json` (schema version `1`) using debounced atomic writes
(temp file plus sync and rename, about 0.5 s of quiet time; continuous edits defer for at most
2 seconds). Failed writes keep state dirty and retry after at least 5 seconds. Detach and
shutdown flush immediately. If a save is already in progress at detach, a failure triggers
one immediate retry with the latest layout.
If the final state write fails, the daemon still cleans up the panes and exits with a
nonzero status. `fram kill` acknowledges the shutdown request before that final write.

The server closes a connection if writing a single frame takes longer than 5 seconds.
Idle connections have no write deadline until a frame is ready. A stalled client follows
the same `on_close` policy as any other lost connection.

Saved state includes workspaces, tabs, split trees and ratios, pane titles, saved working
directories, optional explicit `argv`, optional startup commands and delays, floating pane
geometry (including signed offscreen positions), z-order, minimized flags, sidebar collapse
state and active workspace/tab/pane. Ordinary schema-v1 files remain compatible.

Two levels of survival:

1. **Client closed or connection lost** — with `on_close = "detach"` (default), the server,
   PTYs and shells keep running; the next attach restores the view. With `on_close = "quit"`,
   the server flushes state, terminates shells and exits. `fram kill` stops the server and
   shells. Context-menu **Exit** only detaches the client unless activated with `Ctrl`.
2. **Server restart / reboot** — the server loads the saved layout and starts fresh shells.
   On attach, the active tab of the selected workspace starts its shells; other tabs start
   their panes the first time they are displayed. Each pane starts in its saved `cwd`, falling
   back to the workspace directory and then home. Workspaces, tabs, split trees, floating
   geometry, z-order, minimized flags, titles and active selections are restored; old processes
   are gone.

If `state.json` is corrupt or older-schema, the server copies the original bytes atomically to
`state.json.bak` before replacing it with a fresh layout. A read error, failed backup or newer
`schema_version` starts a temporary workspace with a warning instead, and layout changes in
that session are never saved. Repairable invariant violations (duplicate/out-of-range IDs,
invalid active selections, missing pane references, empty split nodes, tabs with no tiled
pane, undersized floating dimensions, non-normalized z-order, invalid startup commands/delays)
are repaired in place with a localized warning and persisted again.

### Startup commands

A pane can set an optional single-line `startup_command` (max 4096 UTF-8 bytes, no control
characters) and a `startup_command_delay_ms` delay (default `0`, range `0..=60000` ms) from
**Set startup command…** in its context menu. These are stored unencrypted in `state.json`
(mode `0600` on Unix). Setting or clearing them on a live pane never runs the command
immediately; they run on restore after a server restart or on **Restart shell** / **Restart
all** (which clear the screen, replace the shell and keep the pane's id, layout, title, saved
cwd, command, delay and floating geometry). Hold `Ctrl` while activating either restart action
to skip commands once.

Each shell receives its saved command after its own delay using the shell-aware startup plan
where available:

* **PowerShell** (`pwsh`, `powershell`) — starts with existing arguments plus
  `-NoExit -EncodedCommand` running the delayed script; profiles still load and the command
  stays out of PSReadLine history.
* **zsh** — starts with `-o HIST_IGNORE_SPACE` and receives the command after the delay
  prefixed with one space, keeping it out of history unless user config changes that.
* **fish** — arguments unchanged; after the delay the command is injected with one leading
  space, which fish excludes from history by default.
* **`cmd.exe`, bash, sh and custom shells** — after the delay the command is injected into the
  PTY followed by Enter, with no history guarantee. Shell rc files or startup programs that
  read stdin or launch full-screen programs can consume part of a delayed injected command.
* An explicit pane `argv` takes precedence on restore if it starts successfully and skips the
  startup command; if it fails, fram falls back to the configured/default shell with the
  startup plan.

Commands are explicit: fram never captures them from live input or shell history. Commands are
not filtered (for example a restored `exit` can end the pane's shell).

### Working-directory tracking (OSC 7)

fram tracks OSC 7 (`ESC ] 7 ; file://<host>/<path>`) from pane output and updates the pane's
saved cwd. Shell integration is opt-in; add one of these snippets to keep restored panes in the
shell's current directory:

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

Without shell integration the saved cwd stays at the directory the pane started in (or the last
value reported by a program inside it).

## Platform notes

* **Windows** — releases bundle modern Windows Terminal ConPTY (`conpty.dll`,
  `OpenConsole.exe`, MIT licensed) next to `fram.exe` and use it first, falling back to inbox
  ConPTY if absent. Windows Terminal is recommended; legacy `conhost` may degrade rendering or
  mouse input. The default shell is `pwsh.exe` if found in `PATH`, otherwise `powershell.exe`,
  otherwise `cmd.exe`.
* **macOS** — uses Unix domain sockets and `$SHELL` or `/bin/zsh`.
* **Single client** — a server accepts one attached client; a second attach fails with an
  `Already attached` error until the first detaches.
* **Kitty keyboard protocol** — on Unix the client requests disambiguation, event types,
  alternate keys and all-key reporting from the outer terminal. Terminals without support
  cannot distinguish `Shift+Enter` from `Enter` or deliver lone Ctrl events; live menu labels
  still update on other input. On Windows, Ctrl state is polled while menus or docking drags
  need it.
* **Limitations** — selection is visual only (no copy), OSC 7 integration is opt-in, scrollback
  is limited to 10,000 lines per pane, `default_shell` accepts a program only (no arguments),
  and Linux is not a supported release target.
* **Not included** — plugins, WASM, built-in web client, user-installable theme packs,
  network/remote sessions, agent detection, built-in editor, or languages beyond English and
  Russian.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo build --release --locked
```

On Windows x86_64, `build.rs` copies `vendor/conpty/win-x64/conpty.dll` and `OpenConsole.exe`
next to the built `fram.exe`. The Windows target can also be cross-checked on macOS when the
target is installed:

```sh
cargo clippy --target x86_64-pc-windows-msvc --all-targets --locked -- -D warnings
```

Release builds are made for Windows x86_64 and macOS arm64/x86_64.

## Contributing

Issues and pull requests are welcome. Keep changes focused, add or update tests when behavior
changes, update this README when user-facing behavior or configuration changes, and do not
commit secrets, local configuration (`config.toml`, `state.json`) or build artifacts (`target/`,
`dist/`).

## License

Licensed under the [MIT License](LICENSE).
