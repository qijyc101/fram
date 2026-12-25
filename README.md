# fram

**fram** is a cross-platform (Windows + macOS) terminal multiplexer written in Rust. One binary
starts a background server owning PTYs, shells, terminal emulators, layout and persisted state,
and attaches to it with a ratatui TUI client. It is built for working with several project
folders at once — each folder becomes a workspace with tabs, a split-pane tree and floating
panes — with mouse-first controls, keyboard basics, English/Russian UI and identical file paths
on every OS.

## Table of contents

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
  - [Scoop (Windows)](#scoop-windows)
  - [Homebrew (macOS)](#homebrew-macos)
  - [Build from source](#build-from-source)
- [CLI](#cli)
- [Using fram](#using-fram)
- [Configuration](#configuration)
- [Files and paths](#files-and-paths)
- [Persistence and recovery](#persistence-and-recovery)
- [Platform implementations](#platform-implementations)
- [Platform differences and limitations](#platform-differences-and-limitations)
- [Development](#development)
  - [Continuous integration and releases](#continuous-integration-and-releases)
- [Contributing](#contributing)
- [License](#license)

## Features

* **Workspaces** — one per project folder, with sidebar add/rename/remove/select and reordering up
  or down from the sidebar item menu (**Move up** / **Move down**) or by dragging an item. The
  sidebar is borderless with full-width workspace items: drag its rightmost column to resize it
  live, drag it to the far left to collapse it completely, or click the `‹` collapse button at the
  left of the tab bar; click the mirrored `›` expand button to bring it back to the standard
  width (`24` columns, saved to `config.toml`). A one-cell session dot sits immediately left of
  every workspace name (the name/path shifts 2 cells right, truncation reserves the slot and hit
  targets stay unchanged): every workspace with at least one running shell (including the
  first-launch active workspace) shows an animated dot sharing one global slow breathing pulse
  through nine theme-derived brightness levels (200 ms per level, a sixteen-step 3.2 s cycle) —
  the active running workspace pulses at full accent brightness, while inactive running
  workspaces pulse at 70% of those brightness levels (a per-channel 7/10 scaling of the accent
  pulse). Non-running workspaces (unloaded, unvisited or stopped) show a static dim gray dot.
  Shells that have exited do not keep the dot lit. The pulse redraws only when the brightness
  step changes while at least one running workspace's dot is actually shown (not while the
  sidebar is collapsed, hidden or narrow, and only for visible workspace items), leaving
  cursor blinking unaffected.
* **Tabs** — per workspace, renameable, close button (`✕`, bold, 3-cell clickable area) / middle
  click, reorderable within the active workspace by dragging or from the tab menu (**Move left** /
  **Move right**; tabs never move between workspaces), `+` menu. Tabs are wider 2-row bordered
  widgets (`╭─ title ─ ✕ ─╮` /
  `╰───╯` for rounded corners, `┌ … ┐` / `└ … ┘` for square): 3-cell left prefix, title slot 8–28
  cells, then a mandatory space, border dash `─`, space, close glyph, space and right border
  piece (10 cells of overhead) sized from their displayed title with transparent backgrounds.
  The title is always clipped so a space and at least one `─` stay between the title text and
  the close `✕` (never `title─`). The active tab uses the accent border with a bold title;
  inactive and hover states use the base border and text tokens. The `+` button follows the last
  tab immediately: neutral dim text color by default (like the tab close glyph) and accent on
  hover or while its menu is open; the workspace starts below the 2-row tab bar.
* **Appearance and theme tokens** — the whole UI is derived from three user-configurable base
  colors (`text_color`, `border_color`, `accent_color`; defaults white, gray, cyan) in
  `src/theme.rs`; every other token (dim/disabled text, subtle hover borders, error/accent
  text, dialogs, menus, tabs, toasts, cursor, selection highlight, workspace indicator pulses
  and idle dot, etc.) is computed
  deterministically from those three bases, so no unrelated hues or hardcoded colors appear in
  the client. Shortcut key chords use the base **text** color, not accent, in the bottom hint
  bar, dialog hint line and dropdown hints; right-aligned menu shortcut hints use a slightly
  dimmer derived color (three-quarters of the text base), while menu item labels use the base
  text color. Highlighted context-menu rows use brighter accent text (mixed toward the text
  base) and bold on a transparent row; hovered settings rows become bold base text (white by
  default), while the active setting row uses the accent color. Focused panes and active tabs use the
  accent border, while inactive pane borders use the configured base **border** color. Hovering
  an interactive boundary lightens its own color: a focused pane uses `border_focused_hover` (a
  slightly brighter accent) and an inactive pane uses `border_hover` (the configured border
  color lightened, never the accent); hover highlights only the exact interactive
  side/corner/edge or full shared divider band (at an internal divider junction every incident
  full divider band and corner highlights uniformly, including both perpendicular bands of a T
  junction and all incident bands around a four-pane 2x2 center), and non-interactive outer workspace edges
  (topmost top, bottommost bottom, leftmost left, rightmost right and outer corners) never
  highlight. Tiled title glyph cells highlight only when a title interaction is available
  (detach or zoom possible); a floating pane's rendered title glyph cells always highlight.
  Hovering content inside the focused pane leaves its border unchanged. Shared dividers and
  floating resizable edges follow the same focused vs inactive rule; a single divider uses
  `border_focused_hover` when it borders the focused pane, otherwise `border_hover`, while at an
  internal divider junction every incident band and corner shares one junction-wide color:
  `border_focused_hover` if any incident divider borders the focused pane, otherwise
  `border_hover`. While a border/divider drag is active,
  the exact dragged side/corner or all full shared divider bands of the drag stay highlighted
  for the whole drag (updating with geometry and even when the pointer leaves the border) using
  the bright accent `border_drag_hover` token; the highlight clears on release, cancel or reset. Box corners follow the configurable `border_style`
  (`rounded` by default or `square`). All backgrounds are transparent (`Color::Reset`) so your
  terminal's own background shows through, including the tab strip, menus, dialogs, dropdown
  popups and toasts. Borders are single-line boxes around panes, floating panes, menus, dialogs,
  tabs and dropdowns (the sidebar has no frame), and menu separators use the exact same color
  token as the menu outline. While any modal dialog is open, the entire screen behind it
  (sidebar, tabs, panes, menus, hint bar) is uniformly dimmed by scaling explicit/ANSI colors
  toward black and adding SGR dim, leaving `Color::Reset` transparent; the dialog, its hint line,
  dropdown popup and toasts stay at full brightness. Hover
  feedback is local to the client and never changes server state (except with `auto_focus`,
  where entering a different pane sends a focus command): tabs, tab close, `+`, menu
  items (brighter-accent bold text), interactive pane boundaries and shared dividers
  (lightening the hovered pane's own border color, with one junction-wide uniform hover color
  across all incident bands; persistent `border_drag_hover` while
  dragging), rendered title glyph cells when title interaction is available, resizable floating
  edges and corners, the sidebar resize edge, settings rows (the same full-row highlight as menu items),
  dropdown options and dialog buttons highlight under the pointer.
* **Split tree** — panes split horizontally or vertically with draggable dividers, per-mille
  ratios and configurable minimum pane size; each pane has an application-owned 1-cell frame
  around the terminal content. A split that would leave either new pane below the minimum size
  shows a toast. Each tab can hold up to eight panes, including floating and minimized panes.
  Moving, detaching or zooming a tiled pane starts only from a left press landing on the
  rendered title glyph cells (custom title, OSC title, exited label or default `Shell`); dragging
  them by at least 2 cells detaches it into a floating pane (same pane id, shell/runtime and
  screen content) when the tab has another tiled pane; a plain click only focuses it, and
  dragging the last tiled pane's title does nothing. In a vertical split the upper divider row
  resizes the split; on the lower pane's top border, pressing on the rendered title glyph cells
  starts a title drag, while pressing on any non-title border cell starts resizing the shared
  horizontal divider upward instead (it never detaches the pane). Shared dividers are
  resizable from either side of the two-cell band. The grabbed cell follows the pointer
  subject to minimum sizes and the split ratio limits. Above 1000 cells, the nearest
  representable boundary is used. A left drag at an internal divider junction groups every genuinely incident
  perpendicular divider: at a T junction (for example three panes) both perpendicular bands are
  grouped across the junction neighborhood so the wider pane's side approaches both bands; at
  the center of an aligned four-pane 2x2 grid all incident bands are grouped and dragging resizes
  all four panes together from the same pointer, while staggered or separate T junctions stay
  independent. All incident split ratios are updated from the same pointer with minimum-size
  clamps applied per split. Outer workspace boundaries (topmost top, bottommost bottom, leftmost
  left, rightmost right and outer corners) are non-interactive and never highlight. Hover
  highlights only the exact interactive side/corner or all full shared divider bands of the
  junction with one junction-wide color, and title glyph cells highlight only
  when a title interaction is available (tiled title only if detach or zoom is possible; title
  glyph cells take priority over a junction drag). Hovered boundaries lighten that pane's own
  border color (accent-derived when focused, border-derived when inactive); a single shared divider
  uses the focused accent hover when it borders the focused pane, otherwise the border-derived
  hover, while at a junction all incident bands and shared corners uniformly use the focused
  accent hover when any incident divider borders the focused pane, otherwise the border-derived
  hover. During a drag all highlighted side/corner/divider bands persist for the whole gesture
  (updating with geometry, even when the pointer leaves the border) in the bright accent
  `border_drag_hover` token, and clear on release, cancel or reset.
* **Floating panes** — per tab, created from a pane menu / prefix binding, the tab `+` menu, or
  the empty-workspace context menu; no `[×]`/`[−]` close or minimize buttons on the top border
  (the zoom badge remains anchored at the right end of that border), move/drag only by dragging
  the rendered title text glyph cells (blank border, dashes, corners and sides do not move;
  title double-click zoom is preserved), all four sides and corners
  resizable — including the top border resizing upward with the bottom anchored and diagonal
  corner resizing — clamped to the minimum pane size and workspace bounds, z-order on click,
  Ctrl-gated cursor-targeted docking and a live destination preview. Title drags are not
  clamped to the workspace: a floating pane can be moved partially or fully outside the
  workspace (past any side or corner) with signed workspace-relative coordinates; its frame,
  title and content are clipped to the visible workspace (clipped painting and hover/active
  highlights never touch the sidebar, tab bar or hint bar, and a fully offscreen frame draws
  nothing). A partially offscreen pane whose title moved offscreen can still be tiled back or
  minimized through the context menu on its visible cells, or minimized with `Ctrl+b m` and
  restored clamped from its chip; a fully offscreen pane auto-minimizes on release and is
  recovered from its bottom-bar chip. Releasing a moved pane without a dock placement
  auto-minimizes it like **Minimize** when its full frame has no intersection with the visible
  workspace (touching a boundary counts as outside): it becomes a bottom-bar `[title]` chip,
  keeps running, preserves its offscreen geometry in state, and focus falls back to the last
  non-minimized floating or tiled pane. The same auto-minimize applies when a terminal resize,
  attach, tab/workspace switch or layout sync leaves a non-minimized floating pane fully
  outside the new visible workspace (except the pane currently being dragged or resized),
  deferred while zoomed until unzoom. Restoring a minimized floating pane (chip click,
  **Restore** or `Ctrl+b m`) clamps its geometry fully inside the current workspace near the
  nearest edge (no-op when already inside), raises/focuses it and redraws. Partially visible
  panes remain where released; resizing any of their borders snaps them fully inside the
  workspace on the first resize. Close, minimize and restore remain in the floating context
  menu (close still uses the Yes/No confirmation with default No where applicable) and prefix
  commands. A zoomed floating pane suppresses side/corner resize (no-op geometry) and docking
  previews while its title zoom toggle remains. Dragging a floating title without Ctrl only
  moves the pane and never previews or docks, even over a tiled pane or in a workspace edge
  band. Holding Ctrl during an already-moved title drag enables docking while the pane keeps
  following the pointer; a stationary Ctrl press or click before the drag has moved creates no
  candidate. With Ctrl held, workspace-edge docking is resolved first and ignores the floating
  frame's position: if the pointer lies in the outer 1-cell strip of the workspace (Left
  `x <= ws.x`, Right `x >= ws.right() - 1`, Top `y <= ws.y`, Bottom `y >= ws.bottom() - 1`;
  points outside the workspace on that side count), the nearest boundary (fixed Left, Right,
  Top, Bottom tie order) wins regardless of any tiled pane under the pointer, so the Right edge
  is reachable from the last workspace column or outside the screen as well as the other
  edges. Only a pointer strictly inside the workspace interior over a tiled pane selects a
  pane-relative split: its aspect-normalized quadrant yields a primary side and an other-axis
  secondary side (Left/Top insert before the target, Right/Bottom after; exact center defaults
  to Left then Top), and the first side whose post-split layout keeps the incoming and every
  existing pane non-empty and at least the effective minimum outer size wins (the secondary
  side is tried before falling through). Pane-relative splits reject undersized or empty
  layouts, while workspace-edge docking keeps the older permissive whole-root wrap. No
  floating-frame border proximity is checked for either target kind. While a Ctrl drag target
  is available the existing tiled panes reflow live to their simulated post-dock geometry and
  an empty floating frame with a dashed border (`┄`/`┆`, rounded or square corners) previews
  the exact slot the incoming pane will occupy; preview and drop use the same layout
  operation. Releasing the button docks only when Ctrl is still held and a preview candidate is
  stored (even if the release pointer differs from the previewed location); releasing Ctrl
  clears the preview live, and releasing the button without a dock placement keeps the pane
  floating at its moved geometry — or auto-minimizes it when fully outside, even if Ctrl was
  held without a stored candidate. New floating panes
  and title-drag detaches can use optional standard `floating_width`/`floating_height` sizes
  from the settings screen or config (otherwise the 70% default or the pane's current size is
  kept). Tile back also
  works from the floating context menu or `Ctrl+b f`. Each tab always keeps at least one tiled
  pane: the last tiled pane cannot be made floating (the command shows an error toast) or
  detached by dragging its title (silently ignored), and the last remaining tab cannot be
  closed.
* **Pane zoom & compact minimized panes** — double-click a tiled or floating pane's title (or
  choose **Zoom pane** in its context menu; an inactive pane's first click only focuses it) to
  make it temporarily fill the workspace while every other tiled and floating pane, minimized
  chip and divider is hidden. A bold localized ` ZOOM ` / ` ЗУМ ` badge marks the zoomed pane
  (just left of the top-right corner on a tiled pane, or anchored at the right end of the
  floating top border), whose shell keeps its runtime and receives focus/input/resize; hidden
  panes get none. Double-clicking the zoomed title again, choosing **Unzoom pane**, switching
  tabs or workspaces, or any structural layout change restores the exact prior tiled/floating
  layout and redraws the restored panes. Single-pane tabs and minimized floating chips cannot
  zoom, and zoom is transient server state that is never persisted. Double-clicking a visible
  floating title toggles zoom (it never minimizes): minimize from the floating pane menu
  (**Minimize**) or the prefix shortcut `Ctrl+b m`, and restore from the same menu's
  **Restore**, the same shortcut (it toggles the focused floating pane), or by clicking its
  minimized chip. `Ctrl+b m` (**Minimize floating** / **Свернуть плавающую** in the help dialog
  and pane hints) is a silent no-op for a tiled pane or when no pane is focused, and its hint is
  hidden in the pane hints when the focused pane is not floating. Minimized floating panes
  appear right-aligned in the bottom bar as
  compact `[title]` chips sized to their own displayed title (custom, OSC or exited title;
  capped at 28 cells and ellipsized when longer), separated by one-cell gaps. Chips stay within
  half the bar while they fit so hints keep the left side; otherwise the chip cluster expands
  toward the full bar width and later chips are deferred on narrow terminals. Clicking a chip
  restores and raises its pane without replacing the runtime; restoring (chip click, **Restore**
  or `Ctrl+b m`) clamps a partially or fully offscreen pane fully inside the current visible
  workspace near its nearest edge (no-op when already inside) so saved offscreen panes restore
  visible; right-clicking a chip opens that floating pane's menu with **Restore**.
* **Stopping a workspace (dormant workspaces)** — the workspace item menu offers **Stop all
  sessions** (disabled when that workspace has no running sessions). It asks for the standard
  **Yes** / **No** confirmation and then terminates every session across all tabs and panes
  (tiled and floating) of that workspace, removing PTYs, terminal emulators and transient
  dirty/timers/selection state from memory, clearing a transient zoom if the zoomed pane was in
  that workspace, and turning the workspace's dot back to the static dim gray idle dot. The
  saved workspace/tab/pane layout and metadata stay unchanged (no `state.json` write or schema
  change). A stopped
  workspace becomes dormant and transiently stays unloaded: if it was the active workspace its
  panes stay unloaded and do not auto-respawn while displayed; on a later real visit (selecting
  the workspace, selecting/clicking one of its tabs, closing the active tab or removing the
  active workspace to fall back to it, or reattaching the client) its active tab restores fresh
  shells through the normal saved-restore path using saved cwd, argv, startup command and delay,
  and its other tabs restore when first displayed. Creating a new tab, split or floating pane in
  a dormant workspace starts the new pane immediately without reviving the others. Dormant state
  is transient and resets on server restart. Over the protocol,
  `SessionView.running_workspaces` lists workspaces with at least one live pane runtime
  (`exited` shells excluded; the additive field is omitted when empty and defaults to empty for
  legacy frames) and drives the running-workspace pulse animation (active full-brightness and
  inactive 70%-brightness indicators) and the disabled state; raw
  `Command::StopWorkspaceSessions { workspace }` (`stop_workspace_sessions`) executes
  immediately server-side without confirmation, unloads all runtimes including exited ones,
  is idempotent and reports a missing workspace with the localized not-found toast.
* **Full terminal emulation** — `alacritty_terminal` 0.26 grid per pane: alternate screen,
  10,000 lines of scrollback, wide characters and six configurable cursor styles: `block`
  (reversed cell), `underline` (underlined cell) and `beam` (a `▏` bar in the theme cursor
  color), each either static (`block`, `underline`, `beam`) or blinking (`block_blink`,
  `underline_blink`, `beam_blink`, 500 ms half-period, resetting visible on key presses, mouse
  presses, focus changes and terminal output). Static styles never blink or trigger blink
  redraws. The same configured cursor style is drawn in every dialog text input (settings text
  fields, rename and new-workspace fields, including placeholders). OSC title and OSC 7 cwd
  tracking, synchronized updates (DEC 2026), focus events, and kitty keyboard protocol tracking
  (modifiers and `Shift+Enter` are forwarded as `CSI u` while the inner application requests
  disambiguation). Attached client screen dimensions are clamped to at most 1024 columns × 512
  rows.
* **Mouse-first terminal handling** — generated mouse events are forwarded to applications that
  enable mouse reporting (`DECSET 1000`/`1002`/`1003`, with SGR `1006`, UTF-8 `1005` or
  legacy X10 encoding), with an **Alt override** for clicks/drags/motion (but not wheel, so
  Alt+wheel gestures reach the application); wheel scrollback in the primary screen and
  alternate-scroll arrow keys in the alternate screen (terminal panes have no scrollbar; the
  scrollbar belongs only to fram's own scrollable interface lists); drag selection with a
  visual highlight
  (nothing is copied). Input is focus-gated: an inactive pane's left click only focuses/raises
  it and consumes the rest of that gesture, and terminal mouse events (including pointer motion)
  only reach the focused pane. An opt-in `auto_focus` setting focuses panes when the pointer
  hovers over them.
* **Clipboard paste, copy and titles** — bracketed paste is negotiated with the outer terminal
  and forwarded to the focused pane, including empty bracketed-paste packets (image-only
  clipboard pastes: opencode in a pane reads the clipboard image itself on `Ctrl+V`). On
  Windows the client enables console raw VT input (`ENABLE_VIRTUAL_TERMINAL_INPUT`), switches
  the console input code page to UTF-8 (`CP_UTF8`) and writes Win32 input mode
  (`ESC [ ? 9001 h`) to the outer terminal, so the terminal itself delivers real VT input:
  bracketed paste arrives as raw `ESC [ 200 ~` … `ESC [ 201 ~` bytes with UTF-8 text inside
  (newlines normalized to `\n`, Tab kept as `\t`, empty pastes delivered), non-ASCII text
  stays readable, multiline `Ctrl+V` arrives as
  one paste instead of separate keys/Enter, and an image-only clipboard produces an empty
  bracketed-paste packet naturally — no `Win+V` handling, clipboard inspection or hardcoded
  keyboard-layout lists are involved. `Win+V` remains the outer terminal's clipboard history.
  Pane applications copy through
  OSC 52 stores on Windows, which the server writes to the system clipboard (OSC 52 load stays
  disabled), and `Ctrl+V` / `Ctrl+Shift+V` arriving as a key chord in a legacy console is
  forwarded as clipboard text for bracketed-paste panes. Clipboard text is never logged; Unix
  keeps OSC 52 disabled and never reads clipboard text. The outer terminal
  tab/window title follows the active workspace name, and `translate_hotkeys` maps
  Russian-layout shortcut chords to their Latin equivalents (`Ctrl+ч` → `Ctrl+x`; it is the
  only layout-translation mechanism).
* **Context menus everywhere** — panes, floating panes, minimized-pane chips, tabs, sidebar and
  empty workspace; the tiled and floating pane menus include **Set startup command…** and
  **Restart shell**. Both tiled and floating pane menus toggle **Zoom pane** / **Unzoom pane**;
  floating pane menus also toggle **Minimize** / **Restore** (showing the `{prefix} m` shortcut
  hint only when the target pane is focused). Tab menus place **Move left** / **Move right**
  after **Rename tab…**, and workspace item menus place **Move up** / **Move down** after
  **Rename workspace…**, followed by **Stop all sessions** (shown disabled while that workspace
  has no running sessions) and **Remove workspace**; the move items are shown but disabled at
  the corresponding boundary
  (first/last tab or workspace). Every
  menu has a localized title in its top border, semantic separators between item groups, a
  **Settings** item (`prefix s`), an **Exit** item (`Ctrl+Click`), and right-aligned shortcut
  hints in a slightly dimmer derived color (three-quarters of the base text color) for existing
  bindings; the hovered or keyboard-selected row is highlighted across its full transparent
  width in bold brighter-accent text. Menus open at the click point, flip/clamp at
  screen edges, and may overlap pane content. While a menu is open, pressing or releasing
  Ctrl live-updates its modifier-dependent labels and re-places it at the original anchor:
  **Restart shell** / **Restart all** gain a **without command** suffix and **Exit** becomes
  **Exit and stop server**. Plain **Exit** detaches only the client while the server and shells
  keep running (even when `on_close = "quit"`); activating it with Ctrl held sends
  `Command::Quit` and stops the server too, like `fram kill`.
* **Per-pane startup commands & shell restart** — an optional explicit single-line
  `startup_command` per pane (max 4096 UTF-8 bytes, no control characters) plus a per-pane
  `startup_command_delay_ms` delay (default `0`, range `0..=60000` ms), set from
  **Set startup command…** in the tiled/floating pane context menu and stored unencrypted in
  `state.json` (mode `0600` on Unix). Different panes can have different delays. Setting or
  clearing a command on a live pane, or detaching and reattaching a client without a server
  restart, never runs it. After a server restart, the first display of a tab starts its tiled
  and floating panes together. Each shell runs its saved command after its own delay.
  Commands are kept out of shell history where the shell offers a safe startup path:
  PowerShell (`pwsh`/`powershell`) receives the command and delay through
  `-NoExit -EncodedCommand` startup arguments (existing arguments preserved, profiles still
  loading, no `-NoProfile`; the script sleeps for the delay and runs the command before the
  prompt appears), so the command does not enter PSReadLine history; zsh starts with
  `-o HIST_IGNORE_SPACE` and fish spawns with unchanged arguments, both receiving the command
  after the delay prefixed with one leading space (excluded from history under their rules
  unless user rc/config changes them). `cmd.exe`, bash, sh and unknown/custom shells keep the
  existing post-delay PTY injection with no history guarantee. An explicit `argv` takes
  precedence during restore when it starts successfully.
  **Restart shell** starts a fresh shell and runs the saved command again through the same
  shell-aware plan. **Restart all**
  in a tab's context menu does the same for every pane in that tab. Hold `Ctrl` (not
  `Shift`) when selecting either action to skip commands once; the menu shows a
  **Ctrl+Click** hint when a targeted pane has a startup command, and while Ctrl is held
  the labels read **Restart shell without command** / **Restart all without command**.
  Automatic title updates keep an open menu and its highlighted row in place.
* **Close and remove confirmations** — irreversible closes are guarded by a modal
  **Confirmation** / **Подтверждение** dialog with plain-text **Yes** / **No** buttons (the left
  slot holds **Yes**, the right slot holds **No**, and **No** is selected and primary-styled by
  default). It asks before closing a pane that has a configured startup command, a non-zero
  startup delay, explicit `argv` or a custom title, before closing a tab with a custom title,
  more than one pane or configured pane metadata, and before removing any existing workspace
  (even the last one). A default single unconfigured pane and a single-pane tab with the default
  title close directly; closing the last tiled pane or last tab still goes straight to the
  server's error guard. The same confirmation applies from the prefix shortcut, pane/tab
  context menus, clicking a tab's close button, middle-clicking a tab and **Close** in the
  floating pane context menu. `←`/`→`, `Tab`/`Shift+Tab` and `↑`/`↓` switch the choice, `Enter`
  activates it, `Esc` cancels, and clicking **Yes** / **No** accepts / cancels; clicking the
  dimmed backdrop outside the dialog also cancels it (like **No** / `Esc`). The raw protocol
  commands remain immediate; confirmation is client-side.
  `cwd` updated from OSC 7 and pane identity are not treated as configuration. The same
  confirmation guards **Stop all sessions** in the workspace item menu with the message **Are
  you sure you want to stop all sessions in this workspace?** / **Вы действительно хотите
  остановить все сессии в этом воркспейсе?** (default **No**; the menu item is disabled when
  the workspace has no running sessions, while raw `Command::StopWorkspaceSessions` stays
  immediate).
* **Settings screen + TOML config** — fields grouped into General (language, default shell,
  prefix key, close behavior), Layout (minimum pane size, sidebar width, optional floating pane
  width and height, path visibility, auto-focus on hover, shortcut translation) and Appearance (text, border and accent base colors, six
  cursor styles, border corner style rounded/square): hovering a row immediately highlights its
  full width in bold base text (white by default), while the active row uses the accent color,
  and the description of the currently active setting is always shown inside the dialog at the
  bottom, directly above the footer separator, in the dimmer dialog text tone with a blank row
  above it when the screen height allows (wrapping to fit and updating as the active row changes;
  there are no hover/keyboard tooltips). Single-choice fields use a closed select box (`[ value ▾ ]`, `[ ■ value ▾ ]`
  with a true-color square swatch for the three color fields, or a one-cell cursor preview
  `[ ▮ value ▾ ]` for the cursor style) that opens a dropdown list with a `✓` marker,
  per-option color swatches or per-option cursor shape previews, scrolling for long color lists
  and localized labels (custom `#rrggbb` values stay as an extra option and show their actual
  color swatch); saving from the UI writes `config.toml` preserving comments and applies
  immediately. Dialogs have 1-cell horizontal padding and body-only vertical padding: one blank
  row below the top border and one blank row after the last body content/error immediately
  before the footer separator (both collapse on short screens), collapsible group gaps on short
  screens (fitting 80×24). The footer is exactly a separator (`├───┤`), the plain-text localized
  **Save** / **Cancel** buttons directly below it (no bracket labels; click rects match the label
  width) and the bottom border directly below the buttons, with no blank padding row inside the
  footer. The contextual hint line is dimmed outside the dialog, directly under its bottom
  border; opening any dialog dims the rest of the screen behind it. The rename dialogs have no
  label row, start empty with the previous displayed title/name shown dimmed as a placeholder,
  and saving an empty value is a no-op that keeps the existing title and sends nothing.
* **Toasts** — top-right bordered boxes (corners follow `border_style`) at least 3 rows tall and 16–48 columns wide
  (newest at the top, stacked downward, bounded by the screen), with wrapped text, a transparent
  background and an accent-colored right border column including the right corners; an info,
  warning or error message is colored from the derived text/accent tokens. Clicking a toast
  dismisses it; toasts that cannot fit a 3-row box on a short screen are not shown.
* **Persistence & recovery** — debounced atomic `state.json` (a failed debounced write stays
  dirty and is retried after 5 seconds); detaching or losing the client keeps the server and
  shells alive; after a crash or reboot the layout, floating geometry, z-order, titles, active
  workspace/tab/pane, pane working directories and optional pane startup commands (with their
  per-pane delays) are restored with fresh shells.
* **Contextual hint bar** — a one-row bar at the bottom of the screen shows localized keyboard shortcut
  hints for the current context (focused pane, sidebar, tab bar, workspace or menu; mouse hints are omitted); shortcut
  key chords use the base text color while descriptive labels and separators use dim text
  tokens. Layout reserves the row, and the bar updates with the active language and configured
  prefix. Floating toasts are drawn in the top-right corner of the screen. While a dialog is
  open the bottom bar stays empty and the dialog's hints (including dropdown controls when a
  list is open) are drawn under the dialog border with the same text-colored key chords.
* **Help button & full help dialog** — a `?` button at the right end of the tab bar opens a
  large scrollable modal **Help** / **Справка** guide (up to 96×27 cells, filling 80×24 when
  available) describing how to use the application. Its information is split across horizontal
  tabs - General, Workspaces, Tabs, Panes, Mouse, Dialogs, Menus - rendered as padded text
  blocks without separator lines or underlines and switched by clicking a tab or with
  `Tab`/`Shift+Tab` and `←`/`→`. The active tab is filled with the accent color and contrasting
  bold text; hovering another tab fills it with a dimmer accent shade, while inactive tabs are
  plain dim text with one cell of padding on each side inside their fill. Each tab is
  independently scrollable (wheel, `↑`/`↓`, `PageUp`/`PageDown`, `Home`/`End` and its
  scrollbar) and resets scroll on switch. The layout separates sections with blank rows, styles tab/section headings
  in accent bold, wraps paragraphs in the base text color (white by default) with no left
  indent, and indents shortcut rows where the bold key chord is white and its description uses
  the dimmer text tone. Every prefix command and dialog/menu key is localized with the configured
  prefix, and the footer has a right-aligned **Close** button. The settings screen shows the
  dimmed description of the active setting inside the dialog above the footer with a blank row
  above it; there are no tooltips, and hovering only highlights the row. Scrollable dropdown
  lists and the help list draw fram-interface scrollbars (never on terminal panes): a continuous half-block `▐`
  track in the dimmed border color with a brighter border-colored `▐` thumb. The scrollbar is
  mouse-usable: click the track to jump, drag the thumb to scroll, and use the wheel over the
  list. Dialog hint lines fit the dialog's inner width, are centered for settings, and show a
  clickable `…` when hints overflow; clicking the ellipsis (or scrolling the hint line) moves
  between pages to reach the hidden hints. The bottom screen hint bar uses the same paging.
* **Localization** — all UI strings go through one small `i18n` module with complete English and
  Russian dictionaries; switching language is live and never needs a restart.
* Deliberately **not** included: plugins, WASM, built-in web client, user-installable theme
  packs, marketplaces, network/remote sessions, agent detection, built-in editor, extra languages
  beyond en/ru, and Linux support.

## Requirements

* **Rust 1.88+** (edition 2024), only needed when building from source; the prebuilt Windows and
  macOS releases installed through Scoop or Homebrew do not require Rust.
* **macOS** (primary development platform) — uses Unix domain sockets, `setsid`, `/bin/zsh` or
  `$SHELL`.
* **Windows 10/11** with ConPTY - the Windows x86_64 release bundles modern Windows Terminal
  ConPTY (`conpty.dll` and `OpenConsole.exe`, version 1.25 preview, MIT) next to `fram.exe`;
  Windows Terminal is strongly recommended as the outer terminal. If the bundled files are
  absent, fram falls back to the inbox ConPTY. Legacy `conhost` may degrade (see
  [Platform differences and limitations](#platform-differences-and-limitations)).
* A modern terminal emulator with SGR mouse reporting and focus events
  (macOS Terminal/iTerm2/Ghostty/Kitty/WezTerm, Windows Terminal); kitty keyboard protocol
  support (Kitty/Ghostty/WezTerm/Alacritty/iTerm2) is needed to distinguish `Shift+Enter` and
  to deliver lone Ctrl press/release events for live context-menu labels and active title-drag
  docking previews. Out-of-screen drag coordinates (including wrapped negative unsigned values)
  are interpreted as signed for floating-pane dragging, docking, release and title detach.

## Installation

### Scoop (Windows)

Install the latest Windows release with [Scoop](https://scoop.sh/):

```powershell
scoop bucket add fram https://github.com/qijyc101/fram
scoop install fram
```

Or install directly from the manifest without adding the bucket:

```powershell
scoop install https://raw.githubusercontent.com/qijyc101/fram/main/bucket/fram.json
```

Update and uninstall using the standard Scoop commands:

```powershell
scoop update fram
scoop uninstall fram
```

Scoop adds `fram.exe` to your `PATH`. Every release publishes
`fram-v<version>-windows-amd64.zip` together with a matching `.sha256` checksum on the
[Releases](https://github.com/qijyc101/fram/releases) page; the manifest in
[`bucket/fram.json`](bucket/fram.json) is updated automatically by the release workflow. The
archive contains `fram.exe` with the bundled `conpty.dll`, `OpenConsole.exe` and
`CONPTY-LICENSE.txt` flat next to it.

### Homebrew (macOS)

Install the latest macOS release (Apple Silicon or Intel) from this repository's Homebrew tap:

```sh
brew tap qijyc101/fram https://github.com/qijyc101/fram
brew install qijyc101/fram/fram
```

If Homebrew asks for explicit formula trust, approve it with:

```sh
brew trust --formula qijyc101/fram/fram
```

Update and uninstall:

```sh
brew upgrade qijyc101/fram/fram
brew uninstall qijyc101/fram/fram
```

Every release publishes `fram-v<version>-macos-arm64.tar.gz` and
`fram-v<version>-macos-x86_64.tar.gz` with matching `.sha256` checksums on the
[Releases](https://github.com/qijyc101/fram/releases) page; the formula in
[`Formula/fram.rb`](Formula/fram.rb) is updated automatically by the release workflow.

### Build from source

```sh
cargo build --release --locked
./target/release/fram          # attach; starts the detached server on first use
# or, for a debug build:
cargo run
```

The build produces one binary (`target/release/fram`, `fram.exe` on Windows). On Windows
x86_64 `build.rs` also copies `vendor/conpty/win-x64/conpty.dll` and `OpenConsole.exe` flat next
to `fram.exe` in the Cargo profile directory (a no-op on other targets); `portable-pty` loads the
first `conpty.dll` it finds next to the executable and falls back to the inbox ConPTY if absent.
`fram` with no subcommand (or `fram attach`) connects to the server for the current user,
starting a detached server if none is running, and opens the TUI.

## CLI

| Command | Description |
| --- | --- |
| `fram` | Attach to the running server, starting one if needed (same as `fram attach`). |
| `fram attach` | Attach explicitly. |
| `fram ls` | Print server status: pid, version, protocol, uptime, attached client, workspaces, tabs and panes. Exits with status 1 when no server is running. |
| `fram kill` | Stop the server and terminate its shells. |
| `fram --version` | Print the version. |
| `fram __server` | Hidden: run the server in the foreground (used internally and by tests). |

## Using fram

### Keyboard

All key chords go to the focused pane except the configured prefix chord (default `Ctrl+b`).
With no focused pane, keys are dropped; prefix commands still work. Settings are opened from
the context menu (**Settings**). Clicking pane content, a pane frame or a floating title focuses
that pane; clicking empty workspace, tab bar, sidebar or a tab clears focus. An inactive pane's
first left click focuses/raises it and is consumed (drag/move/release of that gesture are
ignored), except a press on a floating pane's title text, which raises and focuses the pane and
starts moving it immediately; click again to act in the now-focused pane.

| Keys | Action |
| --- | --- |
| *(any other key)* | sent to the focused pane (Ctrl+C, Ctrl+W, Ctrl+Z, Tab, Alt+… are never intercepted) |
| `Ctrl+b` | prefix key (configurable); press `Esc` after it to cancel |
| `Ctrl+b` `c` | new tab in the active workspace |
| `Ctrl+b` `w` | new workspace dialog (path + optional name) |
| `Ctrl+b` `%` | split the focused pane to the right |
| `Ctrl+b` `"` | split the focused pane downward |
| `Ctrl+b` `f` | make the focused tiled pane floating; tile the focused floating pane back; create a new floating pane when no pane is focused |
| `Ctrl+b` `z` | toggle transient zoom for the focused tiled or floating pane (same as **Zoom pane** / **Unzoom pane** in its context menu) |
| `Ctrl+b` `m` | toggle minimize for the focused floating pane: minimize it to a compact `[title]` chip, or restore it if already minimized (silent no-op for a tiled pane or no focused pane; **Minimize floating** / **Свернуть плавающую**) |
| `Ctrl+b` `x` | close the focused pane (asks for confirmation when the pane is configured; the last tiled pane is rejected by the server) |
| `Ctrl+b` `←` `→` `↑` `↓` | focus the pane in that direction |
| `Ctrl+b` `[` / `]` | previous / next tab (wraps around) |
| `Ctrl+b` `1`…`9` | select a tab of the active workspace by index |
| `Ctrl+b` `d` | detach (server and shells keep running when `on_close = "detach"`) |
| `Ctrl+b` `s` | open the settings screen |
| `Ctrl+b` `Ctrl+b` | send the prefix chord literally to the pane |

Second keys after the prefix do not accept Ctrl/Alt/Super; Shift is ignored for character keys
(so `%`, `"` and uppercase letters work on any layout). Unknown prefix keys show a localized
info toast.

With `translate_hotkeys = true` in the settings, chords containing Ctrl, Alt or Super are
translated from the Russian (ЙЦУКЕН) keyboard layout to the Latin keys on the same physical
keys (for example `Ctrl+ч` → `Ctrl+x`, `Ctrl+с` → `Ctrl+c`) before prefix matching, terminal
forwarding and the legacy Windows `Ctrl+V` paste fallback. Plain Cyrillic typing and
Shift-only input are never translated. The setting is off by default.

When the inner application enables kitty keyboard protocol disambiguation (the client requests
keyboard disambiguation, event types, alternate keys and all-key reporting from the outer terminal
on Unix), modified Enter chords are forwarded unambiguously: `Shift+Enter` becomes `ESC [ 13 ; 2 u`, `Alt+Enter` `ESC [ 13 ; 3 u` and
`Ctrl+Enter` `ESC [ 13 ; 5 u`; plain `Enter` stays `CR`. Without the inner protocol request the
classic `CR` / `ESC CR` encodings are kept.

On Windows, VT input accepts F1 through F24, including `CSI 42~` through `CSI 45~`
for F21 through F24. Unmodified F1 through F4 are sent to panes as SS3 sequences.

On Windows, when a pane's console application enabled virtual terminal input (for example
lazygit/tcell), a plain `Escape` is forwarded as the kitty sequence `ESC [ 27 u` (modified Escape
as `ESC [ 27 ; <modifier> u`). ConPTY delivers a lone raw ESC byte there as an unterminated VT
input record that such parsers can swallow instead of treating it as the Escape key. Legacy
console panes keep the raw ESC byte.

Bracketed paste is enabled on the outer terminal. Pasted text is forwarded only to the focused
pane and is dropped while a dialog or context menu is open (wrapped in
`ESC [ 200 ~` … `ESC [ 201 ~` when the inner application enabled bracketed paste, otherwise as
raw text). On Windows the client enables console raw VT input (`ENABLE_VIRTUAL_TERMINAL_INPUT`),
switches the console input code page to UTF-8 (`CP_UTF8`) and enables Win32 input mode
(`ESC [ ? 9001 h`) and parses raw VT bytes itself: real bracketed-paste markers arrive from the
outer terminal with UTF-8 body text (including an empty `ESC [ 200 ~` `ESC [ 201 ~` packet
for an image-only clipboard), pasted Win32 input records for Enter/Tab inside the body are
mapped to `\r`/`\t`, and line endings are normalized to `\n` before paste gating. Paste bodies have no short timeout; ambiguous incomplete prefixes outside
a paste (a lone `Esc`, partial UTF-8 or partial CSI/SS3 sequence) wait 20 ms before being
flushed as literal input. Unix keeps relying on crossterm `Event::Paste`. In a legacy Windows
console (raw input mode, where the terminal does not send a paste event), `Ctrl+V` or
`Ctrl+Shift+V` arriving as a key chord is forwarded as clipboard text when the focused pane
enabled bracketed paste and the clipboard holds non-empty text (the chord is recognized after
`translate_hotkeys` translation, so only Latin `Ctrl+V`/`Ctrl+Shift+V` qualifies and
`translate_hotkeys` alone decides Russian-layout shortcut translation); otherwise the chord is
forwarded unchanged. Pane applications copy text through OSC 52 stores on Windows, which the
server writes to the system clipboard; OSC 52 load stays disabled on every platform, and Unix
keeps OSC 52 fully disabled. Clipboard text is never logged.

### Mouse

| Action | Effect |
| --- | --- |
| left click pane border, floating title text, floating border/content (visible clipped cells only) | focus the pane; floating panes rise to the top. On an inactive pane, a non-title click only focuses/raises it, while a floating title press raises/focuses and starts moving at once; double-clicking the floating title text toggles zoom |
| left drag a tiled pane's title text by at least 2 cells | detach the pane into a floating pane at the pointer (signed workspace-relative coordinates, including outside the workspace), preserving pane id, runtime and content; only a left press on the rendered title glyph cells starts this drag; a shorter click only focuses; the last tiled pane of a tab is not detached; if `floating_width`/`floating_height` are configured the detached pane takes those clamped sizes instead of its tiled size |
| left click / drag shared divider or internal divider junction | focus the pane under the pointer and resize the adjacent panes (per-mille ratio, minimum pane sizes enforced); dragging an internal junction (perpendicular horizontal/vertical split bands meeting at a T or 2x2 center, including nested splits) resizes all genuinely incident split ratios from the same pointer with per-split minimum-size clamps — at a T junction both perpendicular bands are grouped across the junction neighborhood, and at an aligned four-pane 2x2 center all incident bands resize all four panes together, while staggered or unrelated junctions stay independent; outer workspace boundaries are non-interactive; in a vertical split the upper band row resizes the split, while the lower pane's non-title top border cells resize the shared horizontal divider upward; the lower pane's title text cells start a title drag/click instead |
| hover an interactive pane boundary, divider or title glyph cells | highlights only the exact interactive side/corner/edge or all full incident shared divider bands and corners of a junction (both perpendicular bands at a T, all incident bands at a 2x2 center) with one junction-wide color — the focused accent hover when any incident divider borders the focused pane, otherwise the inactive base-border hover; a single shared divider uses the focused accent hover when it borders the focused pane, otherwise the inactive base-border hover; title glyph cells highlight only when title interaction is available; outer non-interactive workspace boundaries never highlight |
| active border/divider drag highlight | the dragged side/corner or all full incident shared divider bands stay highlighted for the whole drag (updating with geometry, even when the pointer leaves the border) in the bright accent `border_drag_hover` token, and clear on release, cancel or reset |
| hover a pane with `auto_focus = true` | moving the pointer into a different pane focuses it (when disabled, the default, hover never changes focus) |
| hover an enabled context-menu item | highlights the full row with brighter accent bold text on a transparent background; right-aligned shortcut hints use a slightly dimmer derived color |
| hover a settings row | immediately highlights the full row in bold base text (white by default), while the active row keeps its accent style; the description at the bottom of the dialog still describes the active field, not the hovered row |
| choose **Close** in the floating context menu | close the floating pane (the tab keeps its tiled pane); asks for confirmation when the pane is configured (default **No**; closes directly when default); tile back from the floating menu, `Ctrl+b f` or `Ctrl`-dragging the rendered floating title text to a dock target |
| `Ctrl+b m` (focused floating pane) or choose **Minimize** in a floating pane's context menu | minimize the floating pane to a compact `[title]` chip at the right side of the bottom bar; its shell keeps running; toggling `Ctrl+b m` restores an already-minimized focused floating pane (clamping offscreen geometry inside the current workspace near its nearest edge; silent no-op for a tiled pane or no focus) |
| double-click a tiled or floating pane title (or choose **Zoom pane** / **Unzoom pane** in its context menu) | toggle a transient zoom: the pane fills the workspace with a localized ` ZOOM ` / ` ЗУМ ` badge (at the top-right of a tiled border, or anchored at the right end of the floating top border); all other panes/dividers/minimized chips are hidden; toggling again or any tab/workspace switch or structural layout change restores the prior layout; single-pane tabs and minimized floating chips cannot zoom |
| double-click floating title text | toggle zoom for the floating pane (it never minimizes); while zoomed, side/corner resize is suppressed (no-op geometry) and leaves the saved floating geometry untouched, while the title zoom toggle remains; double-clicking a minimized chip is absorbed to avoid opening two panes as the bar reflows |
| left click a minimized `[title]` chip in the bottom bar | restore the pane and bring it to the front (same shell), clamping its geometry fully inside the current visible workspace near the nearest edge if it was partially or fully offscreen (no-op when already inside); the chip width matches its displayed title, capped at 28 cells with ellipsis and one-cell gaps between chips |
| right click a minimized `[title]` chip | open that floating pane's context menu with **Restore** (without focusing it first) |
| left drag floating rendered title text | move the pane without clamping it to the workspace, letting it extend partially or fully beyond any side or corner (signed workspace-relative `x`/`y`; only visible clipped cells are drawn and hit-testable, and a fully offscreen frame draws nothing); only the rendered title glyph cells move — blank top border, dashes, corners and sides do not; plain drags without Ctrl never preview or dock. Holding Ctrl after the drag has moved enables docking while the pane keeps following the pointer: a live destination preview reflows the existing tiled panes and marks the incoming slot; a stationary Ctrl press or click before motion creates no candidate. With Ctrl held, a pointer in the workspace's outer 1-cell strip (Left `x <= ws.x`, Right `x >= ws.right() - 1`, Top `y <= ws.y`, Bottom `y >= ws.bottom() - 1`; points outside on that side count) resolves a workspace edge first — nearest boundary with fixed Left, Right, Top, Bottom tie order, regardless of any tiled pane under the pointer and with no floating-frame proximity check — so Right (and every edge) is reachable from the last workspace column or outside the screen (permissive whole-root wrap). Only a pointer strictly inside the workspace interior over a tiled pane picks a pane-relative split: its aspect-normalized quadrant picks a side (Left/Top insert before, Right/Bottom after) whose post-split layout meets the minimum pane sizes (the secondary side is tried as fallback), also with no frame proximity check. Releasing with Ctrl still held and a stored preview tiles into that exact slot (even at different release coordinates); releasing Ctrl clears the preview live; otherwise the pane stays floating at its moved geometry and the preview clears, or auto-minimizes to its bottom-bar chip when its full frame has no intersection with the visible workspace (touching a boundary counts outside; even when Ctrl was held without a stored candidate) while preserving its offscreen geometry and shell. Zoomed drags suppress preview and geometry, and border/corner resize drags never preview or dock even with Ctrl |
| left drag floating border / corner | resize any of the four sides or corners — top border upward with the bottom anchored, and diagonal two-axis corner resizing — within `min_pane_width` / `min_pane_height` and workspace bounds; resizing a partially offscreen pane snaps/clamps it fully inside the workspace on the first resize; suppressed while zoomed |
| left click tab / sidebar workspace | select it on release and clear pane focus (the press alone does not select, so dragging from a truncated strip or sidebar list starts without recentering it; dragging an inactive item makes it active on the first actual reorder; the sidebar session dot is part of the unchanged workspace hit target) |
| left click empty workspace, tab bar or sidebar | clear pane focus |
| left drag the sidebar's rightmost column | resize the sidebar live (saved to `config.toml` on release); drag to the far left (4 columns or fewer) to collapse it; this edge keeps priority over workspace item drags |
| left click the `›` / `‹` arrow at the left of the tab bar | expand a collapsed sidebar to the standard width `24` and save it to `config.toml`, or collapse the visible sidebar without changing its saved width |
| left drag a tab | reorder tabs live within the active workspace (no cross-workspace moves); the target follows the nearest visible tab, dragging one cell past the dragged tab's left/right edge steps one slot at a time across truncated tab strips, and dragging the first/last tab past its outer edge is a no-op; release ends the drag; the dragged tab becomes active (and pane focus clears) on the first real reorder if it was inactive, while dragging the already active tab preserves its focus |
| left drag a sidebar workspace | reorder workspaces live up/down in the sidebar; the target follows the nearest visible item, dragging past the dragged item's top/bottom edge steps one slot at a time in a truncated sidebar, and dragging the first/last workspace past its outer edge is a no-op; the dragged workspace becomes active (and pane focus clears) on the first real reorder if it was inactive, while dragging the already active workspace preserves its focus |
| middle click tab | close that tab (asks for confirmation when the tab has a custom title, more than one pane or configured pane metadata; closing the last tab of a workspace shows an error toast) |
| left click a tab's close button `✕` | close that tab with the same confirmation rules as middle click (the press is handled locally and not forwarded) |
| left click `+` on the tab bar | menu: new tab, new floating pane |
| left click `?` at the right of the tab bar | open the full help dialog with horizontal tabs (General, Workspaces, Tabs, Panes, Mouse, Dialogs, Menus) and all prefix commands, dialog/menu keys; click a tab or press `Tab`/`Shift+Tab`/`←`/`→` to switch tabs; `↑`/`↓`, `PageUp`/`PageDown`, `Home`/`End`, the wheel and its scrollbar—click the track or drag the thumb—scroll the active tab; a scrollbar appears on the right while it overflows; `Esc`/`Enter`, **Close** at the bottom right, or clicking the backdrop outside the dialog closes it |
| right click tiled pane border (including a lower pane's title text in a vertical split) | pane menu: split right, split down / make floating / zoom pane (or unzoom pane while zoomed) / rename…, set startup command…, restart shell, close pane (asks for confirmation when configured) / settings, exit |
| right click floating title text, border or minimized chip | floating pane menu: tile back / minimize (or restore when minimized) / zoom pane (or unzoom pane while zoomed) / rename…, set startup command…, restart shell, close pane (asks for confirmation when configured) / settings, exit |
| right click tab | tab menu: rename tab…, move left, move right, restart all, close tab (asks for confirmation when needed) / settings, exit (move left/right are disabled on the first/last tab respectively and never move a tab to another workspace) |
| right click sidebar workspace | workspace item menu: rename workspace…, move up, move down, stop all sessions, remove workspace / settings, exit (move up/down are disabled on the first/last workspace; stop all sessions is disabled while the workspace has no running sessions; stop all sessions and remove workspace always ask for confirmation) |
| right click sidebar empty area, empty workspace | context menu for that region (including settings and exit); the empty-workspace menu creates a split pane or a floating pane at the click point |
| right click focused pane content | forwarded to the application inside the pane when mouse reporting is enabled and Alt is not held; otherwise nothing happens (no fram menu, not forwarded) |
| right click inactive pane content | opens that pane's context menu (pane or floating pane) without focusing it and without forwarding |
| click a toast (top-right box) | dismiss it |
| left click a settings row / dialog button | focus the row, open its dropdown (clicking an option commits it) or activate the button (confirmation dialogs: **Yes** accepts, **No** cancels); any click outside an open list while still inside the dialog closes the list and is consumed, while clicking the dimmed backdrop outside the dialog closes every dialog like **Cancel** / **No** / **Close** |

Context menus open with their **top-left corner at the click point**; near the right or bottom
screen edge the menu flips left/up and is always clamped fully inside the screen. Menus may
overlap pane content. Every menu has a localized **title** embedded in its top border
(`╭─ Pane ─────────╮` rounded or `┌─ Pane ─────────┐` square), **semantic separators** between groups (`├───────┤`, drawn with the same
border color token, without dimming), a **Settings** item with hint `Ctrl+b s` (the configured
prefix plus `s`) that opens the settings screen, and an **Exit** item with hint
`Ctrl+Click` that detaches only the client unless activated with Ctrl held, in which case
it sends `Command::Quit` and stops the server. Other items show right-aligned **shortcut hints**
on item rows (`Ctrl+b %`, `Ctrl+b "`, `Ctrl+b f`, `Ctrl+b z`, `Ctrl+b m`, `Ctrl+b x`, `Ctrl+b c`, `Ctrl+b w`,
`Ctrl+b s`) reflecting the configured prefix, but only when the shortcut performs the same action
in that context: pane-target shortcuts appear only when the menu targets the currently focused
pane (not on inactive pane menus or minimized-chip menus, since right click does not focus them),
**New floating pane** shows `prefix f` only when no pane is focused, **Minimize** / **Restore**
in a floating pane menu shows `prefix m` only when the target pane is focused, and **Zoom pane**
hides its hint when the target pane cannot zoom (a single-pane tab or a minimized floating chip;
the bottom hint bar likewise omits zoom when the focused pane cannot zoom). Restart items show `Ctrl+Click` when
a targeted pane has a startup command. Prefix shortcuts also work while a menu is open: they
close the menu and run their normal focused-pane action (a pending prefix can still be cancelled
with `Esc` while the menu stays open). Holding Ctrl while a menu is open (tracked from mouse
and key modifier state, including lone Ctrl press/release events under the kitty keyboard
protocol) live-updates **Restart shell** / **Restart all** to **Restart shell without command** /
**Restart all without command** and **Exit** to **Exit and stop server**, keeping the selection/hover row and re-placing
the resized menu at its original anchor. Move items (**Move left** / **Move right** in the tab
menu, **Move up** / **Move down** in the workspace item menu) sit directly after the rename item,
carry no shortcut hint, keep their actions while disabled at the first/last boundary, and never
add extra separators; both menus still fit 80×24. **Stop all sessions** in the workspace item
menu carries no shortcut hint and is disabled while the workspace has no running sessions
(`running_workspaces`). Activating either restart with Ctrl held (or
Ctrl+Click / Ctrl+Enter) sets `skip_startup: true` once; Shift does not. Keyboard navigation
(`↑`/`↓`, `Enter`/`Space`, `Esc`) and mouse hover skip separators and disabled rows; clicking a
separator, border or padding (or a disabled move item) keeps the menu open, while clicking
outside or right-clicking closes it.

#### Mouse routing inside pane content

Pane frames, floating title text and borders, split dividers, tabs, the sidebar and empty
workspace belong to fram. Everything inside a pane's content rectangle belongs to the terminal
application, but only when that pane is focused:

* **Focus gating**: an inactive pane's left click only focuses it (and raises it if floating)
  and consumes the press, drag, motion and release of that gesture, except a press on a floating
  pane's title text, which raises/focuses the pane and starts moving it immediately. Once
  focused, terminal mouse events route normally. With `auto_focus = true`, moving the pointer into a different pane
  focuses it once per pane entry (the pointer leaving all panes resets the hover state). The
  client forwards pointer motion only over the focused pane and only
  when the application enabled `1003` motion reporting; other hover highlighting never sends
  anything to the server.
* **Right click**: on the focused pane it follows the reporting/Alt rules below. On an inactive
  pane it opens that pane's context menu without focusing or forwarding.
* **Mouse reporting enabled** (the inner application turned on `DECSET 1000`, `1002` or `1003`):
  clicks, drags, motion, wheel and right clicks are encoded and written to the pane's PTY.

  | Reporting mode | Events sent |
  | --- | --- |
  | `1000` (click) | press, release and wheel (all buttons) |
  | `1002` (drag) | above + drag with the held button |
  | `1003` (motion) | above + pointer motion without a button |

  Encodings, in priority order: **SGR `1006`** (`ESC [ < Cb ; x ; y M` press/drag/move/wheel,
  final `m` for release; `x`/`y` are 1-based content-local cell coordinates), **UTF-8 `1005`**
  (`ESC [ M` + button byte + UTF-8 codepoints `x+32`, `y+32`), otherwise **legacy X10**
  (`ESC [ M` + `Cb+32`, `min(x,223)+32`, `min(y,223)+32`; release is button code `3`,
  regardless of the button). Button codes: left 0, middle 1, right 2, wheel up 64, down 65,
  left 66, right 67; motion adds 32; modifiers add Shift 4, Alt 8, Ctrl 16 (Super is ignored).
  `DECSET 1001` is not tracked by the emulator (applications should use 1000/1002/1003);
  `DECSET 1015` (urxvt) is not supported by `alacritty_terminal` 0.26 and applications that
  enable it without 1006/1005 fall back to the legacy X10 encoding.
* **Alt override**: holding **Alt** while clicking, dragging, moving or right-clicking inside
  pane content makes the event terminal-local — it is never forwarded to the inner application.
  **Wheel events are the exception**: when mouse reporting is enabled, wheel up/down/left/right
  with any modifiers (including Alt) are always reported to the application so Alt+wheel
  gestures such as horizontal scrolling work inside panes.
  On macOS, whether Option/Alt is reported in mouse events depends on the terminal emulator
  (iTerm2, Kitty, WezTerm, Ghostty and Windows Terminal report it; Terminal.app may not, and
  Option may also be used for character composition depending on its "Option as Meta" setting).
* **Wheel**:
  * primary screen (local): scrolls the scrollback history by 3 lines per notch;
  * alternate screen, event local: if the application enabled alternate scroll (`DECSET 1007`),
    three arrow keys per notch are written to the PTY (`ESC [ A`/`ESC [ B`, or `ESC O A`/
    `ESC O B` while application cursor keys `DECCKM` are active); otherwise the wheel is ignored;
  * primary or alternate screen with mouse reporting on: the wheel is forwarded as mouse
    buttons 64/65/66/67 with its modifier bits (Shift/Alt/Ctrl) like any other reporting event.
  * Windows Codex CLI compatibility (tested with 0.179.0): ConPTY can hide native mouse
    capture. When fram sees the paired bracketed paste and Win32 input mode queries, it
    forwards vertical wheel events to the focused pane as SGR mouse reports. This fallback
    stops when the application adds lines to terminal history (as with `codex --no-alt-screen`)
    or disables bracketed paste. Hold `Alt` to use local scrolling during the fallback.
    Explicit mouse reporting always takes precedence.
* **Selection** (local, visual only): press starts an anchor and clears the pane's previous
  selection; drag extends a simple linear selection between the anchor and the pointer (clamped
  to the pane content, also across scrollback while scrolled back); release finalizes it.
  Selected cells toggle the reverse-video attribute instead of swapping foreground and
  background colors (so highlighting stays visible even when terminal defaults are transparent),
  and selection changes force a full repaint. A **plain click without dragging only clears the
  selection**. Selecting while scrolled back keeps the selection attached to the history lines.
  Typing into the pane clears its selection. Text selection is visual only (nothing is copied);
  fram has no copy shortcuts of its own (applications copy through OSC 52 on Windows), while
  clipboard paste is forwarded as described below.
* **Right click in focused pane content**: when mouse reporting is enabled and Alt is **not**
  held, the click (and release) is encoded and forwarded to the inner application. In every other
  case (reporting off, or Alt held) right click does nothing — it neither opens a fram menu nor
  reaches the application. Right click on an inactive pane's content opens that pane's menu
  instead (without focusing or forwarding). Horizontal wheel and pointer motion outside `1003`
  are not sent to applications.
* **Clipboard paste / OSC 52**: bracketed paste is negotiated with the outer terminal, and only
  the focused pane receives pasted text; paste is dropped while a dialog or context menu is
  open (wrapped in `ESC [ 200 ~` … `ESC [ 201 ~` when the inner application enabled bracketed
  paste, otherwise as raw text). On Windows the client enables console raw VT input
  (`ENABLE_VIRTUAL_TERMINAL_INPUT`), switches the console input code page to UTF-8 (`CP_UTF8`)
  and enables Win32 input mode (`ESC [ ? 9001 h`), and parses raw VT bytes itself. Bracketed
  paste arrives from the outer terminal as real `ESC [ 200 ~` … `ESC [ 201 ~` markers with
  UTF-8 text in between (including an empty packet for an image-only clipboard, so
  bracketed-paste-aware applications such as opencode can read the clipboard image themselves);
  Win32 input records for pasted Enter/Tab inside the body are
  mapped to `\r`/`\t`, line endings are normalized to `\n`, literal `Esc` bytes inside the body
  are preserved unless they complete the end marker, and no paste markers leak into key
  events. Paste bodies have no short timeout; an incomplete ambiguous prefix outside a paste
  (lone `Esc`, partial UTF-8 or partial CSI/SS3) waits 20 ms before being flushed as literal
  input. The same parser handles text/control bytes, legacy CSI/SS3 key sequences with
  modifier parameters, Win32 input mode key records (`ESC [ Vk;Sc;Uc;Kd;Cs;Rc _`: decimal
  fields, key releases ignored, repeat counts capped at 32, Ctrl+letter codes mapped from the
  virtual key, Unicode/layout characters taken from Uc, UTF-16 surrogate pairs combined,
  AltGr as Alt+Ctrl; no hardcoded keyboard-layout tables), SGR 1006 mouse reports and focus
  events. Unix keeps relying on crossterm `Event::Paste`. Pastes then pass the normal client
  paste gating (dropped while a dialog or context menu is open; a focused pane is required)
  and the server's `InputEvent::Paste` handling. `Win+V` is handled entirely by the outer
  terminal's clipboard history. In a legacy Windows console (raw input mode), `Ctrl+V` /
  `Ctrl+Shift+V` received as a key chord for a bracketed-paste pane reads the system clipboard
  text and forwards it as a paste when non-empty; otherwise the chord is forwarded unchanged,
  and only Latin `v`/`V` matches after optional `translate_hotkeys` translation. Pane
  applications copy through OSC 52 stores on Windows and the server writes the text to the
  system clipboard; OSC 52 load is ignored on every platform, and Unix keeps OSC 52 stores
  ignored too. Clipboard text is never logged.
* **Focus events**: when the application enabled `DECSET 1004`, client focus gained/lost sends
  `ESC [ I` / `ESC [ O` to the focused pane (focus changes are not reported while a dialog is
  open). Bracketed-paste mode (`DECSET 2004`) is tracked in pane modes to wrap forwarded pastes.

### Contextual hint bar

The bottom screen row is a one-row hint bar (the layout reserves it: the workspace is three rows
shorter than the screen — 2-row tab bar plus hint bar — and the sidebar one row shorter; toasts
are drawn top-right over the screen). It shows localized keyboard shortcut hints with the
configured prefix for the active context (mouse gestures are deliberately not advertised):

* **Pane** when a pane is focused (new tab, splits, floating/tile back, close, focus, tab switch,
  detach, settings; **Minimize floating** appears only while the focused pane is floating);
* **Sidebar**, **Tab bar** or **Workspace** when no pane is focused, selected by the last clicked
  UI area (workspace also when clicking the hint bar or empty workspace);
* **Menu** while a context menu is open.

While a dialog is open the bottom bar is empty (and dimmed as part of the modal backdrop); the
dialog's own hints are drawn on the row directly below the dialog's bottom border with key
chords in the base text color, constrained to the dialog's inner width. That hint line switches
to dropdown controls (choose / confirm / close) while a settings select list is open. Labels
come from the English/Russian dictionaries. When the hints do not fit, the line shows an `…`
indicator: clicking it (or using the wheel over the hint row) moves to the page with the hints
that did not fit and back; the bottom desktop hint bar uses the same paging and truncates
cleanly on narrow terminals. The right side of the bottom bar holds compact minimized floating
pane chips (`[title]` per chip with one-cell gaps); the hint area shrinks to the remaining
left side, and while a pane is zoomed no minimized chips are shown. Settings hints are centered
inside the dialog width.

### Dialogs and settings screen

Workspace, tab and pane rename dialogs, the new-workspace dialog and the pane startup-command
dialog have text fields with typing, cursor movement, `Tab` to switch fields, `Enter` to submit
and `Esc` to cancel; invalid input shows a localized message next to the field and keeps the
dialog open. In every modal dialog (text dialogs, confirmation, settings and help), a left click
on the dimmed backdrop outside the dialog rectangle closes it exactly like the Cancel / No /
Close button (canceling without sending anything); the dialog's own hint row below the border
is part of its chrome and does not close it. Every active text input draws the configured cursor style (block, underline or beam,
static or blinking) via the same shared cursor renderer as terminal panes; placeholder text shows
the cursor on its first cell (block/underline over the placeholder glyph, beam replacing it with
`▏`), and a select field
shows no text cursor. While any dialog is open the entire screen behind it is uniformly dimmed
(explicit/ANSI colors scaled toward black plus SGR dim, transparent `Color::Reset` backgrounds
preserved) so the full-brightness dialog, its hint line and any open dropdown clearly stand out;
toasts remain undimmed. Dialogs are centered: 1 cell of horizontal padding inside the border and
1 blank body padding row after the top border and after the last body content/error row
(immediately before the footer separator; the vertical padding collapses on short screens),
group gaps between fields (collapsed first on short screens, then the vertical padding), and a
footer consisting of the separator (`├───┤`), the plain-text localized **Save** / **Cancel**
buttons directly below it (no brackets; click areas cover just the label text) and the bottom
border directly below the buttons — no blank row inside the footer. The rename dialogs have no
label row, their input starts empty with the previous displayed title/name rendered dimmed as a
placeholder, and saving empty input is a no-op that keeps the existing title and sends nothing.
The settings dialog fits 80×24 (23 rows including borders for a one-line active-field
description with its blank top gap and the 1-row hint below; a two-line description such as
Russian **On close** collapses the top gap to keep the full text and stay at 23 rows; with an
inline error the top gap and body padding collapse to keep all fields, the error row,
description, footer and hint on screen, and on short screens group gaps, body padding,
description gap and description lines collapse adaptively); it clamps cleanly on smaller
screens. Descriptions use greedy wrapping so the longest localized texts fit in at most two
rows at the dialog's inner width and are rendered in the dimmer `dialog_dim` tone. The settings
hint line is centered and drawn outside the dialog, directly below its bottom border (the
bottom hint bar stays empty while a dialog is open).
Clipboard paste is not available in dialogs or while a context menu is open.

The `?` button at the right end of the tab bar opens the full **Help** / **Справка** dialog: a
larger modal (up to 96×27 cells, 78×23 plus its hint row on 80×24) with a horizontal tab bar
(General, Workspaces, Tabs, Panes, Mouse, Dialogs, Menus) rendered as padded fills with no
separator lines, no text underline and no rule below the bar: the active tab has an accent
fill with contrasting bold text, a hovered tab gets a dimmer accent fill, and inactive tabs
are plain dim text, each fill reserving one cell of padding left and right. One blank row
separates the top border from the tab bar and another blank row separates the bar from the
scrollable body for the selected tab. Localized paragraphs are in the base text color (white by
default) with no left indent, section headings use the accent bold style, shortcut rows are
indented with bold white key chords and dimmer descriptions, and two blank rows separate
multiple sections in one tab (Panes contains Panes & splits
and Floating panes). Clicking a tab or using `Tab`/`Shift+Tab`/`←`/`→` switches tabs and resets
scrolling; `↑`/`↓`, `PageUp`/`PageDown`, `Home`/`End`, the wheel and the per-tab scrollbar
scroll the active tab. The hint line shows `↑/↓ Scroll · Tab Switch tab · Esc Close`, the footer
has a right-aligned **Close** button, and `Esc`, `Enter`, **Close**, or a backdrop click closes
the dialog.

A confirmation dialog titled **Confirmation** / **Подтверждение** guards the irreversible
actions: closing a pane with configured metadata (non-empty startup command, non-zero startup
delay, explicit `argv` or custom title), closing a tab with a custom title, more than one pane
or configured pane metadata, removing any existing workspace, and stopping all sessions of a
workspace. Its question wraps onto continuation body rows when needed (the long **Stop all
sessions** prompt spans two rows so the full sentence stays readable in 80×24), and it has the
footer buttons **Yes** / **No** (`Да` / `Нет`) — **Yes** in the left slot,
**No** in the right slot. **No** is selected by default and styled as the primary button; the
selected answer carries the primary style so keyboard selection is visible, while hovering
either button uses the shared hover foreground. The question text is **Are you sure you want to
close this pane?** / **Are you sure you want to close this tab?** / **Are you sure you want to
remove this workspace?** / **Are you sure you want to stop all sessions in this workspace?**
(Russian: **Вы действительно хотите удалить панель?** / **Вы
действительно хотите удалить вкладку?** / **Вы действительно хотите удалить воркспейс?** /
**Вы действительно хотите остановить все сессии в этом воркспейсе?**).
`←`/`→`, `Tab`/`Shift+Tab` and `↑`/`↓` switch the selection, `Enter` activates it (the default
**No** cancels without sending), `Esc` cancels, clicking **Yes** accepts and clicking **No**
or the backdrop outside the dialog cancels. The hint line under the dialog shows
`←/→ Choose · Enter Confirm · Esc Cancel` (localized; **Choose**/**Confirm** use
`hint.confirm.choose`/`hint.confirm.confirm`). A default single unconfigured pane or a
single-pane tab with the default title closes directly, and closing the last tiled pane of a
tab or the last tab of a workspace always goes straight to the server's guard (error toast);
the client never sends a confirmation-gated command until **Yes** is chosen. The **Stop all
sessions** workspace-menu item is disabled while the workspace has no running sessions
(`running_workspaces`), and the raw protocol `ClosePane`, `CloseTab`, `RemoveWorkspace` and
`StopWorkspaceSessions` commands stay immediate for compatibility.

The **Set startup command…** dialog (from the tiled or floating pane menu) is titled
**Startup command** / **Команда запуска**. It contains a prefilled command input under the
label **Runs on restore or restart** / **При восстановлении или перезапуске** (empty when
unset, showing the dim example placeholder **e.g. npm run dev** / **например: npm run dev**)
and a prefilled delay input labelled **Delay before running (ms)** /
**Задержка перед запуском (мс)** (showing the pane's stored delay, `0` by default). `Tab`,
`Shift+Tab`, `↑`/`↓` and clicking an input or its label switch the active field; `Ctrl+U`
clears the active field. **Save** / `Enter` trims surrounding whitespace, parses
the delay (empty means `0`, otherwise an integer from `0` to `60000`), sends
`SetStartupCommand` with the normalized command (or `None` when empty, clearing the stored
command) and `delay_ms`, and closes the dialog. Control characters or commands over 4096 UTF-8
bytes show a localized inline command error; non-numeric, negative or over-60000 delays show a
localized inline delay error, and either error keeps the dialog open. The command and delay are
saved for the next restore or restart. Saving leaves the running shell alone.
**Cancel** / `Esc` closes without changing the stored command or delay. **Restart shell**
and **Restart all** take effect immediately. If any targeted pane has a startup command,
the menu shows a **Ctrl+Click** hint. Hold `Ctrl` (not `Shift`) during activation—by
clicking or pressing `Enter`—to skip all targeted startup commands for that restart once; while
Ctrl is held the menu labels read **Restart shell without command** / **Restart all without
command**. On restore or restart, PowerShell, zsh and fish keep the saved command out of shell
history through the shell-aware startup plan (see
[Startup commands and restarting a shell](#startup-commands-and-restarting-a-shell));
`cmd.exe`, bash, sh and unknown/custom shells keep the existing post-delay PTY injection.

The settings screen (`prefix s`, for example `Ctrl+b s`, or the **Settings** context-menu item)
edits fields grouped into three sections (separated by a blank row on tall screens). Moving the
mouse onto a setting row immediately highlights the full row in bold base text (white by
default), while the active row uses the accent color; there are no tooltips. Instead, the description of
the currently active setting is always displayed inside the dialog at the bottom, directly
above the footer separator in the dimmer `dialog_dim` tone, with one blank row above it when
room allows (wrapped to the dialog's inner width; the gap collapses before the text on short
screens). Keyboard navigation and clicking a row change the active field and therefore its
description; hovering another row only moves the highlight and never changes the description. The hint line under the settings
dialog fits the dialog's inner width, is horizontally centered, and lists field navigation,
list, save and cancel (`Tab/↑↓ Field · Space List · Enter Save · Esc Cancel`), without the old
`Shift+? Hint` entry.

| Group | Field | Default | Range / values |
| --- | --- | --- | --- |
| General | Interface language | `en` | English / Русский (applied after saving) |
| General | Default shell | *(platform default)* | program path/name; empty = platform default |
| General | Prefix key | `C-b` | chord such as `C-a`, `A-Space` |
| General | On close | Detach | Detach / Quit server |
| Layout | Min pane width | `20` | integer `4..=200` cells |
| Layout | Min pane height | `5` | integer `2..=100` cells |
| Layout | Sidebar width | `24` | integer `8..=80` cells |
| Layout | Floating width | *(unset / off)* | optional positive integer cells; empty or `0` disables |
| Layout | Floating height | *(unset / off)* | optional positive integer cells; empty or `0` disables |
| Layout | Show workspace paths | Yes | Yes / No |
| Layout | Auto-focus on hover | No | Yes / No |
| Layout | Translate shortcuts RU to EN | No | Yes / No (`translate_hotkeys`) |
| Appearance | Text color | `white` | palette list or custom `#rrggbb` |
| Appearance | Border color | `gray` | palette list or custom `#rrggbb` |
| Appearance | Accent color | `cyan` | palette list or custom `#rrggbb` |
| Appearance | Cursor style | `block` | Block / Block (blinking) / Underline / Underline (blinking) / Beam / Beam (blinking) |
| Appearance | Border style | `rounded` | Rounded / Square (corners of all panes, dialogs, menus, dropdowns, toasts and tabs) |

Numeric fields accept only integers in their listed range: out-of-range or overflowing values
(for example `65536`, above the `u16` maximum) show a localized range error with the allowed
bounds, while non-numeric, negative or fractional input shows a number error.

Single-choice fields (language, on close, show paths, auto-focus, translate shortcuts, the three base colors, cursor style,
border style) are rendered as a closed select box `[ value ▾ ]`. The three color fields
additionally show a true-color square swatch (`■`) before the color name — `[ ■ Cyan ▾ ]` —
matching the actual configured color for palette names and custom `#rrggbb` values alike. The
cursor style field shows a one-cell preview of the selected cursor shape (a reversed block cell,
an underlined cell or the `▏` beam in the theme cursor color) — for example `[ ▮ Block ▾ ]` —
and `Space` or `Alt+Down` opens a dropdown list anchored below the field (flipping above or
clamping at screen edges and scrolling when the list is tall), with the current value marked by
`✓` and the highlighted option shown in a subtle hover style. Color lists show the 16 built-in
palette colors (canonical lowercase names stored in `config.toml`, labels localized) and draw
each option with its own true-color `■` swatch between the marker and the label; a custom
`#rrggbb` value is preserved and appears as a final extra option with its parsed-color swatch.
The cursor list shows all six styles, each with its own shape preview before the localized label
(static and blinking variants share the shape preview and are distinguished by the label).
Non-preview select lists have no swatches or previews; popup width reserves the preview column
for both color and cursor lists.

Settings keys: `↑`/`↓` or `Tab`/`Shift+Tab` move between fields (wrapping) and close any open
list without committing, updating the active-field description above the footer; on a closed
select, `Space`/`Alt+Down` opens the list; inside an open list, `↑`/`↓` move the highlight
(wrapping), `Enter` or `Space` confirms and closes it, and `Esc` closes only the list; typed
characters are ignored while a list is open. In text fields, `←`/`→` move the cursor (they do
not change select values), typing inserts text (including `?`), and `Backspace`/`Delete`,
`Home`/`End` and `Ctrl+U` edit the value. `Enter` or **Save** on a closed field validates and
sends the configuration, `Esc`, **Cancel**, or a backdrop click closes the dialog without
changes. After the server confirms the save, the dialog closes and language, colors, minimum
sizes, sidebar width, floating pane sizes, auto-focus, cursor style, border style and prefix
switch live. A server-side save failure shows an error toast and keeps the dialog open. With
the mouse, clicking a select row opens its list, clicking an option commits it, hovering
highlights it, and a click inside the dialog outside an open list closes the popup and is
consumed; a click on the dimmed backdrop outside the dialog closes the whole dialog. Dialog
buttons, menu items, settings rows and dropdown options highlight under the pointer (hover is
client-local and never changes server state); menu items and settings rows share the
brighter-accent bold row highlight.

### Workspaces, tabs, panes and floating panes

* **Workspaces** are added from the sidebar empty-area menu (**Add workspace…**) or `Ctrl+b w`,
  renamed/removed from the sidebar item menu, and reordered up/down with **Move up** / **Move down**
  or by dragging the sidebar item (the move items are disabled at the first/last workspace).
  Removing the last workspace creates a default one
  in the home directory. Each workspace item starts with a one-cell dot directly left of its
  name (the name/path starts 2 cells in, truncation reserves the dot cell and the item's hit
  target is unchanged). Every workspace with at least one live runtime whose shell has not
  exited (including the first-launch active workspace) animates its dot through the shared
  global breathing cycle: nine brightness levels, 200 ms per level, a sixteen-step 3.2 s cycle
  with the same phase for every indicator. The active running workspace uses the full
  accent-derived pulse ramp (`sidebar_indicator_pulse`, nine levels); inactive running
  workspaces use a derived 70%-brightness pulse ramp (`sidebar_indicator_inactive_pulse`):
  each full-ramp color scaled per channel to 7/10 with per-channel rounding, nine monotonic
  levels. At the dim pulse steps an inactive running dot can therefore be darker than a
  non-running idle dot. Non-running workspaces (unloaded, never visited or stopped) show a
  static dim gray dot (`sidebar_indicator_idle`, derived from the disabled text color). Exited
  shells do not keep the dot lit. The client advances the pulse phase on every tick; pulse
  redraws are triggered only when the brightness step changes and at least one running
  workspace's indicator is actually visible (the sidebar is not collapsed, hidden or narrow,
  the workspace item has a non-empty visible rect and the workspace is in
  `running_workspaces`), never affecting cursor blinking. Indicator rendering maps non-running
  workspaces to the idle dot, active running workspaces to the full pulse, and inactive running
  workspaces to the 70% pulse with the pulse level clamped to `0..=8`.
  The workspace item menu's **Stop all sessions** (disabled while the workspace has no running
  sessions) asks for the standard confirmation and then terminates every session across all
  tabs and panes (tiled and floating) of that workspace, removing PTYs, terminal emulators and
  transient dirty/timers/selection state from memory, clearing transient zoom if the zoomed pane
  belonged to that workspace, and turning the dot back to the static dim gray idle dot; layout
  and workspace/tab/pane metadata are persisted unchanged (no `state.json` write or schema
  change). The stopped
  workspace is dormant: if active, its panes stay unloaded and do not auto-respawn while
  displayed; on a later real visit (selecting the workspace, selecting/clicking its tab, closing
  the active tab or removing the active workspace to fall back to it, or reattaching the client)
  its active tab restores fresh shells through the normal saved-restore path with saved cwd,
  argv, startup command and delay, while other tabs restore when first displayed. A new
  tab/split/floating pane created in a dormant workspace starts immediately without reviving
  other panes. Dormant state is transient and resets on server restart. The client drops cached
  pane viewports for stopped active-tab panes when the runtime view list no longer includes them
  so those panes render blank/unstarted instead of a stale terminal image, while an exited
  runtime still present in the list keeps its display. Over the wire,
  `SessionView.running_workspaces` is the server-computed list of workspaces with at least one
  live pane runtime (`exited` shells excluded): the additive field is omitted when empty and
  defaults to empty for legacy frames, and it drives the running-workspace pulse animation for
  active and inactive running dots and the disabled menu item. Raw
  `Command::StopWorkspaceSessions { workspace }` (`stop_workspace_sessions`)
  bypasses confirmation, unloads all runtimes including exited ones, is idempotent and reports
  a missing workspace with the existing localized not-found toast.
* **Tabs** are created with `+` → **New tab** or `Ctrl+b c`, renamed/closed from their context
  menu or close glyph, reordered within the active workspace with **Move left** / **Move right**
  or by dragging (disabled at the first/last tab; tabs never move between workspaces), selected
  with `Ctrl+b [`/`]` or `Ctrl+b 1..9`.
  Closing the last tab of a workspace is rejected with a localized error toast, and the last
  tiled pane of a tab cannot be closed either — closing a non-last tab or pane works normally,
  and closing a floating pane is always allowed (the tab keeps its tiled pane).
  Over the protocol, reordering uses the additive `Command::MoveTab { tab, dir }` (left/right)
  and `Command::MoveWorkspace { workspace, dir }` (up/down) commands; wrong-axis directions,
  boundary moves and same-slot moves are silent no-ops, while missing ids show the localized
  not-found toast. Reordering changes only the array order in `state.json` and never changes
  the active workspace/tab/pane focus (dragging an inactive item selects it on the first actual
  reorder).
* **Splits** are created from the pane border menu (**Split right** / **Split down**), the
  empty-workspace menu, or `Ctrl+b %` / `"`; shared dividers resize by drag (including internal
  divider junctions with all incident bands/ratios resized together — T junctions group both
  perpendicular bands, aligned four-pane 2x2 centers resize all four panes together, staggered
  or separate junctions stay independent — with per-split minimum-size clamps), and outer
  workspace boundaries are non-interactive.
* **Floating panes** can be created three ways: from a tiled pane's menu or `Ctrl+b f`
  (**Make floating**, keeping the shell process and screen content), from the `+`/tab-bar menu
  (**New floating pane**, cascaded), or from the empty-workspace context menu (at the click
  point, with optional cwd). They can also be created by dragging a tiled pane's rendered title
  text (only presses on the title glyph cells start the drag) by at least 2 cells when the tab
  has at least one other tiled pane; making the last tiled pane
  floating shows an error toast, and dragging its title is silently ignored. Floating panes have
  no `[×]`/`[−]` close or minimize buttons on the top border (the zoom badge remains anchored at
  the right end of that border), sit above the tiled grid in z-order, move only by dragging their
  rendered title text glyph cells (blank top border, dashes, corners and sides do not move;
  double-clicking the title still toggles zoom), and resize from all four sides and four corners
  — including the top border resizing upward with the bottom anchored and diagonal corner
  resizing — clamped to the minimum pane size and workspace bounds. Title drags are unclamped:
  positions are signed workspace-relative offsets and may extend partially or fully past any
  workspace side or corner; rendering and hit-testing use the full signed frame clipped to the
  visible workspace so clipped borders/titles/content and hover/active highlights never paint
  the sidebar, tab bar or hint bar, and a fully offscreen frame draws nothing. The pane's
  terminal/PTY keeps its full content size rather than the clipped visible intersection, and
  terminal local coordinates and selection use the full signed content rectangle. A partially
  visible pane stays where released. Because a pane whose title moved offscreen cannot be
  grabbed again, recover a partially offscreen pane by tiling it back or minimizing it from
  the context menu on its visible cells (or minimizing it with `Ctrl+b m` and restoring it
  clamped from its chip), and a fully offscreen one from its minimized chip. Resizing a
  partially offscreen pane
  snaps/clamps it fully inside the workspace on the first resize. They can be minimized (the floating context menu's **Minimize** / **Restore**, or
  `Ctrl+b m` toggling the focused floating pane; never a title double-click), raised, tiled
  back (floating context menu, `Ctrl+b f`, or by `Ctrl`-dragging the rendered title text to a
  dock target) or closed from the floating context menu (with the standard Yes/No confirmation
  where applicable). Releasing a moved floating title without a dock placement auto-minimizes
  the pane exactly like **Minimize** when its full frame has no intersection with the visible
  workspace (touching a boundary counts as outside), even when Ctrl is held without a stored
  preview candidate: it becomes a bottom-bar `[title]` chip, its shell keeps running, its
  offscreen geometry is preserved in state, and focus falls back to the last non-minimized
  floating or tiled pane. Terminal resize, attach, tab or workspace selection and layout sync
  similarly auto-minimize any non-minimized floating pane left fully outside the new visible
  workspace, except a pane currently being dragged or resized (`FloatMove`/`FloatResize`);
  zoomed layouts defer this until unzoom. A zoomed floating pane
  suppresses side/corner resize (no-op geometry) and docking previews (its title drag leaves the
  saved geometry and preview untouched) while its title zoom toggle remains. Minimized
  floating panes sit right-aligned in the bottom bar as compact `[title]` chips sized to their
  displayed title (capped at 28 cells, one-cell gaps, overflow deferred on narrow bars); clicking
  a chip, choosing **Restore** or `Ctrl+b m` restores the pane, clamping its geometry fully
  inside the current workspace near the nearest edge when it was partially or fully offscreen
  (a no-op when already inside), raises/focuses it and redraws it; right-clicking a chip opens
  its floating menu with **Restore**. A tiled or floating pane's title double-click (or
  **Zoom pane** / **Unzoom pane** in its menu) toggles a transient workspace-filling zoom marked
  by a localized bold ` ZOOM ` / ` ЗУМ ` badge at the top-right of a tiled border or anchored at
  the right end of the floating top border; other panes are hidden (no focus, input or resize),
  and zooming a single-pane tab or minimized floating chip is a no-op. Zoom resets on another
  double-click/menu toggle, tab or workspace switch, and structural layout changes. Docking is
  cursor-targeted and Ctrl-gated: a plain title drag without Ctrl only moves the pane, never
  previews and never docks, even when the pointer lies over a tiled pane or in a workspace edge
  band. Holding Ctrl during an already-moved title drag keeps the pane following the pointer
  and resolves a live dock target from the pointer position; a stationary Ctrl press or click
  before the drag has moved creates no candidate. With Ctrl held, workspace edges are resolved
  first and no floating-frame proximity is checked:
  * If the pointer lies in the workspace's outer 1-cell strip — Left `x <= ws.x`, Right
    `x >= ws.right() - 1`, Top `y <= ws.y`, Bottom `y >= ws.bottom() - 1` (points outside the
    workspace on that side count) — a workspace-edge candidate applies regardless of any tiled
    pane under the pointer. Candidates are ordered by pointer distance to that boundary
    ascending with the fixed tie order Left, Right, Top, Bottom; the first edge wins. This makes
    the Right edge (and all other edges) reachable from the last workspace column or outside
    the screen. Workspace-edge docking keeps the older permissive whole-root wrap without
    minimum-size rejection.
  * Only when the pointer is strictly inside the workspace interior and over a tiled pane is a
    pane-relative split chosen (no floating-frame proximity is required). The tiled pane's
    quadrant picks a primary side and an other-axis secondary side using
    doubled, aspect-normalized coordinates `dx2 = 2*col + 1 - (2*x + width)` and
    `dy2 = 2*row + 1 - (2*y + height)`: horizontal dominates when
    `|dx2| * height >= |dy2| * width`, otherwise vertical dominates. The primary edge is
    Left/Right from the `dx2` sign or Top/Bottom from the `dy2` sign, and the secondary edge is
    the other axis's side in the same direction (an exact pane center defaults to Left then
    Top). Left/Top insert the incoming pane as the first child of the split target, Right/Bottom
    as the second, at an even ratio. A candidate needs a valid simulated post-dock layout: the
    incoming pane and every existing tiled pane must be non-empty and at least the effective
    minimum outer size (the configured minimum capped to the workspace). If the primary is
    invalid, the secondary is tried; if neither works, no pane-relative candidate applies. Raw
    `Command::TileBack` behavior (root wrap for a zone or fallback-axis split beside the last
    leaf) is unchanged.

  While a dock target is available, the existing tiled panes are drawn at their simulated
  post-dock geometry (reflowing live inside the workspace) and an empty floating frame with a
  dashed border (corners follow `border_style`, edges use `┄`/`┆`, colored with the
  accent-derived preview token, transparent background) previews the exact post-drop rectangle of
  the incoming pane. Preview and drop use the same layout operation, and the preview updates on
  every pointer move and whenever Ctrl is pressed or released while the floating pane's geometry
  is unchanged; releasing the button with Ctrl still held and a stored preview tiles
  the pane into that exact slot (even if the release pointer differs), releasing Ctrl clears
  the preview live, and releasing the button without a dock placement keeps the pane floating
  at its moved geometry — auto-minimizing it if fully outside (even when Ctrl is held without a
  stored preview). Reset, tab/workspace switch, zoom or a new press clears the transient preview.
  Border/corner resize drags never preview or dock even with Ctrl held.
  An inactive pane's first left click focuses/raises it before any border action; a press on a
  floating pane's title text raises/focuses it and starts moving immediately. Over the wire, a
  non-zoomed floating pane whose full frame extends outside the workspace exposes it in the
  optional signed `PaneLayout.frame` field while the legacy `PaneLayout.outer` and `content`
  fields hold the visible intersection clipped to the workspace; `frame` is omitted for tiled,
  zoomed and fully inside panes, and older payloads without it decode unchanged.

## Configuration

`config.toml` is optional; every key is optional and missing keys use the defaults. The settings
screen edits the interactive UI keys and writes the file atomically (temp file in the same
directory, sync, rename) while preserving comments (header, inline, trailing), key order and
unknown keys. Keys missing from an existing file are appended; a missing or syntactically invalid
file is created/replaced from the built-in commented template. Invalid TOML or non-UTF-8 data
is first copied atomically to `config.toml.bak`. Read and backup errors abort the save and
leave the original intact. Invalid values are sanitized
(clamped numbers, invalid colors/chords reset to defaults; a shell containing any control
character resets to the platform default) with warnings logged, shown in the session view's
configuration warning and surfaced once per distinct warning as a localized warning toast.
Configuration is read by the server at start; changes from the settings screen are applied live
and persisted.
The optional standard floating-pane size keys (`floating_width`/`floating_height`) are editable
in the settings screen's Layout group as well as directly in `config.toml`. An empty field shows
a dim localized placeholder (`off` / `выкл`) and, like `0`, disables that axis; the settings
screen writes `0` for a disabled axis and validates other values as positive integers `1..=65535`
(clamped to the workspace when applied).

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

# Standard floating pane size (in cells) used when creating new floating panes and when a
# tiled pane is detached into floating by dragging its title text. Each axis is optional and
# clamped to the minimum pane size and workspace; omit/comment out or set to 0 to disable.
# floating_width = 60
# floating_height = 20

# Show workspace paths in the sidebar.
# show_paths = true

# Focus panes on mouse hover; when disabled, clicks focus panes.
# auto_focus = false

# Three base colors for the whole UI (color name or "#RRGGBB"). Every other theme token is
# derived from them: text (labels, hint labels, shortcut key chords), border (menus, dialogs,
# inactive tabs, inactive pane borders) and accent (focused pane, active tab, selection, errors).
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
| `language` | `"en"` or `"ru"` | `"en"` | interface language, applied immediately after saving |
| `default_shell` | program string; `""` = platform default | `""` | shell used for new and restored panes; the value carries no arguments, while the shell-aware startup plan may add its own flags for recognized shells (PowerShell `-NoExit -EncodedCommand`, zsh `-o HIST_IGNORE_SPACE`) when a startup command is configured |
| `prefix` | chord, e.g. `"C-b"`, `"C-a"`, `"A-Space"` | `"C-b"` | prefix key |
| `min_pane_width` | integer `4..=200` (cells) | `20` | minimum width of a terminal pane |
| `min_pane_height` | integer `2..=100` (cells) | `5` | minimum height of a terminal pane |
| `sidebar_width` | integer `8..=80` (cells) | `24` | sidebar width; updated live when dragging the sidebar's rightmost column and saved on release (the sidebar is hidden below 40 total columns or when collapsed; clicking `‹` collapses it and clicking `›` to expand resets it to `24`) |
| `floating_width` | integer (cells); omit/comment out or `0` disables (settings field empty or `0`) | unset | standard floating pane width applied per axis to new/made-floating panes (fallback: 70% of workspace) and to title-drag detaches (fallback: pane's current width), clamped to the minimum pane width and workspace |
| `floating_height` | integer (cells); omit/comment out or `0` disables (settings field empty or `0`) | unset | standard floating pane height applied per axis to new/made-floating panes (fallback: 70% of workspace) and to title-drag detaches (fallback: pane's current height), clamped to the minimum pane height and workspace |
| `show_paths` | `true` / `false` | `true` | show workspace paths in the sidebar |
| `auto_focus` | `true` / `false` | `false` | when enabled, moving the mouse over a pane focuses it; when disabled, panes focus on click |
| `text_color` | color name or `"#rrggbb"` | `"white"` | base text color (labels, hint labels, shortcut key chords, main menu text, normal text); other text tokens (dim, disabled, hover, slightly dimmer menu shortcut hints) are derived from it |
| `border_color` | color name or `"#rrggbb"` | `"gray"` | base border color (menus, dialogs, inactive tabs, inactive pane borders and their lighter hover step, floating edges, toast outline) |
| `accent_color` | color name or `"#rrggbb"` | `"cyan"` | base accent color (focused pane and its lighter hover step, active tab, cursor, selection, menu/settings row hover highlight mixed toward the text base, errors, toast right border, docking preview outline mixed with the text base) |
| `on_close` | `"detach"` or `"quit"` | `"detach"` | what happens to the server when the client detaches, closes or loses its connection |
| `cursor_style` | `"block"`, `"block_blink"`, `"underline"`, `"underline_blink"`, `"beam"` or `"beam_blink"` | `"block"` | cursor style (shape plus static/blinking) drawn in focused panes and every dialog text input; old static names remain valid, blinking uses a 500 ms half-period, static styles never blink; invalid values fall back to the default during sanitization |
| `border_style` | `"rounded"` or `"square"` | `"rounded"` | box corner style for panes, floating panes, the docking preview, menus, dialogs, select dropdowns, toasts and tab widgets |

**Chord syntax**: zero or more modifiers `C`/`Ctrl`, `A`/`Alt`, `S`/`Shift` (case-insensitive)
separated by `-`, followed by one character (`b`, `,`, `%`, …) or a key name: `Space`, `Tab`,
`BackTab`, `Enter`/`Return`, `Esc`/`Escape`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `Home`,
`End`, `PageUp`, `PageDown`, `Insert`, `Delete`, `F1`…`F12`.

**Color names** (case-insensitive): `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`,
`gray`/`grey`, `darkgray`/`darkgrey`, `lightred`, `lightgreen`, `lightyellow`, `lightblue`,
`lightmagenta`, `lightcyan`, `white`. Hex colors are `#rrggbb` (no short `#rgb` form).

**Theme and transparency**: the client takes every color from the token struct in
`src/theme.rs`. The theme is built from exactly three base colors — `text_color` (default
`white`), `border_color` (default `gray`) and `accent_color` (default `cyan`) — and every other
token is derived deterministically from them (dim/disabled/hover text, three-quarter-strength
menu shortcut hints, brighter-accent highlighted rows, focus-aware border hover
steps — focused accent lightened and inactive border lightened independently, persistent
`border_drag_hover` drag highlights, error text, dialog/menu/tab/toast/cursor tokens, sidebar
workspace-indicator pulse ramps and idle dot) so the UI
never introduces unrelated hues. Sidebar workspace indicators derive from these bases too: the
active running pulse is a nine-level ramp from `accent_color`, the inactive running pulse is a
separate nine-level ramp scaling each active level per channel to 70% (`7/10`, rounded per
channel), and the idle dot comes from the disabled text color.
Shortcut key chords use the text base (except the dimmer menu shortcut hints), menu/settings
row highlights use the brighter accent step, and inactive pane borders use the border base;
focused panes and active tabs stay accent-colored. `border_style` selects the corner glyphs for every
boxed surface without affecting colors. The old `active_border` / `inactive_border` keys are
ignored. Terminal default foreground/background/cursor cells are sent
as a transparent sentinel and rendered with `Color::Reset`, so the terminal's own background is
visible; UI panels, menus, dialogs, toasts, dropdowns, the 2-row tab strip, workspace areas and
floating panes keep transparent backgrounds (`Color::Reset`). The modal backdrop behind an open
dialog dims explicit RGB/ANSI/indexed foreground and background colors by half toward black
(preserving hue) and adds the SGR dim attribute; `Color::Reset` stays transparent so the backdrop
never paints an opaque rectangle, and the dialog, hint line, open dropdown and toasts are drawn
afterwards at full brightness.

## Files and paths

All user files live in the same relative layout on macOS and Windows:

* macOS: `~/.config/fram/` (`$HOME`)
* Windows: `%USERPROFILE%\.config\fram\`

No `~/Library/Application Support`, no `%APPDATA%`.

| Path | Purpose |
| --- | --- |
| `~/.config/fram/config.toml` | configuration (optional; atomic, comment-preserving saves from the settings screen; mode `0600` on Unix) |
| `~/.config/fram/config.toml.bak` | copy of invalid TOML or non-UTF-8 data before rewriting from the template |
| `~/.config/fram/state.json` | persisted layout, panes (including optional `startup_command` and `startup_command_delay_ms`), signed floating geometry (including offscreen positions), minimized flags and z-order, sidebar collapsed flag and active workspace/tab/pane (atomic, debounced writes; mode `0600` on Unix) |
| `~/.config/fram/state.json.bak` | atomic copy of corrupt or older-schema state before replacement |
| `~/.config/fram/logs/fram-server.log` | server log (`tracing`) |
| `~/.config/fram/logs/fram-client.log` | client log (`tracing`) |
| `~/.config/fram/fram.sock` | Unix socket (macOS), mode `0600` |
| `~/.config/fram/fram.lock` | Unix instance lock file, mode `0600` (exclusive `flock` held while a server runs) |
| `\\.\pipe\fram-<user>` | named pipe (Windows) |

On Unix the config directory and `logs/` directory are restricted to mode `0700` on every start
(including pre-existing directories), and files fram writes (`config.toml`, `state.json`,
`fram.lock`, `fram.sock`) use mode `0600`. Environment variables:

* `FRAM_CONFIG_DIR` — overrides the config directory (used by tests and portable setups);
* `FRAM_LOG` — tracing filter for both logs (e.g. `FRAM_LOG=debug`), default `info`.

One server runs per user: on Unix the server holds an exclusive `flock` on `fram.lock` for its
lifetime, then probes the socket; only a stale socket owned by the current user is removed (a
regular file, symlink or foreign-owned socket at the socket path is refused and left untouched).
On Windows the mutex `Local\fram-server-<user>` is the lock. A second `fram __server` exits
quietly; a second attached client is rejected with a localized `AlreadyAttached` fatal error.

## Persistence and recovery

The server owns all state and serializes it to `state.json` (schema version `1`): workspaces (id,
name, path), tabs (id, title, split tree with per-mille ratios, pane metadata, active pane),
per-pane metadata (saved `cwd`, optional explicit `argv`, optional `startup_command`,
`startup_command_delay_ms`, title), floating panes (pane id, signed workspace-relative
`x`/`y`/`w`/`h`, stacking `z`, minimized flag), sidebar collapsed flag, active workspace, active
tab and active pane. Floating `x`/`y` are signed integers and may be negative or extend beyond
the workspace (partially or fully offscreen); old schema-v1 files with ordinary positive
coordinates decode unchanged and no new required fields were added. Minimized flags and the
offscreen geometry of minimized panes round-trip; restoring clamps a pane inside the current
workspace near its nearest edge, and layout sync/attach auto-minimizes any non-minimized pane
left fully outside. The optional pane `startup_command` is omitted from `state.json` when
unset and `startup_command_delay_ms` is omitted when `0`; older schema-v1 files without either
key load cleanly as `None` / `0` without warnings. The shell-aware startup plan adds no
persisted fields or protocol changes: `state.json` keeps only the plaintext optional command
and delay, and shell history suppression is applied at spawn time. The transient pane zoom is
never written to
`state.json` (and is omitted from layout snapshots while off); it resets on server restart and
on tab/workspace switches or structural changes. Layout snapshots keep the existing
`PaneLayout.outer`/`content` fields as the visible intersection clipped to the workspace and
add an optional signed `PaneLayout.frame` only when a floating pane's full frame extends outside
the workspace (omitted otherwise; legacy payloads without `frame` still decode). Workspace and
tab order is persisted as the
array order of `workspaces` and their `tabs`; reordering only moves those entries, so the schema
version stays `1` with unchanged fields and backward compatibility. Stopping all sessions of a
workspace writes nothing to `state.json` and adds no persisted fields: the dormant (stopped)
workspace state and the sidebar running/idle predicate are transient and reset on server restart.
Every mutation marks the state dirty and schedules an atomic write (temp file in the same
directory, sync, rename) after ~500 ms of quiet time. Continuous changes can postpone the
scheduled write for at most 2 seconds from the first edit. A failed write keeps the state
dirty, logs and toasts the error, and delays background retries for at least 5 seconds,
even if more edits arrive. Detach and shutdown bypass both delays for writable state.
The server serializes snapshots and writes both files in the background, one write at a time.
If the disk is busy, the next state write uses the latest layout. Detach requests a flush
without waiting for disk I/O. Graceful shutdown waits for outstanding writes and the final
state save before terminating shells. Settings take effect after a successful save; dragging
the sidebar still previews its width immediately.

Two levels of survival:

1. **Client closed / connection lost** — with `on_close = "detach"` (the default) the server,
   PTYs and shells keep running; the next attach gets a snapshot with everything as it was.
   With `on_close = "quit"` the server flushes `state.json`, terminates the panes and exits.
   `Command::Quit`, `fram kill`, termination signals and the settings' `on_close` follow the same
   state-saving path. The context-menu **Exit** item sends `Command::Detach` to close only the
   attached client (the server and panes keep running regardless of `on_close`), or
   `Command::Quit` when activated with Ctrl held (`Ctrl+Click` / `Ctrl+Enter`).
2. **Server killed / computer restarted** — the server loads the saved layout. When a client
   attaches, only the active tab in the selected workspace starts its shells. Each other tab
   starts all its panes the first time it is displayed, even with no individual pane focused.
   Switching away keeps those processes running. Returning to a tab leaves exited panes exited.
   Each pane starts in its saved `cwd`, falling back to the workspace directory and then home.
   Workspaces, tabs, split trees, floating panes (signed geometry including offscreen positions,
   minimized flags and z-order), titles, active
   workspace/tab/pane and ids match the saved state; the old processes are naturally gone. A
   pane saved fully offscreen auto-minimizes on attach and restores clamped inside the visible
   workspace.
   A dormant workspace (stopped via **Stop all sessions** / `Command::StopWorkspaceSessions`)
   stays unloaded without spawning while it is displayed as the active workspace, including
   after a client reattach; its active tab restores fresh shells through this same normal
   restore path on a later real visit, while newly created tabs/splits/floating panes in it
   start immediately. Dormant state itself is not persisted and is forgotten on server restart.

For corrupt or older-schema state, the server copies the original bytes atomically to
`state.json.bak` before allowing a fresh layout to replace the file. A read error, failed
backup or newer `schema_version` starts a temporary workspace with a warning on attach.
Layout changes in that session are never saved, including on detach and shutdown. Stop the
server, resolve the file error or use a compatible version, then restart to restore saving.

Repairable invariant violations (duplicate/out-of-range ids, invalid
active selections, missing pane references, empty split nodes, tabs with no tiled pane (a fresh
tiled pane is added while floating panes, metadata, focus and z-order are preserved),
undersized floating pane dimensions or non-normalized floating z-order (signed `x`/`y`
offscreen coordinates are accepted as-is), empty workspace list, invalid pane `startup_command`
values (surrounding whitespace is trimmed, empty or control-character/over-4096-byte values are
cleared with text-free repair warnings that never echo the command text), out-of-range
`startup_command_delay_ms` values (clamped to `60000` ms with a text-free repair warning)) are
repaired in place,
logged and reported with a localized warning toast, and the repaired state is persisted again (no
backup is made for repairable states).

Pane IDs are unique across all tabs and workspaces. When a saved tab was copied, the first
occurrence keeps its pane ID. Later occurrences receive fresh IDs with their own working
directory, startup command and focus. Within a tab, a floating entry takes precedence over a
duplicate tiled leaf. The metadata key determines the pane ID. Repairs run before PTYs start.

On load, an exhausted counter is recalculated from occupied IDs. If the remaining range
cannot cover repairs, IDs are compacted together with their references. Creating a workspace,
tab or pane reserves all required IDs up front. If a reservation fails, the server reports
the error and leaves the layout unchanged. The state schema remains version 1.

### Startup commands and restarting a shell

Each pane's `startup_command` is explicit: fram never captures commands from live input, shell
history or the running process. Set or clear it, and set the pane's
`startup_command_delay_ms`, from **Set startup command…** in the tiled or floating pane context
menu (`Command::SetStartupCommand`), which opens a two-input dialog titled **Startup command** /
**Команда запуска** with inline validation. Commands are single-line UTF-8 strings of at most
4096 bytes; surrounding whitespace is trimmed, an empty value clears the stored command (and the
key is omitted from `state.json`), and control characters (including newlines and tabs) or
oversized values are rejected with a localized error (inline in the dialog and as an error toast
when sent directly over the protocol). The per-pane delay is an integer from `0` to `60000`
milliseconds (default `0`, stored per pane so different panes can use different delays); it is
omitted from `state.json` when `0`, and out-of-range protocol values are rejected with a
localized error toast. Commands and delays are persisted to `state.json` (mode `0600` on Unix)
but stored **unencrypted**: commands containing secrets are readable by anyone who can read your
config directory. Hand-edited invalid command values in `state.json` are cleared during state
repair with text-free warnings, and delays above `60000` are clamped to `60000` with a text-free
warning; the command text is never echoed in those warnings or logs.

A startup command runs when the pane is first displayed after a server restart, when a dormant
workspace's pane is restored on a real visit, and on manual restart unless skipped. A
shell-aware startup plan (`plan_shell_startup`) chooses how the fresh shell receives its saved
command and delay, based on the shell program's basename (case-insensitive, ignoring any path
and `.exe` suffix). The saved values, state schema, protocol and triggers are unchanged; the
command text and the generated encoded script/arguments are never logged:

* **PowerShell** (`pwsh` or `powershell`): the shell spawns with its existing arguments plus
  `-NoExit -EncodedCommand <base64 UTF-16LE script>`; the script is the command itself when the
  delay is `0`, otherwise `[System.Threading.Thread]::Sleep(<delay_ms>); <command>`. Normal
  PowerShell profiles still load (no `-NoProfile` is added). Because the command comes from
  startup arguments instead of typed PSReadLine input, it does not enter PSReadLine history.
  `-NoExit` keeps the interactive shell after the script, and the prompt appears only after the
  delay and startup command finish (a blocking interactive program such as opencode runs until
  it exits, then the prompt appears). Base64 here is encoding, not encryption: `state.json`
  still stores the plaintext command unencrypted.
* **zsh** (basename `zsh`): the shell spawns with the added option `-o HIST_IGNORE_SPACE`, and
  after the configured delay the server injects the command into the PTY with one leading
  space; zsh then omits that command from history while the option is in effect. If user rc
  files or later commands unset or override that option or history settings, suppression can be
  lost; the option is passed for that shell session and fram does not re-enable it.
* **fish** (basename `fish`): arguments are unchanged and, after the configured delay, the
  command is injected with one leading space, which fish ignores in its history by default;
  user fish configuration can change that rule.
* **cmd.exe, bash, sh and unknown/custom shells**: unchanged PTY injection after the configured
  delay, with no history guarantee. `cmd.exe` has no persistent history file across sessions,
  though the injected command may appear in that session's recall (F7/`doskey`); bash and
  custom shells may record it. Unknown shell syntax is never guessed.

For those PTY-injection shells (`zsh`, `fish`, `cmd.exe`, `bash`, `sh` and custom/unknown
shells), the delay starts when the shell starts: after spawning the fresh interactive shell,
the server waits the pane's saved `startup_command_delay_ms` (injecting immediately when `0`),
then queues the command plus a carriage return into the pane's PTY input; the prompt appears
first and the command runs there. This injection has a limitation: a shell rc file or startup
script that reads stdin or auto-launches a full-screen program can consume (part of) the
injected command before the prompt appears. Delayed injected commands are generation-checked
and skipped if the pane's runtime is replaced, removed or its shell exits before the delay
elapses. An explicit non-empty pane `argv` takes precedence when it starts successfully and
skips the startup command; if spawning that `argv` fails, the server clears `argv`, falls back
to the configured/default interactive shell and applies the shell-aware startup plan (command
and delay) there. Explicit startup commands are not filtered for `exit` or similar: a restored
command like `exit` can end the pane's shell and leave the pane exited, so choose such
commands knowingly.

**Restart shell** (`Command::RestartPane`) replaces the process with a fresh configured or
default shell, clears the screen and scrollback, then applies the same shell-aware startup plan
with the pane's saved command and delay. The pane keeps its id, layout, focus, saved `cwd`,
title, command, delay and floating geometry.
Manual restart preserves explicit `argv` for future restores. **Stop all sessions** in the
workspace item menu is different: it unloads every session in all tabs/panes of that workspace
(including exited runtimes) and leaves the workspace dormant so panes restore fresh only on a
later real visit; `Command::StopWorkspaceSessions` performs the same server-side stop
immediately without confirmation. **Restart all**
(`Command::RestartTab`) applies the same action to every tiled and floating pane of the
right-clicked tab, including exited panes. This also starts an unopened tab immediately and
keeps the current tab selected. Hold `Ctrl` (not `Shift`) during activation—by clicking or
pressing `Enter`, including `Ctrl+Click` / `Ctrl+Enter`—to skip all targeted startup
commands for that restart (`skip_startup: true`). The menu hint is `Ctrl+Click`, and while
Ctrl is held the item labels change to **Restart shell without command** / **Restart all
without command**.

Because restart terminates the pane's session/process group, daemons that escaped into another
session or process group may survive. State writes are
debounced (~500 ms): a hard crash immediately after setting or clearing a startup command or
delay may lose that change unless the state was flushed by detaching or a clean shutdown.

### Working-directory tracking (OSC 7)

fram sniffs OSC 7 (`ESC ] 7 ; file://<host>/<path>`, BEL or ST terminated) from pane output,
percent-decodes the path (including Windows drive paths `/C:/...` → `C:\...`), updates the pane's
saved `cwd` and marks the state dirty. Shell integration is opt-in; add one of these snippets so
recovery opens panes in the shell's current directory:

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
value reported by a program running inside it).

## Platform implementations

All logic (model, layout, rendering, input, protocol, state, settings, localization, terminal
extraction, mouse encoding) is shared code without OS `cfg`s. Only thin adapters
in `src/platform/` differ:

| Concern | macOS (`platform::unix`) | Windows (`platform::windows`) |
| --- | --- | --- |
| Spawn detached server | `fork` + `setsid` via `pre_exec`, then exec the current binary with `__server` | `CreateProcess` with `DETACHED_PROCESS \| CREATE_NEW_PROCESS_GROUP \| CREATE_NO_WINDOW` |
| Local socket | Unix domain socket `~/.config/fram/fram.sock`, mode `0600`; exclusive `flock` on `fram.lock` as single-instance lock + stale user-owned socket probe/removal (non-sockets, symlinks and foreign sockets refused) | Named pipe `\\.\pipe\fram-<user>`; session-local mutex `Local\fram-server-<user>` as single-instance lock |
| PTY and default shell | `portable-pty` fork/exec in a new session; shell from `$SHELL` or `/bin/zsh` | `portable-pty` ConPTY using the bundled `conpty.dll`/`OpenConsole.exe` next to `fram.exe` when present (falling back to inbox ConPTY); `pwsh.exe` if found in `PATH`, else `powershell.exe` (both `-NoLogo`), else `cmd.exe` |
| Resize | PTY resize delivers SIGWINCH; emulator grid resized | ConPTY re-resize; emulator grid resized |
| Terminate pane | `SIGHUP` to the pane's process group + child killer; wait for exit with timeout | child/ConPTY killer; wait for exit with timeout |
| Home directory | `$HOME` | `%USERPROFILE%` |
| Permissions | config/logs dirs `0700` (also when pre-existing), config/state/lock/socket files `0600` | per-user profile and pipe namespace are already user-scoped |

## Platform differences and limitations

* **Legacy Windows console (`conhost`)**: full ANSI/VT and SGR mouse reporting need virtual
  terminal processing, which is reliable in **Windows Terminal** and modern consoles. In legacy
  `conhost` rendering or mouse input may degrade; use Windows Terminal. The bundled modern
  ConPTY fixes the inner pseudoconsole output; the outer terminal still needs to render the
  resulting VT and mouse reports correctly.
* **Windows character widths**: on Windows fram parses ConPTY output through a pending
  Unicode-grapheme-cluster buffer (`unicode-segmentation`) and measures each cluster with
  `unicode-width`, clamped to at most two cells. Combining marks, variation selectors (for
  example VS16 emoji), ZWJ sequences, skin-tone modifiers, keycap sequences,
  regional-indicator flags and kana combining marks stay attached to their base cell and take
  that cluster's width (wide clusters occupy two cells with a continuation spacer);
  supplementary and BMP private-use/Nerd Font icons occupy one cell. The bundled Windows
  Terminal ConPTY emits clean row-positioned VT matching this model; the inbox ConPTY on older
  Windows builds (for example Windows 11 21H2/build 22000) mis-measures supplementary
  characters, so keep the bundled `conpty.dll` and `OpenConsole.exe` next to `fram.exe`.
* **Windows verification**: the Windows x86_64 target is built and unit-tested on Windows;
  grapheme-cluster width and forwarding tests run on every platform. `tests/server_smoke.rs`
  and `tests/net_security.rs` are Unix-only. macOS is exercised natively, including the
  real-binary smoke tests.
* **Mouse protocol 1015** (urxvt) is not parsed by `alacritty_terminal` 0.26. Applications that
  request only 1015 without SGR (1006) or UTF-8 (1005) receive the legacy X10 encoding instead
  (1-based coordinates capped at 223, release code 3). SGR is preferred whenever 1006 is on;
  1005 is used only when 1006 is off.
* **Out-of-screen mouse drags**: dragging can leave the terminal grid; wrapped unsigned
  coordinates above `i16::MAX` (for example offscreen positions reported as negative values
  wrapped to `65535`) are interpreted as signed negatives for floating-pane drag movement,
  docking, release and title detach, while positive beyond-grid coordinates are handled as-is.
  The Windows raw VT parser saturates SGR coordinates to `u16::MAX`.
* **Kitty keyboard protocol**: the client requests disambiguation, event types, alternate keys
  and all-key reporting from the outer terminal on Unix so modified keys, shifted characters
  (for example `Shift+=` arrives as `+` rather than `=`) and lone Ctrl press/release events
  are delivered (Unix terminals without support cannot distinguish `Shift+Enter` from `Enter`
  and may not deliver lone Ctrl events; live menu labels then update on mouse events that
  carry modifier state or on the next key chord, and active title-drag docking previews update
  on the next drag event). On Windows, console input cannot deliver lone modifier events
  either, so while a context menu is open or a floating title drag is active the client polls
  the physical Ctrl key state (`GetAsyncKeyState` high bit) at ~16 ms intervals and refreshes
  the active title-drag preview at the last pointer position when Ctrl changes. On Windows the
  raw console VT input parser (`src/client/win_input.rs`) also converts legacy CSI/SS3 key
  sequences and Win32 input mode records (`ESC [ Vk;Sc;Uc;Kd;Cs;Rc _`) into key events, SGR
  1006 mouse reports into mouse events, focus reports (`ESC [ I` / `ESC [ O`) into focus events
  and bracketed paste markers into paste events (see **Clipboard** below); window size is
  polled from `crossterm::terminal::size()` each main-loop iteration because raw VT input
  delivers no console resize records. The inner emulator
  tracks applications' kitty keyboard push/pop flags, and modified Enter (`Shift+Enter`,
  `Alt+Enter`, `Ctrl+Enter`) is emitted as `CSI u` while the application enabled disambiguation;
  other keys use classic xterm encodings and modifyOtherKeys reporting is not used.
* **Single client per server**: a second `fram attach` while a client is attached is rejected
  with a localized `Another client is already attached` error; detach first or run `fram ls`.
* **Clipboard**: fram forwards bracketed paste only from the focused pane and drops it while a
  dialog or context menu is open (wrapped for panes with bracketed paste enabled, raw text
  otherwise), including empty bracketed-paste packets for image-only clipboard pastes. On
  Windows the client enables `ENABLE_VIRTUAL_TERMINAL_INPUT`, switches the console input code
  page to UTF-8 (`CP_UTF8`) so non-ASCII typed and pasted text arrives as UTF-8 bytes, writes
  Win32 input mode (`ESC [ ? 9001 h`, restoring the original console mode and code page on
  exit) and parses raw VT input itself (`src/client/win_input.rs`): text and control bytes,
  legacy CSI/SS3 keys with modifier parameters, Win32 input mode records
  (`ESC [ Vk;Sc;Uc;Kd;Cs;Rc _`, key releases ignored, repeat counts bounded at 32, Ctrl+letter
  from `Uc` 1..=26 / virtual key, layout characters from `Uc`, UTF-16 surrogate pairs
  combined, AltGr as Alt+Ctrl, no hardcoded keyboard layouts), SGR 1006 mouse reports, focus
  events and bracketed paste markers (`ESC [ 200 ~` … `ESC [ 201 ~`, empty packets delivered,
  body Win32 Enter/Tab records mapped to `\r`/`\t`, line endings normalized to `\n`, literal
  `Esc` preserved unless it completes the end marker, no short timeout for paste bodies,
  20 ms ambiguity flush for lone `Esc`/partial UTF-8/partial CSI/SS3 outside a paste, and
  handling of arbitrary chunk splits) before client paste gating and server
  `InputEvent::Paste` wrapping/raw forwarding. `Win+V` is handled entirely by the outer
  terminal's clipboard history; the client has no Win+V detection, no image-only clipboard
  inspection, no key-release heuristics and no Cyrillic paste-letter list. On Windows, pane
  OSC 52 stores write the system clipboard (load remains ignored), and in legacy console raw
  mode the client reads the system clipboard only when a Latin `Ctrl+V` / `Ctrl+Shift+V` key
  chord reaches a bracketed-paste pane (after optional `translate_hotkeys` translation) and
  forwards it as a paste; clipboard text is never logged. Unix ignores OSC 52 stores/loads and
  never reads clipboard text. fram has no copy commands or menus of its own.
* **OSC 7 shell integration is opt-in** (snippets above); without it cwd tracking only follows
  what programs report.
* **macOS Option key**: Alt-click/drag is the mouse override; some terminal emulators use Option
  for character composition or do not include Alt in mouse events (notably Terminal.app), in
  which case the override may be unavailable in that terminal.
* **Selection** is a simple linear character selection (no word/line/block modes); selected cells
  are highlighted by toggling reverse video (no color swap), and a drag that stays within one cell
  selects that single character. The highlight is visual only; nothing is copied or exported.
* **Scrollback** is limited to 10,000 lines per pane; synchronized output (DEC 2026) is buffered
  until the application's end marker or a short timeout.
* **Linux is not a supported target.** No status bar, user-installable theme packs, plugins,
  WASM, web client, network/remote sessions, built-in editor, agent detection, or languages other
  than English and Russian.
* **Config `default_shell`** is a program path/name only; extra arguments are not supported and
  any control character makes the value reset to the platform default. The shell-aware startup
  command plan may append its own flags for recognized shells (`-NoExit -EncodedCommand` for
  PowerShell with startup command/delay arguments, `-o HIST_IGNORE_SPACE` for zsh) when a
  startup command is configured. A pane's explicit `argv` (persisted state) is run as-is and
  skips the startup command when it starts successfully.
* **Protocol and screen limits**: NDJSON frames are capped at 64 KiB for the client `Hello`,
  1 MiB for later client → server frames and 32 MiB for server → client frames. The client
  checks the encoded JSON including escapes and the final LF before writing. An oversized
  paste is rejected in full with a notification; the connection stays open. Windows also
  limits unfinished bracketed paste to 1 MiB of UTF-8 before newline normalization and
  discards the rest through the closing marker. At most 64 connections are served concurrently. Client
  screen dimensions are clamped to at most 1024 columns × 512 rows.
* **PTY input**: each pane accepts up to 1024 queued packets and 4 MiB of payload including
  the packet being written. If the queue fills or closes, the server reports rejected input
  and groups repeated warnings. Check the command line before pressing Enter. A queued
  startup command can still fail during writing; fram never automatically retries that write.
* **CLI output** (`fram ls`, errors before the TUI starts) is English; all TUI strings are
  localized.

## Development

Module map (roughly):

| Module | Responsibility |
| --- | --- |
| `src/model/` | persisted model types, tree/floating operations, state repair/serialization |
| `src/layout/` | pure layout engine: sidebar, tabs, split tree, floating panes, hit-testing, menu placement |
| `src/protocol/` | versioned NDJSON framing and wire types (snapshot, views, pane deltas, commands, input events) |
| `src/input/` | key chords, xterm key encoding, prefix state machine, mouse conversion + mouse-report encoding, routing |
| `src/terminal/` | PTY runtime, grapheme-cluster input for Windows ConPTY, `alacritty_terminal` extraction (cells, cursor, modes, selection highlight, deltas), OSC 7 sniffer |
| `src/server/` | core actor: connections, commands, input routing, mouse/selection handling, shell startup planning, persistence scheduler, status |
| `src/client/` | TUI: app state, rendering, terminal view, dialogs, settings, menus, overlays, hint bar, clipboard paste gating, Windows raw VT input parsing |
| `src/platform/` | thin Unix/Windows adapters (see above) |
| `src/config.rs`, `src/i18n.rs`, `src/theme.rs`, `src/paths.rs`, `src/cli.rs` | configuration, en/ru dictionaries, color parsing + the built-in theme token palette, paths, CLI |

Checks:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build

# Windows cross-check (target x86_64-pc-windows-msvc must be installed)
cargo check --target x86_64-pc-windows-msvc --all-targets
cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
```

Crate lints deny `unwrap`/`expect`/`panic` in non-test code; user data never panics. Errors are
logged with `tracing` and surfaced as localized toasts where a client is attached.

Tests:

* **Unit tests** cover the layout engine and hit-testing (including divider-ignoring hit
  resolution, exact interactive boundary/title-glyph hit regions, clipped offscreen floating
  hit regions using full signed geometry (visible cells only, never chrome bars), signed
  `Rect`/`SignedRect`/`SignedPos` geometry with wrapped-negative wire normalization, floating
  frame/offscreen helpers (unclamped signed position, size clamped, clipped legacy rects,
  restore-position clamping, full-outside auto-minimize predicate including boundary-touching),
  edge-first docking resolution (outer 1-cell strip and outside pointers selecting workspace
  edges nearest-first with Left/Right/Top/Bottom tie order, right-edge reachability from the
  last column or outside, wrapped-negative pointers, no floating-frame proximity for workspace
  edges or interior pane splits, interior-only aspect-normalized pane quadrants with
  minimum-size validation, permissive workspace-edge wrap), shared-divider full-band
  highlighting, non-interactive outer-boundary suppression, tiled divider-junction resizing
  (T junction grouping and aligned four-pane 2x2 all-target resizing; staggered or unrelated
  junctions independent, with uniform junction-wide hover colors across all incident bands and
  corners), floating title-glyph-only move and top-upward/corner resize, offscreen resize
  normalization, zoomed floating resize
  suppression, persistent active-drag highlighting (`border_drag_hover`), and additive
  `LayoutSnapshot.active_drag` publishing/omission/legacy defaults with computed
  `PaneLayout.buttons: null` and legacy button decoding, transient zoomed tiled/floating
  workspace layout, and compact title-sized minimized-pane chips with one-cell
  gaps/truncation/overflow), menu placement at the click
  point, zoom badge (including anchored at the right end of the floating top border) and compact
  minimized-chip rendering, zoom/unzoom and minimize/restore menu items, focused-only
  Minimize/Restore `{prefix} m` hints and client context actions, model ops and state
  persistence/migration/repair (including signed offscreen floating coordinates, minimized
  geometry round-trip, legacy positive decode, optional `startup_command` validation, omission
  and text-free repair warnings, and per-pane `startup_command_delay_ms` validation, zero-delay
  omission, clamping and legacy decoding), shell-aware startup planning
  (`plan_shell_startup`: PowerShell `-NoExit -EncodedCommand` base64 UTF-16LE command and
  delay-sleep scripts with existing arguments preserved and no `-NoProfile`, UTF-16LE base64
  vectors and Windows command-line length bound, zsh `-o HIST_IGNORE_SPACE`, zsh/fish
  leading-space injection, unchanged fallback injection for `cmd.exe`/bash/sh/unknown, and
  skipped startup leaving args unchanged with no injection), tab/workspace reorder ops and
  `Command::MoveTab`/`Command::MoveWorkspace` validation/wire shapes, tab/workspace click-on-release
  and live drag reordering (including truncated strip/window edge stepping, boundary no-ops and
  stale/unknown drag releases), config parsing/sanitizing/comment-preserving saves,
  OSC 7 parsing,
  keyboard/focus encoding, prefix machine (including `prefix z` zoom and `prefix m` floating
  minimize/restore toggle, silent no-op for tiled/no focus) and prefix display formatting,
  kitty enhancement flags (alternate keys + all keys), mouse encoding matrix
  (SGR/UTF-8/X10, buttons,
  modifiers, coordinates, reporting-mode filtering, alternate-scroll arrows), kitty keyboard
  modified-Enter encoding and terminal kitty-mode tracking, input routing
  (including Alt override), paste-key gating (Latin `v`/`V` only, `Ctrl`/`Ctrl+Shift`
  accepted, `Alt`/`Super` and Cyrillic layout rejected without translation, clipboard text
  fallback consulted only for bracketed-paste panes), `translate_hotkeys` applied before
  prefix/menu/dialog/paste-fallback key handling (`Ctrl+м` → `Ctrl+v`), Windows raw VT input
  parsing (streaming ASCII/UTF-8 and split scalars, C0 controls, Alt prefixes, standalone Esc
  and incomplete-sequence ambiguity flush, legacy CSI/SS3 arrows/Home/End/Insert/Delete/
  PageUp/PageDown/F1..F20 with modifier parameters, Win32 input mode key records covering
  letters/Unicode layout characters, named keys with modifiers, Ctrl+letter codes, AltGr,
  modifier state bits, ignored key releases, bounded repeat counts, UTF-16 surrogate pairs,
  ignored modifier keys and malformed records, SGR mouse press/release/motion/drag/wheel/
  modifiers/saturated coordinates, focus events distinct from SS3 keys, bracketed paste
  markers/body/Enter-Tab Win32 records/newline normalization/empty and long and literal-Esc
  bodies/partial-marker waits, byte-by-byte and split chunk boundaries), server
  `InputEvent::Paste` bracketed wrapping/raw fallback (including empty bracketed packets),
  terminal extraction (cursor, modes, scrollback, wide chars,
  grapheme clusters, synchronized updates, selection highlight), grapheme-cluster input width
  and Handler forwarding for Windows ConPTY, auto-focus hover transitions, sidebar
  collapse/expand toggle layout and rendering, sidebar session indicator dot placement/truncation
  and hit-target independence, running-workspace pulse brightness cycles (nine levels, 200 ms
  steps, shared sixteen-step 3.2 s global phase), active full-brightness
  `sidebar_indicator_pulse` versus inactive 70%-brightness `sidebar_indicator_inactive_pulse`
  derivation (per-channel 7/10 scaling with rounding, nine monotonic levels) and idle dot
  derivation, indicator mapping/clamping (non-running idle, active running full pulse, inactive
  running 70% pulse, pulse level clamped `0..=8`), phase advancing every tick with redraw gating
  only on visible brightness-step changes when any visible running workspace indicator exists
  (not requiring the active workspace to be running, and suppressing hidden/collapsed/narrow/
  offscreen items) without affecting cursor blinking,
  `SessionView.running_workspaces` encoding/omission/legacy
  default and running predicate (`exited.is_none()`), server-side stop-all-sessions/dormant
  lifecycle (all tabs/panes including floating and metadata-only, no state write, sleep/wake on
  selection/tab/fallback/attach, new panes starting without reviving stopped ones, saved
  cwd/argv/startup delay restore, old-generation event dropping, missing-workspace toast),
  server-core floating drag/release/layout-sync behavior (signed offscreen moves, release
  auto-minimization when fully outside even with Ctrl held without a stored preview, docking
  winning when a preview is stored, restore clamping, first-resize normalization, and sync
  auto-minimization skipping dragged/resized panes and deferring while zoomed),
  protocol framing/serde compatibility (including additive `LayoutSnapshot.active_drag` omission
  and legacy default, legacy `PaneLayout.buttons` decoding and null computed buttons, additive
  omitted-when-inside signed `PaneLayout.frame` with legacy/null decoding, and signed
  `FloatingPane` coordinates round-trip with legacy positive decode), i18n
  dictionary parity/sorting, keyboard-shortcuts help dialog rows (including zoom and
  **Minimize floating** / **Свернуть плавающую**), client menu
  model/placement/rendering (including **Set startup command…**, **Restart shell**, **Stop all
  sessions** disabled state, **Exit** in
  every menu, live Ctrl label updates, context-aware shortcut hints that omit unavailable
  pane actions and zoom, focused-only floating Minimize/Restore `{prefix} m` hint, prefix
  shortcuts from an open menu, zoom/minimize actions, and the
  localized **Move left**/**Move right**/**Move up**/**Move down** items with boundary-disabled
  states),
  dialog/settings/right-click routing, configured-pane/tab/workspace confirmation predicates,
  modal Yes/No confirmation dialog layout/rendering/hints (including the stop-all-sessions
  message and default **No**), client-side close/remove/stop routing
  (prefix, menus and mouse tab-close/middle-click/floating context-menu close interception with
  inactive floating click forwarding) and stale-target closing, cached viewport dropping for stopped
  active-tab panes missing from the runtime view list (while exited runtimes still listed keep
  their display), settings grouping, select dropdown state/geometry/rendering and color palette labels,
  true-color swatches for palette/custom colors, theme derivation from three bases (including
  dimmer menu shortcut hints and brighter highlighted rows), backdrop dimming behind dialogs,
  focus-area/hint contexts (including the pane hint hidden when the focused pane is not
  floating), exact-boundary, shared-divider and uniform junction-wide hover rendering, persistent active-drag
  highlight rendering/clearing, non-interactive outer-edge suppression, context-menu and
  settings-row hover highlighting, dialog
  layout with body-only vertical padding, footer separator, plain buttons and rename
  placeholders, top-right multi-row wrapped toasts, tab geometry/close hit rects and mandatory
  space + dash + close titles, six cursor shapes/styles and blink phase transitions applied to
  panes and dialog inputs, cursor previews, rounded/square border glyphs, adaptive dialog layout
  with outside hints (including the prefilled startup-command dialog with inline validation),
  clipped offscreen floating rendering/hover (full signed frame clipped to the workspace, fully
  offscreen frames draw nothing, no painting into the sidebar/tab bar/hint bar),
  title-glyph-only dragging vs. adjacent/shared divider dragging, floating title-glyph move vs.
  border/corner resize without button hit regions, and zoomed floating resize suppression.
* **Integration smoke tests** (`tests/server_smoke.rs`, Unix only) spawn the real `fram __server`
  binary with an isolated config directory, a real PTY and a real socket, and drive the protocol
  directly: attach/I/O/resize/detach/reattach/status/kill, layout/tabs/workspaces/mouse, tab and
  workspace reordering via `Command::MoveTab`/`Command::MoveWorkspace` and real mouse drags
  (order, active/focus semantics and boundary no-ops), state
  persistence with OSC 7 restore after `SIGKILL`, settings/config saves, `on_close`, corrupt/old
  state recovery, floating panes (creation, title-glyph-only unclamped move into partially or
  fully offscreen positions, clipped layout/hit rendering, top-upward/corner resize,
  z-order, Ctrl-gated cursor-targeted docking (plain title drags without preview or dock,
  workspace-edge priority from the outer 1-cell strip/outside including right-edge
  reachability over tiled panes, nearest-edge/tie order, interior pane-relative splits ignoring
  floating-frame proximity, release requiring Ctrl held and a stored preview, release without
  Ctrl keeping the moved frame floating or auto-minimizing when fully outside, dock winning
  over auto-minimize, wrapped-negative pointer updates, 2x2 restore, multipane reflow, zoom
  and resize suppression) with live dashed destination preview, offscreen partial release vs.
  auto-minimize, restore clamping of offscreen panes, first-resize normalization, layout-sync
  auto-minimization, persistence,
  `LayoutSnapshot.active_drag` publishing, zoomed resize suppression, `prefix m` minimize/restore
  toggle, context-menu close confirmation), last-tab and last-tiled-pane guards
  (close/floating/drag-detach rejection), transient zoom
  (including floating panes and title double-click) and compact minimized-pane commands (zoom
  fill/unzoom restore, compact title chip, preserved runtime), scrollback wheel,
  selection highlight/replace/clear on typing, mouse reporting passthrough + Alt override,
  alternate-screen wheel arrows, bracketed-paste mode reporting, focus-gated inactive clicks,
  title-text-only drag detach, non-title lower-border shared divider resizing, divider-junction
  resizing (T junction and aligned four-pane 2x2 all-target active drag) and non-interactive
  outer-boundary behavior, extreme
  screen-size clamping and attach recovery, context-menu `Command::Detach` keeping the server
  alive even with `on_close = "quit"` and `Command::Quit` stopping it, per-pane startup commands (set/clear persistence
  with the omitted JSON keys, no live execution, execution on first tab display,
  cleared commands staying off across restarts), per-pane differing startup delays defaulting to
  `0` (JSON omission and delayed restore ordering), **Restart shell** (fresh grid, pid
  replacement, preserved metadata/focus/cwd and one-time startup command skip), explicit `argv`
  precedence over startup commands, sidebar collapse/expand toggle clicks,
  kitty-aware `Shift+Enter` forwarding, and ignored OSC 52 stores. Automated tests cover
  Latin-only paste-key gating, `translate_hotkeys` ordering around the paste fallback, the
  Windows raw VT input parser (keys, Win32 input records, SGR mouse, focus, bracketed paste
  and chunk boundaries), shell-aware startup planning, and terminal OSC 52 event forwarding,
  but never access the real system clipboard or log clipboard text.
* **Socket and filesystem security tests** (`tests/net_security.rs`, Unix only) cover the
  `fram.lock` instance lock, stale-socket cleanup, refusing to remove non-socket, symlink or
  foreign paths, and `0700`/`0600` directory/file permissions.

### Continuous integration and releases

Two GitHub Actions workflows keep the project tested and shipped automatically:

* [`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs on every push to `main`, every pull
  request and on demand. On both `windows-latest` and `macos-latest` it checks formatting
  (`cargo fmt --all -- --check`), lints with
  `cargo clippy --all-targets --locked -- -D warnings`, runs `cargo test --all-targets --locked`
  and builds the release binary.
* [`.github/workflows/release.yml`](.github/workflows/release.yml) runs when a `v*` tag is
  pushed. It builds Windows x86_64 (`windows-latest`), macOS arm64 (`macos-15`) and macOS x86_64
  (`macos-15-intel`) in parallel, repeats the checks on each platform, and packages
  `fram-v<version>-windows-amd64.zip`, `fram-v<version>-macos-arm64.tar.gz` and
  `fram-v<version>-macos-x86_64.tar.gz` with matching `.sha256` sidecars. It then updates both
  `bucket/fram.json` and `Formula/fram.rb` with the new version and checksums, commits both to
  `main`, and publishes the GitHub release with all archives and generated release notes.

To prepare a release, bump `version` in `Cargo.toml`, commit the change and push a matching tag:

```sh
git tag v0.4.0
git push origin v0.4.0
```

The same Windows archive and Scoop manifest can be produced locally from an already built
`target/release/fram.exe`:

```powershell
powershell -File tools/package.ps1 -Version 0.4.0 -UpdateManifest
```

`tools/package.ps1` copies `fram.exe` plus `vendor/conpty/win-x64/conpty.dll`,
`OpenConsole.exe` and `vendor/conpty/LICENSE` (as `CONPTY-LICENSE.txt`) into the archive root;
it fails if the bundled ConPTY files are missing. Provenance and version details are in
[`vendor/conpty/README.md`](vendor/conpty/README.md).

On macOS, `bash tools/package-macos.sh 0.4.0` produces the matching architecture's `.tar.gz` and
checksum. `pwsh -File tools/update-packages.ps1` regenerates the Scoop manifest and Homebrew
formula from the three release archives.

## Contributing

Issues and pull requests are welcome. Before opening a pull request, make sure the local checks
pass:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
```

Keep changes focused, add or update tests when behaviour changes, and update the README when
user-facing behaviour or configuration changes. Do not commit secrets, local configuration
(`config.toml`, `state.json`) or build artifacts (`target/`, `dist/`).

## License

Licensed under the [MIT License](LICENSE).
