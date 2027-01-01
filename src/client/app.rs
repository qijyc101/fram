//! Client-side application state: viewports, prefix handling, menus, dialogs, toasts and
//! input routing.

mod dialog;
mod keyboard;
mod mouse;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};
use ratatui::layout::Rect;

use crate::config::{Config, Lang};
use crate::i18n;
use crate::input::{
    PrefixAction, PrefixMachine, PrefixOutcome, key_event_to_chord, mouse_event_to_input,
    parse_chord,
};
use crate::layout::{self, Hit};
use crate::model::view::{
    pane_is_configured, pane_owner, pane_title_custom, tab_needs_close_confirmation,
};
use crate::model::{
    Axis, PaneId, Pos, STARTUP_COMMAND_DELAY_MAX_MS, TabId, WorkspaceId, normalize_startup_command,
};
use crate::protocol::{
    CellWire, ClientMsg, Command, CursorShapeView, CursorView, DEFAULT_COLOR, DeltaBody, ErrorCode,
    FrameError, InputEvent, KeyChord, LineView, Mods, MouseButtonDto, MouseInput, MouseKindDto,
    MouseReporting, PaneDelta, PaneModes, ServerMsg, SessionView, Toast, ToastLevel,
};
use crate::terminal::{MIN_COLS, MIN_ROWS};
use crate::theme::Theme;

use super::connect::Conn;
use super::dialogs::{
    ConfirmAction, ConfirmChoice, ConfirmDialog, DialogLayout, DialogState, HelpDialog,
    NewWorkspaceDialog, RenameDialog, RenameTarget, STARTUP_COMMAND_FIELD, STARTUP_DELAY_FIELD,
    StartupCommandDialog, TextInput, dialog_layout, help_scroll_limits, help_scrollbar_track,
    select_popup_layout,
};
use super::hints::{FocusArea, Hint, HintContext, HintNav, hint_nav_at, hint_pages, hints_for};
use super::menu::{
    DialogKind, MenuAction, MenuContext, MenuKind, MenuState, build_menu, menu_size,
};
use super::overlays::{rect_contains, toast_layout};
#[cfg(windows)]
use super::paste::paste_text_for_key;
use super::scrollbar::{scrollbar_drag_offset, scrollbar_drag_update, scrollbar_thumb};
use super::settings::{self, SettingsForm, SettingsValue};

/// Prefix chord used when the configured one cannot be parsed.
pub const DEFAULT_PREFIX: &str = "C-b";
/// Maximum number of toasts kept on screen.
pub const MAX_TOASTS: usize = 4;
/// Lifetime of an info or warning toast.
pub const TOAST_TTL: Duration = Duration::from_secs(4);
/// Lifetime of an error toast.
pub const TOAST_ERROR_TTL: Duration = Duration::from_secs(8);
/// Cursor blink half-period (visible and hidden phases).
pub const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);
const PULSE_CYCLE_MS: u128 = 3200;
#[cfg(test)]
const WORKSPACE_PULSE_STEP: Duration =
    Duration::from_millis(PULSE_CYCLE_MS.div_ceil(WORKSPACE_PULSE_CYCLE_STEPS as u128) as u64);
const PULSE_HALF: usize = crate::theme::WORKSPACE_INDICATOR_PULSE_LEVELS - 1;
/// Number of brightness steps in one full sidebar indicator pulse cycle.
pub const WORKSPACE_PULSE_CYCLE_STEPS: usize = 2 * PULSE_HALF;
/// Brightness levels (indices into the theme pulse ramp) for each step of the pulse cycle.
pub const WORKSPACE_PULSE_LEVELS: [u8; WORKSPACE_PULSE_CYCLE_STEPS] = {
    let mut levels = [0; WORKSPACE_PULSE_CYCLE_STEPS];
    let mut frame = 0;
    while frame < levels.len() {
        levels[frame] = frame.abs_diff(PULSE_HALF) as u8;
        frame += 1;
    }
    levels
};
/// Number of help rows scrolled by one mouse wheel notch.
pub const HELP_WHEEL_SCROLL_ROWS: usize = 3;
/// Number of dropdown options moved by one mouse wheel notch.
pub const POPUP_WHEEL_ROWS: usize = 3;

/// Seam for sending frames to the server (implemented by [`Conn`], faked in tests).
pub trait ClientTransport {
    fn send_message(&self, message: &ClientMsg) -> Result<(), FrameError>;
}

impl ClientTransport for Conn {
    fn send_message(&self, message: &ClientMsg) -> Result<(), FrameError> {
        self.send_checked(message)
    }
}

/// Default prefix chord (`Ctrl+b`).
pub fn default_prefix_chord() -> KeyChord {
    parse_chord(DEFAULT_PREFIX).unwrap_or(KeyChord {
        code: crate::protocol::KeyCodeDto::Char('b'),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    })
}

/// A blank cell used for padding (transparent default colors).
pub fn blank_cell() -> CellWire {
    CellWire(" ".to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0)
}

/// How long a toast of the given level stays visible.
pub fn toast_ttl(level: ToastLevel) -> Duration {
    match level {
        ToastLevel::Info | ToastLevel::Warn => TOAST_TTL,
        ToastLevel::Error => TOAST_ERROR_TTL,
    }
}

/// Maps elapsed time since the pulse start to the current brightness level in the cycle.
pub fn workspace_pulse_level_for_elapsed(elapsed: Duration) -> u8 {
    let frame = (elapsed.as_millis() % PULSE_CYCLE_MS) * WORKSPACE_PULSE_CYCLE_STEPS as u128
        / PULSE_CYCLE_MS;
    WORKSPACE_PULSE_LEVELS[frame as usize]
}

/// Client-side mirror of one pane's screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportState {
    pub cols: u16,
    pub rows: u16,
    /// `rows` rows of `cols` cells.
    pub lines: Vec<Vec<CellWire>>,
    pub cursor: CursorView,
    pub modes: PaneModes,
    pub display_offset: u32,
    pub rev: u64,
}

impl ViewportState {
    /// Builds a viewport from a full delta. Returns `None` for partial deltas.
    pub fn from_full(delta: &PaneDelta) -> Option<ViewportState> {
        let DeltaBody::Full { lines } = &delta.body else {
            return None;
        };
        Some(ViewportState {
            cols: delta.cols,
            rows: delta.rows,
            lines: normalize_lines(lines, delta.cols, delta.rows),
            cursor: delta.cursor.clone(),
            modes: delta.modes.clone(),
            display_offset: delta.display_offset,
            rev: delta.rev,
        })
    }

    /// Applies a delta. Returns `false` when the delta cannot be applied and a resync is needed.
    pub fn apply(&mut self, delta: &PaneDelta) -> bool {
        match &delta.body {
            DeltaBody::Full { lines } => {
                self.cols = delta.cols;
                self.rows = delta.rows;
                self.lines = normalize_lines(lines, delta.cols, delta.rows);
                self.apply_meta(delta);
                true
            }
            DeltaBody::Partial { lines } => {
                if delta.cols != self.cols || delta.rows != self.rows {
                    return false;
                }
                if delta.rev != self.rev.wrapping_add(1) {
                    return false;
                }
                let cols = self.cols as usize;
                for update in lines {
                    if let Some(row) = self.lines.get_mut(update.row as usize) {
                        *row = normalize_row(&update.line.cells, cols);
                    } else {
                        tracing::debug!(row = update.row, "ignoring out-of-range row update");
                    }
                }
                self.apply_meta(delta);
                true
            }
        }
    }

    fn apply_meta(&mut self, delta: &PaneDelta) {
        self.cursor = delta.cursor.clone();
        self.modes = delta.modes.clone();
        self.display_offset = delta.display_offset;
        self.rev = delta.rev;
    }

    /// Concatenated text of one viewport row (spacers contribute nothing).
    pub fn row_text(&self, row: usize) -> String {
        self.lines
            .get(row)
            .map(|cells| cells.iter().map(|cell| cell.0.as_str()).collect())
            .unwrap_or_default()
    }

    /// Returns `true` if the visible viewport contains `needle` on any row.
    pub fn contains_text(&self, needle: &str) -> bool {
        (0..self.lines.len()).any(|row| self.row_text(row).contains(needle))
    }
}

fn normalize_row(cells: &[CellWire], cols: usize) -> Vec<CellWire> {
    let mut row: Vec<CellWire> = cells.iter().take(cols).cloned().collect();
    row.resize(cols, blank_cell());
    row
}

fn normalize_lines(lines: &[LineView], cols: u16, rows: u16) -> Vec<Vec<CellWire>> {
    let mut out = Vec::with_capacity(rows as usize);
    for row in 0..rows as usize {
        let cells = lines
            .get(row)
            .map(|line| line.cells.as_slice())
            .unwrap_or(&[]);
        out.push(normalize_row(cells, cols as usize));
    }
    out
}

/// A toast with its expiry time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastEntry {
    pub toast: Toast,
    pub expires_at: Instant,
}

/// Why the client should exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitReason {
    Detached,
    ConnLost(String),
    Fatal { code: ErrorCode, message: String },
    InputFailed(String),
}

impl ExitReason {
    /// Message printed to stderr after the terminal is restored, or `None` for a silent exit.
    pub fn message(&self, lang: Lang) -> Option<String> {
        match self {
            ExitReason::Detached => None,
            ExitReason::ConnLost(detail) => {
                Some(format!("{}: {detail}", i18n::t(lang, "client.conn_lost")))
            }
            ExitReason::Fatal { code, message } => Some(match code {
                ErrorCode::ProtocolMismatch => i18n::t(lang, "error.protocol_mismatch").to_string(),
                ErrorCode::AlreadyAttached => i18n::t(lang, "error.already_attached").to_string(),
                ErrorCode::BadRequest | ErrorCode::Internal => message.clone(),
            }),
            ExitReason::InputFailed(detail) => {
                Some(format!("{}: {detail}", i18n::t(lang, "error.fatal")))
            }
        }
    }
}

/// A fram-interface scrollbar currently being dragged with the left mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScrollbarDrag {
    target: ScrollbarTarget,
    thumb_len: u16,
    grab: u16,
    last: usize,
}

/// Which interface list scrollbar a drag controls. Terminal panes intentionally have no
/// scrollbar; their scrollback stays wheel-driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollbarTarget {
    Help,
    Popup,
}

/// Identity of the hint line state that `hint_page` belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HintPageKey {
    context: HintContext,
    lang: Lang,
    prefix: String,
    width: u16,
}

/// Client application state.
pub struct ClientApp {
    pub view: SessionView,
    pub viewports: BTreeMap<PaneId, ViewportState>,
    pub prefix: PrefixMachine,
    pub prefix_chord: KeyChord,
    pub pending_resync: BTreeSet<PaneId>,
    pub toasts: Vec<ToastEntry>,
    pub should_quit: Option<ExitReason>,
    pub dirty: bool,
    /// Last known terminal `(cols, rows)`.
    pub size: (u16, u16),
    pub menu: Option<MenuState>,
    /// Anchor cell of the open context menu, reused when modifier labels resize it.
    menu_anchor: Option<Pos>,
    /// Whether Control is currently held (drives modifier-dependent menu labels and docking).
    control_held: bool,
    /// Whether the physical left mouse button is currently down (tracks title drags even when a
    /// local handler consumes the press or release).
    left_button_down: bool,
    /// Whether the outer terminal currently has focus (offsets Windows global Control polling).
    window_focused: bool,
    pub dialog: Option<DialogState>,
    pub theme: Theme,
    /// Last mouse pointer cell, used for hover highlighting.
    pub pointer: Option<(u16, u16)>,
    /// Last pane hovered while `auto_focus` was enabled (used to focus on pane transitions).
    hover_pane: Option<PaneId>,
    /// Last client-side UI area clicked (used for hints when no pane is focused).
    pub focus_area: FocusArea,
    /// Active fram-interface scrollbar drag (help dialog or dropdown list).
    scroll_drag: Option<ScrollbarDrag>,
    /// Current page of the paged contextual hint line and the state it belongs to.
    hint_page: usize,
    hint_page_key: Option<HintPageKey>,
    /// Configuration sent with the last save while waiting for the server's matching View.
    pub pending_config: Option<Config>,
    /// Current cursor blink phase (`true` = visible).
    pub blink_visible: bool,
    /// When the blink phase last toggled (or was reset by input).
    blink_last_toggle: Instant,
    /// Current brightness level of the sidebar running-workspace indicator pulse.
    pub workspace_pulse_level: u8,
    /// When the sidebar running-workspace indicator pulse cycle started.
    workspace_pulse_started: Instant,
    /// Last non-empty `SessionView.config_warning` surfaced as a toast.
    last_config_warning: Option<String>,
    transport: Box<dyn ClientTransport>,
}

impl ClientApp {
    pub fn new(
        view: SessionView,
        panes: Vec<PaneDelta>,
        transport: Box<dyn ClientTransport>,
        size: (u16, u16),
    ) -> ClientApp {
        let mut viewports = BTreeMap::new();
        for delta in &panes {
            if let Some(viewport) = ViewportState::from_full(delta) {
                viewports.insert(delta.pane, viewport);
            }
        }
        let prefix_chord = parse_chord(&view.config.prefix).unwrap_or_else(|| {
            tracing::warn!(
                prefix = %view.config.prefix,
                "invalid prefix in configuration; using default"
            );
            default_prefix_chord()
        });
        let theme = Theme::from_config(&view.config);
        let prefix = PrefixMachine::new(prefix_chord.clone());
        let mut app = ClientApp {
            view,
            viewports,
            prefix,
            prefix_chord,
            pending_resync: BTreeSet::new(),
            toasts: Vec::new(),
            should_quit: None,
            dirty: true,
            size,
            menu: None,
            menu_anchor: None,
            control_held: false,
            left_button_down: false,
            window_focused: true,
            dialog: None,
            theme,
            pointer: None,
            hover_pane: None,
            focus_area: FocusArea::default(),
            scroll_drag: None,
            hint_page: 0,
            hint_page_key: None,
            pending_config: None,
            blink_visible: true,
            blink_last_toggle: Instant::now(),
            workspace_pulse_level: WORKSPACE_PULSE_LEVELS[0],
            workspace_pulse_started: Instant::now(),
            last_config_warning: None,
            transport,
        };
        app.surface_config_warning();
        app
    }

    /// Advances the sidebar indicator pulse and cursor blink timers.
    ///
    /// The pulse phase always advances so it stays continuous across workspace switches, but the
    /// app is marked dirty only on a brightness step while at least one visible running
    /// workspace indicator is shown (active workspaces use the full-brightness ramp, inactive
    /// running workspaces its lower half). The cursor blink marks the app dirty only
    /// when the phase toggles and a blinking cursor or cursor preview is actually present: a
    /// blinking cursor-style setting preview in an open settings dialog, an active text input
    /// with a blinking configured cursor style, or (with no dialog) the focused pane's visible
    /// app cursor. Static styles and static previews never cause tick redraws.
    pub fn tick(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.workspace_pulse_started);
        let pulse_level = workspace_pulse_level_for_elapsed(elapsed);
        if pulse_level != self.workspace_pulse_level {
            self.workspace_pulse_level = pulse_level;
            if self.has_visible_pulsing_indicator() {
                self.dirty = true;
            }
        }
        if now.saturating_duration_since(self.blink_last_toggle) < CURSOR_BLINK_INTERVAL {
            return;
        }
        self.blink_visible = !self.blink_visible;
        self.blink_last_toggle = now;
        if self.has_blinking_cursor() {
            self.dirty = true;
        }
    }

    /// Align idle wakeups to frame boundaries even when drawing takes part of a frame.
    pub(super) fn pulse_timeout(&self, now: Instant, idle: Duration) -> Duration {
        if !self.has_visible_pulsing_indicator() {
            return idle;
        }
        let elapsed = now.saturating_duration_since(self.workspace_pulse_started);
        if workspace_pulse_level_for_elapsed(elapsed) != self.workspace_pulse_level {
            return Duration::ZERO;
        }
        let frames = WORKSPACE_PULSE_CYCLE_STEPS as u128;
        let offset = (elapsed.as_millis() * frames) % PULSE_CYCLE_MS;
        let remaining = (PULSE_CYCLE_MS - offset).div_ceil(frames);
        idle.min(Duration::from_millis(remaining as u64))
    }

    fn has_visible_pulsing_indicator(&self) -> bool {
        if self.view.state.sidebar_collapsed
            || self.view.layout.sidebar.is_empty()
            || self.view.layout.sidebar_items.is_empty()
        {
            return false;
        }
        self.view.layout.sidebar_items.iter().any(|item| {
            !item.rect.is_empty() && self.view.running_workspaces.contains(&item.workspace)
        })
    }

    fn has_blinking_cursor(&self) -> bool {
        if let Some(dialog) = &self.dialog {
            let text_cursor = self.view.config.cursor_style.blinks() && dialog.has_text_cursor();
            let preview = match dialog {
                DialogState::Settings(form) => {
                    let closed_preview_blinks = form
                        .fields
                        .get(settings::FIELD_CURSOR_STYLE)
                        .and_then(SettingsValue::cursor_style)
                        .is_some_and(|style| style.blinks());
                    let open_cursor_preview =
                        form.open_select == Some(settings::FIELD_CURSOR_STYLE);
                    closed_preview_blinks || open_cursor_preview
                }
                DialogState::Help(_) | DialogState::Confirm(_) => false,
                DialogState::NewWorkspace(_)
                | DialogState::Rename(_)
                | DialogState::StartupCommand(_) => false,
            };
            return text_cursor || preview;
        }
        if !self.view.config.cursor_style.blinks() {
            return false;
        }
        self.focused_viewport().is_some_and(|viewport| {
            viewport.cursor.visible
                && viewport.cursor.shape != CursorShapeView::Hidden
                && viewport.display_offset == 0
        })
    }

    /// Makes the cursor visible again and restarts the blink interval (called on local user
    /// input so typing feels responsive). Terminal output never resets the blink timer: a
    /// continuously updating pane (a spinner, a clock, an agent TUI) would otherwise keep the
    /// cursor permanently frozen in the visible phase.
    fn reset_blink(&mut self) {
        self.blink_last_toggle = Instant::now();
        if !self.blink_visible {
            self.blink_visible = true;
            self.dirty = true;
        }
    }

    /// Title the client should set on its outer terminal window/tab: the active workspace name.
    pub fn terminal_title(&self) -> String {
        self.view
            .state
            .active_workspace()
            .map(|workspace| workspace.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or("fram")
            .to_string()
    }

    pub fn lang(&self) -> Lang {
        self.view.config.language
    }

    /// Effective hint-bar context from the open overlay and focus state.
    pub fn hint_context(&self) -> HintContext {
        if let Some(dialog) = &self.dialog {
            return match dialog {
                DialogState::Settings(form) if form.open_select.is_some() => {
                    HintContext::SettingsDropdown
                }
                DialogState::Settings(_) => HintContext::Settings,
                DialogState::Help(_) => HintContext::Help,
                DialogState::Confirm(_) => HintContext::Confirm,
                _ => HintContext::Dialog,
            };
        }
        if self.menu.is_some() {
            HintContext::Menu
        } else if self.view.focused.is_some() {
            HintContext::Pane
        } else {
            match self.focus_area {
                FocusArea::Pane => HintContext::Pane,
                FocusArea::Sidebar => HintContext::Sidebar,
                FocusArea::TabBar => HintContext::TabBar,
                FocusArea::Workspace => HintContext::Workspace,
            }
        }
    }

    /// Active tab's floating entry for the focused pane when that pane is floating.
    fn focused_floating_entry(&self) -> Option<(PaneId, bool)> {
        let pane = self.view.focused?;
        let entry = self
            .view
            .state
            .active_tab()?
            .floating
            .iter()
            .find(|entry| entry.pane == pane)?;
        Some((entry.pane, entry.minimized))
    }

    /// Contextual hints for the current view state, omitting shortcuts that are no-ops here
    /// (zoom for a single-pane tab or minimized floating pane, and minimize for a tiled pane).
    pub fn context_hints(&self, context: HintContext) -> Vec<Hint> {
        let prefix = crate::input::prefix_display(&self.view.config.prefix);
        let lang = self.lang();
        let mut hints = hints_for(context, lang, &prefix);
        if context == HintContext::Pane {
            if !self
                .view
                .focused
                .is_some_and(|pane| pane_can_zoom(&self.view, pane))
            {
                let zoom_label = i18n::t(lang, "hint.pane.zoom");
                hints.retain(|hint| hint.text != zoom_label);
            }
            if self.focused_floating_entry().is_none() {
                let minimize_label = i18n::t(lang, "hint.pane.minimize");
                hints.retain(|hint| hint.text != minimize_label);
            }
        }
        hints
    }

    fn hint_page_key_for(&self, context: HintContext, width: u16) -> HintPageKey {
        HintPageKey {
            context,
            lang: self.lang(),
            prefix: crate::input::prefix_display(&self.view.config.prefix),
            width,
        }
    }

    /// Current page shown for a paged hint line of `context` and `width`.
    pub fn hint_page_for(&self, context: HintContext, width: u16) -> usize {
        let key = self.hint_page_key_for(context, width);
        if self.hint_page_key.as_ref() == Some(&key) {
            self.hint_page
        } else {
            0
        }
    }

    /// The focused pane when its viewport is known.
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.view
            .focused
            .filter(|pane| self.viewports.contains_key(pane))
    }

    pub fn focused_viewport(&self) -> Option<&ViewportState> {
        let pane = self.focused_pane()?;
        self.viewports.get(&pane)
    }

    pub(super) fn input_too_large(&mut self) {
        self.push_toast(Toast {
            level: ToastLevel::Error,
            message: i18n::t(self.lang(), "error.input_too_large").into(),
        });
    }

    fn send(&mut self, message: ClientMsg) {
        if let Err(error) = self.transport.send_message(&message) {
            if matches!(error, FrameError::TooLarge) {
                self.input_too_large();
                return;
            }
            tracing::warn!(error = %error, "failed to send a message to the server");
            if self.should_quit.is_none() {
                self.should_quit = Some(ExitReason::ConnLost(match error {
                    FrameError::Io(e) => e.to_string(),
                    other => other.to_string(),
                }));
            }
        }
    }

    /// Applies a frame received from the server.
    pub fn handle_server(&mut self, message: ServerMsg) {
        match message {
            ServerMsg::Snapshot(snapshot) => self.apply_snapshot(*snapshot),
            ServerMsg::View(view) => self.apply_view(*view),
            ServerMsg::Pane(delta) => self.apply_delta(*delta),
            ServerMsg::Toast(toast) => {
                // A failed settings save answers with an error toast (no View): stop waiting so
                // a later unrelated View cannot close the dialog by accident.
                if toast.level == ToastLevel::Error {
                    self.pending_config = None;
                }
                self.push_toast(toast);
            }
            ServerMsg::Detached { reason } => {
                tracing::info!(?reason, "server detached the client");
                self.should_quit = Some(ExitReason::Detached);
            }
            ServerMsg::Fatal { code, message } => {
                tracing::error!(?code, %message, "server reported a fatal error");
                self.should_quit = Some(ExitReason::Fatal { code, message });
            }
            ServerMsg::Welcome { .. } | ServerMsg::Status(_) => {
                tracing::debug!("ignoring unexpected server message after handshake");
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: crate::protocol::Snapshot) {
        self.view = snapshot.view;
        self.viewports.clear();
        self.pending_resync.clear();
        for delta in &snapshot.panes {
            if let Some(viewport) = ViewportState::from_full(delta) {
                self.viewports.insert(delta.pane, viewport);
            }
        }
        self.menu = None;
        self.dialog = None;
        self.scroll_drag = None;
        self.left_button_down = false;
        self.pending_config = None;
        self.refresh_config();
        self.surface_config_warning();
        self.reset_blink();
        self.dirty = true;
    }

    fn apply_view(&mut self, view: SessionView) {
        let active_panes = active_tab_panes(&view);
        // Only panes still present in the runtime view keep their cached terminal content.
        // Stopped workspaces omit their runtimes, so stale active-tab viewports are dropped
        // while exited-but-present runtimes keep their display.
        let live: BTreeSet<PaneId> = view
            .runtime
            .iter()
            .map(|runtime| runtime.pane)
            .filter(|pane| active_panes.contains(pane))
            .collect();
        let pending_applied = self.pending_config.as_ref() == Some(&view.config);
        // A title can also resize the tab label. Pane menus only depend on the target
        // pane's geometry, so keep their selection and hover across those updates.
        if let Some(menu) = &self.menu {
            let stale = match menu.kind {
                MenuKind::PaneBorder { pane } | MenuKind::FloatingPane { pane } => {
                    let target = self.view.layout.panes.iter().find(|p| p.pane == pane);
                    !live.contains(&pane)
                        || target.is_none()
                        || target != view.layout.panes.iter().find(|p| p.pane == pane)
                }
                _ => self.view.layout != view.layout || self.view.focused != view.focused,
            };
            if stale || self.view.config != view.config {
                self.menu = None;
            }
        }
        self.view = view;
        self.viewports.retain(|pane, _| live.contains(pane));
        self.pending_resync.retain(|pane| live.contains(pane));
        self.scroll_drag = None;
        // The settings dialog closes once the server confirmed the saved configuration, which
        // also switches the UI language immediately.
        if pending_applied {
            self.pending_config = None;
            if matches!(self.dialog, Some(DialogState::Settings(_))) {
                self.dialog = None;
            }
        }
        // A rename dialog closes when its target no longer exists.
        let target_gone = self
            .dialog
            .as_ref()
            .is_some_and(|dialog| !dialog_target_exists(dialog, &self.view));
        if target_gone {
            self.dialog = None;
        }
        self.refresh_config();
        self.surface_config_warning();
        self.dirty = true;
    }

    fn refresh_config(&mut self) {
        self.theme = Theme::from_config(&self.view.config);
        let chord = match parse_chord(&self.view.config.prefix) {
            Some(chord) => chord,
            None => {
                tracing::warn!(
                    prefix = %self.view.config.prefix,
                    "invalid prefix in view; using default"
                );
                default_prefix_chord()
            }
        };
        self.prefix_chord = chord.clone();
        self.prefix.set_prefix(chord);
        if !self.view.config.auto_focus {
            self.hover_pane = None;
        }
    }

    /// Shows the server's configuration warning as a warning toast once per distinct value.
    ///
    /// Repeating a view with the same warning does not duplicate the toast; clearing the warning
    /// (or replacing it with a blank value) allows an identical warning to be shown again later.
    fn surface_config_warning(&mut self) {
        let warning = self
            .view
            .config_warning
            .as_deref()
            .filter(|warning| !warning.trim().is_empty())
            .map(str::to_string);
        if warning.as_deref() == self.last_config_warning.as_deref() {
            return;
        }
        let Some(warning) = warning else {
            self.last_config_warning = None;
            return;
        };
        let lang = self.view.config.language;
        let message = format!("{}: {}", i18n::t(lang, "toast.config_warning"), warning);
        self.last_config_warning = Some(warning);
        self.push_toast(Toast {
            level: ToastLevel::Warn,
            message,
        });
    }

    fn apply_delta(&mut self, delta: PaneDelta) {
        let pane = delta.pane;
        if let Some(viewport) = self.viewports.get_mut(&pane) {
            if viewport.apply(&delta) {
                self.pending_resync.remove(&pane);
                self.dirty = true;
            } else {
                tracing::debug!(
                    pane,
                    rev = delta.rev,
                    "delta out of sequence; requesting resync"
                );
                self.request_resync(pane);
                self.dirty = true;
            }
            return;
        }

        // Unknown pane: a full delta is self-contained, anything else needs a resync.
        if let Some(viewport) = ViewportState::from_full(&delta) {
            self.viewports.insert(pane, viewport);
            self.pending_resync.remove(&pane);
            self.dirty = true;
        } else {
            self.request_resync(pane);
        }
    }

    fn request_resync(&mut self, pane: PaneId) {
        if self.pending_resync.insert(pane) {
            tracing::debug!(pane, "requesting pane resync");
            self.send(ClientMsg::ResyncPane { pane });
        }
    }

    /// Shows a toast (from the server or generated locally).
    pub fn push_toast(&mut self, toast: Toast) {
        let expires_at = Instant::now() + toast_ttl(toast.level);
        self.toasts.push(ToastEntry { toast, expires_at });
        if self.toasts.len() > MAX_TOASTS {
            let overflow = self.toasts.len() - MAX_TOASTS;
            self.toasts.drain(0..overflow);
        }
        self.dirty = true;
    }

    /// Drops expired toasts. Returns `true` when the list changed.
    pub fn expire_toasts(&mut self, now: Instant) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|entry| entry.expires_at > now);
        let changed = self.toasts.len() != before;
        if changed {
            self.dirty = true;
        }
        changed
    }
}

/// Pane ids belonging to the active tab of `view` (pane map keys plus tree/floating ids).
pub fn active_tab_panes(view: &SessionView) -> BTreeSet<PaneId> {
    let mut panes = BTreeSet::new();
    if let Some(tab) = view.state.active_tab() {
        panes.extend(tab.panes.keys().copied());
        panes.extend(tab.pane_ids());
    }
    panes
}

/// Finds pane metadata (tiled or floating) in any workspace and tab of `view`.
/// Whether `pane` can toggle transient zoom: it must be a visible tiled or floating pane in the
/// active tab when the active tab has more than one pane.
fn pane_can_zoom(view: &SessionView, pane: PaneId) -> bool {
    view.state.active_tab().is_some_and(|tab| {
        tab.panes.contains_key(&pane)
            && tab.pane_ids().len() > 1
            && !tab.is_minimized(pane)
            && (tab.is_floating(pane) || crate::model::ops::tiled_panes(&tab.root).contains(&pane))
    })
}

fn find_pane(view: &SessionView, id: PaneId) -> Option<&crate::model::Pane> {
    view.state
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .find_map(|tab| tab.panes.get(&id))
}

/// Returns `true` when a modal dialog's target still exists in the view.
fn dialog_target_exists(dialog: &DialogState, view: &SessionView) -> bool {
    match dialog {
        DialogState::Rename(rename) => match rename.target {
            RenameTarget::Workspace(id) => view.state.workspaces.iter().any(|ws| ws.id == id),
            RenameTarget::Tab(id) => view
                .state
                .workspaces
                .iter()
                .any(|ws| ws.tabs.iter().any(|tab| tab.id == id)),
            RenameTarget::Pane(id) => view
                .state
                .workspaces
                .iter()
                .any(|ws| ws.tabs.iter().any(|tab| tab.panes.contains_key(&id))),
        },
        DialogState::StartupCommand(startup) => find_pane(view, startup.pane).is_some(),
        DialogState::Confirm(confirm) => match confirm.action {
            ConfirmAction::ClosePane(pane) => find_pane(view, pane).is_some(),
            ConfirmAction::CloseTab(tab) => view
                .state
                .workspaces
                .iter()
                .any(|ws| ws.tabs.iter().any(|candidate| candidate.id == tab)),
            ConfirmAction::RemoveWorkspace(workspace) => {
                view.state.workspaces.iter().any(|ws| ws.id == workspace)
            }
            ConfirmAction::StopWorkspaceSessions(workspace) => {
                view.state.workspaces.iter().any(|ws| ws.id == workspace)
            }
        },
        DialogState::NewWorkspace(_) | DialogState::Settings(_) | DialogState::Help(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::menu::MenuEntry;
    use crate::config::Config;
    use crate::layout::{PaneLayout, compute_layout};
    use crate::model::ops::fixtures as ops;
    use crate::model::{Dir, PersistedState, TabId, WorkspaceId};
    use crate::protocol::{CursorShapeView, KeyCodeDto, LineUpdate, PaneRuntimeView, SessionView};
    use ratatui::style::Color;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct RecordingTransport {
        sent: Rc<RefCell<Vec<ClientMsg>>>,
        fail: Rc<RefCell<Option<String>>>,
    }

    impl ClientTransport for RecordingTransport {
        fn send_message(&self, message: &ClientMsg) -> Result<(), FrameError> {
            if let Some(error) = self.fail.borrow().as_ref() {
                return Err(FrameError::Io(std::io::Error::other(error.clone())));
            }
            crate::protocol::write_client_frame(&mut std::io::sink(), message)?;
            self.sent.borrow_mut().push(message.clone());
            Ok(())
        }
    }

    fn session_view(prefix: &str, size: (u16, u16)) -> SessionView {
        session_view_with(prefix, size, Lang::En)
    }

    fn session_view_with(prefix: &str, size: (u16, u16), language: Lang) -> SessionView {
        let (state, _) =
            PersistedState::single_pane("ws", Path::new("/tmp/ws"), Path::new("/tmp/ws"));
        let config = Config {
            prefix: prefix.to_string(),
            language,
            ..Config::default()
        };
        let layout = compute_layout(&state, &config, size.0, size.1);
        SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            running_workspaces: Vec::new(),
            focused: Some(3),
            layout,
        }
    }

    fn cell(symbol: &str) -> CellWire {
        CellWire(symbol.to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0)
    }

    fn row(symbols: &[&str], cols: u16) -> LineView {
        let mut cells: Vec<CellWire> = symbols.iter().map(|s| cell(s)).collect();
        cells.resize(cols as usize, cell(" "));
        LineView { cells }
    }

    fn full_delta(pane: PaneId, rev: u64, cols: u16, rows: u16, first_row: &[&str]) -> PaneDelta {
        let mut lines = vec![row(first_row, cols)];
        for _ in 1..rows {
            lines.push(row(&[], cols));
        }
        PaneDelta {
            pane,
            rev,
            cols,
            rows,
            body: DeltaBody::Full { lines },
            cursor: CursorView {
                row: 0,
                col: 0,
                visible: true,
                shape: CursorShapeView::Block,
            },
            modes: PaneModes::default(),
            display_offset: 0,
        }
    }

    fn partial_delta(
        pane: PaneId,
        rev: u64,
        cols: u16,
        rows: u16,
        updates: &[(u16, &[&str])],
    ) -> PaneDelta {
        let lines = updates
            .iter()
            .map(|(r, symbols)| LineUpdate {
                row: *r,
                line: row(symbols, cols),
            })
            .collect();
        PaneDelta {
            pane,
            rev,
            cols,
            rows,
            body: DeltaBody::Partial { lines },
            cursor: CursorView {
                row: 1,
                col: 2,
                visible: true,
                shape: CursorShapeView::Beam,
            },
            modes: PaneModes {
                app_cursor: true,
                ..PaneModes::default()
            },
            display_offset: 0,
        }
    }

    const TEST_SIZE: (u16, u16) = (60, 16);

    fn app_with(transport: &RecordingTransport) -> ClientApp {
        let view = session_view("C-b", TEST_SIZE);
        let layout = &view.layout;
        let content = layout.panes[0].content;
        let delta = full_delta(3, 1, content.w, content.h, &["h", "i"]);
        ClientApp::new(view, vec![delta], Box::new(transport.clone()), TEST_SIZE)
    }

    fn set_startup_command(app: &mut ClientApp, pane: PaneId, command: Option<&str>) {
        for workspace in &mut app.view.state.workspaces {
            for tab in &mut workspace.tabs {
                if let Some(metadata) = tab.panes.get_mut(&pane) {
                    metadata.startup_command = command.map(str::to_string);
                }
            }
        }
    }

    fn set_startup_command_delay(app: &mut ClientApp, pane: PaneId, delay_ms: u32) {
        for workspace in &mut app.view.state.workspaces {
            for tab in &mut workspace.tabs {
                if let Some(metadata) = tab.panes.get_mut(&pane) {
                    metadata.startup_command_delay_ms = delay_ms;
                }
            }
        }
    }

    fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn press_char(app: &mut ClientApp, c: char) {
        app.handle_term(Event::Key(key_event(KeyCode::Char(c), KeyModifiers::NONE)));
    }

    fn press_prefix(app: &mut ClientApp) {
        app.handle_term(Event::Key(key_event(
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
        )));
    }

    fn mouse(kind: MouseKindDto, button: Option<MouseButtonDto>, col: u16, row: u16) -> MouseInput {
        MouseInput {
            kind,
            button,
            col,
            row,
            mods: Mods::default(),
        }
    }

    fn send_mouse(app: &mut ClientApp, input: MouseInput) {
        let kind = match (input.kind, input.button) {
            (MouseKindDto::Down, Some(b)) => {
                crossterm::event::MouseEventKind::Down(crossterm_button(b))
            }
            (MouseKindDto::Up, Some(b)) => {
                crossterm::event::MouseEventKind::Up(crossterm_button(b))
            }
            (MouseKindDto::Drag, Some(b)) => {
                crossterm::event::MouseEventKind::Drag(crossterm_button(b))
            }
            (MouseKindDto::Move, _) => crossterm::event::MouseEventKind::Moved,
            (MouseKindDto::WheelUp, _) => crossterm::event::MouseEventKind::ScrollUp,
            (MouseKindDto::WheelDown, _) => crossterm::event::MouseEventKind::ScrollDown,
            (MouseKindDto::WheelLeft, _) => crossterm::event::MouseEventKind::ScrollLeft,
            (MouseKindDto::WheelRight, _) => crossterm::event::MouseEventKind::ScrollRight,
            (_, None) => crossterm::event::MouseEventKind::Moved,
        };
        let mut modifiers = crossterm::event::KeyModifiers::NONE;
        if input.mods.shift {
            modifiers |= crossterm::event::KeyModifiers::SHIFT;
        }
        if input.mods.ctrl {
            modifiers |= crossterm::event::KeyModifiers::CONTROL;
        }
        if input.mods.alt {
            modifiers |= crossterm::event::KeyModifiers::ALT;
        }
        if input.mods.super_key {
            modifiers |= crossterm::event::KeyModifiers::SUPER;
        }
        app.handle_term(Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: input.col,
            row: input.row,
            modifiers,
        }));
    }

    fn send_mouse_with_ctrl(
        app: &mut ClientApp,
        kind: MouseKindDto,
        button: Option<MouseButtonDto>,
        col: u16,
        row: u16,
        ctrl: bool,
    ) {
        let mut input = mouse(kind, button, col, row);
        input.mods.ctrl = ctrl;
        send_mouse(app, input);
    }

    fn drag_msg(col: u16, row: u16, ctrl: bool) -> ClientMsg {
        ClientMsg::Input(InputEvent::Mouse(MouseInput {
            kind: MouseKindDto::Drag,
            button: Some(MouseButtonDto::Left),
            col,
            row,
            mods: Mods {
                ctrl,
                ..Mods::default()
            },
        }))
    }

    fn app_with_reorder_targets(
        transport: &RecordingTransport,
    ) -> (ClientApp, Vec<TabId>, Vec<WorkspaceId>) {
        let mut view = session_view("C-b", TEST_SIZE);
        let ws0 = view.state.active_workspace.expect("ws0");
        let mut tabs = vec![view.state.active_tab().expect("tab0").id];
        for title in ["second", "third"] {
            let pane = ops::alloc_id(&mut view.state);
            let tab = ops::alloc_id(&mut view.state);
            let ws = view.state.active_workspace_mut().expect("active workspace");
            tabs.push(ops::new_tab(ws, tab, Some(title.to_string()), pane));
        }
        let mut workspaces = vec![ws0];
        for name in ["two", "three"] {
            let pane = ops::alloc_id(&mut view.state);
            let path = Path::new("/tmp").join(name);
            workspaces.push(ops::new_workspace(
                &mut view.state,
                name.to_string(),
                path,
                pane,
            ));
        }
        view.state.active_workspace = Some(ws0);
        if let Some(ws) = view.state.active_workspace_mut() {
            ws.active_tab = Some(tabs[1]);
        }
        view.layout = compute_layout(&view.state, &view.config, TEST_SIZE.0, TEST_SIZE.1);
        let app = ClientApp::new(view, Vec::new(), Box::new(transport.clone()), TEST_SIZE);
        (app, tabs, workspaces)
    }

    fn menu_index_of(menu: &MenuState, action: &MenuAction) -> usize {
        menu.entries
            .iter()
            .position(|entry| entry.as_item().is_some_and(|item| &item.action == action))
            .expect("menu item")
    }

    fn click_menu_item(app: &mut ClientApp, index: usize) {
        let row = app.menu.as_ref().expect("menu").item_rect(index);
        send_mouse(
            app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
    }

    fn crossterm_button(button: MouseButtonDto) -> crossterm::event::MouseButton {
        match button {
            MouseButtonDto::Left => crossterm::event::MouseButton::Left,
            MouseButtonDto::Right => crossterm::event::MouseButton::Right,
            MouseButtonDto::Middle => crossterm::event::MouseButton::Middle,
        }
    }

    fn add_default_tab(app: &mut ClientApp, title: Option<&str>) -> TabId {
        let pane = ops::alloc_id(&mut app.view.state);
        let tab = ops::alloc_id(&mut app.view.state);
        let ws = app.view.state.active_workspace_mut().expect("workspace");
        let id = ops::new_tab(ws, tab, title.map(str::to_string), pane);
        app.view.layout =
            compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        id
    }

    fn confirm_state(app: &ClientApp) -> (ConfirmAction, ConfirmChoice) {
        match app.dialog.as_ref() {
            Some(DialogState::Confirm(confirm)) => (confirm.action, confirm.choice),
            other => panic!("expected confirmation dialog, got {other:?}"),
        }
    }

    #[test]
    fn initial_viewport_comes_from_snapshot() {
        let transport = RecordingTransport::default();
        let app = app_with(&transport);
        let viewport = app.focused_viewport().expect("viewport");
        let content = &app.view.layout.panes[0].content;

        assert_eq!(viewport.cols, content.w);
        assert_eq!(viewport.rows, content.h);
        assert_eq!(viewport.lines.len(), content.h as usize);
        assert!(
            viewport
                .lines
                .iter()
                .all(|row| row.len() == content.w as usize)
        );
        assert_eq!(
            viewport.row_text(0),
            format!("hi{}", " ".repeat(content.w as usize - 2))
        );
        assert!(viewport.contains_text("hi"));
        assert_eq!(viewport.rev, 1);
    }

    #[test]
    fn partial_delta_updates_rows_and_cursor() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let content = app.view.layout.panes[0].content;

        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            2,
            content.w,
            content.h,
            &[(1, &["o", "k"])],
        ))));

        let viewport = app.focused_viewport().expect("viewport");
        assert_eq!(viewport.rev, 2);
        assert!(viewport.row_text(1).starts_with("ok"));
        assert!(viewport.row_text(0).starts_with("hi"));
        assert_eq!((viewport.cursor.row, viewport.cursor.col), (1, 2));
        assert_eq!(viewport.cursor.shape, CursorShapeView::Beam);
        assert!(viewport.modes.app_cursor);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn out_of_sequence_partial_requests_resync_once() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let c = app.view.layout.panes[0].content;

        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            5,
            c.w,
            c.h,
            &[(0, &["x"])],
        ))));
        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            6,
            c.w,
            c.h,
            &[(0, &["y"])],
        ))));

        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], ClientMsg::ResyncPane { pane: 3 });
        assert_eq!(app.focused_viewport().expect("viewport").rev, 1);
        drop(sent);

        app.handle_server(ServerMsg::Pane(Box::new(full_delta(
            3,
            7,
            c.w,
            c.h,
            &["r", "e", "s"],
        ))));
        assert!(
            app.focused_viewport()
                .expect("viewport")
                .row_text(0)
                .starts_with("res")
        );
        assert!(app.pending_resync.is_empty());

        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            8,
            c.w,
            c.h,
            &[(1, &["z"])],
        ))));
        assert!(
            app.focused_viewport()
                .expect("viewport")
                .row_text(1)
                .starts_with("z")
        );
    }

    #[test]
    fn resized_full_delta_replaces_dimensions() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_server(ServerMsg::Pane(Box::new(full_delta(
            3,
            2,
            5,
            2,
            &["a", "b", "c"],
        ))));

        let viewport = app.focused_viewport().expect("viewport");
        assert_eq!((viewport.cols, viewport.rows), (5, 2));
        assert_eq!(viewport.lines.len(), 2);
        assert!(viewport.lines.iter().all(|row| row.len() == 5));
        assert_eq!(viewport.row_text(0), "abc  ");
    }

    #[test]
    fn partial_with_mismatched_size_requests_resync() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            2,
            3,
            1,
            &[(0, &["x"])],
        ))));

        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::ResyncPane { pane: 3 }
        );
    }

    #[test]
    fn view_prunes_viewports_of_removed_panes_and_updates_prefix() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let mut view = session_view("C-a", TEST_SIZE);
        view.runtime.clear();
        view.state.workspaces.clear();
        view.focused = None;

        app.handle_server(ServerMsg::View(Box::new(view)));

        assert!(app.viewports.is_empty());
        assert_eq!(app.prefix_chord, parse_chord("C-a").expect("chord"));
        assert_eq!(app.prefix.prefix(), &parse_chord("C-a").expect("chord"));
    }

    #[test]
    fn apply_view_drops_stopped_viewports_but_keeps_exited_runtime_viewports() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let mut panes: Vec<PaneId> = app.viewports.keys().copied().collect();
        assert_eq!(panes.len(), 2);
        let exited = panes.pop().expect("exited pane");
        let stopped = panes.pop().expect("stopped pane");
        assert_ne!(exited, stopped);

        // The stopped pane vanished from the active-tab runtime list; the exited shell is
        // still present in the runtime view and keeps its cached display.
        let mut view = app.view.clone();
        view.runtime = vec![PaneRuntimeView {
            pane: exited,
            osc_title: None,
            exited: Some(crate::protocol::ExitInfo {
                code: Some(0),
                signal: None,
            }),
        }];
        view.running_workspaces.clear();
        app.pending_resync.insert(exited);
        app.pending_resync.insert(stopped);
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert!(app.viewports.contains_key(&exited));
        assert!(!app.viewports.contains_key(&stopped));
        assert!(app.pending_resync.contains(&exited));
        assert!(!app.pending_resync.contains(&stopped));

        // After stopping the whole workspace the active tab runtime list is empty, so every
        // active-tab viewport is dropped and panes render blank frames.
        let mut stopped_view = app.view.clone();
        stopped_view.runtime.clear();
        stopped_view.running_workspaces.clear();
        app.handle_server(ServerMsg::View(Box::new(stopped_view)));
        assert!(app.viewports.is_empty());
        assert!(app.pending_resync.is_empty());
    }

    #[test]
    fn config_warning_is_surfaced_once_per_distinct_warning() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        assert!(app.toasts.is_empty());

        let mut view = session_view("C-b", TEST_SIZE);
        view.config_warning = Some("min pane width raised".to_string());
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].toast.level, ToastLevel::Warn);
        assert_eq!(
            app.toasts[0].toast.message,
            format!(
                "{}: min pane width raised",
                i18n::t(Lang::En, "toast.config_warning")
            )
        );

        // Repeating the same warning does not duplicate the toast.
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.toasts.len(), 1);

        // A changed warning is surfaced as a new toast.
        view.config_warning = Some("sidebar clamped".to_string());
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.toasts.len(), 2);
        assert_eq!(app.toasts[1].toast.level, ToastLevel::Warn);
        assert_eq!(
            app.toasts[1].toast.message,
            format!(
                "{}: sidebar clamped",
                i18n::t(Lang::En, "toast.config_warning")
            )
        );

        // Clearing the warning allows a later identical warning to be shown again.
        view.config_warning = None;
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.toasts.len(), 2);
        view.config_warning = Some("sidebar clamped".to_string());
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.toasts.len(), 3);

        // Blank warnings behave like absent ones and do not toast.
        view.config_warning = Some("   ".to_string());
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert_eq!(app.toasts.len(), 3);
    }

    #[test]
    fn snapshot_config_warning_pushes_warn_toast_in_view_language() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let mut view = session_view_with("C-b", TEST_SIZE, Lang::Ru);
        view.config_warning = Some("invalid setting removed".to_string());
        let snapshot = crate::protocol::Snapshot {
            view,
            panes: Vec::new(),
        };
        app.handle_server(ServerMsg::Snapshot(Box::new(snapshot)));
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].toast.level, ToastLevel::Warn);
        assert_eq!(
            app.toasts[0].toast.message,
            format!(
                "{}: invalid setting removed",
                i18n::t(Lang::Ru, "toast.config_warning")
            )
        );
    }

    #[test]
    fn initial_view_config_warning_is_surfaced_on_construction() {
        let transport = RecordingTransport::default();
        let mut view = session_view("C-b", TEST_SIZE);
        view.config_warning = Some("fixed on startup".to_string());
        let content = view.layout.panes[0].content;
        let delta = full_delta(3, 1, content.w, content.h, &["h", "i"]);
        let app = ClientApp::new(view, vec![delta], Box::new(transport.clone()), TEST_SIZE);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].toast.level, ToastLevel::Warn);
        assert_eq!(
            app.toasts[0].toast.message,
            format!(
                "{}: fixed on startup",
                i18n::t(Lang::En, "toast.config_warning")
            )
        );
    }

    #[test]
    fn title_updates_keep_menu_selection_and_layout_changes_close_menu() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let border = app.view.layout.panes[0].outer;
        app.open_menu(
            MenuKind::PaneBorder { pane: 3 },
            Pos {
                x: border.x,
                y: border.y,
            },
        );
        assert!(app.menu.is_some());

        let row = app.menu.as_ref().unwrap().item_rect(1);
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, row.x, row.y));
        let open = app.menu.clone().unwrap();
        assert_eq!(open.hover, Some(1));
        let mut view = app.view.clone();
        view.runtime[0].osc_title = Some("Agent running".into());
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.menu.as_ref(), Some(&open));
        view.state
            .active_tab_mut()
            .unwrap()
            .panes
            .get_mut(&3)
            .unwrap()
            .title = Some("A much longer title".into());
        view.layout = compute_layout(&view.state, &view.config, TEST_SIZE.0, TEST_SIZE.1);
        assert_ne!(app.view.layout.tab_items, view.layout.tab_items);
        app.handle_server(ServerMsg::View(Box::new(view.clone())));
        assert_eq!(app.menu.as_ref(), Some(&open));
        view.layout.panes.clear();
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert!(app.menu.is_none());

        // A rename dialog for an existing pane survives a view update...
        app.open_dialog(DialogKind::RenamePane(3));
        assert!(app.dialog.is_some());
        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
        assert!(app.dialog.is_some());

        // ...but closes when the target disappears.
        let mut view = session_view("C-b", TEST_SIZE);
        view.state.workspaces.clear();
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn toasts_accumulate_and_expire_with_level_ttl() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        for i in 0..6 {
            app.handle_server(ServerMsg::Toast(Toast {
                level: ToastLevel::Info,
                message: format!("toast {i}"),
            }));
        }
        assert_eq!(app.toasts.len(), MAX_TOASTS);
        assert_eq!(app.toasts[0].toast.message, "toast 2");

        let future = Instant::now() + TOAST_TTL + Duration::from_secs(1);
        assert!(app.expire_toasts(future));
        assert!(app.toasts.is_empty());
        assert!(!app.expire_toasts(future));

        app.handle_server(ServerMsg::Toast(Toast {
            level: ToastLevel::Error,
            message: "boom".to_string(),
        }));
        assert_eq!(toast_ttl(ToastLevel::Error), TOAST_ERROR_TTL);
        assert!(TOAST_ERROR_TTL > TOAST_TTL);
        let early = Instant::now() + TOAST_TTL + Duration::from_secs(1);
        assert!(!app.expire_toasts(early));
        assert_eq!(app.toasts.len(), 1);
        assert!(app.expire_toasts(Instant::now() + TOAST_ERROR_TTL + Duration::from_secs(1)));
    }

    #[test]
    fn typing_sends_keys_and_prefix_is_swallowed() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        press_char(&mut app, 'x');
        press_prefix(&mut app);
        assert!(app.prefix.pending());
        assert_eq!(transport.sent.borrow().len(), 1);

        // The key following the prefix is consumed by the prefix handler; `y` is unbound.
        press_char(&mut app, 'y');
        assert!(!app.prefix.pending());
        assert_eq!(
            transport.sent.borrow().len(),
            1,
            "prefix + unknown key does not forward the key"
        );

        // Unknown prefix key shows a localized info toast.
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].toast.level, ToastLevel::Info);
        assert_eq!(
            app.toasts[0].toast.message,
            i18n::t(Lang::En, "prefix.unknown")
        );

        // The next key goes to the terminal again.
        press_char(&mut app, 'x');
        assert_eq!(transport.sent.borrow().len(), 2);
    }

    #[test]
    fn prefix_twice_sends_prefix_key() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        press_prefix(&mut app);
        press_prefix(&mut app);

        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0],
            ClientMsg::Input(InputEvent::Key(default_prefix_chord()))
        );
        assert!(app.should_quit.is_none());
        assert!(app.toasts.is_empty());
    }

    #[test]
    fn prefix_d_detaches() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        press_prefix(&mut app);
        press_char(&mut app, 'd');

        assert_eq!(transport.sent.borrow().last(), Some(&ClientMsg::Detach));
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
    }

    #[test]
    fn prefix_actions_send_commands() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        press_prefix(&mut app);
        press_char(&mut app, '%');
        press_prefix(&mut app);
        press_char(&mut app, '"');
        press_prefix(&mut app);
        app.handle_term(Event::Key(key_event(KeyCode::Left, KeyModifiers::NONE)));
        press_prefix(&mut app);
        press_char(&mut app, 'c');
        press_prefix(&mut app);
        press_char(&mut app, 'x');

        let sent = transport.sent.borrow();
        assert_eq!(
            sent[0],
            ClientMsg::Command(Command::SplitPane {
                pane: Some(3),
                axis: Axis::Horizontal,
                cwd: None
            })
        );
        assert_eq!(
            sent[1],
            ClientMsg::Command(Command::SplitPane {
                pane: Some(3),
                axis: Axis::Vertical,
                cwd: None
            })
        );
        assert_eq!(
            sent[2],
            ClientMsg::Command(Command::FocusDir {
                dir: crate::model::Dir::Left
            })
        );
        assert_eq!(
            sent[3],
            ClientMsg::Command(Command::NewTab {
                workspace: None,
                cwd: None
            })
        );
        assert_eq!(sent[4], ClientMsg::Command(Command::ClosePane { pane: 3 }));
        assert_eq!(sent.len(), 5);
    }

    #[test]
    fn prefix_tab_navigation_wraps() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        {
            let pane = ops::alloc_id(&mut app.view.state);
            let tab_id = ops::alloc_id(&mut app.view.state);
            let ws = app.view.state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, Some("second".to_string()), pane);
        }
        // Tabs: id 2 (active_tab None currently? keep existing active tab as first).
        let tab_ids: Vec<TabId> = app
            .view
            .state
            .active_workspace()
            .expect("ws")
            .tabs
            .iter()
            .map(|tab| tab.id)
            .collect();
        assert_eq!(tab_ids.len(), 2);
        app.view
            .state
            .active_workspace_mut()
            .expect("ws")
            .active_tab = Some(tab_ids[0]);

        press_prefix(&mut app);
        press_char(&mut app, ']');
        press_prefix(&mut app);
        press_char(&mut app, '[');
        press_prefix(&mut app);
        press_char(&mut app, '2');
        press_prefix(&mut app);
        press_char(&mut app, '9');

        // The client only sends commands; the view stays on tab_ids[0] until a new View
        // arrives, so each navigation key is computed from the first tab.
        // `]` -> next tab; `[` from the first tab wraps to the last; `2` selects index 1;
        // `9` is out of range and ignored.
        let sent = transport.sent.borrow();
        assert_eq!(
            sent[0],
            ClientMsg::Command(Command::SelectTab { tab: tab_ids[1] })
        );
        assert_eq!(
            sent[1],
            ClientMsg::Command(Command::SelectTab { tab: tab_ids[1] })
        );
        assert_eq!(
            sent[2],
            ClientMsg::Command(Command::SelectTab { tab: tab_ids[1] })
        );
        assert_eq!(sent.len(), 3, "out-of-range tab index is ignored");
        drop(sent);

        // After the server selects the last tab, `]` wraps forward to the first tab.
        app.view
            .state
            .active_workspace_mut()
            .expect("ws")
            .active_tab = Some(tab_ids[1]);
        press_prefix(&mut app);
        press_char(&mut app, ']');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SelectTab { tab: tab_ids[0] }))
        );
    }

    #[test]
    fn no_focus_drops_keys_but_prefix_actions_still_work() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.focused = None;

        press_char(&mut app, 'x');
        press_prefix(&mut app);
        press_prefix(&mut app); // literal prefix key needs a focused pane
        assert!(transport.sent.borrow().is_empty());

        press_prefix(&mut app);
        press_char(&mut app, 'c');
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::NewTab {
                workspace: None,
                cwd: None
            })
        );

        // Split with no focus sends None so the server splits the last leaf.
        press_prefix(&mut app);
        press_char(&mut app, '%');
        assert_eq!(
            transport.sent.borrow()[1],
            ClientMsg::Command(Command::SplitPane {
                pane: None,
                axis: Axis::Horizontal,
                cwd: None
            })
        );

        // With no focused pane, pasted text is dropped.
        app.handle_term(Event::Paste("echo hi\n".to_string()));
        assert_eq!(transport.sent.borrow().len(), 2);
    }

    fn session_view_with_config(config: Config, size: (u16, u16)) -> SessionView {
        let (state, _) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let layout = compute_layout(&state, &config, size.0, size.1);
        SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            running_workspaces: Vec::new(),
            focused: Some(3),
            layout,
        }
    }

    fn press_key(app: &mut ClientApp, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_term(Event::Key(key_event(code, modifiers)));
    }

    fn type_text(app: &mut ClientApp, text: &str) {
        for ch in text.chars() {
            press_char(app, ch);
        }
    }

    fn clear_active_text(app: &mut ClientApp) {
        press_key(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    }

    fn settings_form(app: &ClientApp) -> &SettingsForm {
        match app.dialog.as_ref() {
            Some(DialogState::Settings(form)) => form,
            other => panic!("expected settings dialog, got {other:?}"),
        }
    }

    #[test]
    fn settings_keys_are_forwarded_and_do_not_intercept_terminal_keys() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        // F2, Ctrl+, and every other chord that is not the prefix go to the focused pane.
        let chords = [
            (KeyCode::F(2), KeyModifiers::NONE),
            (KeyCode::Char(','), KeyModifiers::CONTROL),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Char('w'), KeyModifiers::CONTROL),
            (KeyCode::Char('x'), KeyModifiers::ALT),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::F(1), KeyModifiers::NONE),
        ];
        for (code, modifiers) in chords {
            press_key(&mut app, code, modifiers);
            let last = transport.sent.borrow().last().cloned();
            assert!(
                matches!(last, Some(ClientMsg::Input(InputEvent::Key(_)))),
                "{code:?} with {modifiers:?} must reach the pane, got {last:?}"
            );
        }
        assert!(app.dialog.is_none());

        // Settings still open programmatically / from the menu, and Esc cancels locally.
        let sent_before = transport.sent.borrow().len();
        app.open_settings();
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);

        // Opening settings while a context menu is open closes the menu.
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        assert!(app.menu.is_some());
        app.open_settings();
        assert!(app.menu.is_none());
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
    }

    #[test]
    fn settings_navigation_and_validation_errors() {
        use crate::client::settings::{
            FIELD_LANGUAGE, FIELD_MIN_PANE_WIDTH, FIELD_PREFIX, FIELD_TEXT_COLOR,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);

        // Tab / Down move forward, Up / BackTab move backward, wrapping around.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, 1);
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_PREFIX);
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, 1);
        press_key(&mut app, KeyCode::BackTab, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).active_field,
            crate::client::settings::FIELD_BORDER_STYLE
        );
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);

        // Move to prefix, replace it with an invalid chord and try to save.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        clear_active_text(&mut app);
        assert_eq!(settings_form(&app).active_field, FIELD_PREFIX);
        type_text(&mut app, "bogus-");
        assert_eq!(
            settings_form(&app)
                .text(FIELD_PREFIX)
                .expect("prefix")
                .value,
            "bogus-"
        );
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            transport.sent.borrow().is_empty(),
            "invalid form is not sent"
        );
        let (field, message) = settings_form(&app).error.clone().expect("validation error");
        assert_eq!(field, FIELD_PREFIX);
        assert_eq!(message, i18n::t(Lang::En, "settings.error_prefix"));

        // Typing edits the field and clears the error.
        press_char(&mut app, 'C');
        assert!(settings_form(&app).error.is_none());
        assert_eq!(
            settings_form(&app)
                .text(FIELD_PREFIX)
                .expect("prefix")
                .value,
            "bogus-C"
        );
        // Repair the prefix so later validations are reached.
        clear_active_text(&mut app);
        type_text(&mut app, "C-a");

        // An out-of-range number reports a range error with bounds.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE); // on_close
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE); // min_pane_width
        assert_eq!(settings_form(&app).active_field, FIELD_MIN_PANE_WIDTH);
        clear_active_text(&mut app);
        type_text(&mut app, "3");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (field, message) = settings_form(&app).error.clone().expect("range error");
        assert_eq!(field, FIELD_MIN_PANE_WIDTH);
        assert!(message.contains(i18n::t(Lang::En, "settings.error_range")));
        assert!(message.contains("4..=200"), "message: {message}");

        // A non-numeric value reports a number error.
        clear_active_text(&mut app);
        type_text(&mut app, "abc");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (field, message) = settings_form(&app).error.clone().expect("number error");
        assert_eq!(field, FIELD_MIN_PANE_WIDTH);
        assert_eq!(message, i18n::t(Lang::En, "settings.error_number"));
        clear_active_text(&mut app);
        type_text(&mut app, "24");

        // Invalid text color is reported on the text_color field.
        for _ in 0..(FIELD_TEXT_COLOR - FIELD_MIN_PANE_WIDTH) {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_TEXT_COLOR);
        // Typing on a select field is ignored; the palette cannot produce invalid values, so
        // simulate a corrupted custom color directly in the form.
        press_char(&mut app, 'x');
        assert_eq!(
            settings_form(&app).fields[FIELD_TEXT_COLOR],
            SettingsValue::Color("white".to_string())
        );
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.fields[FIELD_TEXT_COLOR] = SettingsValue::Color("neon".to_string());
        }
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (field, message) = settings_form(&app).error.clone().expect("color error");
        assert_eq!(field, FIELD_TEXT_COLOR);
        assert_eq!(message, i18n::t(Lang::En, "settings.error_color"));
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn settings_save_sends_config_and_matching_view_applies_it() {
        use crate::client::settings::{
            FIELD_LANGUAGE, FIELD_PREFIX, FIELD_SHOW_PATHS, FIELD_SIDEBAR_WIDTH, FIELD_TEXT_COLOR,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();

        // Language: Space opens the dropdown, Down highlights Русский, Enter commits.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(settings_form(&app).open_select, Some(FIELD_LANGUAGE));
        assert_eq!(settings_form(&app).highlighted_option, 0);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).highlighted_option, 1);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(
            settings_form(&app).fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::Ru)
        );
        // Move to sidebar_width, replace "24" with "30".
        for _ in 0..FIELD_SIDEBAR_WIDTH {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_SIDEBAR_WIDTH);
        clear_active_text(&mut app);
        type_text(&mut app, "30");
        // Move past the floating-size inputs to show_paths: Space opens the list, Down selects
        // "No" and Enter commits.
        for _ in 0..(FIELD_SHOW_PATHS - FIELD_SIDEBAR_WIDTH) {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_SHOW_PATHS);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[FIELD_SHOW_PATHS],
            SettingsValue::Bool(false)
        );
        // Text color: skip auto-focus and pick lightblue (palette entry 12) from the color list.
        for _ in 0..(FIELD_TEXT_COLOR - FIELD_SHOW_PATHS) {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_TEXT_COLOR);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).highlighted_option,
            15,
            "white is the current text color"
        );
        for _ in 0..3 {
            press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).highlighted_option, 12);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[FIELD_TEXT_COLOR],
            SettingsValue::Color("lightblue".to_string())
        );
        // Up from text_color back to prefix, change C-b to C-a.
        for _ in 0..(FIELD_TEXT_COLOR - FIELD_PREFIX) {
            press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_PREFIX);
        clear_active_text(&mut app);
        type_text(&mut app, " C-a ");
        assert_eq!(settings_form(&app).text(2).expect("prefix").value, " C-a ");

        let expected = Config {
            language: Lang::Ru,
            prefix: "C-a".to_string(),
            sidebar_width: 30,
            show_paths: false,
            text_color: "lightblue".to_string(),
            ..Config::default()
        };

        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        {
            let sent = transport.sent.borrow();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0], ClientMsg::SetConfig(Box::new(expected.clone())));
        }
        // The dialog stays open while waiting for the server's View.
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert_eq!(app.pending_config, Some(expected.clone()));

        // A View carrying a different configuration does not close the dialog.
        let unrelated = Config {
            sidebar_width: 20,
            ..Config::default()
        };
        app.handle_server(ServerMsg::View(Box::new(session_view_with_config(
            unrelated, TEST_SIZE,
        ))));
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert_eq!(app.pending_config, Some(expected.clone()));

        // The matching View closes the dialog and switches language/theme/prefix immediately.
        app.handle_server(ServerMsg::View(Box::new(session_view_with_config(
            expected.clone(),
            TEST_SIZE,
        ))));
        assert!(app.dialog.is_none());
        assert!(app.pending_config.is_none());
        assert_eq!(app.lang(), Lang::Ru);
        assert_eq!(
            app.theme.text,
            Color::Rgb(0x5C, 0x5C, 0xFF),
            "lightblue resolves to ANSI bright blue"
        );
        assert_eq!(app.prefix_chord, parse_chord("C-a").expect("chord"));
    }

    #[test]
    fn settings_error_toast_clears_pending_and_keeps_dialog_open() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        clear_active_text(&mut app);
        type_text(&mut app, "C-a");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.pending_config.is_some());
        let sent_count = transport.sent.borrow().len();

        // Server rejects the save with an error toast: waiting stops, dialog stays open.
        app.handle_server(ServerMsg::Toast(Toast {
            level: ToastLevel::Error,
            message: "failed to save configuration".to_string(),
        }));
        assert!(app.pending_config.is_none());
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert_eq!(app.toasts.len(), 1);

        // A later View cannot close the dialog through a stale pending configuration.
        let submitted = Config {
            prefix: "C-a".to_string(),
            ..Config::default()
        };
        app.handle_server(ServerMsg::View(Box::new(session_view_with_config(
            submitted, TEST_SIZE,
        ))));
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));

        // A snapshot always closes dialogs and clears pending state.
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.pending_config.is_some());
        let snapshot = crate::protocol::Snapshot {
            view: session_view("C-b", TEST_SIZE),
            panes: Vec::new(),
        };
        app.handle_server(ServerMsg::Snapshot(Box::new(snapshot)));
        assert!(app.dialog.is_none());
        assert!(app.pending_config.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_count + 1);
    }

    #[test]
    fn settings_mouse_click_opens_selects_and_saves() {
        use crate::client::settings::{
            FIELD_COUNT, FIELD_LANGUAGE, FIELD_SHOW_PATHS, FIELD_SIDEBAR_WIDTH,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let rows = layout
            .settings
            .as_ref()
            .expect("settings layout")
            .rows
            .clone();
        assert_eq!(rows.len(), FIELD_COUNT);

        // Click the language row: it becomes active and opens its dropdown; click the second
        // option (Русский) in the popup to commit it.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_LANGUAGE].x,
                rows[FIELD_LANGUAGE].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);
        assert_eq!(settings_form(&app).open_select, Some(FIELD_LANGUAGE));
        let popup = {
            let dialog = app.dialog.as_ref().expect("dialog");
            let layout = dialog_layout(dialog, app.lang(), app.size);
            let DialogState::Settings(form) = dialog else {
                panic!("settings");
            };
            select_popup_layout(form, &layout, app.lang(), app.size).expect("popup")
        };
        let option = popup.option_rect(1);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                option.x + 1,
                option.y,
            ),
        );
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(
            settings_form(&app).fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::Ru)
        );

        // Click the show_paths row and choose "No" from its dropdown.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_SHOW_PATHS].x,
                rows[FIELD_SHOW_PATHS].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_SHOW_PATHS);
        assert_eq!(settings_form(&app).open_select, Some(FIELD_SHOW_PATHS));
        let popup = {
            let dialog = app.dialog.as_ref().expect("dialog");
            let layout = dialog_layout(dialog, Lang::Ru, app.size);
            let DialogState::Settings(form) = dialog else {
                panic!("settings");
            };
            select_popup_layout(form, &layout, Lang::Ru, app.size).expect("popup")
        };
        let option = popup.option_rect(1);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                option.x + 1,
                option.y,
            ),
        );
        assert_eq!(
            settings_form(&app).fields[FIELD_SHOW_PATHS],
            SettingsValue::Bool(false)
        );

        // Click a text row: only focuses it, value is not changed.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_SIDEBAR_WIDTH].x,
                rows[FIELD_SIDEBAR_WIDTH].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_SIDEBAR_WIDTH);
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(
            settings_form(&app)
                .text(FIELD_SIDEBAR_WIDTH)
                .expect("text")
                .value,
            "24"
        );
        // Clicking the dialog's hint row does not close it.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                layout.hint.x,
                layout.hint.y,
            ),
        );
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));

        // Click Save: sends the config derived from the selections (language=ru, show_paths=false).
        let save = layout.save;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                save.x,
                save.y,
            ),
        );
        let expected = Config {
            language: Lang::Ru,
            show_paths: false,
            ..Config::default()
        };
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::SetConfig(Box::new(expected.clone())))
        );
        assert_eq!(app.pending_config, Some(expected.clone()));

        // Matching View closes the dialog.
        app.handle_server(ServerMsg::View(Box::new(session_view_with_config(
            expected, TEST_SIZE,
        ))));
        assert!(app.dialog.is_none());

        // Reopen and click Cancel: closes without sending anything.
        let sent_before = transport.sent.borrow().len();
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let cancel = layout.cancel;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                cancel.x,
                cancel.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert!(app.pending_config.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);
    }

    #[test]
    fn settings_floating_size_fields_edit_clear_focus_and_save() {
        use crate::client::settings::{
            FIELD_FLOATING_HEIGHT, FIELD_FLOATING_WIDTH, FIELD_SHOW_PATHS,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.config.floating_width = Some(60);
        app.view.config.floating_height = Some(22);
        app.open_settings();
        let form = settings_form(&app);
        assert_eq!(form.text(FIELD_FLOATING_WIDTH).expect("width").value, "60");
        assert_eq!(
            form.text(FIELD_FLOATING_HEIGHT).expect("height").value,
            "22"
        );
        assert_eq!(settings_form(&app).active_field, 0);

        // Click the floating-width row: it focuses as a text input (no dropdown opened).
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let rows = layout
            .settings
            .as_ref()
            .expect("settings layout")
            .rows
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_FLOATING_WIDTH].x,
                rows[FIELD_FLOATING_WIDTH].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_FLOATING_WIDTH);
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(
            settings_form(&app)
                .text(FIELD_FLOATING_WIDTH)
                .expect("width")
                .value,
            "60"
        );

        // Ctrl+U clears the field, typing digits fills it, Backspace edits it.
        clear_active_text(&mut app);
        assert_eq!(
            settings_form(&app)
                .text(FIELD_FLOATING_WIDTH)
                .expect("width")
                .value,
            ""
        );
        type_text(&mut app, "48");
        assert_eq!(
            settings_form(&app)
                .text(FIELD_FLOATING_WIDTH)
                .expect("width")
                .value,
            "48"
        );

        // Move down to floating height, clear it (empty = disabled) and click the width row
        // again via the mouse to confirm both rows are hit-testable.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_FLOATING_HEIGHT);
        assert_eq!(
            settings_form(&app)
                .text(FIELD_FLOATING_HEIGHT)
                .expect("height")
                .value,
            "22"
        );
        clear_active_text(&mut app);
        assert_eq!(
            settings_form(&app)
                .text(FIELD_FLOATING_HEIGHT)
                .expect("height")
                .value,
            ""
        );
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_FLOATING_WIDTH].x,
                rows[FIELD_FLOATING_WIDTH].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_FLOATING_WIDTH);

        // An invalid floating size reports the localized number error on that field and nothing
        // is sent.
        type_text(&mut app, "x");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (field, message) = settings_form(&app).error.clone().expect("number error");
        assert_eq!(field, FIELD_FLOATING_WIDTH);
        assert_eq!(message, i18n::t(Lang::En, "settings.error_number"));
        assert!(transport.sent.borrow().is_empty());

        // Removing the invalid character clears the error; saving with an empty height sends
        // floating_width = Some(48) and floating_height = None.
        press_key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        assert!(settings_form(&app).error.is_none());
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let expected = Config {
            floating_width: Some(48),
            floating_height: None,
            ..Config::default()
        };
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::SetConfig(Box::new(expected.clone())))
        );
        assert_eq!(app.pending_config, Some(expected));

        // Typing "0" disables the axis like an empty field; editing height sets it again.
        clear_active_text(&mut app);
        type_text(&mut app, "0");
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_FLOATING_HEIGHT);
        type_text(&mut app, "14");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let expected = Config {
            floating_width: None,
            floating_height: Some(14),
            ..Config::default()
        };
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::SetConfig(Box::new(expected.clone())))
        );
        assert_eq!(app.pending_config, Some(expected));

        // Mouse click on the floating height row focuses it as well.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_FLOATING_HEIGHT].x,
                rows[FIELD_FLOATING_HEIGHT].y,
            ),
        );
        assert_eq!(settings_form(&app).active_field, FIELD_FLOATING_HEIGHT);
        // The keyboard field order keeps floating width/height adjacent and before show_paths.
        assert_eq!(FIELD_FLOATING_WIDTH + 1, FIELD_FLOATING_HEIGHT);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_SHOW_PATHS);
    }

    #[test]
    fn settings_selected_language_cleared_on_cancel_and_snapshot() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        // Left/Right no longer cycle select values.
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::En)
        );
        // Space opens the list, Down highlights Russian, Enter commits.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::Ru)
        );
        // Reopen, Up highlights English, Enter commits it back.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(settings_form(&app).highlighted_option, 1);
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::En)
        );
        // Move to min_pane_width (index 4), type 'x' and insert a space.
        for _ in 0..4 {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        press_key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app)
                .text(crate::client::settings::FIELD_MIN_PANE_WIDTH)
                .expect("min width")
                .value,
            "20x "
        );
        // Escape cancels and discards everything.
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(app.pending_config.is_none());
        assert!(transport.sent.borrow().is_empty());
        // The view configuration is untouched.
        assert_eq!(app.view.config, Config::default());
    }

    #[test]
    fn paste_limit_keeps_connection_and_next_key_working() {
        use crate::protocol::{MAX_CLIENT_FRAME_BYTES, encode_frame};
        let prefix = "ю🙂\"\n";
        let base = ClientMsg::Input(InputEvent::Paste {
            text: prefix.into(),
        });
        let padding = MAX_CLIENT_FRAME_BYTES - encode_frame(&base).unwrap().len();
        for hotkey in [
            false,
            #[cfg(windows)]
            true,
        ] {
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            for len in [padding - 1, padding, padding + 1] {
                let text = format!("{prefix}{}", "x".repeat(len));
                #[cfg(windows)]
                if hotkey {
                    let pane = app.view.focused.unwrap();
                    app.viewports.get_mut(&pane).unwrap().modes.bracketed_paste = true;
                    let key = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
                    assert!(app.try_clipboard_paste(pane, &key, || Some(text)));
                    continue;
                }
                app.handle_term(Event::Paste(text));
            }
            assert_eq!(transport.sent.borrow().len(), 2, "hotkey: {hotkey}");
            assert_eq!(app.toasts.len(), 1);
            assert!(app.should_quit.is_none());
            press_key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
            assert!(matches!(
                transport.sent.borrow().last(),
                Some(ClientMsg::Input(InputEvent::Key(_)))
            ));
        }
    }

    #[test]
    fn resize_focus_and_paste_are_forwarded() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_term(Event::Paste("echo hi\n".to_string()));
        app.handle_term(Event::Resize(60, 20));
        app.handle_term(Event::FocusGained);
        app.handle_term(Event::FocusLost);
        app.handle_term(Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }));

        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 4, "move events are ignored");
        assert_eq!(
            sent[0],
            ClientMsg::Input(InputEvent::Paste {
                text: "echo hi\n".to_string()
            })
        );
        assert_eq!(sent[1], ClientMsg::Resize { cols: 60, rows: 20 });
        assert_eq!(
            sent[2],
            ClientMsg::Input(InputEvent::Focus { focused: true })
        );
        assert_eq!(
            sent[3],
            ClientMsg::Input(InputEvent::Focus { focused: false })
        );
        assert_eq!(app.size, (60, 20));
    }

    #[test]
    fn cursor_blink_toggles_at_interval_and_resets_on_input() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.config.cursor_style = crate::config::CursorStyle::BlockBlink;
        assert!(app.blink_visible);
        app.dirty = false;

        let t0 = Instant::now();
        // Before the interval nothing changes and no redraw is requested.
        app.tick(t0 + CURSOR_BLINK_INTERVAL - Duration::from_millis(1));
        assert!(app.blink_visible);
        assert!(!app.dirty);

        // First interval hides the cursor and marks the app dirty.
        app.tick(t0 + CURSOR_BLINK_INTERVAL);
        assert!(!app.blink_visible);
        assert!(app.dirty);

        // A tick inside the same phase does not request another redraw.
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL + Duration::from_millis(10));
        assert!(!app.blink_visible);
        assert!(!app.dirty);

        // Next interval shows the cursor again.
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
        assert!(app.blink_visible);
        assert!(app.dirty);

        // Hide again, then a key press resets the phase to visible immediately.
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 3);
        assert!(!app.blink_visible);
        app.dirty = false;
        press_char(&mut app, 'x');
        assert!(app.blink_visible);
        assert!(app.dirty);

        // Hide again and reset with a mouse click.
        let t1 = Instant::now();
        app.tick(t1 + CURSOR_BLINK_INTERVAL);
        assert!(!app.blink_visible);
        app.dirty = false;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 5),
        );
        assert!(app.blink_visible);
        assert!(app.dirty);
    }

    #[test]
    fn terminal_output_does_not_reset_cursor_blink() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.config.cursor_style = crate::config::CursorStyle::BlockBlink;
        let t0 = Instant::now();
        app.tick(t0 + CURSOR_BLINK_INTERVAL);
        assert!(!app.blink_visible);

        // Background/settings-preview cursor keeps its phase while a pane keeps producing output.
        app.open_settings();
        let viewport = app.viewports.get(&3).expect("viewport");
        let delta = full_delta(3, 2, viewport.cols, viewport.rows, &["spinner"]);
        app.handle_server(ServerMsg::Pane(Box::new(delta)));
        assert!(
            !app.blink_visible,
            "terminal output must not reset the blink phase"
        );

        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
        assert!(app.blink_visible, "blink keeps toggling after output");
        assert!(app.dirty, "blinking preview requests a redraw");
    }

    #[test]
    fn translate_hotkeys_maps_ctrl_cyrillic_to_latin_chords() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        // Disabled by default: Cyrillic chords are forwarded unchanged.
        press_key(&mut app, KeyCode::Char('ч'), KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('ч'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );

        // Enabled: Ctrl+ч becomes Ctrl+x, while plain text stays Cyrillic.
        app.view.config.translate_hotkeys = true;
        transport.sent.borrow_mut().clear();
        press_key(&mut app, KeyCode::Char('ч'), KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('x'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );
        transport.sent.borrow_mut().clear();
        press_key(&mut app, KeyCode::Char('ч'), KeyModifiers::NONE);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('ч'),
                mods: Mods::default(),
            })))
        );
        transport.sent.borrow_mut().clear();
        press_key(&mut app, KeyCode::Char('Ч'), KeyModifiers::SHIFT);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('Ч'),
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            })))
        );
    }

    #[test]
    fn empty_paste_requests_are_forwarded_to_the_focused_pane() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.handle_term(Event::Paste(String::new()));
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Paste {
                text: String::new()
            }))
        );
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_v_without_bracketed_paste_still_forwards_the_key() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // The test viewport has bracketed paste disabled, so the clipboard is not consulted.
        press_key(&mut app, KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('v'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );
    }

    #[cfg(windows)]
    #[test]
    fn translate_hotkeys_controls_cyrillic_paste_fallback_key() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        // Bracketed paste is disabled on the test viewport, so the legacy paste fallback never
        // touches the clipboard and the forwarded chord shows whether translation ran first.
        press_key(&mut app, KeyCode::Char('м'), KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('м'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );

        // With translate_hotkeys enabled, Ctrl+м becomes Ctrl+v before handle_key, so the
        // paste-key fallback path sees the Latin chord (and forwards it unchanged here because
        // bracketed paste is disabled).
        app.view.config.translate_hotkeys = true;
        transport.sent.borrow_mut().clear();
        press_key(&mut app, KeyCode::Char('м'), KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: KeyCodeDto::Char('v'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );
    }

    #[test]
    fn terminal_title_tracks_the_active_workspace_name() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        assert_eq!(app.terminal_title(), "ws");
        app.view.state.workspaces[0].name = "Проект".to_string();
        assert_eq!(app.terminal_title(), "Проект");
        app.view.state.workspaces[0].name = "  ".to_string();
        assert_eq!(app.terminal_title(), "fram");
    }

    #[test]
    fn blink_tick_does_not_redraw_without_a_visible_cursor() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.config.cursor_style = crate::config::CursorStyle::BlockBlink;
        app.view.focused = None;
        app.dirty = false;
        let t0 = Instant::now();
        app.tick(t0 + CURSOR_BLINK_INTERVAL);
        assert!(!app.blink_visible, "phase still advances");
        assert!(!app.dirty, "no focused pane cursor -> no redraw");

        // A focused pane with an app-hidden cursor does not redraw either.
        app.view.focused = Some(3);
        if let Some(viewport) = app.viewports.get_mut(&3) {
            viewport.cursor.shape = CursorShapeView::Hidden;
        }
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
        assert!(app.blink_visible);
        assert!(!app.dirty, "hidden cursor -> no redraw");
    }

    #[test]
    fn static_cursor_styles_never_redraw_on_tick() {
        for style in [
            crate::config::CursorStyle::Block,
            crate::config::CursorStyle::Underline,
            crate::config::CursorStyle::Beam,
        ] {
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            app.view.config.cursor_style = style;
            app.dirty = false;
            let t0 = Instant::now();
            app.tick(t0 + CURSOR_BLINK_INTERVAL);
            assert!(!app.dirty, "static {:?} must not redraw on tick", style);
            app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
            assert!(!app.dirty, "static {:?} stays constant", style);

            // Static styles also never request redraws for an open text dialog.
            app.open_dialog(DialogKind::RenamePane(3));
            app.dirty = false;
            app.tick(t0 + CURSOR_BLINK_INTERVAL * 3);
            assert!(
                !app.dirty,
                "static {:?} dialog cursor does not blink",
                style
            );
        }
    }

    #[test]
    fn blinking_cursor_styles_toggle_and_dirty() {
        for style in [
            crate::config::CursorStyle::BlockBlink,
            crate::config::CursorStyle::UnderlineBlink,
            crate::config::CursorStyle::BeamBlink,
        ] {
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            app.view.config.cursor_style = style;
            app.dirty = false;
            assert!(app.blink_visible);
            let t0 = Instant::now();
            app.tick(t0 + CURSOR_BLINK_INTERVAL);
            assert!(!app.blink_visible, "blinking {:?} toggles", style);
            assert!(app.dirty, "blinking {:?} requests redraw", style);
            app.dirty = false;
            app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
            assert!(app.blink_visible);
            assert!(app.dirty);
        }
    }

    #[test]
    fn dialog_blinking_cursor_follows_text_inputs_and_blinks() {
        use crate::client::settings::FIELD_DEFAULT_SHELL;
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.config.cursor_style = crate::config::CursorStyle::BlockBlink;

        // Settings opens on the language select: no text cursor, but the closed cursor-style
        // preview holds the blinking configured style, so ticking toggles and dirties.
        app.open_settings();
        assert_eq!(settings_form(&app).active_field, 0);
        app.dirty = false;
        let t0 = Instant::now();
        app.tick(t0 + CURSOR_BLINK_INTERVAL);
        assert!(
            app.dirty,
            "closed blinking cursor-style preview requests redraws"
        );
        assert!(!app.blink_visible);

        // Moving to a text field adds a blinking cursor that toggles and marks dirty.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = FIELD_DEFAULT_SHELL;
        }
        let before = app.blink_visible;
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
        assert!(app.dirty, "text field cursor blinks and dirties");
        assert_ne!(app.blink_visible, before);
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 3);
        assert!(app.dirty);
        assert_eq!(app.blink_visible, before);

        // An open new-workspace dialog also has an active text cursor.
        app.open_dialog(DialogKind::NewWorkspace);
        let before = app.blink_visible;
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 4);
        assert!(app.dirty);
        assert_ne!(app.blink_visible, before);

        // A rename dialog has a text cursor too.
        app.open_dialog(DialogKind::RenamePane(3));
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 5);
        assert!(app.dirty);

        // With no dialog, the focused pane's visible cursor drives blinking again.
        app.close_dialog();
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 6);
        assert!(app.dirty);

        // reset_blink on input makes a blinking dialog cursor visible immediately.
        app.open_dialog(DialogKind::RenamePane(3));
        if app.blink_visible {
            app.tick(t0 + CURSOR_BLINK_INTERVAL * 7);
        }
        assert!(!app.blink_visible);
        app.dirty = false;
        press_char(&mut app, 'x');
        assert!(app.blink_visible);
    }

    #[test]
    fn cursor_style_preview_blink_controls_tick_dirty() {
        use crate::client::settings::FIELD_CURSOR_STYLE;
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // Default config has a static cursor style and settings opens on the language select.
        app.open_settings();
        app.dirty = false;
        let t0 = Instant::now();

        // Static closed cursor-style field preview with no text cursor does not redraw.
        app.tick(t0 + CURSOR_BLINK_INTERVAL);
        assert!(!app.blink_visible, "phase still advances");
        assert!(
            !app.dirty,
            "static closed cursor preview and select field do not dirty"
        );

        // Selecting a blinking cursor style in the form makes the closed preview blink.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            let field = form
                .fields
                .get_mut(FIELD_CURSOR_STYLE)
                .expect("cursor style field");
            assert!(field.select_option(1), "Block (blinking)");
        }
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 2);
        assert!(app.blink_visible);
        assert!(
            app.dirty,
            "closed blinking cursor-style preview requests redraws"
        );

        // Back to a static value, but open the cursor dropdown: blinking options still blink.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            let field = form
                .fields
                .get_mut(FIELD_CURSOR_STYLE)
                .expect("cursor style field");
            assert!(field.select_option(0), "Block");
            form.active_field = FIELD_CURSOR_STYLE;
            assert!(form.open_active_select());
        }
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 3);
        assert!(!app.blink_visible);
        assert!(
            app.dirty,
            "open cursor dropdown previews blinking options even with a static selection"
        );

        // Closing the dropdown leaves only static previews and no text cursor: no redraw.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.close_select();
        }
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 4);
        assert!(app.blink_visible);
        assert!(!app.dirty, "static previews never request redraws");

        // A text input field with the static configured cursor style does not dirty either.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = crate::client::settings::FIELD_DEFAULT_SHELL;
        }
        app.dirty = false;
        app.tick(t0 + CURSOR_BLINK_INTERVAL * 5);
        assert!(!app.dirty, "static text cursor does not blink");
    }

    #[test]
    fn workspace_pulse_maps_elapsed_to_smooth_breathing_cycle() {
        let cases = [
            (0u64, 15u8),
            (106, 15),
            (107, 14),
            (800, 8),
            (1599, 1),
            (1600, 0),
            (1706, 0),
            (1707, 1),
            (2400, 7),
            (3199, 14),
            (3200, 15),
            (3307, 14),
        ];
        for (millis, level) in cases {
            assert_eq!(
                workspace_pulse_level_for_elapsed(Duration::from_millis(millis)),
                level,
                "{millis} ms"
            );
        }
        assert_eq!(WORKSPACE_PULSE_LEVELS.len(), 30);
        let long = Duration::from_secs(3600) + WORKSPACE_PULSE_STEP;
        assert_eq!(
            workspace_pulse_level_for_elapsed(long),
            WORKSPACE_PULSE_LEVELS[1]
        );
    }

    fn pulse_test_app(transport: &RecordingTransport) -> (ClientApp, Instant) {
        let mut app = app_with(transport);
        let ws_id = app.view.state.active_workspace().expect("ws").id;
        app.view.running_workspaces = vec![ws_id];
        let start = Instant::now();
        app.workspace_pulse_started = start;
        app.workspace_pulse_level = WORKSPACE_PULSE_LEVELS[0];
        app.dirty = false;
        (app, start)
    }

    fn add_workspace_with_pane(app: &mut ClientApp, name: &str) -> WorkspaceId {
        let pane = ops::alloc_id(&mut app.view.state);
        let id = ops::new_workspace(
            &mut app.view.state,
            name.to_string(),
            Path::new("/tmp").join(name),
            pane,
        );
        app.view.layout =
            compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        id
    }

    #[test]
    fn pulse_timeout_tracks_frame_deadlines_only_for_visible_dots() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);
        let idle = Duration::from_millis(100);
        let drawn = start + Duration::from_millis(12);
        assert_eq!(app.pulse_timeout(drawn, idle), Duration::from_millis(95));
        assert_eq!(
            app.pulse_timeout(start + WORKSPACE_PULSE_STEP, idle),
            Duration::ZERO
        );
        app.view.state.sidebar_collapsed = true;
        assert_eq!(app.pulse_timeout(drawn, idle), idle);
    }

    #[test]
    fn workspace_pulse_tick_dirties_only_on_visible_running_steps() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);
        assert!(app.has_visible_pulsing_indicator());
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[0]);

        app.tick(start + WORKSPACE_PULSE_STEP - Duration::from_millis(1));
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[0]);
        assert!(!app.dirty, "level unchanged before the first step");

        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(app.dirty, "visible brightness step requests a redraw");

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP + Duration::from_millis(49));
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "same brightness step does not redraw");

        // Without a visible running workspace the phase still advances without redraws.
        app.view.running_workspaces.clear();
        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(
            !app.dirty,
            "no running workspace -> phase stored without redraw"
        );

        // The phase kept up while hidden; showing a running workspace resumes redraws on steps.
        let ws_id = app.view.state.workspaces[0].id;
        app.view.running_workspaces = vec![ws_id];
        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 3);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[3]);
        assert!(app.dirty);
    }

    #[test]
    fn workspace_pulse_animates_visible_inactive_running_workspaces() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);
        let active = app.view.state.active_workspace().expect("ws").id;
        let other = add_workspace_with_pane(&mut app, "other");
        assert_ne!(active, other);
        app.view.state.active_workspace = Some(active);
        app.view.layout =
            compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        assert!(
            app.view
                .layout
                .sidebar_items
                .iter()
                .any(|item| item.workspace == other && !item.rect.is_empty()),
            "the inactive workspace must be visible in the sidebar"
        );
        // The active workspace is not running; only the visible inactive running workspace
        // pulses.
        app.view.running_workspaces = vec![other];
        app.dirty = false;
        assert!(app.has_visible_pulsing_indicator());
        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(app.dirty, "visible inactive running workspace pulses");

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(app.dirty, "inactive running pulse keeps requesting redraws");
    }

    #[test]
    fn workspace_pulse_ignores_active_non_running_workspace() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);
        app.view.running_workspaces.clear();
        app.dirty = false;
        assert!(!app.has_visible_pulsing_indicator());
        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "active non-running workspace does not pulse");
    }

    #[test]
    fn workspace_pulse_is_suppressed_when_sidebar_or_indicator_is_hidden() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);

        // Collapsed sidebar flag suppresses redraws even before the layout updates.
        app.view.state.sidebar_collapsed = true;
        assert!(!app.has_visible_pulsing_indicator());
        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "collapsed sidebar suppresses pulse redraws");

        // Narrow layout hides the sidebar entirely.
        app.view.state.sidebar_collapsed = false;
        app.view.layout = compute_layout(&app.view.state, &app.view.config, 30, 10);
        assert!(app.view.layout.sidebar_items.is_empty());
        assert!(!app.has_visible_pulsing_indicator());
        app.workspace_pulse_level = WORKSPACE_PULSE_LEVELS[0];
        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "hidden sidebar suppresses pulse redraws");

        // A running workspace scrolled out of the visible sidebar window does not dirty, while
        // the active workspace is visible and non-running.
        let mut app = app_with(&transport);
        for index in 0..8 {
            let pane = ops::alloc_id(&mut app.view.state);
            ops::new_workspace(
                &mut app.view.state,
                format!("extra-{index}"),
                Path::new("/tmp").join(format!("extra-{index}")),
                pane,
            );
        }
        let visible = app.view.state.workspaces[0].id;
        let hidden = app.view.state.workspaces.last().expect("last workspace").id;
        app.view.state.active_workspace = Some(visible);
        app.view.layout =
            compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        assert!(
            app.view
                .layout
                .sidebar_items
                .iter()
                .all(|item| item.workspace != hidden)
        );
        app.view.running_workspaces = vec![hidden];
        let hidden_start = Instant::now();
        app.workspace_pulse_started = hidden_start;
        app.workspace_pulse_level = WORKSPACE_PULSE_LEVELS[0];
        app.dirty = false;
        app.tick(hidden_start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(
            !app.dirty,
            "offscreen running workspace suppresses pulse redraws"
        );

        // Switching to a visible running workspace resumes redraws on the next step using
        // the phase that kept advancing while hidden.
        app.view.running_workspaces = vec![visible];
        assert!(app.has_visible_pulsing_indicator());
        app.dirty = false;
        app.tick(hidden_start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(app.dirty, "visible running workspace resumes redraws");
    }

    #[test]
    fn workspace_pulse_steps_keep_cursor_blink_schedule() {
        let transport = RecordingTransport::default();
        let (mut app, start) = pulse_test_app(&transport);
        app.view.config.cursor_style = crate::config::CursorStyle::BlockBlink;
        app.blink_visible = true;
        app.blink_last_toggle = start;
        app.dirty = false;

        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(app.blink_visible, "blink interval has not elapsed yet");
        assert!(app.dirty, "visible pulse step dirties");

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(app.blink_visible);
        assert!(app.dirty);

        // Blink still toggles at 500 ms, independently of intervening pulse frames.
        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[4]);
        assert!(!app.blink_visible);
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 5);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[5]);
        assert!(!app.blink_visible, "pulse step must not reset blink");
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 5 + Duration::from_millis(49));
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[5]);
        assert!(!app.blink_visible);
        assert!(!app.dirty, "between pulse steps and before blink deadline");

        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[9]);
        assert!(app.blink_visible, "blink keeps its own 500 ms schedule");
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 10);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[10]);
        assert!(app.blink_visible);
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL * 3);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[14]);
        assert!(!app.blink_visible);
        assert!(app.dirty);
    }

    #[test]
    fn queued_events_after_detach_do_not_send_input_or_replace_exit_reason() {
        use crate::client::{ClientEvent, apply_event};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        for event in [
            ClientEvent::Server(ServerMsg::Detached {
                reason: crate::protocol::DetachReason::Shutdown,
            }),
            ClientEvent::Term(Event::Resize(120, 40)),
            ClientEvent::Server(ServerMsg::Fatal {
                code: ErrorCode::BadRequest,
                message: "late error".into(),
            }),
            ClientEvent::ConnLost("eof".into()),
        ] {
            apply_event(&mut app, event);
        }
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
        assert_eq!(app.size, TEST_SIZE);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn detached_and_fatal_messages_stop_the_app() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.handle_server(ServerMsg::Detached {
            reason: crate::protocol::DetachReason::Shutdown,
        });
        assert_eq!(app.should_quit, Some(ExitReason::Detached));

        let mut app = app_with(&transport);
        app.handle_server(ServerMsg::Fatal {
            code: ErrorCode::AlreadyAttached,
            message: "busy".to_string(),
        });
        assert_eq!(
            app.should_quit,
            Some(ExitReason::Fatal {
                code: ErrorCode::AlreadyAttached,
                message: "busy".to_string()
            })
        );
    }

    #[test]
    fn transport_failure_marks_connection_lost() {
        let transport = RecordingTransport::default();
        *transport.fail.borrow_mut() = Some("broken pipe".to_string());
        let mut app = app_with(&transport);

        press_char(&mut app, 'x');

        assert_eq!(
            app.should_quit,
            Some(ExitReason::ConnLost("broken pipe".to_string()))
        );
    }

    #[test]
    fn exit_messages_are_localized() {
        assert_eq!(ExitReason::Detached.message(Lang::En), None);
        let lost = ExitReason::ConnLost("eof".to_string())
            .message(Lang::Ru)
            .expect("message");
        assert!(lost.contains("eof"));
        assert_eq!(
            ExitReason::Fatal {
                code: ErrorCode::AlreadyAttached,
                message: "busy".to_string()
            }
            .message(Lang::En),
            Some(i18n::t(Lang::En, "error.already_attached").to_string())
        );
    }

    // ---- M1 mouse / menu / dialog tests -----------------------------------------------------

    #[test]
    fn right_click_on_pane_border_opens_menu_at_the_click_point() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;

        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );

        let menu = app.menu.expect("menu open");
        assert_eq!(menu.kind, MenuKind::PaneBorder { pane: 3 });
        assert_eq!(menu.title, "Pane");
        // The menu is taller than the space below the click on this short test screen, so it
        // flips upward and stays clamped on screen.
        assert_eq!(menu.rect.x, outer.x);
        assert_eq!(menu.rect.y, 0);
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
        let count = menu.entries.len();
        assert_eq!(
            menu.entries.get(count - 2),
            Some(&MenuEntry::Item(crate::client::menu::MenuItem {
                label: "Settings".to_string(),
                hint: Some("Ctrl+b s".to_string()),
                action: MenuAction::OpenSettings,
                enabled: true,
            }))
        );
        assert!(matches!(
            menu.entries.last(),
            Some(MenuEntry::Item(item))
                if item.action == MenuAction::Exit
                    && item.label == "Exit"
                    && item.hint.as_deref() == Some("Ctrl+Click")
        ));
        assert!(transport.sent.borrow().is_empty(), "menu is client-side");
    }

    #[test]
    fn menu_flips_toward_left_and_up_near_screen_edges() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // Near the bottom-right corner: the menu flips left and up and stays on screen.
        let anchor = Pos {
            x: TEST_SIZE.0 - 1,
            y: TEST_SIZE.1 - 1,
        };
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, anchor);
        let menu = app.menu.as_ref().expect("menu");
        assert!(menu.rect.x < anchor.x, "flipped left: {:?}", menu.rect);
        assert!(menu.rect.y < anchor.y, "flipped up: {:?}", menu.rect);
        assert_eq!(menu.rect.x + menu.rect.width, anchor.x + 1);
        assert_eq!(menu.rect.y + menu.rect.height, anchor.y + 1);
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
    }

    fn set_mouse_reporting(app: &mut ClientApp, pane: PaneId, reporting: MouseReporting) {
        if let Some(viewport) = app.viewports.get_mut(&pane) {
            viewport.modes.mouse_reporting = reporting;
        }
    }

    fn right_click_with_alt(col: u16, row: u16) -> MouseInput {
        MouseInput {
            kind: MouseKindDto::Down,
            button: Some(MouseButtonDto::Right),
            col,
            row,
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn right_click_on_pane_content_forwards_only_when_reporting_and_not_alt() {
        let content = {
            let transport = RecordingTransport::default();
            let app = app_with(&transport);
            app.view.layout.panes[0].content
        };

        // Mouse reporting off: nothing happens (no fram menu, nothing forwarded).
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                content.x + 1,
                content.y + 1,
            ),
        );
        assert!(app.menu.is_none(), "no menu over pane content");
        assert!(
            transport.sent.borrow().is_empty(),
            "not forwarded when local"
        );
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Up,
                Some(MouseButtonDto::Right),
                content.x + 1,
                content.y + 1,
            ),
        );
        assert!(
            transport.sent.borrow().is_empty(),
            "right release is not forwarded when local"
        );
        // Alt without reporting is also local and ignored.
        send_mouse(&mut app, right_click_with_alt(content.x + 1, content.y + 1));
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());

        // All reporting modes forward right click (and its release) to the inner application.
        for reporting in [
            MouseReporting::Click,
            MouseReporting::Drag,
            MouseReporting::Motion,
        ] {
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            set_mouse_reporting(&mut app, 3, reporting);
            send_mouse(
                &mut app,
                mouse(
                    MouseKindDto::Down,
                    Some(MouseButtonDto::Right),
                    content.x + 1,
                    content.y + 1,
                ),
            );
            assert!(app.menu.is_none(), "{reporting:?}");
            send_mouse(
                &mut app,
                mouse(
                    MouseKindDto::Up,
                    Some(MouseButtonDto::Right),
                    content.x + 1,
                    content.y + 1,
                ),
            );
            let sent = transport.sent.borrow();
            assert_eq!(sent.len(), 2, "{reporting:?}");
            assert!(matches!(
                &sent[0],
                ClientMsg::Input(InputEvent::Mouse(m))
                    if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Right)
            ));
            assert!(matches!(
                &sent[1],
                ClientMsg::Input(InputEvent::Mouse(m))
                    if m.kind == MouseKindDto::Up && m.button == Some(MouseButtonDto::Right)
            ));

            // Alt override: right click stays local and does nothing (no menu, not forwarded).
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            set_mouse_reporting(&mut app, 3, reporting);
            send_mouse(&mut app, right_click_with_alt(content.x + 1, content.y + 1));
            send_mouse(
                &mut app,
                MouseInput {
                    kind: MouseKindDto::Up,
                    button: Some(MouseButtonDto::Right),
                    col: content.x + 1,
                    row: content.y + 1,
                    mods: Mods {
                        alt: true,
                        ..Mods::default()
                    },
                },
            );
            assert!(app.menu.is_none(), "no menu with Alt {reporting:?}");
            assert!(
                transport.sent.borrow().is_empty(),
                "Alt right click is not forwarded {reporting:?}"
            );
        }
    }

    #[test]
    fn auto_focus_follows_hover_only_when_enabled() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let panes: Vec<(PaneId, layout::Rect)> = app
            .view
            .layout
            .panes
            .iter()
            .map(|pane| (pane.pane, pane.content))
            .collect();
        assert!(panes.len() >= 2);
        let focused = app.view.focused.expect("focused pane");
        let current = panes
            .iter()
            .copied()
            .find(|(pane, _)| *pane == focused)
            .expect("focused layout");
        let other = panes
            .iter()
            .copied()
            .find(|(pane, _)| *pane != focused)
            .expect("inactive layout");
        let at_other = (other.1.x + 1, other.1.y + 1);
        let at_current = (current.1.x + 1, current.1.y + 1);

        // Disabled by default: pointer movement never changes focus.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, at_other.0, at_other.1),
        );
        assert!(transport.sent.borrow().is_empty());

        app.view.config.auto_focus = true;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, at_other.0, at_other.1),
        );
        {
            let sent = transport.sent.borrow();
            assert_eq!(sent.len(), 1);
            assert_eq!(
                sent[0],
                ClientMsg::Command(Command::FocusPane {
                    pane: Some(other.0)
                })
            );
        }
        // Moving within the same pane does not repeat the command.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, at_other.0 + 1, at_other.1),
        );
        assert_eq!(transport.sent.borrow().len(), 1);

        // Simulate the server confirming the focus, then hover the first pane.
        app.view.focused = Some(other.0);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, at_current.0, at_current.1),
        );
        {
            let sent = transport.sent.borrow();
            assert_eq!(sent.len(), 2);
            assert_eq!(
                sent[1],
                ClientMsg::Command(Command::FocusPane {
                    pane: Some(focused)
                })
            );
        }
        // Leaving the panes (sidebar) sends nothing; re-entering the first pane focuses it again.
        app.view.focused = Some(other.0);
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 1, 5));
        assert_eq!(transport.sent.borrow().len(), 2);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, at_current.0, at_current.1),
        );
        assert_eq!(transport.sent.borrow().len(), 3);

        // Hovering a pane border also focuses its pane.
        let border = (other.1.x.saturating_sub(1), other.1.y.saturating_sub(1) + 2);
        app.pointer = None;
        app.view.focused = Some(focused);
        app.view.config.auto_focus = false;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, border.0, border.1),
        );
        app.view.config.auto_focus = true;
        // Clear the last hovered pane by leaving panes first.
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 1, 5));
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, border.0, border.1),
        );
        assert!(matches!(
            transport.sent.borrow().last(),
            Some(ClientMsg::Command(Command::FocusPane { .. }))
        ));
    }

    #[test]
    fn move_events_are_forwarded_only_with_motion_reporting() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let content = app.view.layout.panes[0].content;
        let at = (content.x + 2, content.y + 2);

        // Reporting off and Click modes drop motion events.
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, at.0, at.1));
        set_mouse_reporting(&mut app, 3, MouseReporting::Click);
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, at.0, at.1));
        set_mouse_reporting(&mut app, 3, MouseReporting::Drag);
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, at.0, at.1));
        assert!(transport.sent.borrow().is_empty());

        // Motion mode (1003) forwards moves inside content only.
        set_mouse_reporting(&mut app, 3, MouseReporting::Motion);
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, at.0, at.1));
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 0, 0)); // sidebar
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            ClientMsg::Input(InputEvent::Mouse(m))
                if m.kind == MouseKindDto::Move && m.col == at.0 && m.row == at.1
        ));
    }

    #[test]
    fn menu_keyboard_navigation_and_activation_sends_commands() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        // First item ("Split right") is selected; Enter activates it.
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::SplitPane {
                pane: Some(3),
                axis: Axis::Horizontal,
                cwd: None
            })
        );

        // Open again, move down four times (make floating, zoom, rename), activate with Space -> dialog opens.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
        )));
        assert!(app.menu.is_none());
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.target, RenameTarget::Pane(3));
                assert_eq!(rename.input.value, "");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }

        // Esc closes the menu without sending anything.
        let sent_before = transport.sent.borrow().len();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        app.handle_term(Event::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);
    }

    #[test]
    fn menu_mouse_hover_click_outside_and_right_click_close() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.clone().expect("menu open");
        let item = menu.item_rect(1); // Split down
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, item.x + 1, item.y),
        );
        assert_eq!(app.menu.as_ref().expect("menu").hover, Some(1));
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.x,
                item.y,
            ),
        );
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SplitPane {
                pane: Some(3),
                axis: Axis::Vertical,
                cwd: None
            }))
        );

        // Click outside the menu closes it.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
        );
        assert!(app.menu.is_none());

        // Right click while open closes it.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Right), 0, 0),
        );
        assert!(app.menu.is_none());
    }

    #[test]
    fn menu_context_computes_move_availability_for_tabs_and_workspaces() {
        let transport = RecordingTransport::default();
        let (app, tabs, workspaces) = app_with_reorder_targets(&transport);
        let tab_flags = |tab: TabId| {
            let ctx = app.menu_context(&MenuKind::Tab { tab });
            (ctx.tab_can_move_left, ctx.tab_can_move_right)
        };
        assert_eq!(tab_flags(tabs[0]), (false, true));
        assert_eq!(tab_flags(tabs[1]), (true, true));
        assert_eq!(tab_flags(tabs[2]), (true, false));
        assert_eq!(tab_flags(9999), (false, false));

        let workspace_flags = |workspace: WorkspaceId| {
            let ctx = app.menu_context(&MenuKind::SidebarWorkspace { workspace });
            (ctx.workspace_can_move_up, ctx.workspace_can_move_down)
        };
        assert_eq!(workspace_flags(workspaces[0]), (false, true));
        assert_eq!(workspace_flags(workspaces[1]), (true, true));
        assert_eq!(workspace_flags(workspaces[2]), (true, false));
        assert_eq!(workspace_flags(9999), (false, false));

        let tab_ctx = app.menu_context(&MenuKind::Tab { tab: tabs[1] });
        assert!(!tab_ctx.workspace_can_move_up && !tab_ctx.workspace_can_move_down);
        let workspace_ctx = app.menu_context(&MenuKind::SidebarWorkspace {
            workspace: workspaces[1],
        });
        assert!(!workspace_ctx.tab_can_move_left && !workspace_ctx.tab_can_move_right);
    }

    #[test]
    fn menu_context_marks_running_sessions_only_for_sidebar_workspace_menus() {
        let transport = RecordingTransport::default();
        let (mut app, tabs, workspaces) = app_with_reorder_targets(&transport);
        app.view.running_workspaces = vec![workspaces[1]];
        assert!(
            !app.menu_context(&MenuKind::SidebarWorkspace {
                workspace: workspaces[0]
            })
            .workspace_has_running_sessions
        );
        assert!(
            app.menu_context(&MenuKind::SidebarWorkspace {
                workspace: workspaces[1]
            })
            .workspace_has_running_sessions
        );
        assert!(
            !app.menu_context(&MenuKind::SidebarWorkspace {
                workspace: workspaces[2]
            })
            .workspace_has_running_sessions
        );
        assert!(
            !app.menu_context(&MenuKind::SidebarWorkspace { workspace: 9999 })
                .workspace_has_running_sessions
        );
        for kind in [
            MenuKind::Tab { tab: tabs[0] },
            MenuKind::PaneBorder { pane: 3 },
            MenuKind::SidebarEmpty,
            MenuKind::TabsAdd,
        ] {
            assert!(
                !app.menu_context(&kind).workspace_has_running_sessions,
                "only workspace item menus expose the running-session flag: {kind:?}"
            );
        }
    }

    #[test]
    fn move_menu_items_send_commands_and_disabled_items_keep_menu_open() {
        let transport = RecordingTransport::default();
        let (mut app, tabs, workspaces) = app_with_reorder_targets(&transport);

        // First tab: Move left is disabled, Move right sends the exact command.
        app.open_menu(MenuKind::Tab { tab: tabs[0] }, Pos { x: 1, y: 1 });
        let left = MenuAction::Command(Command::MoveTab {
            tab: tabs[0],
            dir: Dir::Left,
        });
        let right = MenuAction::Command(Command::MoveTab {
            tab: tabs[0],
            dir: Dir::Right,
        });
        let menu = app.menu.as_ref().expect("menu");
        let left_index = menu_index_of(menu, &left);
        let right_index = menu_index_of(menu, &right);
        assert!(!menu.entries[left_index].as_item().expect("item").enabled);
        assert!(menu.entries[right_index].as_item().expect("item").enabled);
        click_menu_item(&mut app, left_index);
        assert!(app.menu.is_some(), "disabled move keeps menu open");
        assert!(transport.sent.borrow().is_empty());
        click_menu_item(&mut app, right_index);
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().as_slice(),
            &[ClientMsg::Command(Command::MoveTab {
                tab: tabs[0],
                dir: Dir::Right,
            })]
        );

        // Last tab: Move right is disabled, Move left sends the exact command.
        transport.sent.borrow_mut().clear();
        app.open_menu(MenuKind::Tab { tab: tabs[2] }, Pos { x: 1, y: 1 });
        let right = MenuAction::Command(Command::MoveTab {
            tab: tabs[2],
            dir: Dir::Right,
        });
        let left = MenuAction::Command(Command::MoveTab {
            tab: tabs[2],
            dir: Dir::Left,
        });
        let menu = app.menu.as_ref().expect("menu");
        let right_index = menu_index_of(menu, &right);
        let left_index = menu_index_of(menu, &left);
        assert!(!menu.entries[right_index].as_item().expect("item").enabled);
        assert!(menu.entries[left_index].as_item().expect("item").enabled);
        click_menu_item(&mut app, right_index);
        assert!(app.menu.is_some());
        assert!(transport.sent.borrow().is_empty());
        click_menu_item(&mut app, left_index);
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().as_slice(),
            &[ClientMsg::Command(Command::MoveTab {
                tab: tabs[2],
                dir: Dir::Left,
            })]
        );

        // First workspace: Move up is disabled, Move down sends the exact command.
        transport.sent.borrow_mut().clear();
        app.open_menu(
            MenuKind::SidebarWorkspace {
                workspace: workspaces[0],
            },
            Pos { x: 1, y: 1 },
        );
        let up = MenuAction::Command(Command::MoveWorkspace {
            workspace: workspaces[0],
            dir: Dir::Up,
        });
        let down = MenuAction::Command(Command::MoveWorkspace {
            workspace: workspaces[0],
            dir: Dir::Down,
        });
        let menu = app.menu.as_ref().expect("menu");
        let up_index = menu_index_of(menu, &up);
        let down_index = menu_index_of(menu, &down);
        assert!(!menu.entries[up_index].as_item().expect("item").enabled);
        assert!(menu.entries[down_index].as_item().expect("item").enabled);
        click_menu_item(&mut app, up_index);
        assert!(app.menu.is_some());
        assert!(transport.sent.borrow().is_empty());
        click_menu_item(&mut app, down_index);
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().as_slice(),
            &[ClientMsg::Command(Command::MoveWorkspace {
                workspace: workspaces[0],
                dir: Dir::Down,
            })]
        );

        // Last workspace: Move down is disabled, Move up sends the exact command.
        transport.sent.borrow_mut().clear();
        app.open_menu(
            MenuKind::SidebarWorkspace {
                workspace: workspaces[2],
            },
            Pos { x: 1, y: 1 },
        );
        let down = MenuAction::Command(Command::MoveWorkspace {
            workspace: workspaces[2],
            dir: Dir::Down,
        });
        let up = MenuAction::Command(Command::MoveWorkspace {
            workspace: workspaces[2],
            dir: Dir::Up,
        });
        let menu = app.menu.as_ref().expect("menu");
        let down_index = menu_index_of(menu, &down);
        let up_index = menu_index_of(menu, &up);
        assert!(!menu.entries[down_index].as_item().expect("item").enabled);
        assert!(menu.entries[up_index].as_item().expect("item").enabled);
        click_menu_item(&mut app, down_index);
        assert!(app.menu.is_some());
        assert!(transport.sent.borrow().is_empty());
        click_menu_item(&mut app, up_index);
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().as_slice(),
            &[ClientMsg::Command(Command::MoveWorkspace {
                workspace: workspaces[2],
                dir: Dir::Up,
            })]
        );
    }

    #[test]
    fn left_click_on_tab_add_opens_tabs_menu_locally() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let add = app.view.layout.add_tab_button.expect("add button");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                add.x + 1,
                add.y,
            ),
        );
        assert!(transport.sent.borrow().is_empty());
        let menu = app.menu.as_ref().expect("menu open");
        assert_eq!(menu.kind, MenuKind::TabsAdd);
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::NewTab {
                workspace: None,
                cwd: None
            })
        );
    }

    #[test]
    fn left_click_in_pane_content_is_forwarded_to_server() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let content = app.view.layout.panes[0].content;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                content.x + 2,
                content.y + 3,
            ),
        );
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            ClientMsg::Input(InputEvent::Mouse(m))
                if m.kind == MouseKindDto::Down && m.col == content.x + 2
        ));
        // Wheel events are forwarded as well.
        drop(sent);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::WheelUp, None, content.x, content.y),
        );
        assert_eq!(transport.sent.borrow().len(), 2);
    }

    #[test]
    fn workspace_empty_right_click_opens_menu_targeting_focused_pane() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // Clicking the workspace area outside the tiled pane requires a split layout with a gap;
        // construct one directly: add an empty workspace rect hit by placing a tiny pane.
        let mut view = app.view.clone();
        view.layout.panes = vec![PaneLayout {
            pane: 3,
            outer: layout::Rect::new(25, 2, 10, 5),
            content: layout::Rect::new(26, 3, 8, 3),
            frame: None,
            floating: false,
            z: 0,
            buttons: None,
        }];
        app.view = view;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Right), 30, 10),
        );
        let menu = app.menu.as_ref().expect("menu open");
        assert!(matches!(menu.kind, MenuKind::WorkspaceEmpty { .. }));
        // The menu stays on screen (flipping up near the bottom edge if needed).
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::SplitPane {
                pane: Some(3),
                axis: Axis::Horizontal,
                cwd: None
            })
        );
    }

    #[test]
    fn new_workspace_dialog_edits_and_submits() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_prefix(&mut app);
        press_char(&mut app, 'w');
        match app.dialog.as_ref() {
            Some(DialogState::NewWorkspace(ws)) => {
                assert_eq!(ws.path.value, "/tmp/ws");
                assert_eq!(ws.name.value, "");
                assert_eq!(ws.active_field, 0);
            }
            other => panic!("expected new workspace dialog, got {other:?}"),
        }

        // Append to the path, switch to the name field, type a name and submit.
        type_text(&mut app, "/sub");
        app.handle_term(Event::Key(key_event(KeyCode::Tab, KeyModifiers::NONE)));
        press_char(&mut app, 'p');
        press_char(&mut app, 'r');
        press_char(&mut app, 'o');
        press_char(&mut app, 'j');
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));

        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::AddWorkspace {
                name: Some("proj".to_string()),
                path: "/tmp/ws/sub".to_string()
            })
        );
    }

    #[test]
    fn new_workspace_dialog_validates_path_and_cancel() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_prefix(&mut app);
        press_char(&mut app, 'w');
        // Clear the prefilled path and submit: validation error keeps the dialog open.
        if let Some(DialogState::NewWorkspace(ws)) = app.dialog.as_mut() {
            ws.path.clear();
        }
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        match app.dialog.as_ref() {
            Some(DialogState::NewWorkspace(ws)) => {
                assert_eq!(
                    ws.error.as_deref(),
                    Some(i18n::t(Lang::En, "error.path_required"))
                );
            }
            other => panic!("expected dialog to stay open, got {other:?}"),
        }
        assert!(transport.sent.borrow().is_empty());

        // Typing clears the error.
        press_char(&mut app, '/');
        match app.dialog.as_ref() {
            Some(DialogState::NewWorkspace(ws)) => assert!(ws.error.is_none()),
            other => panic!("expected dialog, got {other:?}"),
        }
        // Esc cancels without sending.
        app.handle_term(Event::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn rename_dialog_submits_and_empty_input_keeps_title_unchanged() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // Pane rename: input starts empty with the previous title as placeholder.
        app.open_dialog(DialogKind::RenamePane(3));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.value, "");
                assert_eq!(rename.placeholder, "Shell");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_char(&mut app, 'e');
        press_char(&mut app, 'd');
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::RenamePane {
                pane: 3,
                title: Some("ed".to_string())
            }))
        );

        // Tab rename: placeholder is the effective tab title; empty save keeps it unchanged
        // and sends nothing.
        let tab = app
            .view
            .state
            .active_workspace()
            .and_then(|ws| ws.active_tab)
            .expect("active tab");
        app.open_dialog(DialogKind::RenameTab(tab));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.value, "");
                assert_eq!(rename.placeholder, "Tab");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        let sent_before = transport.sent.borrow().len();
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);

        // Non-empty tab title sets the custom title.
        app.open_dialog(DialogKind::RenameTab(tab));
        press_char(&mut app, 'l');
        press_char(&mut app, 's');
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::RenameTab {
                tab,
                title: Some("ls".to_string())
            }))
        );

        // Workspace rename: empty input is a no-op that keeps the existing name.
        app.open_dialog(DialogKind::RenameWorkspace(1));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.value, "");
                assert_eq!(rename.placeholder, "ws");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        let sent_before = transport.sent.borrow().len();
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);

        // Placeholders follow the UI language.
        app.view.config.language = Lang::Ru;
        app.open_dialog(DialogKind::RenamePane(3));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.placeholder, "Оболочка");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        app.open_dialog(DialogKind::RenameTab(tab));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.placeholder, "Вкладка");
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
    }

    #[test]
    fn dialog_text_inputs_support_selection_undo_redo_and_paste() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_dialog(DialogKind::RenamePane(3));
        type_text(&mut app, "hello");

        // Shift+Left selects text; pasted text replaces the selection as one undo step.
        press_key(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
        press_key(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.selected_text(), Some("lo"));
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        app.handle_term(Event::Paste("p".to_string()));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, "help"),
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.value, "hello");
                assert_eq!(rename.input.selected_range(), None);
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, "help"),
            other => panic!("expected rename dialog, got {other:?}"),
        }

        // Ctrl+A selects everything, Backspace clears it and undo/redo walk history.
        press_key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.selected_text(), Some("help"));
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, ""),
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        press_key(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, "hello"),
            other => panic!("expected rename dialog, got {other:?}"),
        }

        // Word shortcuts select and delete whole words; Home/End with Shift select to edges.
        press_key(&mut app, KeyCode::End, KeyModifiers::NONE);
        press_key(
            &mut app,
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(rename.input.selected_text(), Some("hello"));
            }
            other => panic!("expected rename dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Delete, KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, ""),
            other => panic!("expected rename dialog, got {other:?}"),
        }
        assert!(
            transport.sent.borrow().is_empty(),
            "rename stays client-side"
        );
    }

    #[test]
    fn settings_text_fields_support_selection_undo_and_paste() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        let field = settings::FIELD_MIN_PANE_WIDTH;
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = field;
        }
        let original = settings_form(&app)
            .text(field)
            .expect("text field")
            .value
            .clone();

        press_key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(
            settings_form(&app)
                .text(field)
                .expect("text")
                .selected_text(),
            Some(original.as_str())
        );
        app.handle_term(Event::Paste("120".to_string()));
        assert_eq!(settings_form(&app).text(field).expect("text").value, "120");
        press_key(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(
            settings_form(&app).text(field).expect("text").value,
            original
        );
        press_key(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert_eq!(settings_form(&app).text(field).expect("text").value, "120");
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn pane_menu_startup_command_opens_prefilled_dialog_and_restart_shell_sends_command() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        let outer = app.view.layout.panes[0].outer;

        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.clone().expect("menu open");
        let startup_index = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    MenuEntry::Item(item)
                        if item.action == MenuAction::OpenDialog(DialogKind::StartupCommand(3))
                )
            })
            .expect("set startup command item");
        let restart_index = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    MenuEntry::Item(item)
                        if item.action == MenuAction::Command(Command::RestartPane { pane: 3, skip_startup: false })
                )
            })
            .expect("restart shell item");
        assert_eq!(restart_index, startup_index + 1);
        let startup_item = menu.entries[startup_index].as_item().expect("startup item");
        assert_eq!(startup_item.label, "Set startup command…");
        assert_eq!(startup_item.hint, None);
        let restart_item = menu.entries[restart_index].as_item().expect("restart item");
        assert_eq!(restart_item.label, "Restart shell");
        assert_eq!(restart_item.hint.as_deref(), Some("Ctrl+Click"));

        // Clicking "Set startup command…" opens the dialog prefilled from the pane metadata.
        let row = menu.item_rect(startup_index);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert!(app.menu.is_none());
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.pane, 3);
                assert_eq!(dialog.input.value, "cargo test");
                assert_eq!(dialog.delay_input.value, "0");
                assert_eq!(dialog.active_field, 0);
                assert_eq!(dialog.error, None);
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }
        assert!(
            transport.sent.borrow().is_empty(),
            "opening the startup command dialog is client-side"
        );

        app.handle_term(Event::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Clicking "Restart shell" sends the command immediately without opening a dialog.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.clone().expect("menu open");
        let restart_index = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    MenuEntry::Item(item)
                        if item.action == MenuAction::Command(Command::RestartPane { pane: 3, skip_startup: false })
                )
            })
            .expect("restart shell item");
        let row = menu.item_rect(restart_index);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert!(app.menu.is_none());
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::RestartPane {
                pane: 3,
                skip_startup: false
            }))
        );
        assert_eq!(transport.sent.borrow().len(), 1);
    }

    #[test]
    fn modified_restart_click_and_enter_skip_commands_once() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("echo hello"));
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 0, y: 0 });
        let menu = app.menu.as_ref().unwrap();
        let index = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|i| &i.action),
                    Some(MenuAction::Command(Command::RestartPane { .. }))
                )
            })
            .unwrap();
        let row = menu.item_rect(index);
        let mut click = mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), row.x, row.y);
        click.mods.ctrl = true;
        send_mouse(&mut app, click);
        assert!(app.menu.is_none());
        let tab = app.view.layout.tab_items[0].clone();
        for (modifiers, expected_skip) in [
            (KeyModifiers::CONTROL, true),
            (KeyModifiers::SHIFT, false),
            (KeyModifiers::NONE, false),
        ] {
            send_mouse(
                &mut app,
                mouse(
                    MouseKindDto::Down,
                    Some(MouseButtonDto::Right),
                    tab.rect.x + 3,
                    tab.rect.y,
                ),
            );
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            press_key(&mut app, KeyCode::Enter, modifiers);
            assert!(app.menu.is_none());
            assert_eq!(
                transport.sent.borrow().last(),
                Some(&ClientMsg::Command(Command::RestartTab {
                    tab: tab.tab,
                    skip_startup: expected_skip
                })),
                "modifiers: {modifiers:?}"
            );
        }
        assert_eq!(
            *transport.sent.borrow(),
            vec![
                ClientMsg::Command(Command::RestartPane {
                    pane: 3,
                    skip_startup: true
                }),
                ClientMsg::Command(Command::RestartTab {
                    tab: tab.tab,
                    skip_startup: true
                }),
                ClientMsg::Command(Command::RestartTab {
                    tab: tab.tab,
                    skip_startup: false
                }),
                ClientMsg::Command(Command::RestartTab {
                    tab: tab.tab,
                    skip_startup: false
                }),
            ]
        );
    }

    #[test]
    fn startup_command_dialog_saves_trimmed_command_overwrites_and_clears() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("old --flag"));
        app.open_dialog(DialogKind::StartupCommand(3));
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.pane, 3);
                assert_eq!(dialog.input.value, "old --flag");
                assert_eq!(dialog.delay_input.value, "0");
                assert_eq!(dialog.error, None);
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }

        // Replace the prefilled value with a trimmed non-empty command.
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => assert_eq!(dialog.input.value, ""),
            other => panic!("expected startup command dialog, got {other:?}"),
        }
        type_text(&mut app, "  cargo test -- --nocapture  ");
        // Tab moves to the delay field, where a trimmed per-pane delay is entered.
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(
            match app.dialog.as_ref() {
                Some(DialogState::StartupCommand(dialog)) => dialog.active_field,
                other => panic!("expected startup command dialog, got {other:?}"),
            },
            STARTUP_DELAY_FIELD
        );
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        type_text(&mut app, " 750 ");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        {
            let sent = transport.sent.borrow();
            assert_eq!(sent.len(), 1);
            assert_eq!(
                sent[0],
                ClientMsg::Command(Command::SetStartupCommand {
                    pane: 3,
                    command: Some("cargo test -- --nocapture".to_string()),
                    delay_ms: 750,
                })
            );
        }

        // Saving an empty input clears the stored command.
        app.open_dialog(DialogKind::StartupCommand(3));
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetStartupCommand {
                pane: 3,
                command: None,
                delay_ms: 0,
            }))
        );

        // Whitespace-only input also clears it.
        app.open_dialog(DialogKind::StartupCommand(3));
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        type_text(&mut app, "   ");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetStartupCommand {
                pane: 3,
                command: None,
                delay_ms: 0,
            }))
        );
        assert_eq!(transport.sent.borrow().len(), 3);
        assert!(
            transport.sent.borrow().iter().all(|message| matches!(
                message,
                ClientMsg::Command(Command::SetStartupCommand { .. })
            )),
            "setting or clearing never sends shell input"
        );
    }

    #[test]
    fn startup_command_dialog_rejects_invalid_input_and_editing_clears_error() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let too_long = "x".repeat(crate::model::STARTUP_COMMAND_MAX_BYTES + 1);
        app.open_dialog(DialogKind::StartupCommand(3));
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_mut() {
            dialog.input = TextInput::new(too_long.clone());
        }
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, too_long);
                assert_eq!(
                    dialog.error.as_deref(),
                    Some(
                        format!(
                            "Command is too long (maximum {} bytes)",
                            crate::model::STARTUP_COMMAND_MAX_BYTES
                        )
                        .as_str()
                    )
                );
            }
            other => panic!("expected startup command dialog to stay open, got {other:?}"),
        }
        assert!(
            transport.sent.borrow().is_empty(),
            "too-long command is not sent"
        );

        // Editing clears the inline error but keeps the dialog open.
        press_char(&mut app, 'a');
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value.len(), too_long.len() + 1);
                assert!(dialog.error.is_none());
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }

        // Submitting again still reports the error; Ctrl+U clears both the input and error.
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert!(dialog.error.is_some());
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, "");
                assert!(dialog.error.is_none());
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }
        assert!(transport.sent.borrow().is_empty());

        // Control characters are rejected with the localized control-character error.
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_mut() {
            dialog.input = TextInput::new("echo\thi");
        }
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, "echo\thi");
                assert_eq!(
                    dialog.error.as_deref(),
                    Some(i18n::t(Lang::En, "error.startup_command_control"))
                );
            }
            other => panic!("expected startup command dialog to stay open, got {other:?}"),
        }
        assert!(transport.sent.borrow().is_empty());
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, "");
                assert!(dialog.error.is_none());
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }

        // A valid command afterwards saves normally.
        type_text(&mut app, " echo ok ");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetStartupCommand {
                pane: 3,
                command: Some("echo ok".to_string()),
                delay_ms: 0,
            }))
        );

        // Localized Russian error text is used when the UI language is Russian.
        app.view.config.language = Lang::Ru;
        app.open_dialog(DialogKind::StartupCommand(3));
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_mut() {
            dialog.input = TextInput::new(too_long);
        }
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(
                    dialog.error.as_deref(),
                    Some(
                        format!(
                            "Слишком длинная команда (максимум {} байт)",
                            crate::model::STARTUP_COMMAND_MAX_BYTES
                        )
                        .as_str()
                    )
                );
            }
            other => panic!("expected startup command dialog to stay open, got {other:?}"),
        }
        assert_eq!(transport.sent.borrow().len(), 1);
    }

    #[test]
    fn startup_command_dialog_saves_per_pane_delay_and_rejects_invalid_values() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("run"));
        set_startup_command_delay(&mut app, 3, 250);
        app.open_dialog(DialogKind::StartupCommand(3));
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, "run");
                assert_eq!(dialog.delay_input.value, "250");
                assert_eq!(dialog.active_field, STARTUP_COMMAND_FIELD);
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }

        // Tab/Up/Down switch focus between the command and delay inputs.
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.active_field, STARTUP_DELAY_FIELD);
        }
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.active_field, STARTUP_COMMAND_FIELD);
        }
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);

        // Invalid delay text or out-of-range values keep the dialog open with a localized error.
        for bad in ["abc", "-1", "1.5", "60001", "99999999999999999999"] {
            if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_mut() {
                dialog.delay_input = TextInput::new(bad);
            }
            press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            match app.dialog.as_ref() {
                Some(DialogState::StartupCommand(dialog)) => {
                    assert_eq!(dialog.delay_input.value, bad);
                    assert_eq!(
                        dialog.error.as_deref(),
                        Some(i18n::t(Lang::En, "error.startup_command_delay")),
                        "delay {bad:?}"
                    );
                }
                other => panic!("expected startup command dialog to stay open, got {other:?}"),
            }
            assert!(transport.sent.borrow().is_empty());
        }

        // Ctrl+U clears the invalid delay and its error; a valid delay is saved with the command.
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.delay_input.value, "");
            assert!(dialog.error.is_none());
        }
        type_text(&mut app, " 1500 ");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetStartupCommand {
                pane: 3,
                command: Some("run".to_string()),
                delay_ms: 1500,
            }))
        );

        // An empty delay input saves as 0 ms.
        app.open_dialog(DialogKind::StartupCommand(3));
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetStartupCommand {
                pane: 3,
                command: Some("run".to_string()),
                delay_ms: 0,
            }))
        );

        // Mouse clicks focus either input directly and clear any error.
        app.open_dialog(DialogKind::StartupCommand(3));
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let delay = layout.field_startup_delay.expect("delay field");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                delay.x + 1,
                delay.y,
            ),
        );
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.active_field, STARTUP_DELAY_FIELD);
        }
        let command = layout.field_title.expect("command field");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                command.x + 1,
                command.y,
            ),
        );
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.active_field, STARTUP_COMMAND_FIELD);
        }
        // Switching back to the delay field and clicking the command label focuses the command.
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        let command_label = layout.label_startup.expect("command label");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                command_label.x,
                command_label.y,
            ),
        );
        if let Some(DialogState::StartupCommand(dialog)) = app.dialog.as_ref() {
            assert_eq!(dialog.active_field, STARTUP_COMMAND_FIELD);
        }
    }

    #[test]
    fn startup_command_dialog_escape_cancels_without_sending() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("run me"));
        app.open_dialog(DialogKind::StartupCommand(3));
        type_text(&mut app, " --release");
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.input.value, "run me --release");
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn startup_command_dialog_finds_pane_across_workspaces_and_ignores_missing_pane() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let metadata = app.view.state.workspaces[0].tabs[0]
            .panes
            .remove(&3)
            .expect("pane metadata");
        let mut other_workspace = app.view.state.workspaces[0].clone();
        other_workspace.id = 99;
        other_workspace.name = "other".to_string();
        other_workspace.tabs[0].id = 100;
        other_workspace.tabs[0].panes.clear();
        other_workspace.tabs[0].panes.insert(
            3,
            crate::model::Pane {
                startup_command: Some("make serve".to_string()),
                startup_command_delay_ms: 325,
                ..metadata
            },
        );
        app.view.state.workspaces.push(other_workspace);

        app.open_dialog(DialogKind::StartupCommand(3));
        match app.dialog.as_ref() {
            Some(DialogState::StartupCommand(dialog)) => {
                assert_eq!(dialog.pane, 3);
                assert_eq!(dialog.input.value, "make serve");
                assert_eq!(dialog.delay_input.value, "325");
            }
            other => panic!("expected startup command dialog, got {other:?}"),
        }

        app.dialog = None;
        app.open_dialog(DialogKind::StartupCommand(12345));
        assert!(app.dialog.is_none(), "missing pane opens no dialog");
    }

    #[test]
    fn view_closes_startup_command_dialog_when_pane_disappears() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_dialog(DialogKind::StartupCommand(3));
        assert!(matches!(app.dialog, Some(DialogState::StartupCommand(_))));

        // A view that still contains the pane keeps the dialog open.
        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
        assert!(matches!(app.dialog, Some(DialogState::StartupCommand(_))));

        // Removing the pane metadata closes the dialog.
        let mut view = session_view("C-b", TEST_SIZE);
        if let Some(tab) = view
            .state
            .workspaces
            .first_mut()
            .and_then(|workspace| workspace.tabs.first_mut())
        {
            tab.panes.remove(&3);
        }
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn dialog_mouse_clicks_buttons_and_fields() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_dialog(DialogKind::NewWorkspace);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        // Click the name field.
        let name_field = layout.field_name.expect("name field");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                name_field.x + 1,
                name_field.y,
            ),
        );
        match app.dialog.as_ref() {
            Some(DialogState::NewWorkspace(ws)) => assert_eq!(ws.active_field, 1),
            other => panic!("expected dialog, got {other:?}"),
        }
        // Click Cancel: dialog closes, nothing sent.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                layout.cancel.x,
                layout.cancel.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Reopen and click Save: submits with the prefilled path.
        app.open_dialog(DialogKind::NewWorkspace);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                layout.save.x,
                layout.save.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::AddWorkspace {
                name: None,
                path: "/tmp/ws".to_string()
            })
        );
    }

    #[test]
    fn dialog_backdrop_clicks_cancel_every_dialog_like_the_cancel_button() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.size = (80, 24);
        let openers: [fn(&mut ClientApp); 6] = [
            |app| app.open_dialog(DialogKind::NewWorkspace),
            |app| app.open_dialog(DialogKind::RenamePane(3)),
            |app| app.open_dialog(DialogKind::StartupCommand(3)),
            |app| app.open_confirm(ConfirmAction::ClosePane(3)),
            |app| app.open_settings(),
            |app| app.open_help(),
        ];
        for open in openers {
            open(&mut app);
            assert!(app.dialog.is_some());
            let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
            // The hint row belongs to the dialog chrome and does not close it.
            send_mouse(
                &mut app,
                mouse(
                    MouseKindDto::Down,
                    Some(MouseButtonDto::Left),
                    layout.hint.x,
                    layout.hint.y,
                ),
            );
            assert!(
                app.dialog.is_some(),
                "clicking the hint row keeps the dialog"
            );
            // A click on the dimmed backdrop outside the dialog cancels it.
            send_mouse(
                &mut app,
                mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
            );
            assert!(app.dialog.is_none(), "backdrop click closes the dialog");
            assert!(transport.sent.borrow().is_empty());
        }

        // With a settings dropdown open, a backdrop click closes the whole dialog; a click
        // inside the dialog outside the list only closes the list.
        app.open_settings();
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = crate::client::settings::FIELD_LANGUAGE;
            assert!(form.open_active_select());
        }
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
        );
        assert!(app.dialog.is_none());
    }

    #[test]
    fn dialog_swallows_keys_and_other_events() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_dialog(DialogKind::RenamePane(3));
        press_char(&mut app, 'x');
        press_prefix(&mut app);
        // The prefix key was inserted as text (well, Ctrl+b is blocked); nothing was forwarded.
        app.handle_term(Event::FocusGained);
        assert!(transport.sent.borrow().is_empty());
        assert!(!app.prefix.pending());
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => assert_eq!(rename.input.value, "x"),
            other => panic!("expected dialog, got {other:?}"),
        }
    }

    fn app_with_floating(transport: &RecordingTransport) -> ClientApp {
        let mut view = session_view("C-b", TEST_SIZE);
        let mut state = view.state.clone();
        let pane = ops::alloc_id(&mut state);
        let tab = state.active_tab_mut().expect("tab");
        tab.panes.insert(
            pane,
            crate::model::Pane {
                id: pane,
                cwd: std::path::PathBuf::from("/tmp/ws"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.floating.push(crate::model::FloatingPane {
            pane,
            x: 3,
            y: 2,
            w: 30,
            h: 10,
            z: 1,
            minimized: false,
        });
        view.state = state;
        view.layout = compute_layout(&view.state, &view.config, TEST_SIZE.0, TEST_SIZE.1);
        let mut deltas = Vec::new();
        for layout_pane in &view.layout.panes {
            let text = if layout_pane.pane == pane { "f" } else { "hi" };
            deltas.push(full_delta(
                layout_pane.pane,
                1,
                layout_pane.content.w,
                layout_pane.content.h,
                &[text],
            ));
        }
        ClientApp::new(view, deltas, Box::new(transport.clone()), TEST_SIZE)
    }

    fn app_with_vertical_split(transport: &RecordingTransport) -> ClientApp {
        let mut view = session_view("C-b", TEST_SIZE);
        let new_pane = ops::alloc_id(&mut view.state);
        let tab = view.state.active_tab_mut().expect("tab");
        tab.panes.insert(
            new_pane,
            crate::model::Pane {
                id: new_pane,
                cwd: std::path::PathBuf::from("/tmp/ws"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        assert!(ops::split_leaf(
            &mut tab.root,
            3,
            Axis::Vertical,
            new_pane,
            500
        ));
        view.layout = compute_layout(&view.state, &view.config, TEST_SIZE.0, TEST_SIZE.1);
        let mut deltas = Vec::new();
        for layout_pane in &view.layout.panes {
            deltas.push(full_delta(
                layout_pane.pane,
                1,
                layout_pane.content.w,
                layout_pane.content.h,
                &["x"],
            ));
        }
        ClientApp::new(view, deltas, Box::new(transport.clone()), TEST_SIZE)
    }

    #[test]
    fn prefix_f_makes_tiles_or_creates_floating_panes() {
        // Focused tiled pane -> MakeFloating.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_prefix(&mut app);
        press_char(&mut app, 'f');
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::MakeFloating { pane: 3, at: None })
        );

        // Focused floating pane -> TileBack.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating = app.view.layout.panes[1].pane;
        assert!(app.view.layout.panes[1].floating);
        app.view.focused = Some(floating);
        press_prefix(&mut app);
        press_char(&mut app, 'f');
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::TileBack {
                pane: floating,
                zone: None
            })
        );

        // No focused pane -> NewFloating.
        app.view.focused = None;
        press_prefix(&mut app);
        press_char(&mut app, 'f');
        assert_eq!(
            transport.sent.borrow()[1],
            ClientMsg::Command(Command::NewFloating {
                workspace: None,
                at: None,
                cwd: None
            })
        );
    }

    #[test]
    fn prefix_m_minimizes_or_restores_the_focused_floating_pane() {
        // Focused visible floating pane -> minimize.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        app.view.focused = Some(floating);
        press_prefix(&mut app);
        press_char(&mut app, 'm');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetFloatingMinimized {
                pane: floating,
                minimized: true
            }))
        );

        // Minimized floating entry -> restore.
        let tab = app.view.state.active_tab_mut().expect("tab");
        tab.floating
            .iter_mut()
            .find(|entry| entry.pane == floating)
            .expect("floating entry")
            .minimized = true;
        let sent_before = transport.sent.borrow().len();
        press_prefix(&mut app);
        press_char(&mut app, 'm');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetFloatingMinimized {
                pane: floating,
                minimized: false
            }))
        );
        assert_eq!(transport.sent.borrow().len(), sent_before + 1);

        // Focused tiled pane -> no command, even when the tab has a floating pane.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        assert_eq!(app.view.focused, Some(3));
        press_prefix(&mut app);
        press_char(&mut app, 'm');
        assert!(transport.sent.borrow().is_empty());

        // No focused pane -> no command.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.view.focused = None;
        press_prefix(&mut app);
        press_char(&mut app, 'm');
        assert!(transport.sent.borrow().is_empty());

        // Missing active-tab floating entry -> no command.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        app.view.focused = Some(floating);
        app.view
            .state
            .active_tab_mut()
            .expect("tab")
            .floating
            .clear();
        press_prefix(&mut app);
        press_char(&mut app, 'm');
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn tabs_add_menu_offers_new_floating_pane() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let add = app.view.layout.add_tab_button.expect("add button");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                add.x + 1,
                add.y,
            ),
        );
        let menu = app.menu.as_ref().expect("menu");
        assert_eq!(menu.kind, MenuKind::TabsAdd);
        assert_eq!(menu.title, "Tabs");
        assert_eq!(menu.entries.len(), 5);
        assert_eq!(
            menu.entries[1].as_item().map(|item| item.label.as_str()),
            Some("New floating pane")
        );
        // Move to the second item and activate it.
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::NewFloating {
                workspace: None,
                at: None,
                cwd: None
            })
        );
    }

    #[test]
    fn control_modifier_updates_menu_labels_live_and_exit_menu_actions_work() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("echo hello"));
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 2, y: 2 });
        let initial = app.menu.clone().expect("menu open");
        let restart_index = initial
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|item| &item.action),
                    Some(MenuAction::Command(Command::RestartPane { .. }))
                )
            })
            .expect("restart item");
        let exit_index = initial
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|item| &item.action),
                    Some(MenuAction::Exit)
                )
            })
            .expect("exit item");
        let label = |app: &ClientApp, index: usize| {
            app.menu.as_ref().expect("menu").entries[index]
                .as_item()
                .map(|item| item.label.clone())
                .expect("item")
        };
        assert_eq!(label(&app, restart_index), "Restart shell");
        assert_eq!(label(&app, exit_index), "Exit");

        // A lone Control press delivered by the enhanced keyboard protocol updates the open
        // menu's modifier labels and re-places the wider menu at the original anchor.
        app.handle_term(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert_eq!(label(&app, restart_index), "Restart shell without command");
        assert_eq!(label(&app, exit_index), "Exit and stop server");
        let held = app.menu.as_ref().expect("menu");
        assert_eq!(held.selected, initial.selected);
        assert_eq!(held.hover, initial.hover);
        assert_eq!((held.rect.x, held.rect.y), (initial.rect.x, initial.rect.y));
        assert!(held.rect.x + held.rect.width <= TEST_SIZE.0);
        assert!(held.rect.y + held.rect.height <= TEST_SIZE.1);

        // Releasing Control restores the normal labels.
        app.handle_term(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        )));
        assert_eq!(label(&app, restart_index), "Restart shell");
        assert_eq!(label(&app, exit_index), "Exit");

        // Mouse moves also track the held modifier when the terminal sends no modifier keys.
        send_mouse_with_ctrl(&mut app, MouseKindDto::Move, None, 3, 3, true);
        assert_eq!(label(&app, restart_index), "Restart shell without command");
        assert_eq!(label(&app, exit_index), "Exit and stop server");
        send_mouse_with_ctrl(&mut app, MouseKindDto::Move, None, 3, 3, false);
        assert_eq!(label(&app, exit_index), "Exit");

        // Platforms that cannot deliver lone modifier events poll the Control key state.
        app.sync_polled_control(true);
        assert_eq!(label(&app, restart_index), "Restart shell without command");
        assert_eq!(label(&app, exit_index), "Exit and stop server");
        app.sync_polled_control(false);
        assert_eq!(label(&app, restart_index), "Restart shell");
        assert_eq!(label(&app, exit_index), "Exit");
        app.handle_term(Event::FocusLost);
        app.sync_polled_control(true);
        assert_eq!(label(&app, exit_index), "Exit");
        app.handle_term(Event::FocusGained);
        app.sync_polled_control(false);

        // Plain Exit detaches the client while keeping the server alive; Ctrl+Click quits.
        let row = app.menu.as_ref().expect("menu").item_rect(exit_index);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::Detach))
        );
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
        assert!(app.menu.is_none());

        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 2, y: 2 });
        let exit_index = app
            .menu
            .as_ref()
            .expect("menu")
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|item| &item.action),
                    Some(MenuAction::Exit)
                )
            })
            .expect("exit item");
        let row = app.menu.as_ref().expect("menu").item_rect(exit_index);
        send_mouse_with_ctrl(
            &mut app,
            MouseKindDto::Down,
            Some(MouseButtonDto::Left),
            row.x + 1,
            row.y,
            true,
        );
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::Quit))
        );
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
        assert!(app.menu.is_none());

        // Ctrl+Enter on the keyboard-selected Exit row also quits the server.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 2, y: 2 });
        let exit_index = app
            .menu
            .as_ref()
            .expect("menu")
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|item| &item.action),
                    Some(MenuAction::Exit)
                )
            })
            .expect("exit item");
        app.menu.as_mut().expect("menu").selected = exit_index;
        press_key(&mut app, KeyCode::Enter, KeyModifiers::CONTROL);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::Quit))
        );
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
    }

    #[test]
    fn pane_title_drag_syncs_ctrl_changes_without_mouse_motion() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let pane = app.view.layout.panes[0].pane;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 4, 2),
        );
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane });
        assert!(app.wants_fast_control_poll());
        transport.sent.borrow_mut().clear();

        app.handle_term(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(4, 2, true)));

        app.handle_term(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        )));
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(4, 2, false)));

        send_mouse(
            &mut app,
            mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 4, 2),
        );
        assert!(!app.wants_fast_control_poll());
        transport.sent.borrow_mut().clear();

        app.handle_term(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert!(transport.sent.borrow().is_empty());

        let menu_transport = RecordingTransport::default();
        let mut menu_app = app_with(&menu_transport);
        menu_app.open_menu(MenuKind::TabsAdd, Pos { x: 2, y: 2 });
        assert!(menu_app.wants_fast_control_poll());
    }

    #[test]
    fn polled_ctrl_syncs_active_drag() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let pane = app.view.layout.panes[0].pane;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 5, 3),
        );
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane });
        transport.sent.borrow_mut().clear();

        app.sync_polled_control(true);
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(5, 3, true)));
        let after_press = transport.sent.borrow().len();
        app.sync_polled_control(true);
        assert_eq!(transport.sent.borrow().len(), after_press);

        app.sync_polled_control(false);
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(5, 3, false)));
        let after_release = transport.sent.borrow().len();
        app.sync_polled_control(false);
        assert_eq!(transport.sent.borrow().len(), after_release);

        // Unfocused windows ignore polled modifier changes entirely.
        app.window_focused = false;
        app.sync_polled_control(true);
        assert_eq!(transport.sent.borrow().len(), after_release);
        assert!(!app.control_held);
        app.window_focused = true;

        // Releasing the left button stops synthetic drags even while active_drag still names the
        // pane.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 5, 3),
        );
        transport.sent.borrow_mut().clear();
        app.sync_polled_control(true);
        assert!(transport.sent.borrow().is_empty());
        app.sync_polled_control(false);

        // A button-down without an active title drag is not synchronized either.
        let idle_transport = RecordingTransport::default();
        let mut idle = app_with(&idle_transport);
        send_mouse(
            &mut idle,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 5, 3),
        );
        idle_transport.sent.borrow_mut().clear();
        idle.sync_polled_control(true);
        assert!(idle_transport.sent.borrow().is_empty());

        // A missing pointer also suppresses the synthetic drag.
        let no_pointer_transport = RecordingTransport::default();
        let mut no_pointer = app_with(&no_pointer_transport);
        let pane = no_pointer.view.layout.panes[0].pane;
        no_pointer.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane });
        no_pointer.left_button_down = true;
        assert_eq!(no_pointer.pointer, None);
        no_pointer.sync_polled_control(true);
        assert!(no_pointer_transport.sent.borrow().is_empty());
    }

    #[test]
    fn mouse_move_and_drag_modifiers_sync_active_title_drag() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let pane = app.view.layout.panes[0].pane;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 4, 2),
        );
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane });
        transport.sent.borrow_mut().clear();

        // A bare move updates the pointer cell before the synthetic drag is emitted.
        send_mouse_with_ctrl(&mut app, MouseKindDto::Move, None, 7, 4, true);
        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(7, 4, true)));

        send_mouse_with_ctrl(&mut app, MouseKindDto::Move, None, 8, 5, false);
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(8, 5, false)));

        // The move itself is not forwarded when motion reporting is off; unchanged modifiers
        // therefore send nothing.
        transport.sent.borrow_mut().clear();
        send_mouse_with_ctrl(&mut app, MouseKindDto::Move, None, 9, 6, false);
        assert!(transport.sent.borrow().is_empty());

        // Real drag events already carry the terminal modifiers to the server, so no duplicate
        // synthetic drag is added.
        send_mouse_with_ctrl(
            &mut app,
            MouseKindDto::Drag,
            Some(MouseButtonDto::Left),
            9,
            6,
            true,
        );
        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Mouse(MouseInput {
                kind: MouseKindDto::Drag,
                button: Some(MouseButtonDto::Left),
                col: 9,
                row: 6,
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            })))
        );
    }

    #[test]
    fn focus_lost_clears_title_drag_preview_and_button_state() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let pane = app.view.layout.panes[0].pane;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 4, 2),
        );
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane });
        app.sync_polled_control(true);
        assert_eq!(transport.sent.borrow().last(), Some(&drag_msg(4, 2, true)));
        transport.sent.borrow_mut().clear();

        app.handle_term(Event::FocusLost);
        assert!(!app.left_button_down);
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], drag_msg(4, 2, false));
        assert_eq!(
            sent[1],
            ClientMsg::Input(InputEvent::Focus { focused: false })
        );
        drop(sent);

        app.handle_term(Event::FocusGained);
        transport.sent.borrow_mut().clear();
        app.sync_polled_control(true);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn prefix_shortcuts_work_while_a_menu_is_open_and_close_it() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        assert!(app.menu.is_some());

        // Cancelling a pending prefix keeps the menu open.
        press_prefix(&mut app);
        assert!(app.prefix.pending());
        app.handle_term(Event::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!app.prefix.pending());
        assert!(app.menu.is_some());

        // A complete prefix shortcut closes the menu and performs its focused-pane action.
        press_prefix(&mut app);
        press_char(&mut app, 'x');
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );
    }

    #[test]
    fn context_hints_omit_zoom_when_the_focused_pane_cannot_zoom() {
        let transport = RecordingTransport::default();
        let zoom_label = i18n::t(Lang::En, "hint.pane.zoom");
        let has_zoom = |app: &ClientApp| {
            app.context_hints(HintContext::Pane)
                .iter()
                .any(|hint| hint.text == zoom_label)
        };

        // A single-pane tab cannot zoom.
        let app = app_with(&transport);
        assert!(!has_zoom(&app));

        // A tiled pane in a split tab can zoom.
        let app = app_with_vertical_split(&transport);
        assert!(has_zoom(&app));

        // A floating pane in a tab with a tiled pane can zoom too.
        let app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        let mut app = app;
        app.view.focused = Some(floating);
        assert!(has_zoom(&app));

        // A minimized floating pane cannot take focus or zoom.
        let tab = app.view.state.active_tab_mut().expect("tab");
        tab.floating
            .iter_mut()
            .find(|entry| entry.pane == floating)
            .expect("floating entry")
            .minimized = true;
        app.view.layout =
            layout::compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        assert!(!has_zoom(&app));
    }

    #[test]
    fn context_hints_omit_minimize_when_the_focused_pane_is_not_floating() {
        let transport = RecordingTransport::default();
        let minimize_label = i18n::t(Lang::En, "hint.pane.minimize");
        let has_minimize = |app: &ClientApp| {
            app.context_hints(HintContext::Pane)
                .iter()
                .any(|hint| hint.text == minimize_label)
        };

        // Tiled panes and missing focus cannot toggle floating minimize.
        let app = app_with(&transport);
        assert!(!has_minimize(&app));
        let mut unfocused = app_with(&transport);
        unfocused.view.focused = None;
        assert!(!has_minimize(&unfocused));

        // A focused floating pane shows both the key and the localized label.
        let mut app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        app.view.focused = Some(floating);
        let hints = app.context_hints(HintContext::Pane);
        assert!(
            hints
                .iter()
                .any(|hint| { hint.keys == "Ctrl+b m" && hint.text == minimize_label })
        );
        assert!(has_minimize(&app));

        // Focusing the tiled pane hides the hint again even with a floating pane present.
        app.view.focused = Some(3);
        assert!(!has_minimize(&app));

        // Missing floating entry hides the hint even if its id is focused.
        app.view.focused = Some(floating);
        app.view
            .state
            .active_tab_mut()
            .expect("tab")
            .floating
            .clear();
        assert!(!has_minimize(&app));

        // The label follows the configured interface language.
        let mut ru_app = app_with_floating(&transport);
        ru_app.view.config.language = Lang::Ru;
        let ru_floating = ru_app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        ru_app.view.focused = Some(ru_floating);
        assert!(ru_app.context_hints(HintContext::Pane).iter().any(|hint| {
            hint.keys == "Ctrl+b m" && hint.text == "Свернуть плавающую"
        }));
    }

    #[test]
    fn shifted_plus_is_forwarded_as_plus() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_char(&mut app, '+');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Key(KeyChord {
                code: crate::protocol::KeyCodeDto::Char('+'),
                mods: Mods::default(),
            })))
        );
    }

    #[test]
    fn prefix_z_zooms_the_focused_pane() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_prefix(&mut app);
        press_char(&mut app, 'z');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ZoomPane { pane: 3 }))
        );
        assert!(app.should_quit.is_none());
    }

    #[test]
    fn pane_menu_zoom_and_minimized_chip_context_actions_send_commands() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.clone().expect("pane menu");
        let zoom_entry = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    MenuEntry::Item(item)
                        if item.action == MenuAction::Command(Command::ZoomPane { pane: 3 })
                )
            })
            .expect("zoom menu item");
        assert_eq!(
            menu.entries[zoom_entry]
                .as_item()
                .map(|item| item.label.as_str()),
            Some("Zoom pane")
        );
        let row = menu.item_rect(zoom_entry);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ZoomPane { pane: 3 }))
        );

        // While zoomed, the same menu item is labelled "Unzoom pane".
        app.view.layout = layout::compute_layout_with(
            &app.view.state,
            &app.view.config,
            TEST_SIZE.0,
            TEST_SIZE.1,
            Some(3),
            None,
        );
        let zoomed_outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                zoomed_outer.x,
                zoomed_outer.y,
            ),
        );
        let menu = app.menu.as_ref().expect("zoomed pane menu");
        let zoom_item = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .find(|item| item.action == MenuAction::Command(Command::ZoomPane { pane: 3 }))
            .expect("unzoom item");
        assert_eq!(zoom_item.label, "Unzoom pane");
        app.menu = None;

        // The floating pane menu offers the same zoom action and sends it for its target.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating_pane = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        app.view.focused = Some(floating_pane);
        let floating_header = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                floating_header.x + 2,
                floating_header.y,
            ),
        );
        let menu = app.menu.clone().expect("floating menu");
        assert_eq!(
            menu.kind,
            MenuKind::FloatingPane {
                pane: floating_pane
            }
        );
        let minimize_item = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .find(|item| {
                item.action
                    == MenuAction::Command(Command::SetFloatingMinimized {
                        pane: floating_pane,
                        minimized: true,
                    })
            })
            .expect("floating minimize menu item");
        assert_eq!(minimize_item.label, "Minimize");
        assert_eq!(minimize_item.hint.as_deref(), Some("Ctrl+b m"));
        let zoom_index = menu
            .entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    MenuEntry::Item(item)
                        if item.action
                            == MenuAction::Command(Command::ZoomPane { pane: floating_pane })
                )
            })
            .expect("floating zoom menu item");
        let zoom_item = menu.entries[zoom_index].as_item().expect("zoom item");
        assert_eq!(zoom_item.label, "Zoom pane");
        assert_eq!(zoom_item.hint.as_deref(), Some("Ctrl+b z"));
        let row = menu.item_rect(zoom_index);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ZoomPane {
                pane: floating_pane
            }))
        );

        // While zoomed, the floating menu item is labelled "Unzoom pane".
        app.view.layout = layout::compute_layout_with(
            &app.view.state,
            &app.view.config,
            TEST_SIZE.0,
            TEST_SIZE.1,
            Some(floating_pane),
            None,
        );
        let zoomed = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                zoomed.x + 2,
                zoomed.y,
            ),
        );
        let menu = app.menu.as_ref().expect("zoomed floating menu");
        assert_eq!(
            menu.kind,
            MenuKind::FloatingPane {
                pane: floating_pane
            }
        );
        let zoom_item = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .find(|item| {
                item.action
                    == MenuAction::Command(Command::ZoomPane {
                        pane: floating_pane,
                    })
            })
            .expect("floating unzoom item");
        assert_eq!(zoom_item.label, "Unzoom pane");
        assert_eq!(zoom_item.hint.as_deref(), Some("Ctrl+b z"));
        app.menu = None;

        // A minimized chip's right-click menu offers Restore and sends the minimize command.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        let tab = app.view.state.active_tab_mut().expect("tab");
        tab.floating
            .iter_mut()
            .find(|entry| entry.pane == floating)
            .expect("floating entry")
            .minimized = true;
        app.view.layout =
            layout::compute_layout(&app.view.state, &app.view.config, TEST_SIZE.0, TEST_SIZE.1);
        let item = app.view.layout.minimized_panes[0].clone();
        assert_eq!(item.pane, floating);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                item.rect.x,
                item.rect.y,
            ),
        );
        let menu = app.menu.as_ref().expect("minimized pane menu");
        assert_eq!(menu.kind, MenuKind::FloatingPane { pane: floating });
        let labels: Vec<&str> = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(
            labels,
            vec![
                "Tile back",
                "Restore",
                "Zoom pane",
                "Rename…",
                "Set startup command…",
                "Restart shell",
                "Close pane",
                "Settings",
                "Exit",
            ]
        );
        let hints: Vec<Option<&str>> = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| item.hint.as_deref())
            .collect();
        // The minimized chip was not focused by the right click (and cannot zoom), so pane
        // shortcuts that act on the focused pane are not advertised.
        assert_eq!(hints[0], None);
        assert_eq!(hints[1], None);
        assert_eq!(hints[2], None);
        assert_eq!(hints[6], None);
        assert_eq!(hints[7], Some("Ctrl+b s"));
        assert_eq!(hints[8], Some("Ctrl+Click"));
        // First item is Tile back; Down selects Restore and Enter sends the command.
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::SetFloatingMinimized {
                pane: floating,
                minimized: false
            }))
        );
    }

    #[test]
    fn right_click_on_floating_header_and_border_opens_floating_menu() {
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating_layout = app.view.layout.panes[1].clone();
        let floating = floating_layout.pane;
        // Header cell right of the left corner.
        let header = (floating_layout.outer.x + 2, floating_layout.outer.y);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                header.0,
                header.1,
            ),
        );
        let menu = app.menu.clone().expect("menu open");
        assert_eq!(menu.kind, MenuKind::FloatingPane { pane: floating });
        assert_eq!(menu.title, "Floating pane");
        let labels: Vec<&str> = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(
            labels,
            vec![
                "Tile back",
                "Minimize",
                "Zoom pane",
                "Rename…",
                "Set startup command…",
                "Restart shell",
                "Close pane",
                "Settings",
                "Exit",
            ]
        );
        let actions: Vec<&MenuAction> = menu
            .entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| &item.action)
            .collect();
        assert_eq!(
            actions[1],
            &MenuAction::Command(Command::SetFloatingMinimized {
                pane: floating,
                minimized: true
            })
        );
        assert_eq!(
            actions[2],
            &MenuAction::Command(Command::ZoomPane { pane: floating })
        );
        assert_eq!(
            actions[4],
            &MenuAction::OpenDialog(DialogKind::StartupCommand(floating))
        );
        assert_eq!(
            actions[5],
            &MenuAction::Command(Command::RestartPane {
                pane: floating,
                skip_startup: false
            })
        );
        assert_eq!(
            actions[6],
            &MenuAction::Command(Command::ClosePane { pane: floating })
        );
        // The taller menu flips upward and stays inside the 16-row test screen.
        assert_eq!((menu.rect.x, menu.rect.y), (header.0, 0));
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
        // Enter activates "Tile back".
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::TileBack {
                pane: floating,
                zone: None
            })
        );

        // Right click on the left border of the floating pane also opens the floating menu.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                floating_layout.outer.x,
                floating_layout.outer.y + 2,
            ),
        );
        let menu = app.menu.as_ref().expect("menu open");
        assert_eq!(menu.kind, MenuKind::FloatingPane { pane: floating });

        // The floating top-right border (where the title-bar buttons used to live) is part of
        // the floating pane's border, so right click there opens the floating pane menu too.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let button_cell = (
            floating_layout.outer.right().saturating_sub(1),
            floating_layout.outer.y,
        );
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                button_cell.0,
                button_cell.1,
            ),
        );
        assert_eq!(
            app.menu.as_ref().expect("floating menu").kind,
            MenuKind::FloatingPane { pane: floating }
        );
        app.menu = None;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                floating_layout.content.x + 1,
                floating_layout.content.y + 1,
            ),
        );
        // Right click on an inactive floating pane's content opens that pane's menu (as if
        // its title was clicked) without forwarding anything.
        assert_eq!(
            app.menu.as_ref().expect("floating menu").kind,
            MenuKind::FloatingPane { pane: floating }
        );
        app.menu = None;
        assert!(transport.sent.borrow().is_empty());

        // The tiled pane border still opens the tiled pane menu.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let tiled_outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                tiled_outer.x,
                tiled_outer.y,
            ),
        );
        assert_eq!(
            app.menu.as_ref().expect("menu").kind,
            MenuKind::PaneBorder { pane: 3 }
        );
    }

    #[test]
    fn pane_menu_make_floating_item_sends_command() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Down, KeyModifiers::NONE)));
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::Command(Command::MakeFloating { pane: 3, at: None })
        );
    }

    #[test]
    fn right_click_on_lower_pane_title_in_vertical_split_opens_its_menu() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let top = app.view.layout.panes[0].clone();
        let bottom = app.view.layout.panes[1].clone();
        assert_eq!(app.view.layout.panes.len(), 2);
        let col = bottom.outer.x + 4;
        let row = bottom.outer.y;
        // The lower row of a vertical divider band is the lower pane's title row.
        assert!(matches!(
            layout::hit_test(&app.view.layout, col, row),
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } if pane == bottom.pane && edges.contains(crate::model::Edge::Top)
        ));
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Right), col, row),
        );
        let menu = app.menu.as_ref().expect("menu open");
        assert_eq!(menu.kind, MenuKind::PaneBorder { pane: bottom.pane });
        assert_eq!(menu.title, "Pane");
        // The upper pane's bottom border row still resolves to the upper pane.
        app.menu = None;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                col,
                top.outer.bottom().saturating_sub(1),
            ),
        );
        assert_eq!(
            app.menu.as_ref().expect("menu open").kind,
            MenuKind::PaneBorder { pane: top.pane }
        );
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn menu_settings_item_opens_the_settings_dialog() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.as_ref().expect("menu");
        let settings = menu.entries.len() - 2;
        assert!(matches!(
            menu.entries.get(settings),
            Some(MenuEntry::Item(item)) if item.action == MenuAction::OpenSettings
        ));
        assert!(matches!(
            menu.entries.last(),
            Some(MenuEntry::Item(item)) if item.action == MenuAction::Exit
        ));
        let row = menu.item_rect(settings);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                row.x + 1,
                row.y,
            ),
        );
        assert!(app.menu.is_none());
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn menu_click_on_separator_or_border_keeps_menu_open() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let outer = app.view.layout.panes[0].outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.clone().expect("menu");
        // Entry 2 is the first separator row; clicking it or the top border keeps the menu open.
        let sep = menu.item_rect(2);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                sep.x + 1,
                sep.y,
            ),
        );
        assert!(app.menu.is_some());
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                menu.rect.x,
                menu.rect.y,
            ),
        );
        assert!(app.menu.is_some());
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn clicking_a_toast_dismisses_it() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.push_toast(Toast {
            level: ToastLevel::Error,
            message: "boom".to_string(),
        });
        // Toast box is drawn top-right (minimum 16 wide, 3 rows tall): x 44..60, y 0..3.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                TEST_SIZE.0 - 2,
                1,
            ),
        );
        assert!(app.toasts.is_empty());
        assert!(
            transport.sent.borrow().is_empty(),
            "click on toast is swallowed"
        );
    }
    #[test]
    fn right_click_on_inactive_tiled_content_opens_its_menu_without_focusing() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        assert_eq!(app.view.focused, Some(3));
        let inactive = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane != 3)
            .expect("second pane")
            .clone();
        let col = inactive.content.x + 1;
        let row = inactive.content.y + 1;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Right), col, row),
        );
        let menu = app.menu.as_ref().expect("inactive pane menu");
        assert_eq!(
            menu.kind,
            MenuKind::PaneBorder {
                pane: inactive.pane
            }
        );
        assert_eq!(app.view.focused, Some(3), "right click must not focus");
        assert!(
            transport.sent.borrow().is_empty(),
            "inactive right click must not be forwarded"
        );
        let items: Vec<&crate::client::menu::MenuItem> =
            menu.entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(items[0].label, "Split right");
        assert_eq!(items[0].hint, None);
        assert_eq!(items[2].label, "Make floating");
        assert_eq!(items[2].hint, None);
        assert_eq!(items[3].label, "Zoom pane");
        assert_eq!(items[3].hint, None);
        assert_eq!(items[7].label, "Close pane");
        assert_eq!(items[7].hint, None);
        assert_eq!(items[8].hint.as_deref(), Some("Ctrl+b s"));
    }

    #[test]
    fn right_click_on_divider_junction_opens_no_menu_and_left_click_focuses_workspace() {
        let mut view = session_view("C-b", (80, 24));
        let right = ops::alloc_id(&mut view.state);
        let tab = view.state.active_tab_mut().expect("tab");
        tab.panes.insert(
            right,
            crate::model::Pane {
                id: right,
                cwd: std::path::PathBuf::from("/tmp/ws"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        assert!(ops::split_leaf(
            &mut tab.root,
            3,
            Axis::Horizontal,
            right,
            500
        ));
        let bottom = ops::alloc_id(&mut view.state);
        let tab = view.state.active_tab_mut().expect("tab");
        tab.panes.insert(
            bottom,
            crate::model::Pane {
                id: bottom,
                cwd: std::path::PathBuf::from("/tmp/ws"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        assert!(ops::split_leaf(
            &mut tab.root,
            3,
            Axis::Vertical,
            bottom,
            500
        ));
        view.layout = layout::compute_layout(&view.state, &view.config, 80, 24);
        let mut junction = None;
        'scan: for row in 0..24 {
            for col in 0..80 {
                if matches!(
                    layout::hit_test(&view.layout, col, row),
                    Hit::DividerJunction { .. }
                ) {
                    junction = Some((col, row));
                    break 'scan;
                }
            }
        }
        let (col, row) = junction.expect("divider junction");

        let transport = RecordingTransport::default();
        let mut app = ClientApp::new(view, Vec::new(), Box::new(transport.clone()), (80, 24));
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Right), col, row),
        );
        assert!(app.menu.is_none(), "junction opens no context menu");
        assert!(transport.sent.borrow().is_empty());

        app.focus_area = FocusArea::Pane;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), col, row),
        );
        assert_eq!(app.focus_area, FocusArea::Workspace);
    }

    #[test]
    fn focus_area_and_pointer_drive_hint_context_without_server_state() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        assert_eq!(app.hint_context(), HintContext::Pane);

        // Moving the pointer updates hover state locally and never sends a message.
        let sidebar_item = app.view.layout.sidebar_items[0].rect;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, sidebar_item.x, sidebar_item.y),
        );
        assert_eq!(app.pointer, Some((sidebar_item.x, sidebar_item.y)));
        assert!(
            transport.sent.borrow().is_empty(),
            "hover must not change server state"
        );

        // With no focused pane, the last clicked UI area selects the hint context.
        app.view.focused = None;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                sidebar_item.x,
                sidebar_item.y,
            ),
        );
        assert_eq!(app.focus_area, FocusArea::Sidebar);
        assert_eq!(app.hint_context(), HintContext::Sidebar);

        let tab = app.view.layout.tab_items[0].rect;
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), tab.x, tab.y),
        );
        assert_eq!(app.focus_area, FocusArea::TabBar);
        assert_eq!(app.hint_context(), HintContext::TabBar);

        let hint_bar = app.view.layout.hint_bar;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                hint_bar.x,
                hint_bar.y,
            ),
        );
        assert_eq!(app.focus_area, FocusArea::Workspace);
        assert_eq!(app.hint_context(), HintContext::Workspace);

        // Overlays take precedence over the clicked area and focus state.
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 4, y: 4 });
        assert_eq!(app.hint_context(), HintContext::Menu);
        app.menu = None;
        app.open_settings();
        assert_eq!(app.hint_context(), HintContext::Settings);
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.open_active_select();
        }
        assert_eq!(app.hint_context(), HintContext::SettingsDropdown);
    }

    #[test]
    fn move_events_only_forward_over_the_focused_pane_with_motion_reporting() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let top = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == 3)
            .expect("top pane")
            .clone();
        let bottom = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane != 3)
            .expect("bottom pane")
            .clone();
        set_mouse_reporting(&mut app, top.pane, MouseReporting::Motion);
        set_mouse_reporting(&mut app, bottom.pane, MouseReporting::Motion);
        let top_at = (top.content.x + 1, top.content.y + 1);
        let bottom_at = (bottom.content.x + 1, bottom.content.y + 1);

        // Focused pane (3) forwards motion; the unfocused pane is ignored by the client.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, top_at.0, top_at.1),
        );
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, bottom_at.0, bottom_at.1),
        );
        assert_eq!(transport.sent.borrow().len(), 1);

        // Focus the bottom pane: only its motion is forwarded now.
        app.view.focused = Some(bottom.pane);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, top_at.0, top_at.1),
        );
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, bottom_at.0, bottom_at.1),
        );
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert!(matches!(
            &sent[1],
            ClientMsg::Input(InputEvent::Mouse(m))
                if m.kind == MouseKindDto::Move && m.col == bottom_at.0 && m.row == bottom_at.1
        ));
    }

    #[test]
    fn settings_cursor_style_selects_all_values_and_saves() {
        use crate::config::{BorderStyle, CursorStyle};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).active_field,
            crate::client::settings::FIELD_BORDER_STYLE
        );
        assert_eq!(
            settings_form(&app).fields[crate::client::settings::FIELD_CURSOR_STYLE],
            SettingsValue::Cursor(Config::default().cursor_style)
        );
        // Move up to cursor style, open the list, pick Block (blinking) (index 1), commit.
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).active_field,
            crate::client::settings::FIELD_CURSOR_STYLE
        );
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[crate::client::settings::FIELD_CURSOR_STYLE],
            SettingsValue::Cursor(CursorStyle::BlockBlink)
        );
        // Reopen (highlight starts on Block (blinking)), move to Underline blinking and commit.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(settings_form(&app).highlighted_option, 1);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[crate::client::settings::FIELD_CURSOR_STYLE],
            SettingsValue::Cursor(CursorStyle::UnderlineBlink)
        );
        // Select Beam blinking and square borders, then save.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[crate::client::settings::FIELD_CURSOR_STYLE],
            SettingsValue::Cursor(CursorStyle::BeamBlink)
        );
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[crate::client::settings::FIELD_BORDER_STYLE],
            SettingsValue::BorderStyle(BorderStyle::Square)
        );
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let expected = Config {
            cursor_style: CursorStyle::BeamBlink,
            border_style: BorderStyle::Square,
            ..Config::default()
        };
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::SetConfig(Box::new(expected)))
        );
    }

    #[test]
    fn settings_dropdown_keyboard_cancel_escape_and_tab_close_the_list() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        // Open the language list and close it with Esc: only the dropdown closes.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(settings_form(&app).open_select, Some(0));
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::En)
        );
        // Typing is ignored while the list is open.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        press_char(&mut app, 'x');
        assert!(settings_form(&app).open_select.is_some());
        // Tab closes the list without committing and moves to the next field.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(settings_form(&app).active_field, 1);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::En)
        );
        // Alt+Down opens the list on a select field; Left/Right still edit text fields.
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::ALT);
        assert_eq!(settings_form(&app).open_select, Some(0));
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    }

    #[test]
    fn settings_dropdown_mouse_hover_outside_click_and_color_commit() {
        use crate::client::settings::{FIELD_LANGUAGE, FIELD_TEXT_COLOR};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.size = (100, 30);
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let rows = layout
            .settings
            .as_ref()
            .expect("settings layout")
            .rows
            .clone();
        // Open text_color color list.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_TEXT_COLOR].x,
                rows[FIELD_TEXT_COLOR].y,
            ),
        );
        assert_eq!(settings_form(&app).open_select, Some(FIELD_TEXT_COLOR));
        let popup = {
            let dialog = app.dialog.as_ref().expect("dialog");
            let layout = dialog_layout(dialog, app.lang(), app.size);
            let DialogState::Settings(form) = dialog else {
                panic!("settings");
            };
            select_popup_layout(form, &layout, app.lang(), app.size).expect("popup")
        };
        // Hover the first visible option and check the highlight follows it.
        let target = popup.first_visible;
        let option_row = popup.option_rect(0);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Move, None, option_row.x, option_row.y),
        );
        assert_eq!(settings_form(&app).highlighted_option, target);
        // Clicking outside the popup closes it and consumes the click (does not activate a row).
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_LANGUAGE].x,
                rows[FIELD_LANGUAGE].y,
            ),
        );
        assert!(settings_form(&app).open_select.is_none());
        assert_eq!(settings_form(&app).active_field, FIELD_TEXT_COLOR);
        // Reopen, click the first visible option and check canonical lowercase storage.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                rows[FIELD_TEXT_COLOR].x,
                rows[FIELD_TEXT_COLOR].y,
            ),
        );
        let popup = {
            let dialog = app.dialog.as_ref().expect("dialog");
            let layout = dialog_layout(dialog, app.lang(), app.size);
            let DialogState::Settings(form) = dialog else {
                panic!("settings");
            };
            select_popup_layout(form, &layout, app.lang(), app.size).expect("popup")
        };
        let option_row = popup.option_rect(0);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                option_row.x,
                option_row.y,
            ),
        );
        assert_eq!(
            settings_form(&app).fields[FIELD_TEXT_COLOR],
            SettingsValue::Color(crate::theme::COLOR_PALETTE[target].to_string())
        );
        assert!(settings_form(&app).open_select.is_none());
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn help_button_opens_a_local_help_dialog_with_keyboard_scrolling_and_close() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let help = app.view.layout.help_button.expect("help button");
        assert_eq!(
            help.x + help.w,
            app.view.layout.tab_bar.x + app.view.layout.tab_bar.w
        );

        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                help.x + 1,
                help.y,
            ),
        );
        assert!(matches!(app.dialog, Some(DialogState::Help(_))));
        assert!(transport.sent.borrow().is_empty(), "help is client-side");
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let (visible, max_scroll) = help_scroll_limits(app.lang(), &layout, help_tab(&app));
        assert!(visible > 0 && max_scroll > 0);
        assert_eq!(scroll_of(&app), 0);

        // Mouse wheel scrolls by a few rows and clamps at the end.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::WheelDown, None, help.x, help.y),
        );
        assert_eq!(scroll_of(&app), HELP_WHEEL_SCROLL_ROWS.min(max_scroll));
        send_mouse(&mut app, mouse(MouseKindDto::WheelUp, None, help.x, help.y));
        assert_eq!(scroll_of(&app), 0);
        for _ in 0..100 {
            send_mouse(
                &mut app,
                mouse(MouseKindDto::WheelDown, None, help.x, help.y),
            );
        }
        assert_eq!(scroll_of(&app), max_scroll);
        send_mouse(&mut app, mouse(MouseKindDto::WheelUp, None, help.x, help.y));
        assert_eq!(
            scroll_of(&app),
            max_scroll.saturating_sub(HELP_WHEEL_SCROLL_ROWS)
        );

        // Keyboard scrolling: Down/Up, PageDown/PageUp, Home and End.
        press_key(&mut app, KeyCode::Home, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), 0);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), 1);
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), 0);
        press_key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), visible.min(max_scroll));
        press_key(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), 0);
        press_key(&mut app, KeyCode::End, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), max_scroll);

        // Clicking the Close button closes the dialog without sending anything.
        let close = layout.close.expect("close button");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                close.x,
                close.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Esc also closes the help dialog.
        app.open_help();
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());

        // Right-clicking the help button opens neither a menu nor a dialog.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                help.x + 1,
                help.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());
    }

    fn scroll_of(app: &ClientApp) -> usize {
        match app.dialog.as_ref() {
            Some(DialogState::Help(help)) => help.scroll,
            other => panic!("expected help dialog, got {other:?}"),
        }
    }

    fn help_tab(app: &ClientApp) -> usize {
        match app.dialog.as_ref() {
            Some(DialogState::Help(help)) => help.tab,
            other => panic!("expected help dialog, got {other:?}"),
        }
    }

    #[test]
    fn help_tabs_switch_with_mouse_and_keyboard_and_reset_scroll() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.size = (80, 24);
        app.open_help();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        assert!(layout.help_tabs.len() >= 7);
        assert!(layout.help_tabs.iter().all(|rect| rect.width > 0));

        // Clicking a tab switches to it.
        let tab_rect = layout.help_tabs[3];
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                tab_rect.x + 1,
                tab_rect.y,
            ),
        );
        assert_eq!(help_tab(&app), 3);
        assert_eq!(scroll_of(&app), 0);

        // Scrolling is per-tab and resets when switching tabs.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(scroll_of(&app), 2);
        press_key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(help_tab(&app), 4);
        assert_eq!(scroll_of(&app), 0);
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(help_tab(&app), 5);
        press_key(&mut app, KeyCode::BackTab, KeyModifiers::NONE);
        assert_eq!(help_tab(&app), 4);
        press_key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(help_tab(&app), 3);
        // Right/Left wrap around all tabs.
        for _ in 0..4 {
            press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        }
        assert_eq!(help_tab(&app), 0);
        press_key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(help_tab(&app), crate::client::hints::HELP_TAB_COUNT - 1);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn help_scrollbar_is_clickable_and_draggable_with_the_mouse() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_help();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let track = help_scrollbar_track(app.lang(), &layout, 0).expect("help scrollbar track");
        let (_, max_scroll) = help_scroll_limits(app.lang(), &layout, 0);
        assert!(max_scroll > 0);
        assert_eq!(scroll_of(&app), 0);

        // Clicking the bare track near the bottom jumps to the end and starts a drag.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height - 1,
            ),
        );
        assert_eq!(scroll_of(&app), max_scroll);
        assert!(app.scroll_drag.is_some());

        // Dragging to the top moves the list back to the beginning.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                track.x,
                track.y,
            ),
        );
        assert_eq!(scroll_of(&app), 0);

        // Dragging into the middle scrolls partway.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height / 2,
            ),
        );
        let middle = scroll_of(&app);
        assert!(middle > 0 && middle < max_scroll, "middle scroll {middle}");

        // Releasing ends the drag; later drag events no longer scroll.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Up,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height / 2,
            ),
        );
        assert!(app.scroll_drag.is_none());
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height - 1,
            ),
        );
        assert_eq!(scroll_of(&app), middle);
        assert!(
            transport.sent.borrow().is_empty(),
            "scrollbar interaction is client-local"
        );
    }

    #[test]
    fn dropdown_scrollbar_and_wheel_are_mouse_usable() {
        use crate::client::settings::FIELD_TEXT_COLOR;

        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.size = (80, 24);
        app.open_settings();
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = FIELD_TEXT_COLOR;
            assert!(form.open_active_select());
            form.highlighted_option = 15;
        }
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let popup = {
            let Some(DialogState::Settings(form)) = app.dialog.as_ref() else {
                panic!("settings dialog");
            };
            select_popup_layout(form, &layout, app.lang(), app.size).expect("popup")
        };
        let total = popup.option_count;
        let visible = popup.visible;
        assert_eq!(total, 16);
        assert!(total > visible && visible > 0);
        let track = popup.scrollbar_track().expect("popup scrollbar track");

        // Clicking the top of the track scrolls to the first page.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                track.x,
                track.y,
            ),
        );
        assert_eq!(settings_form(&app).highlighted_option, visible - 1);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let DialogState::Settings(form) = app.dialog.as_ref().expect("dialog") else {
            panic!("settings dialog");
        };
        let popup = select_popup_layout(form, &layout, app.lang(), app.size).expect("popup");
        assert_eq!(popup.first_visible, 0);

        // Dragging to the bottom reaches the final option.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height - 1,
            ),
        );
        assert_eq!(settings_form(&app).highlighted_option, total - 1);
        let DialogState::Settings(form) = app.dialog.as_ref().expect("dialog") else {
            panic!("settings dialog");
        };
        let popup = select_popup_layout(form, &layout, app.lang(), app.size).expect("popup");
        assert_eq!(popup.first_visible, total - visible);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Up,
                Some(MouseButtonDto::Left),
                track.x,
                track.y + track.height - 1,
            ),
        );
        assert!(app.scroll_drag.is_none());

        // The mouse wheel scrolls the open list as well.
        let option_row = popup.option_rect(0);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::WheelUp, None, option_row.x + 1, option_row.y),
        );
        assert_eq!(
            settings_form(&app).highlighted_option,
            total - 1 - POPUP_WHEEL_ROWS
        );
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::WheelDown,
                None,
                option_row.x + 1,
                option_row.y,
            ),
        );
        assert_eq!(settings_form(&app).highlighted_option, total - 1);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn paged_hint_line_click_and_wheel_navigate_and_reset_per_context() {
        use crate::client::settings::FIELD_LANGUAGE;

        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let bar = app.view.layout.hint_bar;
        let width = bar.w;
        let prefix = crate::input::prefix_display(&app.view.config.prefix);
        let hints = app.context_hints(HintContext::Pane);
        let pages = hint_pages(&hints, usize::from(width));
        assert!(pages.len() > 1, "pane hints must overflow the test screen");
        let span = crate::client::hints::hint_page_span(&hints, &pages[0]);
        let ellipsis_col = bar.x + u16::try_from(span).expect("span") - 1;
        assert_eq!(app.hint_page_for(HintContext::Pane, width), 0);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                ellipsis_col,
                bar.y,
            ),
        );
        assert_eq!(app.hint_page_for(HintContext::Pane, width), 1);
        // A different context uses its own fresh first page.
        app.view.focused = None;
        app.focus_area = FocusArea::Sidebar;
        assert_eq!(app.hint_page_for(HintContext::Sidebar, width), 0);

        // Settings dialog hints fit on one page; opening a dropdown switches hint context.
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let dialog_width = layout.hint.width;
        let hints = hints_for(HintContext::Settings, app.lang(), &prefix);
        let pages = hint_pages(&hints, usize::from(dialog_width));
        assert_eq!(pages.len(), 1);
        assert_eq!(app.hint_page_for(HintContext::Settings, dialog_width), 0);

        // Opening a dropdown switches to the dropdown hint context starting at page 0.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = FIELD_LANGUAGE;
            assert!(form.open_active_select());
        }
        let dropdown_hints = hints_for(HintContext::SettingsDropdown, app.lang(), &prefix);
        assert_eq!(
            hint_pages(&dropdown_hints, usize::from(dialog_width)).len(),
            1
        );
        assert_eq!(
            app.hint_page_for(HintContext::SettingsDropdown, dialog_width),
            0
        );
    }

    #[test]
    fn settings_description_follows_active_field_and_hover_keeps_highlight_only() {
        use crate::client::settings::{FIELD_DEFAULT_SHELL, FIELD_LANGUAGE, FIELD_ON_CLOSE};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.size = (80, 24);
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let language_description = layout.description.expect("language description");
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);
        let rows = layout.settings.expect("settings").rows;

        // Hovering a row only highlights it; the active field's description stays visible.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Move,
                None,
                rows[FIELD_ON_CLOSE].x + 1,
                rows[FIELD_ON_CLOSE].y,
            ),
        );
        assert_eq!(settings_form(&app).hovered_field, Some(FIELD_ON_CLOSE));
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);
        let hovered_layout =
            dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        assert_eq!(
            hovered_layout.description,
            Some(language_description),
            "hover does not change the description block"
        );

        // Moving away clears the hover highlight and leaves the description unchanged.
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 0, 0));
        assert_eq!(settings_form(&app).hovered_field, None);

        // Keyboard navigation changes the active field and its description.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_DEFAULT_SHELL);
        let shell_description =
            dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size)
                .description
                .expect("shell description");
        assert!(shell_description.height >= 1);

        // `?` is ordinary text in a text field (it no longer toggles a tooltip).
        press_key(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert_eq!(
            settings_form(&app)
                .text(FIELD_DEFAULT_SHELL)
                .expect("shell input")
                .value,
            "?"
        );

        // A long description still fits on 80x24 above the settings footer.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            form.active_field = FIELD_ON_CLOSE;
        }
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        assert!(layout.description.is_some());
        assert!(layout.rect.bottom() <= app.size.1);
        assert!(layout.hint.y < app.size.1);
    }

    #[test]
    fn default_pane_closes_directly_and_configured_panes_confirm() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_prefix(&mut app);
        press_char(&mut app, 'x');
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );

        // The last remaining pane of a single-pane tab is rejected by the server, so it goes
        // directly to the server guard even when configured.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        press_prefix(&mut app);
        press_char(&mut app, 'x');
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );

        let configure: [fn(&mut crate::model::Pane); 4] = [
            |pane| pane.startup_command = Some("cargo test".to_string()),
            |pane| pane.startup_command_delay_ms = 250,
            |pane| pane.title = Some("editor".to_string()),
            |pane| pane.argv = vec!["zsh".to_string()],
        ];
        for configure_pane in configure {
            let transport = RecordingTransport::default();
            let mut app = app_with_vertical_split(&transport);
            for workspace in &mut app.view.state.workspaces {
                for tab in &mut workspace.tabs {
                    if let Some(pane) = tab.panes.get_mut(&3) {
                        configure_pane(pane);
                    }
                }
            }
            press_prefix(&mut app);
            press_char(&mut app, 'x');
            assert!(transport.sent.borrow().is_empty());
            assert_eq!(
                confirm_state(&app),
                (ConfirmAction::ClosePane(3), ConfirmChoice::No)
            );
        }
    }

    #[test]
    fn confirm_dialog_keyboard_mouse_and_escape_route_yes_no() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        let open = |app: &mut ClientApp| {
            press_prefix(app);
            press_char(app, 'x');
            assert_eq!(
                confirm_state(app),
                (ConfirmAction::ClosePane(3), ConfirmChoice::No)
            );
        };

        // Esc cancels even after selecting Yes.
        open(&mut app);
        press_key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::ClosePane(3), ConfirmChoice::Yes)
        );
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Enter activates the default No (cancels without sending).
        open(&mut app);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Every switch key toggles the selection; Yes + Enter sends the close command.
        open(&mut app);
        for key in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Up,
            KeyCode::Down,
        ] {
            let before = confirm_state(&app).1;
            press_key(&mut app, key, KeyModifiers::NONE);
            let after = confirm_state(&app).1;
            assert_ne!(before, after, "{key:?} must switch selection");
            press_key(&mut app, key, KeyModifiers::NONE);
            assert_eq!(confirm_state(&app).1, before, "{key:?} toggles back");
        }
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );

        // Mouse: a backdrop click cancels like No, No cancels, Yes accepts.
        let sent_before = transport.sent.borrow().len();
        open(&mut app);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
        );
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);
        open(&mut app);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                layout.cancel.x,
                layout.cancel.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), sent_before);

        open(&mut app);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                layout.save.x,
                layout.save.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );
    }

    #[test]
    fn menu_and_prefix_close_pane_prompt_for_configured_panes() {
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        let outer = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == 3)
            .expect("pane 3 layout")
            .outer;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                outer.x,
                outer.y,
            ),
        );
        let menu = app.menu.as_ref().expect("menu").clone();
        let close_index =
            menu_index_of(&menu, &MenuAction::Command(Command::ClosePane { pane: 3 }));
        click_menu_item(&mut app, close_index);
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::ClosePane(3), ConfirmChoice::No)
        );
        press_key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::ClosePane { pane: 3 }))
        );

        // A prefix close while a menu is open closes the menu and opens confirmation.
        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        app.open_menu(MenuKind::PaneBorder { pane: 3 }, Pos { x: 2, y: 2 });
        press_prefix(&mut app);
        press_char(&mut app, 'x');
        assert!(app.menu.is_none());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::ClosePane(3), ConfirmChoice::No)
        );
        assert!(transport.sent.borrow().is_empty());

        // The floating pane menu Close item also routes through the confirmation path.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating_layout = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let floating_id = floating_layout.pane;
        set_startup_command(&mut app, floating_id, Some("cargo test"));
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                floating_layout.outer.x + 2,
                floating_layout.outer.y,
            ),
        );
        let menu = app.menu.as_ref().expect("floating menu").clone();
        assert_eq!(menu.kind, MenuKind::FloatingPane { pane: floating_id });
        let close_index = menu_index_of(
            &menu,
            &MenuAction::Command(Command::ClosePane { pane: floating_id }),
        );
        click_menu_item(&mut app, close_index);
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::ClosePane(floating_id), ConfirmChoice::No)
        );
    }

    #[test]
    fn floating_button_clicks_are_forwarded_without_local_close() {
        // Inactive floating pane: the click is forwarded to preserve focus/raise behavior.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let floating_id = floating.pane;
        let close = (floating.outer.right().saturating_sub(1), floating.outer.y);
        assert_ne!(app.view.focused, Some(floating_id));
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                close.0,
                close.1,
            ),
        );
        assert!(app.dialog.is_none());
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            ClientMsg::Input(InputEvent::Mouse(m))
                if m.kind == MouseKindDto::Down
                    && m.button == Some(MouseButtonDto::Left)
                    && m.col == close.0
                    && m.row == close.1
        ));
        drop(sent);

        // Focused configured floating pane: border clicks are forwarded without a local close
        // or confirmation dialog.
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let floating_layout = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let floating_id = floating_layout.pane;
        set_startup_command(&mut app, floating_id, Some("cargo test"));
        app.view.focused = Some(floating_id);
        let close = (
            floating_layout.outer.right().saturating_sub(1),
            floating_layout.outer.y,
        );
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                close.0,
                close.1,
            ),
        );
        assert!(app.dialog.is_none());
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            ClientMsg::Input(InputEvent::Mouse(m))
                if m.kind == MouseKindDto::Down
                    && m.button == Some(MouseButtonDto::Left)
                    && m.col == close.0
                    && m.row == close.1
        ));
    }

    #[test]
    fn tab_close_confirmation_rules_and_mouse_interception() {
        // Last tab of a workspace sends directly even when it is configured.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        let last_tab = app.view.state.active_workspace().expect("workspace").tabs[0].id;
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == last_tab)
            .expect("tab item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.close.x,
                item.close.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::CloseTab { tab: last_tab }))
        );

        // Two default tabs: closing an unconfigured single-pane tab sends directly.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let first_tab = app.view.state.active_workspace().expect("ws").tabs[0].id;
        let _second_tab = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == first_tab)
            .expect("first tab item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.close.x,
                item.close.y,
            ),
        );
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::CloseTab { tab: first_tab }))
        );

        // Configured single pane, custom tab title, and a multi-pane tab all confirm.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let target = app.view.state.active_workspace().expect("ws").tabs[0].id;
        set_startup_command(&mut app, 3, Some("cargo test"));
        let _second = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == target)
            .expect("item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.close.x,
                item.close.y,
            ),
        );
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::CloseTab(target), ConfirmChoice::No)
        );

        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let target = app.view.state.active_workspace().expect("ws").tabs[0].id;
        {
            let ws = app.view.state.active_workspace_mut().expect("ws");
            ws.tabs[0].title = Some("logs".to_string());
        }
        let _second = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == target)
            .expect("item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.close.x,
                item.close.y,
            ),
        );
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::CloseTab(target), ConfirmChoice::No)
        );

        let transport = RecordingTransport::default();
        let mut app = app_with_vertical_split(&transport);
        let target = app.view.state.active_workspace().expect("ws").tabs[0].id;
        let _second = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == target)
            .expect("item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                item.close.x,
                item.close.y,
            ),
        );
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::CloseTab(target), ConfirmChoice::No)
        );

        // Middle click on a tab closes through the same routing without forwarding.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let first_tab = app.view.state.active_workspace().expect("ws").tabs[0].id;
        let _second = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == first_tab)
            .expect("item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Middle),
                item.rect.x,
                item.rect.y + 1,
            ),
        );
        assert!(app.dialog.is_none());
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0],
            ClientMsg::Command(Command::CloseTab { tab: first_tab })
        );
        drop(sent);

        // A configured tab still confirms on middle click.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        set_startup_command(&mut app, 3, Some("cargo test"));
        let first_tab = app.view.state.active_workspace().expect("ws").tabs[0].id;
        let _second = add_default_tab(&mut app, None);
        let item = app
            .view
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == first_tab)
            .expect("item")
            .clone();
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Middle),
                item.rect.x,
                item.rect.y + 1,
            ),
        );
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::CloseTab(first_tab), ConfirmChoice::No)
        );
    }

    #[test]
    fn workspace_removal_always_confirms_and_missing_ids_send_directly() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let ws_id = app.view.state.active_workspace().expect("ws").id;
        let sidebar_item = app.view.layout.sidebar_items[0].rect;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                sidebar_item.x,
                sidebar_item.y,
            ),
        );
        let menu = app.menu.as_ref().expect("menu").clone();
        let remove_index = menu_index_of(
            &menu,
            &MenuAction::Command(Command::RemoveWorkspace { workspace: ws_id }),
        );
        click_menu_item(&mut app, remove_index);
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (ConfirmAction::RemoveWorkspace(ws_id), ConfirmChoice::No)
        );

        // Default No + Enter cancels.
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Reopen, select Yes and confirm.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                sidebar_item.x,
                sidebar_item.y,
            ),
        );
        let menu = app.menu.as_ref().expect("menu").clone();
        let remove_index = menu_index_of(
            &menu,
            &MenuAction::Command(Command::RemoveWorkspace { workspace: ws_id }),
        );
        click_menu_item(&mut app, remove_index);
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::RemoveWorkspace {
                workspace: ws_id
            }))
        );

        // Missing targets take the existing server error path directly.
        let sent_before = transport.sent.borrow().len();
        app.request_command(Command::RemoveWorkspace { workspace: 999 });
        app.request_command(Command::CloseTab { tab: 999 });
        app.request_command(Command::ClosePane { pane: 999 });
        assert!(app.dialog.is_none());
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), sent_before + 3);
        assert_eq!(
            sent[sent_before],
            ClientMsg::Command(Command::RemoveWorkspace { workspace: 999 })
        );
        assert_eq!(
            sent[sent_before + 1],
            ClientMsg::Command(Command::CloseTab { tab: 999 })
        );
        assert_eq!(
            sent[sent_before + 2],
            ClientMsg::Command(Command::ClosePane { pane: 999 })
        );
    }

    #[test]
    fn workspace_stop_sessions_menu_confirms_and_routes_commands() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let ws_id = app.view.state.active_workspace().expect("ws").id;
        let sidebar_item = app.view.layout.sidebar_items[0].rect;
        let open_workspace_menu = |app: &mut ClientApp| {
            send_mouse(
                app,
                mouse(
                    MouseKindDto::Down,
                    Some(MouseButtonDto::Right),
                    sidebar_item.x,
                    sidebar_item.y,
                ),
            );
        };
        let stop_action = MenuAction::Command(Command::StopWorkspaceSessions { workspace: ws_id });

        // Disabled while the workspace has no running sessions: clicking keeps the menu open.
        open_workspace_menu(&mut app);
        let menu = app.menu.as_ref().expect("menu").clone();
        let stop_index = menu_index_of(&menu, &stop_action);
        let stop_item = menu.entries[stop_index].as_item().expect("stop item");
        assert_eq!(
            stop_item.label,
            i18n::t(Lang::En, "menu.sidebar.stop_sessions")
        );
        assert_eq!(stop_item.hint, None);
        assert!(!stop_item.enabled);
        click_menu_item(&mut app, stop_index);
        assert!(app.menu.is_some(), "disabled stop item keeps menu open");
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.menu.is_none());

        // Running workspace: item is enabled and opens the confirmation defaulting to No.
        app.view.running_workspaces = vec![ws_id];
        open_workspace_menu(&mut app);
        let menu = app.menu.as_ref().expect("menu").clone();
        let stop_index = menu_index_of(&menu, &stop_action);
        assert!(
            menu.entries[stop_index]
                .as_item()
                .expect("stop item")
                .enabled
        );
        click_menu_item(&mut app, stop_index);
        assert!(app.menu.is_none());
        assert!(transport.sent.borrow().is_empty());
        assert_eq!(
            confirm_state(&app),
            (
                ConfirmAction::StopWorkspaceSessions(ws_id),
                ConfirmChoice::No
            )
        );

        // Default No + Enter cancels without sending.
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Reopen, switch to Yes and confirm: sends the stop command.
        open_workspace_menu(&mut app);
        let menu = app.menu.as_ref().expect("menu").clone();
        let stop_index = menu_index_of(&menu, &stop_action);
        click_menu_item(&mut app, stop_index);
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            confirm_state(&app),
            (
                ConfirmAction::StopWorkspaceSessions(ws_id),
                ConfirmChoice::Yes
            )
        );
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::StopWorkspaceSessions {
                workspace: ws_id
            }))
        );

        // Missing workspace ids take the existing server error path directly.
        let sent_before = transport.sent.borrow().len();
        app.request_command(Command::StopWorkspaceSessions { workspace: 999 });
        assert!(app.dialog.is_none());
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), sent_before + 1);
        assert_eq!(
            sent[sent_before],
            ClientMsg::Command(Command::StopWorkspaceSessions { workspace: 999 })
        );
    }

    #[test]
    fn apply_view_closes_confirm_dialog_when_target_disappears() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.open_confirm(ConfirmAction::ClosePane(3));
        let mut view = session_view("C-b", TEST_SIZE);
        if let Some(tab) = view
            .state
            .workspaces
            .first_mut()
            .and_then(|workspace| workspace.tabs.first_mut())
        {
            tab.panes.remove(&3);
        }
        app.handle_server(ServerMsg::View(Box::new(view)));
        assert!(app.dialog.is_none());

        app.open_confirm(ConfirmAction::CloseTab(999));
        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
        assert!(app.dialog.is_none());

        app.open_confirm(ConfirmAction::RemoveWorkspace(999));
        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
        assert!(app.dialog.is_none());

        app.open_confirm(ConfirmAction::StopWorkspaceSessions(999));
        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
        assert!(app.dialog.is_none());

        let ws = app.view.state.active_workspace().expect("ws");
        let tab_id = ws.tabs[0].id;
        let ws_id = ws.id;
        for action in [
            ConfirmAction::ClosePane(3),
            ConfirmAction::CloseTab(tab_id),
            ConfirmAction::RemoveWorkspace(ws_id),
            ConfirmAction::StopWorkspaceSessions(ws_id),
        ] {
            app.open_confirm(action);
            app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
            assert_eq!(
                confirm_state(&app),
                (action, ConfirmChoice::No),
                "existing target must keep the dialog open"
            );
        }

        // An open stop confirmation closes (cancels) when its workspace disappears.
        let mut removed = session_view("C-b", TEST_SIZE);
        removed.state.workspaces.clear();
        app.open_confirm(ConfirmAction::StopWorkspaceSessions(ws_id));
        app.handle_server(ServerMsg::View(Box::new(removed)));
        assert!(app.dialog.is_none());
    }
}
