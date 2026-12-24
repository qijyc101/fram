//! Client-side application state: viewports, prefix handling, menus, dialogs, toasts and
//! input routing.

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
    Axis, PaneId, Pos, STARTUP_COMMAND_DELAY_MAX_MS, StartupCommandError, TabId, WorkspaceId,
    normalize_startup_command,
};
use crate::protocol::{
    CellWire, ClientMsg, Command, CursorShapeView, CursorView, DEFAULT_COLOR, DeltaBody, ErrorCode,
    InputEvent, KeyChord, LineView, Mods, MouseButtonDto, MouseInput, MouseKindDto, MouseReporting,
    PaneDelta, PaneModes, ServerMsg, SessionView, Toast, ToastLevel,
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
use super::paste::{clipboard_has_image_without_text, paste_text_for_key};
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
/// Duration of each brightness step of the sidebar active-workspace indicator pulse.
pub const WORKSPACE_PULSE_STEP: Duration = Duration::from_millis(200);
/// Number of brightness steps in one full sidebar indicator pulse cycle.
pub const WORKSPACE_PULSE_CYCLE_STEPS: usize = 16;
/// Brightness levels (indices into the theme pulse ramp) for each step of the pulse cycle.
pub const WORKSPACE_PULSE_LEVELS: [u8; WORKSPACE_PULSE_CYCLE_STEPS] =
    [8, 7, 6, 5, 4, 3, 2, 1, 0, 1, 2, 3, 4, 5, 6, 7];
/// Number of help rows scrolled by one mouse wheel notch.
pub const HELP_WHEEL_SCROLL_ROWS: usize = 3;
/// Number of dropdown options moved by one mouse wheel notch.
pub const POPUP_WHEEL_ROWS: usize = 3;

/// Seam for sending frames to the server (implemented by [`Conn`], faked in tests).
pub trait ClientTransport {
    fn send_message(&self, message: &ClientMsg) -> Result<(), String>;
}

impl ClientTransport for Conn {
    fn send_message(&self, message: &ClientMsg) -> Result<(), String> {
        self.send(message)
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
    let step_millis = WORKSPACE_PULSE_STEP.as_millis();
    if step_millis == 0 {
        return WORKSPACE_PULSE_LEVELS[0];
    }
    let cycle_steps = u128::try_from(WORKSPACE_PULSE_CYCLE_STEPS).unwrap_or(1);
    let step = (elapsed.as_millis() / step_millis) % cycle_steps;
    let index = usize::try_from(step).unwrap_or(0);
    WORKSPACE_PULSE_LEVELS
        .get(index)
        .copied()
        .unwrap_or(WORKSPACE_PULSE_LEVELS[0])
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
    /// Current brightness level of the sidebar active-workspace indicator pulse.
    pub workspace_pulse_level: u8,
    /// When the sidebar active-workspace indicator pulse cycle started.
    workspace_pulse_started: Instant,
    /// Character keys whose press was seen but whose release has not arrived yet. Used on
    /// Windows to detect a `Ctrl+V` press consumed by the outer terminal paste action: only
    /// the matching key release reaches the client, with no preceding press.
    #[cfg(windows)]
    pressed_chars: BTreeSet<char>,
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
            #[cfg(windows)]
            pressed_chars: BTreeSet::new(),
            last_config_warning: None,
            transport,
        };
        app.surface_config_warning();
        app
    }

    /// Advances the sidebar indicator pulse and cursor blink timers.
    ///
    /// The pulse phase always advances so it stays continuous across workspace switches, but the
    /// app is marked dirty only on a brightness step while the active running workspace's dot is
    /// visible. The cursor blink marks the app dirty only when the phase toggles and a blinking
    /// cursor or cursor preview is actually present: a blinking cursor-style setting preview in an
    /// open settings dialog, an active text input with a blinking configured cursor style, or
    /// (with no dialog) the focused pane's visible app cursor. Static styles and static previews
    /// never cause tick redraws.
    pub fn tick(&mut self, now: Instant) {
        if let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            && form.tick_tooltip(now)
        {
            self.dirty = true;
        }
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

    /// Deadline at which a pending hover tooltip should become visible, if any.
    pub fn tooltip_deadline(&self) -> Option<Instant> {
        match self.dialog.as_ref() {
            Some(DialogState::Settings(form)) => form.tooltip_deadline(),
            _ => None,
        }
    }

    fn has_visible_pulsing_indicator(&self) -> bool {
        let Some(active) = self.view.state.active_workspace() else {
            return false;
        };
        if !self.view.running_workspaces.contains(&active.id)
            || self.view.state.sidebar_collapsed
            || self.view.layout.sidebar.is_empty()
            || self.view.layout.sidebar_items.is_empty()
        {
            return false;
        }
        self.view
            .layout
            .sidebar_items
            .iter()
            .any(|item| item.workspace == active.id && !item.rect.is_empty())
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

    fn send(&mut self, message: ClientMsg) {
        if let Err(error) = self.transport.send_message(&message) {
            tracing::warn!(error = %error, "failed to send a message to the server");
            if self.should_quit.is_none() {
                self.should_quit = Some(ExitReason::ConnLost(error));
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

    // -----------------------------------------------------------------------------------------
    // Terminal events
    // -----------------------------------------------------------------------------------------

    /// Applies a terminal event (key, resize, focus, mouse).
    pub fn handle_term(&mut self, event: Event) {
        match event {
            Event::Key(key) => {
                if matches!(key.code, KeyCode::Modifier(_)) {
                    self.handle_modifier_key(&key);
                    return;
                }
                if key.kind == KeyEventKind::Release {
                    #[cfg(windows)]
                    self.handle_key_release(key);
                    return;
                }
                #[cfg(windows)]
                if let KeyCode::Char(c) = key.code {
                    self.pressed_chars.insert(lowercase_key(c));
                }
                if self.set_control_held(key.modifiers.contains(KeyModifiers::CONTROL)) {
                    self.sync_drag_modifiers();
                }
                self.reset_blink();
                let key = self.translate_shortcut_key(key);
                if self.dialog.is_some() {
                    self.handle_dialog_key(&key);
                } else if self.menu.is_some() {
                    self.handle_menu_key(&key);
                } else {
                    self.handle_key(key);
                }
            }
            Event::Mouse(mouse) => {
                let input = mouse_event_to_input(&mouse);
                let input_kind = input.kind;
                if input.button == Some(MouseButtonDto::Left) {
                    match input_kind {
                        MouseKindDto::Down => self.left_button_down = true,
                        MouseKindDto::Up => self.left_button_down = false,
                        _ => {}
                    }
                }
                let control_changed = self.control_held != input.mods.ctrl;
                if input_kind == MouseKindDto::Move {
                    self.set_control_held(input.mods.ctrl);
                } else {
                    self.control_held = input.mods.ctrl;
                }
                let position = Some((input.col, input.row));
                if input.kind == MouseKindDto::Down {
                    self.reset_blink();
                }
                if self.pointer != position || input.kind == MouseKindDto::Move {
                    self.dirty = true;
                }
                self.pointer = position;
                if control_changed && input_kind == MouseKindDto::Move {
                    self.sync_drag_modifiers();
                }
                if self.dialog.is_some() {
                    self.handle_dialog_mouse(input);
                } else if self.menu.is_some() {
                    self.handle_menu_mouse(input);
                } else if self.handle_bottom_hint_mouse(&input) {
                    // The paged bottom hint line handled the click/wheel itself.
                    self.prefix.cancel();
                } else {
                    self.handle_mouse(input);
                }
                if control_changed && input_kind != MouseKindDto::Move && self.menu.is_some() {
                    self.refresh_open_menu();
                }
            }
            Event::Paste(text) => self.handle_paste(text),
            Event::Resize(cols, rows) => {
                let cols = cols.max(MIN_COLS);
                let rows = rows.max(MIN_ROWS);
                self.size = (cols, rows);
                // The layout is about to change; an open menu no longer matches it.
                self.menu = None;
                self.send(ClientMsg::Resize { cols, rows });
                self.dirty = true;
            }
            Event::FocusGained => {
                self.window_focused = true;
                self.reset_blink();
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: true }));
                }
            }
            Event::FocusLost => {
                self.window_focused = false;
                #[cfg(windows)]
                self.pressed_chars.clear();
                let control_changed = self.set_control_held(false);
                if control_changed {
                    // Clear a docking preview while the drag flag is still set, then drop the
                    // physical button state because release events may never arrive unfocused.
                    self.sync_drag_modifiers();
                }
                self.left_button_down = false;
                self.reset_blink();
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: false }));
                }
            }
        }
    }

    /// Tracks lone Control presses/releases delivered by the terminal keyboard protocol.
    fn handle_modifier_key(&mut self, key: &KeyEvent) {
        if matches!(
            key.code,
            KeyCode::Modifier(ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl)
        ) && self.set_control_held(key.kind != KeyEventKind::Release)
        {
            self.sync_drag_modifiers();
        }
    }

    /// Applies a polled platform Control state while the outer terminal is focused.
    pub fn sync_polled_control(&mut self, held: bool) {
        if self.window_focused && self.set_control_held(held) {
            self.sync_drag_modifiers();
        }
    }

    /// Updates the held-Control state and refreshes open-menu modifier labels if it changed.
    fn set_control_held(&mut self, held: bool) -> bool {
        if self.control_held == held {
            return false;
        }
        self.control_held = held;
        if self.menu.is_some() {
            self.refresh_open_menu();
        }
        true
    }

    /// Whether a pane title is being dragged with the physical left button currently held down.
    fn dragging_pane_title(&self) -> bool {
        self.left_button_down
            && matches!(
                &self.view.layout.active_drag,
                Some(layout::ActiveDrag::PaneTitle { .. })
            )
    }

    /// Sends a synthetic drag at the last pointer cell so the server can update or clear the
    /// docking preview immediately when Control changes during a pane title drag.
    fn sync_drag_modifiers(&mut self) {
        if !self.dragging_pane_title() {
            return;
        }
        let Some((col, row)) = self.pointer else {
            return;
        };
        let input = MouseInput {
            kind: MouseKindDto::Drag,
            button: Some(MouseButtonDto::Left),
            col,
            row,
            mods: Mods {
                ctrl: self.control_held,
                ..Mods::default()
            },
        };
        self.send(ClientMsg::Input(InputEvent::Mouse(input)));
    }

    /// Whether the client loop should poll the platform Control key at a reduced interval for
    /// live modifier feedback (open context menus and pane title drag docking previews).
    pub fn wants_fast_control_poll(&self) -> bool {
        self.menu.is_some() || self.dragging_pane_title()
    }

    /// Translates a key chord typed in a non-Latin layout when `translate_hotkeys` is enabled.
    fn translate_shortcut_key(&self, mut key: KeyEvent) -> KeyEvent {
        if !self.view.config.translate_hotkeys {
            return key;
        }
        let command_modifier = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if command_modifier && let KeyCode::Char(c) = key.code {
            key.code = KeyCode::Char(crate::input::cyrillic_to_latin_key(c));
        }
        key
    }

    /// Handles a key release event.
    ///
    /// On Windows the outer terminal (for example Windows Terminal) consumes the press of a
    /// bound `Ctrl+V` and only the release reaches the client when the clipboard carries an
    /// image without text. That unmatched release triggers an image paste request for panes
    /// that enabled bracketed paste. The released character depends on the active keyboard
    /// layout (for example `v` on US or `м` on Russian), so matching is by press/release pairing
    /// rather than by a fixed letter.
    #[cfg(windows)]
    fn handle_key_release(&mut self, key: KeyEvent) {
        let KeyCode::Char(c) = key.code else {
            return;
        };
        let c = lowercase_key(c);
        if self.pressed_chars.remove(&c) {
            return;
        }
        // The outer terminal consumed the press; the released character varies with the active
        // keyboard layout (v on US, м on Russian) and may carry Control or not depending on
        // which key the user released first, so any unmatched character release is a candidate.
        self.request_image_paste();
    }

    #[cfg(windows)]
    fn request_image_paste(&mut self) {
        if self.dialog.is_some() || self.menu.is_some() {
            return;
        }
        let Some(pane) = self.view.focused else {
            return;
        };
        let bracketed = self
            .viewports
            .get(&pane)
            .is_some_and(|viewport| viewport.modes.bracketed_paste);
        if !bracketed || !clipboard_has_image_without_text() {
            return;
        }
        self.reset_blink();
        tracing::debug!(
            pane,
            "forwarding image-only clipboard paste as empty bracketed paste"
        );
        self.send(ClientMsg::Input(InputEvent::Paste {
            text: String::new(),
        }));
    }

    /// Forwards pasted clipboard text to the focused pane.
    fn handle_paste(&mut self, text: String) {
        if self.dialog.is_some() || self.menu.is_some() {
            return;
        }
        if self.view.focused.is_none() {
            return;
        }
        self.reset_blink();
        self.send(ClientMsg::Input(InputEvent::Paste { text }));
    }

    fn handle_key(&mut self, key: KeyEvent) {
        let chord = key_event_to_chord(&key);

        match self.prefix.on_key(&chord) {
            PrefixOutcome::PrefixPressed => {
                self.dirty = true;
            }
            PrefixOutcome::ForwardToTerminal => {
                let Some(pane) = self.view.focused else {
                    return;
                };
                #[cfg(not(windows))]
                let _ = pane;
                // Legacy Windows consoles (conhost raw mode) deliver `Ctrl+V` as a key chord.
                // For bracketed-paste panes forward the system clipboard text as a paste;
                // otherwise keep forwarding the chord unchanged.
                #[cfg(windows)]
                {
                    let bracketed = self
                        .viewports
                        .get(&pane)
                        .is_some_and(|viewport| viewport.modes.bracketed_paste);
                    if let Some(text) =
                        paste_text_for_key(&key, bracketed, crate::platform::clipboard_get_text)
                    {
                        self.reset_blink();
                        tracing::debug!(pane, "forwarding clipboard text as paste for Ctrl+V");
                        self.send(ClientMsg::Input(InputEvent::Paste { text }));
                        return;
                    }
                }
                self.send(ClientMsg::Input(InputEvent::Key(chord)));
            }
            PrefixOutcome::Literal => {
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
            }
            PrefixOutcome::Action(action) => self.execute_prefix_action(action),
            PrefixOutcome::Cancelled => {
                self.dirty = true;
            }
        }
    }

    /// Routes user-initiated commands that can discard configuration through confirmation.
    fn request_command(&mut self, command: Command) {
        match command {
            Command::ClosePane { pane } => self.request_close_pane(pane),
            Command::CloseTab { tab } => self.request_close_tab(tab),
            Command::RemoveWorkspace { workspace } => self.request_remove_workspace(workspace),
            Command::StopWorkspaceSessions { workspace } => {
                self.request_stop_workspace_sessions(workspace)
            }
            other => self.send(ClientMsg::Command(other)),
        }
    }

    /// Closes `pane` directly when it is default or cannot be removed; otherwise confirms.
    fn request_close_pane(&mut self, pane: PaneId) {
        let needs_confirm = pane_owner(&self.view.state, pane)
            .and_then(|(_, tab_id)| {
                self.view
                    .state
                    .workspaces
                    .iter()
                    .flat_map(|ws| ws.tabs.iter())
                    .find(|tab| tab.id == tab_id)
            })
            .is_some_and(|tab| {
                tab.panes.get(&pane).is_some_and(pane_is_configured)
                    && crate::model::ops::can_remove_pane(tab, pane)
            });
        if needs_confirm {
            self.open_confirm(ConfirmAction::ClosePane(pane));
        } else {
            self.send(ClientMsg::Command(Command::ClosePane { pane }));
        }
    }

    /// Closes `tab` directly when it is the last/default/unconfigured tab; otherwise confirms.
    fn request_close_tab(&mut self, tab_id: TabId) {
        let needs_confirm = self
            .view
            .state
            .active_workspace()
            .filter(|ws| ws.tabs.len() > 1)
            .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == tab_id))
            .is_some_and(tab_needs_close_confirmation);
        if needs_confirm {
            self.open_confirm(ConfirmAction::CloseTab(tab_id));
        } else {
            self.send(ClientMsg::Command(Command::CloseTab { tab: tab_id }));
        }
    }

    /// Always confirms removal of an existing workspace; missing ids take the server error path.
    fn request_remove_workspace(&mut self, workspace: WorkspaceId) {
        if self
            .view
            .state
            .workspaces
            .iter()
            .any(|ws| ws.id == workspace)
        {
            self.open_confirm(ConfirmAction::RemoveWorkspace(workspace));
        } else {
            self.send(ClientMsg::Command(Command::RemoveWorkspace { workspace }));
        }
    }

    /// Confirms stopping all sessions of an existing workspace; missing ids take the server
    /// error path directly.
    fn request_stop_workspace_sessions(&mut self, workspace: WorkspaceId) {
        if self
            .view
            .state
            .workspaces
            .iter()
            .any(|ws| ws.id == workspace)
        {
            self.open_confirm(ConfirmAction::StopWorkspaceSessions(workspace));
        } else {
            self.send(ClientMsg::Command(Command::StopWorkspaceSessions {
                workspace,
            }));
        }
    }

    fn execute_prefix_action(&mut self, action: PrefixAction) {
        match action {
            PrefixAction::NewTab => {
                self.send(ClientMsg::Command(Command::NewTab {
                    workspace: None,
                    cwd: None,
                }));
            }
            PrefixAction::NewWorkspace => self.open_dialog(DialogKind::NewWorkspace),
            PrefixAction::SplitRight => {
                self.send(ClientMsg::Command(Command::SplitPane {
                    pane: self.view.focused,
                    axis: Axis::Horizontal,
                    cwd: None,
                }));
            }
            PrefixAction::SplitDown => {
                self.send(ClientMsg::Command(Command::SplitPane {
                    pane: self.view.focused,
                    axis: Axis::Vertical,
                    cwd: None,
                }));
            }
            PrefixAction::ToggleFloating => match self.view.focused {
                Some(pane) => {
                    let floating = self
                        .view
                        .state
                        .active_tab()
                        .is_some_and(|tab| tab.is_floating(pane));
                    let command = if floating {
                        Command::TileBack { pane, zone: None }
                    } else {
                        Command::MakeFloating { pane, at: None }
                    };
                    self.send(ClientMsg::Command(command));
                }
                None => {
                    self.send(ClientMsg::Command(Command::NewFloating {
                        workspace: None,
                        at: None,
                        cwd: None,
                    }));
                }
            },
            PrefixAction::ToggleFloatingMinimized => {
                if let Some((pane, minimized)) = self.focused_floating_entry() {
                    self.send(ClientMsg::Command(Command::SetFloatingMinimized {
                        pane,
                        minimized: !minimized,
                    }));
                }
            }
            PrefixAction::ToggleZoom => {
                if let Some(pane) = self.view.focused {
                    self.send(ClientMsg::Command(Command::ZoomPane { pane }));
                }
            }
            PrefixAction::ClosePane => {
                if let Some(pane) = self.view.focused {
                    self.request_command(Command::ClosePane { pane });
                }
            }
            PrefixAction::FocusDir(dir) => {
                self.send(ClientMsg::Command(Command::FocusDir { dir }));
            }
            PrefixAction::PrevTab => self.cycle_tab(false),
            PrefixAction::NextTab => self.cycle_tab(true),
            PrefixAction::SelectTabIndex(index) => {
                let target = self
                    .view
                    .state
                    .active_workspace()
                    .and_then(|ws| ws.tabs.get(index))
                    .map(|tab| tab.id);
                if let Some(tab) = target {
                    self.send(ClientMsg::Command(Command::SelectTab { tab }));
                }
            }
            PrefixAction::Detach => {
                self.send(ClientMsg::Detach);
                self.should_quit = Some(ExitReason::Detached);
            }
            PrefixAction::OpenSettings => self.open_settings(),
            PrefixAction::Literal => {
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
            }
            PrefixAction::Unknown => {
                let message = i18n::t(self.lang(), "prefix.unknown").to_string();
                self.push_toast(Toast {
                    level: ToastLevel::Info,
                    message,
                });
            }
        }
        self.dirty = true;
    }

    fn cycle_tab(&mut self, forward: bool) {
        let Some(ws) = self.view.state.active_workspace() else {
            return;
        };
        if ws.tabs.is_empty() {
            return;
        }
        let current = ws
            .active_tab
            .and_then(|id| ws.tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        let len = ws.tabs.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let tab = ws.tabs[next].id;
        self.send(ClientMsg::Command(Command::SelectTab { tab }));
    }

    /// Cancels a pending prefix (kept for callers that need to reset it explicitly).
    pub fn cancel_prefix(&mut self) {
        if self.prefix.pending() {
            self.prefix.cancel();
            self.dirty = true;
        }
    }

    // -----------------------------------------------------------------------------------------
    // Mouse routing
    // -----------------------------------------------------------------------------------------

    fn handle_mouse(&mut self, m: MouseInput) {
        self.prefix.cancel();
        match (m.kind, m.button) {
            (MouseKindDto::Move, _) => self.handle_mouse_move(&m),
            (MouseKindDto::Down, Some(MouseButtonDto::Right)) => {
                self.handle_right_click(&m);
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
                if let Some(index) = self.toast_at(m.col, m.row) {
                    if index < self.toasts.len() {
                        self.toasts.remove(index);
                        self.dirty = true;
                    }
                    return;
                }
                let hit = layout::hit_test(&self.view.layout, m.col, m.row);
                self.update_focus_area(&hit);
                match hit {
                    Hit::TabAdd => {
                        self.open_menu(MenuKind::TabsAdd, Pos { x: m.col, y: m.row });
                        return;
                    }
                    Hit::HelpButton => {
                        self.open_help();
                        return;
                    }
                    Hit::TabClose(tab) => {
                        self.request_close_tab(tab);
                        return;
                    }
                    _ => {}
                }
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
            _ => {
                // Middle click on a tab closes it (with confirmation when needed) without
                // forwarding the press.
                if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Middle) {
                    let hit = layout::hit_test(&self.view.layout, m.col, m.row);
                    if let Hit::Tab(tab) = &hit {
                        self.update_focus_area(&hit);
                        self.request_close_tab(*tab);
                        return;
                    }
                }
                // Local right-button events inside pane content are ignored entirely (no fram
                // menu and no forwarding to the server/inner application).
                if m.button == Some(MouseButtonDto::Right)
                    && let Hit::PaneContent { pane, .. } =
                        layout::hit_test(&self.view.layout, m.col, m.row)
                    && self.content_mouse_is_local(pane, m.mods.alt)
                {
                    return;
                }
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
        }
    }

    fn update_focus_area(&mut self, hit: &Hit) {
        self.focus_area = if matches!(
            hit,
            Hit::SidebarItem(_) | Hit::SidebarEmpty | Hit::SidebarResize | Hit::SidebarToggle
        ) {
            FocusArea::Sidebar
        } else if matches!(
            hit,
            Hit::Tab(_) | Hit::TabClose(_) | Hit::TabAdd | Hit::HelpButton | Hit::TabBarEmpty
        ) {
            FocusArea::TabBar
        } else if matches!(
            hit,
            Hit::PaneBorder { .. } | Hit::PaneContent { .. } | Hit::MinimizedPane(_)
        ) {
            FocusArea::Pane
        } else {
            // Hint bar, empty workspace, outside cells, dividers and divider junctions.
            FocusArea::Workspace
        };
    }

    /// Whether mouse events inside `pane` belong to the local terminal (selection, scrollback):
    /// mouse reporting is off or Alt is held.
    fn content_mouse_is_local(&self, pane: PaneId, alt: bool) -> bool {
        let reporting = self
            .viewports
            .get(&pane)
            .map(|viewport| viewport.modes.mouse_reporting)
            .unwrap_or(MouseReporting::Off);
        reporting == MouseReporting::Off || alt
    }

    /// Motion events are only forwarded to applications that enabled motion reporting (1003);
    /// crossterm emits them for every pointer movement. When `auto_focus` is enabled, moving the
    /// pointer into a different pane also asks the server to focus it.
    fn handle_mouse_move(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        let hovered_pane = match &hit {
            Hit::PaneContent { pane, .. } | Hit::PaneBorder { pane, .. } => Some(*pane),
            _ => None,
        };
        if self.view.config.auto_focus {
            if hovered_pane != self.hover_pane
                && let Some(pane) = hovered_pane
                && self.view.focused != Some(pane)
            {
                self.send(ClientMsg::Command(Command::FocusPane { pane: Some(pane) }));
            }
            self.hover_pane = hovered_pane;
        } else {
            self.hover_pane = None;
        }
        if let Hit::PaneContent { pane, .. } = hit
            && self.view.focused == Some(pane)
            && self
                .viewports
                .get(&pane)
                .is_some_and(|viewport| viewport.modes.mouse_reporting == MouseReporting::Motion)
        {
            self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
        }
    }

    /// Right click inside the focused pane's content belongs to the application inside the pane
    /// when mouse reporting is enabled and Alt is not held; otherwise it does nothing. Right
    /// click on an inactive pane opens that pane's context menu (as if its title was clicked)
    /// without focusing it.
    fn handle_right_click(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        if let Hit::PaneContent { pane, .. } = hit {
            if self.view.focused == Some(pane) {
                if !self.content_mouse_is_local(pane, m.mods.alt) {
                    self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
                }
                return;
            }
            let floating = self
                .view
                .layout
                .panes
                .iter()
                .any(|layout_pane| layout_pane.pane == pane && layout_pane.floating);
            let kind = if floating {
                MenuKind::FloatingPane { pane }
            } else {
                MenuKind::PaneBorder { pane }
            };
            self.open_menu(kind, Pos { x: m.col, y: m.row });
            return;
        }
        self.open_context_menu(m);
    }

    fn open_context_menu(&mut self, m: &MouseInput) {
        // Divider-junction cells do not open pane menus; regular divider bands cover adjacent
        // pane borders (including the title row of a lower pane in a vertical split), so context
        // menus resolve the pane underneath.
        let raw = layout::hit_test(&self.view.layout, m.col, m.row);
        if matches!(raw, Hit::DividerJunction { .. }) {
            return;
        }
        let hit = layout::hit_test_ignoring_dividers(&self.view.layout, m.col, m.row);
        let kind = match hit {
            Hit::PaneBorder {
                pane,
                floating: true,
                ..
            } => Some(MenuKind::FloatingPane { pane }),
            Hit::PaneBorder {
                pane,
                floating: false,
                ..
            } => Some(MenuKind::PaneBorder { pane }),
            Hit::MinimizedPane(pane) => Some(MenuKind::FloatingPane { pane }),
            Hit::Tab(tab) => Some(MenuKind::Tab { tab }),
            Hit::TabAdd => Some(MenuKind::TabsAdd),
            Hit::TabBarEmpty => Some(MenuKind::TabBarEmpty),
            Hit::SidebarEmpty => Some(MenuKind::SidebarEmpty),
            Hit::SidebarItem(workspace) => Some(MenuKind::SidebarWorkspace { workspace }),
            Hit::WorkspaceEmpty { .. } => Some(MenuKind::WorkspaceEmpty {
                at: Pos { x: m.col, y: m.row },
            }),
            _ => None,
        };
        if let Some(kind) = kind {
            self.open_menu(kind, Pos { x: m.col, y: m.row });
        }
    }

    /// Builds the context needed to render `kind` from the current view and modifier state.
    fn menu_context(&self, kind: &MenuKind) -> MenuContext {
        let focused_pane = self.view.focused;
        let focused_tiled = focused_pane.filter(|pane| {
            self.view
                .layout
                .panes
                .iter()
                .any(|layout| layout.pane == *pane && !layout.floating)
        });
        let has_startup_command = match kind {
            MenuKind::PaneBorder { pane } | MenuKind::FloatingPane { pane } => {
                find_pane(&self.view, *pane).is_some_and(|p| p.startup_command.is_some())
            }
            MenuKind::Tab { tab } => self
                .view
                .state
                .active_workspace()
                .and_then(|ws| ws.tabs.iter().find(|t| t.id == *tab))
                .is_some_and(|t| t.panes.values().any(|p| p.startup_command.is_some())),
            _ => false,
        };
        let floating_minimized = match kind {
            MenuKind::FloatingPane { pane } => self
                .view
                .state
                .active_tab()
                .is_some_and(|tab| tab.is_minimized(*pane)),
            _ => false,
        };
        let zoom_available = match kind {
            MenuKind::PaneBorder { pane } | MenuKind::FloatingPane { pane } => {
                pane_can_zoom(&self.view, *pane)
            }
            _ => false,
        };
        let (tab_can_move_left, tab_can_move_right) = match kind {
            MenuKind::Tab { tab } => self
                .view
                .state
                .active_workspace()
                .and_then(|ws| {
                    ws.tabs
                        .iter()
                        .position(|candidate| candidate.id == *tab)
                        .map(|index| {
                            (
                                index > 0,
                                index
                                    .checked_add(1)
                                    .is_some_and(|next| next < ws.tabs.len()),
                            )
                        })
                })
                .unwrap_or((false, false)),
            _ => (false, false),
        };
        let (workspace_can_move_up, workspace_can_move_down) = match kind {
            MenuKind::SidebarWorkspace { workspace } => {
                let len = self.view.state.workspaces.len();
                self.view
                    .state
                    .workspaces
                    .iter()
                    .position(|ws| ws.id == *workspace)
                    .map(|index| {
                        (
                            index > 0,
                            index.checked_add(1).is_some_and(|next| next < len),
                        )
                    })
                    .unwrap_or((false, false))
            }
            _ => (false, false),
        };
        let workspace_has_running_sessions = match kind {
            MenuKind::SidebarWorkspace { workspace } => {
                self.view.running_workspaces.contains(workspace)
            }
            _ => false,
        };
        MenuContext {
            focused_pane,
            focused_tiled,
            has_startup_command,
            zoomed_pane: self.view.layout.zoomed_pane,
            zoom_available,
            floating_minimized,
            control_held: self.control_held,
            tab_can_move_left,
            tab_can_move_right,
            workspace_can_move_up,
            workspace_can_move_down,
            workspace_has_running_sessions,
            prefix_display: crate::input::prefix_display(&self.view.config.prefix),
        }
    }

    /// Rebuilds the open menu with current modifier labels and re-places it at its anchor.
    fn refresh_open_menu(&mut self) {
        let Some(menu) = self.menu.as_ref() else {
            return;
        };
        let kind = menu.kind;
        let selected = menu.selected;
        let hover = menu.hover;
        let anchor = self.menu_anchor.unwrap_or(Pos {
            x: menu.rect.x,
            y: menu.rect.y,
        });
        let ctx = self.menu_context(&kind);
        let (title, entries) = build_menu(&kind, self.lang(), &ctx);
        if entries.is_empty() {
            self.menu = None;
            return;
        }
        let size = menu_size(&title, &entries);
        let screen = layout::Rect::new(0, 0, self.size.0, self.size.1);
        let placed = layout::place_menu_at(anchor, size, screen);
        let rect = Rect::new(placed.x, placed.y, placed.w, placed.h);
        let mut refreshed = MenuState::new(kind, title, entries, rect);
        if selected < refreshed.entries.len() {
            refreshed.selected = selected;
        }
        if hover.is_some_and(|index| index < refreshed.entries.len()) {
            refreshed.hover = hover;
        }
        self.menu = Some(refreshed);
        self.dirty = true;
    }

    /// Opens a context menu with its top-left corner at `anchor`, placed inside the screen.
    pub fn open_menu(&mut self, kind: MenuKind, anchor: Pos) {
        self.prefix.cancel();
        let ctx = self.menu_context(&kind);
        let (title, entries) = build_menu(&kind, self.lang(), &ctx);
        if entries.is_empty() {
            return;
        }
        let size = menu_size(&title, &entries);
        let screen = layout::Rect::new(0, 0, self.size.0, self.size.1);
        let placed = layout::place_menu_at(anchor, size, screen);
        let rect = Rect::new(placed.x, placed.y, placed.w, placed.h);
        self.menu = Some(MenuState::new(kind, title, entries, rect));
        self.menu_anchor = Some(anchor);
        self.dialog = None;
        self.scroll_drag = None;
        self.dirty = true;
    }

    fn activate_highlighted_menu_item(&mut self, modifiers: KeyModifiers) {
        let action = self.menu.as_ref().and_then(MenuState::activate_selected);
        if let Some(action) = action {
            self.menu = None;
            self.perform_menu_action(action, modifiers.contains(KeyModifiers::CONTROL));
        }
    }

    fn perform_menu_action(&mut self, action: MenuAction, modified: bool) {
        self.dirty = true;
        match action {
            MenuAction::Command(mut command) => {
                if let Command::RestartPane { skip_startup, .. }
                | Command::RestartTab { skip_startup, .. } = &mut command
                {
                    *skip_startup = modified;
                }
                self.request_command(command);
            }
            MenuAction::OpenDialog(kind) => self.open_dialog(kind),
            MenuAction::OpenSettings => self.open_settings(),
            MenuAction::Exit => {
                if modified {
                    self.send(ClientMsg::Command(Command::Quit));
                } else {
                    self.send(ClientMsg::Command(Command::Detach));
                }
                self.should_quit = Some(ExitReason::Detached);
            }
        }
    }

    fn handle_menu_key(&mut self, key: &KeyEvent) {
        // Prefix shortcuts remain available while a menu is open: they close the menu and
        // perform their normal focused-pane action. Hints are only shown for menu items
        // whose shortcut would perform the displayed action in the current context.
        match self.prefix.on_key(&key_event_to_chord(key)) {
            PrefixOutcome::PrefixPressed => {
                self.dirty = true;
                return;
            }
            PrefixOutcome::Action(action) => {
                self.menu = None;
                self.execute_prefix_action(action);
                return;
            }
            PrefixOutcome::Cancelled => {
                self.dirty = true;
                return;
            }
            PrefixOutcome::Literal => {
                self.menu = None;
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
                self.dirty = true;
                return;
            }
            PrefixOutcome::ForwardToTerminal => {}
        }
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.dirty = true;
            }
            KeyCode::Up => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.move_selection(-1);
                }
                self.dirty = true;
            }
            KeyCode::Down => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.move_selection(1);
                }
                self.dirty = true;
            }
            KeyCode::Enter => self.activate_highlighted_menu_item(key.modifiers),
            KeyCode::Char(' ')
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.activate_highlighted_menu_item(key.modifiers);
            }
            _ => {}
        }
    }

    fn handle_menu_mouse(&mut self, m: MouseInput) {
        if self.handle_bottom_hint_mouse(&m) {
            return;
        }
        match (m.kind, m.button) {
            (MouseKindDto::Move, _) => {
                if let Some(menu) = self.menu.as_mut() {
                    match menu.item_at(m.col, m.row) {
                        Some(index) => {
                            menu.hover = Some(index);
                            menu.selected = index;
                        }
                        None => menu.hover = None,
                    }
                }
                self.dirty = true;
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
                let Some(menu) = self.menu.as_ref() else {
                    return;
                };
                if let Some(index) = menu.item_at(m.col, m.row) {
                    let action = menu.entry_action(index);
                    if let Some(action) = action {
                        self.prefix.cancel();
                        self.menu = None;
                        self.perform_menu_action(action, m.mods.ctrl);
                    }
                    // Disabled item rows keep the menu open.
                    return;
                }
                if menu.is_inside(m.col, m.row) {
                    // Borders, padding and separator rows ignore left clicks.
                    return;
                }
                self.prefix.cancel();
                self.menu = None;
                self.dirty = true;
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Right)) => {
                self.prefix.cancel();
                self.menu = None;
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn toast_at(&self, col: u16, row: u16) -> Option<usize> {
        let area = Rect::new(0, 0, self.size.0, self.size.1);
        toast_layout(area, &self.toasts)
            .into_iter()
            .find(|hit| rect_contains(hit.rect, col, row))
            .map(|hit| hit.index)
    }

    // -----------------------------------------------------------------------------------------
    // Dialogs
    // -----------------------------------------------------------------------------------------

    pub fn open_dialog(&mut self, kind: DialogKind) {
        self.prefix.cancel();
        let dialog = match kind {
            DialogKind::NewWorkspace => {
                let prefill = self
                    .view
                    .state
                    .active_workspace()
                    .map(|ws| ws.path.display().to_string())
                    .unwrap_or_default();
                DialogState::NewWorkspace(NewWorkspaceDialog {
                    path: TextInput::new(prefill),
                    name: TextInput::new(String::new()),
                    active_field: 0,
                    error: None,
                })
            }
            DialogKind::RenameWorkspace(id) => {
                let Some(ws) = self.view.state.workspaces.iter().find(|ws| ws.id == id) else {
                    return;
                };
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Workspace(id),
                    placeholder: ws.name.clone(),
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::RenameTab(id) => {
                let lang = self.lang();
                let Some(tab) = self
                    .view
                    .state
                    .active_workspace()
                    .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == id))
                else {
                    return;
                };
                let placeholder = super::render::tab_display_title(&self.view, tab, lang);
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Tab(id),
                    placeholder,
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::RenamePane(id) => {
                let lang = self.lang();
                let Some(tab) = self.view.state.active_tab() else {
                    return;
                };
                let Some(pane) = tab.panes.get(&id) else {
                    return;
                };
                let runtime = self.view.runtime.iter().find(|runtime| runtime.pane == id);
                let placeholder = crate::model::view::pane_display_title(
                    pane_title_custom(pane),
                    runtime.and_then(|runtime| runtime.osc_title.as_deref()),
                    runtime.is_some_and(|runtime| runtime.exited.is_some()),
                    lang,
                );
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Pane(id),
                    placeholder,
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::StartupCommand(id) => {
                let Some(pane) = find_pane(&self.view, id) else {
                    return;
                };
                DialogState::StartupCommand(StartupCommandDialog {
                    pane: id,
                    input: TextInput::new(pane.startup_command.clone().unwrap_or_default()),
                    delay_input: TextInput::new(pane.startup_command_delay_ms.to_string()),
                    active_field: STARTUP_COMMAND_FIELD,
                    error: None,
                })
            }
        };
        self.menu = None;
        self.scroll_drag = None;
        self.dialog = Some(dialog);
        self.dirty = true;
    }

    /// Opens a confirmation dialog defaulting to the safe **No** choice.
    fn open_confirm(&mut self, action: ConfirmAction) {
        self.prefix.cancel();
        self.menu = None;
        self.scroll_drag = None;
        self.dialog = Some(DialogState::Confirm(ConfirmDialog::new(action)));
        self.dirty = true;
    }

    /// Opens the modal settings screen from the current configuration (closing any menu).
    pub fn open_settings(&mut self) {
        self.prefix.cancel();
        self.menu = None;
        self.scroll_drag = None;
        self.pending_config = None;
        let form = SettingsForm::from_config(&self.view.config);
        self.dialog = Some(DialogState::Settings(form));
        self.dirty = true;
    }

    /// Opens the keyboard-shortcuts help dialog using the configured prefix display.
    pub fn open_help(&mut self) {
        self.prefix.cancel();
        self.menu = None;
        self.scroll_drag = None;
        let prefix = crate::input::prefix_display(&self.view.config.prefix);
        self.dialog = Some(DialogState::Help(HelpDialog::new(prefix)));
        self.dirty = true;
    }

    fn close_dialog(&mut self) {
        self.dialog = None;
        self.scroll_drag = None;
        self.pending_config = None;
        self.dirty = true;
    }

    fn handle_confirm_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc => self.close_dialog(),
            KeyCode::Enter => self.submit_dialog(),
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Up
            | KeyCode::Down => {
                if let Some(DialogState::Confirm(confirm)) = self.dialog.as_mut() {
                    confirm.choice = match confirm.choice {
                        ConfirmChoice::No => ConfirmChoice::Yes,
                        ConfirmChoice::Yes => ConfirmChoice::No,
                    };
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn handle_dialog_key(&mut self, key: &KeyEvent) {
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            self.handle_settings_key(key);
            return;
        }
        if matches!(self.dialog, Some(DialogState::Help(_))) {
            self.handle_help_key(key);
            return;
        }
        if matches!(self.dialog, Some(DialogState::Confirm(_))) {
            self.handle_confirm_key(key);
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.close_dialog();
                return;
            }
            KeyCode::Enter => {
                self.submit_dialog();
                return;
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                match self.dialog.as_mut() {
                    Some(DialogState::NewWorkspace(dialog)) => {
                        dialog.active_field = usize::from(dialog.active_field == 0);
                    }
                    Some(DialogState::StartupCommand(dialog)) => {
                        dialog.active_field = if dialog.active_field == STARTUP_COMMAND_FIELD {
                            STARTUP_DELAY_FIELD
                        } else {
                            STARTUP_COMMAND_FIELD
                        };
                    }
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            _ => {}
        }

        let blocked = key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
            || key.modifiers.contains(KeyModifiers::SUPER);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let sup = key.modifiers.contains(KeyModifiers::SUPER);
        let mut edited = false;
        let mut moved = false;
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char('u') | KeyCode::Char('U') if ctrl && !alt && !sup => {
                if let Some(input) = dialog.active_input_mut() {
                    input.clear();
                    edited = true;
                }
            }
            KeyCode::Char(c) if !blocked => {
                if let Some(input) = dialog.active_input_mut() {
                    input.insert_char(c);
                    edited = true;
                }
            }
            KeyCode::Backspace => {
                if let Some(input) = dialog.active_input_mut() {
                    input.backspace();
                    edited = true;
                }
            }
            KeyCode::Delete => {
                if let Some(input) = dialog.active_input_mut() {
                    input.delete();
                    edited = true;
                }
            }
            KeyCode::Left => {
                if let Some(input) = dialog.active_input_mut() {
                    input.left();
                    moved = true;
                }
            }
            KeyCode::Right => {
                if let Some(input) = dialog.active_input_mut() {
                    input.right();
                    moved = true;
                }
            }
            KeyCode::Home => {
                if let Some(input) = dialog.active_input_mut() {
                    input.home();
                    moved = true;
                }
            }
            KeyCode::End => {
                if let Some(input) = dialog.active_input_mut() {
                    input.end();
                    moved = true;
                }
            }
            _ => {}
        }
        if edited {
            dialog.clear_error();
        }
        if edited || moved {
            self.dirty = true;
        }
    }

    fn handle_help_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                self.close_dialog();
                return;
            }
            _ => {}
        }
        let lang = self.lang();
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let layout = dialog_layout(dialog, lang, self.size);
        let (visible, max_scroll) = help_scroll_limits(lang, &layout);
        let Some(DialogState::Help(help)) = self.dialog.as_mut() else {
            return;
        };
        let before = help.scroll;
        let page = visible.max(1);
        match key.code {
            KeyCode::Up => help.scroll = help.scroll.saturating_sub(1),
            KeyCode::Down => help.scroll = help.scroll.saturating_add(1),
            KeyCode::PageUp => help.scroll = help.scroll.saturating_sub(page),
            KeyCode::PageDown => help.scroll = help.scroll.saturating_add(page),
            KeyCode::Home => help.scroll = 0,
            KeyCode::End => help.scroll = max_scroll,
            _ => {}
        }
        help.scroll = help.scroll.min(max_scroll);
        if help.scroll != before {
            self.dirty = true;
        }
    }

    fn handle_settings_key(&mut self, key: &KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let sup = key.modifiers.contains(KeyModifiers::SUPER);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let help_key = (key.code == KeyCode::Char('?')
            || (key.code == KeyCode::Char('/') && shift))
            && !ctrl
            && !alt
            && !sup;

        if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
            let mut changed = form.clear_hover();
            if help_key {
                changed |= form.toggle_keyboard_tooltip();
            }
            if changed {
                self.dirty = true;
            }
        }
        if help_key {
            return;
        }

        let dropdown_open = matches!(
            &self.dialog,
            Some(DialogState::Settings(form)) if form.open_select.is_some()
        );
        if dropdown_open {
            let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
                return;
            };
            let option_count = form.open_select_option_count().unwrap_or(0);
            let mut changed = false;
            let mut dirty = true;
            match key.code {
                KeyCode::Up => form.move_highlight(-1, option_count),
                KeyCode::Down => form.move_highlight(1, option_count),
                KeyCode::Enter => {
                    changed = form.commit_highlight();
                }
                KeyCode::Char(' ') if !ctrl && !alt && !sup => {
                    changed = form.commit_highlight();
                }
                KeyCode::Esc => form.close_select(),
                KeyCode::Tab => {
                    form.close_select();
                    form.move_field(1);
                }
                KeyCode::BackTab => {
                    form.close_select();
                    form.move_field(-1);
                }
                // Everything else (typing, Left/Right, ...) is ignored while the list is open.
                _ => dirty = false,
            }
            if changed {
                form.clear_error();
            }
            if dirty || changed {
                self.dirty = true;
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                self.close_dialog();
                return;
            }
            KeyCode::Enter => {
                self.submit_settings();
                return;
            }
            KeyCode::Down if alt => {
                let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
                    return;
                };
                if form.active_is_select() {
                    form.hide_keyboard_tooltip();
                }
                if form.open_active_select() {
                    form.clear_error();
                    self.dirty = true;
                }
                return;
            }
            _ => {}
        }

        let mut changed = false;
        let mut navigated = false;
        let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
            return;
        };

        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                form.move_field(-1);
                navigated = true;
            }
            KeyCode::Down | KeyCode::Tab => {
                form.move_field(1);
                navigated = true;
            }
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                if let Some(input) = form.active_text_mut() {
                    if forward {
                        input.right();
                    } else {
                        input.left();
                    }
                    navigated = true;
                }
                // Select fields ignore Left/Right; they no longer cycle values.
            }
            KeyCode::Char(' ') if !ctrl && !alt && !sup => {
                if form.active_is_select() {
                    form.hide_keyboard_tooltip();
                    form.open_active_select();
                    navigated = true;
                } else if let Some(input) = form.active_text_mut() {
                    input.insert_char(' ');
                    changed = true;
                }
            }
            KeyCode::Char(c) if !ctrl && !alt && !sup => {
                if let Some(input) = form.active_text_mut() {
                    input.insert_char(c);
                    changed = true;
                }
            }
            KeyCode::Char('u') | KeyCode::Char('U') if ctrl && !alt => {
                if let Some(input) = form.active_text_mut() {
                    input.clear();
                    changed = true;
                }
            }
            KeyCode::Backspace => {
                if let Some(input) = form.active_text_mut() {
                    input.backspace();
                    changed = true;
                }
            }
            KeyCode::Delete => {
                if let Some(input) = form.active_text_mut() {
                    input.delete();
                    changed = true;
                }
            }
            KeyCode::Home => {
                if let Some(input) = form.active_text_mut() {
                    input.home();
                    navigated = true;
                }
            }
            KeyCode::End => {
                if let Some(input) = form.active_text_mut() {
                    input.end();
                    navigated = true;
                }
            }
            _ => {}
        }
        if changed {
            form.clear_error();
        }
        if changed || navigated {
            self.dirty = true;
        }
    }

    fn submit_settings(&mut self) {
        let lang = self.lang();
        let result = match self.dialog.as_ref() {
            Some(DialogState::Settings(form)) => form.to_config(),
            _ => return,
        };
        match result {
            Ok(mut config) => {
                let warnings = config.sanitize();
                if !warnings.is_empty() {
                    tracing::warn!(
                        warnings = ?warnings,
                        "settings form produced sanitize warnings"
                    );
                }
                self.pending_config = Some(config.clone());
                self.send(ClientMsg::SetConfig(Box::new(config)));
                self.dirty = true;
            }
            Err(error) => {
                let message = settings::error_message(lang, &error);
                if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                    form.error = Some((error.field, message));
                }
                self.dirty = true;
            }
        }
    }

    /// Maps a dropdown scrollbar position to the option highlighted at the bottom of that window.
    fn popup_highlight_for_scroll(
        first_visible: usize,
        visible: usize,
        option_count: usize,
    ) -> usize {
        if option_count == 0 {
            return 0;
        }
        let visible = visible.max(1);
        let max_first = option_count.saturating_sub(visible);
        let first = first_visible.min(max_first);
        first
            .saturating_add(visible.saturating_sub(1))
            .min(option_count - 1)
    }

    /// Handles click/wheel navigation of a paged hint line (`…` indicators and horizontal wheel).
    fn handle_hint_line_mouse(
        &mut self,
        m: &MouseInput,
        rect: Rect,
        context: HintContext,
        centered: bool,
    ) -> bool {
        if rect.width == 0 || !rect_contains(rect, m.col, m.row) {
            return false;
        }
        let prefix = crate::input::prefix_display(&self.view.config.prefix);
        let hints = self.context_hints(context);
        let width = usize::from(rect.width);
        let pages = hint_pages(&hints, width);
        if pages.len() <= 1 {
            return false;
        }
        let key = HintPageKey {
            context,
            lang: self.lang(),
            prefix,
            width: rect.width,
        };
        let page = self.hint_page_for(context, rect.width).min(pages.len() - 1);
        let nav = match (m.kind, m.button) {
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => hint_nav_at(
                &hints,
                width,
                page,
                usize::from(m.col.saturating_sub(rect.x)),
                centered,
            ),
            (MouseKindDto::WheelUp, _) | (MouseKindDto::WheelLeft, _) => Some(HintNav::Prev),
            (MouseKindDto::WheelDown, _) | (MouseKindDto::WheelRight, _) => Some(HintNav::Next),
            _ => None,
        };
        let Some(nav) = nav else {
            return false;
        };
        let next = match nav {
            HintNav::Prev => {
                if page == 0 {
                    pages.len() - 1
                } else {
                    page - 1
                }
            }
            HintNav::Next => {
                if page + 1 >= pages.len() {
                    0
                } else {
                    page + 1
                }
            }
        };
        self.hint_page_key = Some(key);
        self.hint_page = next;
        self.dirty = true;
        true
    }

    fn handle_bottom_hint_mouse(&mut self, m: &MouseInput) -> bool {
        let bar = self.view.layout.hint_area();
        let rect = Rect::new(bar.x, bar.y, bar.w, bar.h);
        let context = self.hint_context();
        self.handle_hint_line_mouse(m, rect, context, false)
    }

    fn handle_dialog_hint_mouse(&mut self, m: &MouseInput, layout: &DialogLayout) -> bool {
        let Some(dialog) = self.dialog.as_ref() else {
            return false;
        };
        let context = match dialog {
            DialogState::Settings(form) if form.open_select.is_some() => {
                HintContext::SettingsDropdown
            }
            DialogState::Settings(_) => HintContext::Settings,
            DialogState::Help(_) => HintContext::Help,
            DialogState::Confirm(_) => HintContext::Confirm,
            _ => HintContext::Dialog,
        };
        let centered = matches!(dialog, DialogState::Settings(_));
        self.handle_hint_line_mouse(m, layout.hint, context, centered)
    }

    /// Updates help/dropdown scrollbar dragging; scrollbars belong only to fram's interface.
    fn handle_dialog_scrollbar_mouse(&mut self, m: &MouseInput, layout: &DialogLayout) -> bool {
        if let Some(drag) = self.scroll_drag {
            match (m.kind, m.button) {
                (MouseKindDto::Drag | MouseKindDto::Move, _) => {
                    self.update_dialog_scrollbar_drag(drag, m, layout);
                    return true;
                }
                (MouseKindDto::Up, Some(MouseButtonDto::Left)) => {
                    self.scroll_drag = None;
                    return true;
                }
                _ => {}
            }
        }
        if m.kind != MouseKindDto::Down || m.button != Some(MouseButtonDto::Left) {
            return false;
        }

        if let Some(DialogState::Help(help)) = self.dialog.as_ref()
            && let Some(track) = help_scrollbar_track(self.lang(), layout)
            && rect_contains(track, m.col, m.row)
        {
            let (visible, max_scroll) = help_scroll_limits(self.lang(), layout);
            let total = visible.saturating_add(max_scroll);
            let offset = help.scroll.min(max_scroll);
            let row = m.row.saturating_sub(track.y);
            if let Some((new_offset, grab)) =
                scrollbar_drag_offset(track.height, total, visible, offset, row)
                && let Some((_, thumb_len)) = scrollbar_thumb(track.height, total, visible, offset)
            {
                if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                    help.scroll = new_offset;
                }
                self.scroll_drag = Some(ScrollbarDrag {
                    target: ScrollbarTarget::Help,
                    thumb_len,
                    grab,
                    last: new_offset,
                });
                self.dirty = true;
                return true;
            }
        }

        if let Some(DialogState::Settings(form)) = self.dialog.as_ref()
            && let Some(popup) = select_popup_layout(form, layout, self.lang(), self.size)
            && let Some(track) = popup.scrollbar_track()
            && rect_contains(track, m.col, m.row)
        {
            let total = popup.option_count;
            let visible = popup.visible;
            let offset = popup.first_visible;
            let row = m.row.saturating_sub(track.y);
            if let Some((new_first, grab)) =
                scrollbar_drag_offset(track.height, total, visible, offset, row)
                && let Some((_, thumb_len)) = scrollbar_thumb(track.height, total, visible, offset)
            {
                let highlight = Self::popup_highlight_for_scroll(new_first, visible, total);
                if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                    form.highlighted_option = highlight;
                }
                self.scroll_drag = Some(ScrollbarDrag {
                    target: ScrollbarTarget::Popup,
                    thumb_len,
                    grab,
                    last: highlight,
                });
                self.dirty = true;
                return true;
            }
        }
        false
    }

    fn update_dialog_scrollbar_drag(
        &mut self,
        drag: ScrollbarDrag,
        m: &MouseInput,
        layout: &DialogLayout,
    ) {
        match drag.target {
            ScrollbarTarget::Help => {
                let Some(track) = help_scrollbar_track(self.lang(), layout) else {
                    self.scroll_drag = None;
                    return;
                };
                let (visible, max_scroll) = help_scroll_limits(self.lang(), layout);
                let total = visible.saturating_add(max_scroll);
                let row = m.row.saturating_sub(track.y);
                let Some(new_offset) = scrollbar_drag_update(
                    track.height,
                    total,
                    visible,
                    drag.thumb_len,
                    drag.grab,
                    row,
                ) else {
                    return;
                };
                let new_offset = new_offset.min(max_scroll);
                if new_offset != drag.last {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = new_offset;
                    }
                    if let Some(active) = self.scroll_drag.as_mut() {
                        active.last = new_offset;
                    }
                    self.dirty = true;
                }
            }
            ScrollbarTarget::Popup => {
                let Some(DialogState::Settings(form)) = self.dialog.as_ref() else {
                    self.scroll_drag = None;
                    return;
                };
                let Some(popup) = select_popup_layout(form, layout, self.lang(), self.size) else {
                    self.scroll_drag = None;
                    return;
                };
                let Some(track) = popup.scrollbar_track() else {
                    self.scroll_drag = None;
                    return;
                };
                let row = m.row.saturating_sub(track.y);
                let Some(new_first) = scrollbar_drag_update(
                    track.height,
                    popup.option_count,
                    popup.visible,
                    drag.thumb_len,
                    drag.grab,
                    row,
                ) else {
                    return;
                };
                let highlight =
                    Self::popup_highlight_for_scroll(new_first, popup.visible, popup.option_count);
                if highlight != drag.last {
                    if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                        form.highlighted_option = highlight;
                    }
                    if let Some(active) = self.scroll_drag.as_mut() {
                        active.last = highlight;
                    }
                    self.dirty = true;
                }
            }
        }
    }

    fn handle_dialog_mouse(&mut self, m: MouseInput) {
        let layout = {
            let Some(dialog) = self.dialog.as_ref() else {
                return;
            };
            dialog_layout(dialog, self.lang(), self.size)
        };
        if self.handle_dialog_scrollbar_mouse(&m, &layout) {
            return;
        }

        // The help dialog handles wheel scrolling, its scrollbar thumb, hint navigation and its
        // single Close button locally.
        let help_scroll = match self.dialog.as_ref() {
            Some(DialogState::Help(help)) => Some(help.scroll),
            _ => None,
        };
        if let Some(scroll) = help_scroll {
            if self.handle_dialog_hint_mouse(&m, &layout) {
                return;
            }
            let (_, max_scroll) = help_scroll_limits(self.lang(), &layout);
            match m.kind {
                MouseKindDto::WheelUp => {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = scroll.saturating_sub(HELP_WHEEL_SCROLL_ROWS);
                    }
                    self.dirty = true;
                }
                MouseKindDto::WheelDown => {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = scroll
                            .saturating_add(HELP_WHEEL_SCROLL_ROWS)
                            .min(max_scroll);
                    }
                    self.dirty = true;
                }
                MouseKindDto::Down
                    if m.button == Some(MouseButtonDto::Left)
                        && layout
                            .close
                            .is_some_and(|rect| rect_contains(rect, m.col, m.row)) =>
                {
                    self.close_dialog();
                }
                _ => {}
            }
            return;
        }

        // Pointer movement tracks the hovered settings row for its delayed tooltip, and while a
        // dropdown is open highlights the option under the cursor.
        if m.kind == MouseKindDto::Move {
            let popup = match self.dialog.as_ref() {
                Some(DialogState::Settings(form)) => {
                    select_popup_layout(form, &layout, self.lang(), self.size)
                }
                _ => None,
            };
            let hovered_row = if popup.is_some() {
                None
            } else {
                layout.settings.as_ref().and_then(|settings| {
                    settings
                        .rows
                        .iter()
                        .position(|row| rect_contains(*row, m.col, m.row))
                })
            };
            let hovered_option = popup.and_then(|popup| popup.option_at(m.col, m.row));
            let field_count = self
                .dialog
                .as_ref()
                .and_then(|dialog| match dialog {
                    DialogState::Settings(form) => Some(form.fields.len()),
                    _ => None,
                })
                .unwrap_or(0);
            let mut changed = false;
            let now = Instant::now();
            if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                if form.set_hovered_field(hovered_row, field_count, now) {
                    changed = true;
                }
                if let Some(option) = hovered_option
                    && form.highlighted_option != option
                {
                    form.highlighted_option = option;
                    changed = true;
                }
            }
            if changed {
                self.dirty = true;
            }
            return;
        }

        if matches!(
            m.kind,
            MouseKindDto::WheelUp
                | MouseKindDto::WheelDown
                | MouseKindDto::WheelLeft
                | MouseKindDto::WheelRight
        ) {
            let popup = match self.dialog.as_ref() {
                Some(DialogState::Settings(form)) => {
                    select_popup_layout(form, &layout, self.lang(), self.size)
                }
                _ => None,
            };
            if let Some(popup) = popup
                && rect_contains(popup.rect, m.col, m.row)
                && matches!(m.kind, MouseKindDto::WheelUp | MouseKindDto::WheelDown)
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                let max = popup.option_count.saturating_sub(1);
                let current = form.highlighted_option.min(max);
                let next = if m.kind == MouseKindDto::WheelUp {
                    current.saturating_sub(POPUP_WHEEL_ROWS)
                } else {
                    current.saturating_add(POPUP_WHEEL_ROWS).min(max)
                };
                if form.highlighted_option != next {
                    form.highlighted_option = next;
                    self.dirty = true;
                }
                return;
            }
            if self.handle_dialog_hint_mouse(&m, &layout) {
                return;
            }
            return;
        }
        if m.kind != MouseKindDto::Down || m.button != Some(MouseButtonDto::Left) {
            return;
        }

        // An open dropdown swallows clicks: an option click commits it, any other click only
        // closes the dropdown without activating the control underneath.
        let open_popup = match self.dialog.as_ref() {
            Some(DialogState::Settings(form)) => {
                select_popup_layout(form, &layout, self.lang(), self.size)
            }
            _ => None,
        };
        if let Some(popup) = open_popup {
            if let Some(option) = popup.option_at(m.col, m.row)
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                form.highlighted_option = option;
                let _ = form.commit_highlight();
                form.clear_error();
                self.dirty = true;
                return;
            }
            if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                form.close_select();
            }
            self.dirty = true;
            return;
        }

        if self.handle_dialog_hint_mouse(&m, &layout) {
            return;
        }

        if rect_contains(layout.save, m.col, m.row) {
            // Clicking Yes on a confirmation dialog accepts even while No is selected.
            if let Some(DialogState::Confirm(confirm)) = self.dialog.as_mut() {
                confirm.choice = ConfirmChoice::Yes;
            }
            self.submit_dialog();
            return;
        }
        if rect_contains(layout.cancel, m.col, m.row) {
            self.close_dialog();
            return;
        }
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            let Some(settings) = layout.settings.as_ref() else {
                return;
            };
            let hit_row = settings
                .rows
                .iter()
                .position(|row| rect_contains(*row, m.col, m.row));
            if let Some(index) = hit_row
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                form.active_field = index;
                form.hide_keyboard_tooltip();
                form.clear_error();
                if form.fields.get(index).is_some_and(SettingsValue::is_select) {
                    form.clear_hover();
                    form.open_active_select();
                } else {
                    form.close_select();
                    form.set_hovered_field(Some(index), form.fields.len(), Instant::now());
                }
                self.dirty = true;
            }
            return;
        }
        if let Some(DialogState::NewWorkspace(ws)) = self.dialog.as_mut() {
            if layout
                .field_path
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                ws.active_field = 0;
                self.dirty = true;
            } else if layout
                .field_name
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                ws.active_field = 1;
                self.dirty = true;
            }
        }
        if let Some(DialogState::StartupCommand(startup)) = self.dialog.as_mut() {
            if layout
                .field_title
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
                || layout
                    .label_startup
                    .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                startup.active_field = STARTUP_COMMAND_FIELD;
                startup.error = None;
                self.dirty = true;
            } else if layout
                .field_startup_delay
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
                || layout
                    .label_startup_delay
                    .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                startup.active_field = STARTUP_DELAY_FIELD;
                startup.error = None;
                self.dirty = true;
            }
        }
    }

    fn submit_dialog(&mut self) {
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            self.submit_settings();
            return;
        }
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let lang = self.lang();
        match dialog {
            DialogState::NewWorkspace(mut ws) => {
                let path = ws.path.value.trim().to_string();
                if path.is_empty() {
                    ws.error = Some(i18n::t(lang, "error.path_required").to_string());
                    self.dialog = Some(DialogState::NewWorkspace(ws));
                    self.dirty = true;
                    return;
                }
                let name_text = ws.name.value.trim();
                let name = if name_text.is_empty() {
                    None
                } else {
                    Some(name_text.to_string())
                };
                self.send(ClientMsg::Command(Command::AddWorkspace { name, path }));
            }
            DialogState::Rename(rename) => {
                let text = rename.input.value.trim().to_string();
                if text.is_empty() {
                    // Empty input keeps the existing title unchanged (no command is sent).
                    self.dirty = true;
                    return;
                }
                match rename.target {
                    RenameTarget::Workspace(id) => {
                        self.send(ClientMsg::Command(Command::RenameWorkspace {
                            workspace: id,
                            name: text,
                        }));
                    }
                    RenameTarget::Tab(id) => {
                        self.send(ClientMsg::Command(Command::RenameTab {
                            tab: id,
                            title: Some(text),
                        }));
                    }
                    RenameTarget::Pane(id) => {
                        self.send(ClientMsg::Command(Command::RenamePane {
                            pane: id,
                            title: Some(text),
                        }));
                    }
                }
            }
            DialogState::StartupCommand(mut startup) => {
                let command = match normalize_startup_command(&startup.input.value) {
                    Ok(command) => command,
                    Err(error) => {
                        let key = match error {
                            StartupCommandError::ControlCharacter => {
                                "error.startup_command_control"
                            }
                            StartupCommandError::TooLong => "error.startup_command_too_long",
                        };
                        startup.error = Some(i18n::t(lang, key).to_string());
                        self.dialog = Some(DialogState::StartupCommand(startup));
                        self.dirty = true;
                        return;
                    }
                };
                let delay_text = startup.delay_input.value.trim();
                let delay_ms = if delay_text.is_empty() {
                    0
                } else {
                    match delay_text.parse::<u32>() {
                        Ok(value) if value <= STARTUP_COMMAND_DELAY_MAX_MS => value,
                        _ => {
                            startup.error =
                                Some(i18n::t(lang, "error.startup_command_delay").to_string());
                            self.dialog = Some(DialogState::StartupCommand(startup));
                            self.dirty = true;
                            return;
                        }
                    }
                };
                self.send(ClientMsg::Command(Command::SetStartupCommand {
                    pane: startup.pane,
                    command,
                    delay_ms,
                }));
            }
            DialogState::Confirm(confirm) => {
                if confirm.choice == ConfirmChoice::Yes {
                    match confirm.action {
                        ConfirmAction::ClosePane(pane) => {
                            self.send(ClientMsg::Command(Command::ClosePane { pane }));
                        }
                        ConfirmAction::CloseTab(tab) => {
                            self.send(ClientMsg::Command(Command::CloseTab { tab }));
                        }
                        ConfirmAction::RemoveWorkspace(workspace) => {
                            self.send(ClientMsg::Command(Command::RemoveWorkspace { workspace }));
                        }
                        ConfirmAction::StopWorkspaceSessions(workspace) => {
                            self.send(ClientMsg::Command(Command::StopWorkspaceSessions {
                                workspace,
                            }));
                        }
                    }
                }
            }
            DialogState::Settings(_) => {}
            DialogState::Help(_) => {}
        }
        self.dirty = true;
    }
}

#[cfg(windows)]
fn lowercase_key(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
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
    use crate::model::ops;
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
        fn send_message(&self, message: &ClientMsg) -> Result<(), String> {
            if let Some(error) = self.fail.borrow().as_ref() {
                return Err(error.clone());
            }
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
        // Clicking outside the dialog is ignored.
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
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
    fn workspace_pulse_maps_elapsed_to_sixteen_step_breathing_cycle() {
        let cases = [
            (0u64, 8u8),
            (199, 8),
            (200, 7),
            (399, 7),
            (400, 6),
            (1600, 0),
            (1799, 0),
            (1800, 1),
            (3000, 7),
            (3199, 7),
            (3200, 8),
            (3400, 7),
        ];
        for (millis, level) in cases {
            assert_eq!(
                workspace_pulse_level_for_elapsed(Duration::from_millis(millis)),
                level,
                "{millis} ms"
            );
        }
        let cycle_steps = u32::try_from(WORKSPACE_PULSE_CYCLE_STEPS).expect("cycle steps");
        assert_eq!(WORKSPACE_PULSE_LEVELS.len(), WORKSPACE_PULSE_CYCLE_STEPS);
        assert_eq!(
            WORKSPACE_PULSE_STEP * cycle_steps,
            Duration::from_millis(3200)
        );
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
    fn workspace_pulse_tick_dirties_only_on_visible_active_running_steps() {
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
        app.tick(start + WORKSPACE_PULSE_STEP + Duration::from_millis(99));
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "same brightness step does not redraw");

        // Without a visible active running workspace the phase still advances without redraws.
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
    fn workspace_pulse_ignores_inactive_running_workspaces() {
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
        app.view.running_workspaces = vec![other];
        app.dirty = false;
        assert!(!app.has_visible_pulsing_indicator());
        app.tick(start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(!app.dirty, "inactive running workspace does not pulse");

        app.tick(start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(!app.dirty, "phase still advances without redraw");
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

        // An active running workspace scrolled out of the visible sidebar window does not dirty.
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
        app.view.state.active_workspace = Some(hidden);
        app.view.running_workspaces = vec![hidden];
        let hidden_start = Instant::now();
        app.workspace_pulse_started = hidden_start;
        app.workspace_pulse_level = WORKSPACE_PULSE_LEVELS[0];
        app.dirty = false;
        assert!(!app.has_visible_pulsing_indicator());
        app.tick(hidden_start + WORKSPACE_PULSE_STEP);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[1]);
        assert!(
            !app.dirty,
            "offscreen active running workspace suppresses pulse redraws"
        );

        // Switching to a visible active running workspace resumes redraws on the next step using
        // the phase that kept advancing while hidden.
        app.view.state.active_workspace = Some(visible);
        app.view.running_workspaces = vec![visible];
        assert!(app.has_visible_pulsing_indicator());
        app.dirty = false;
        app.tick(hidden_start + WORKSPACE_PULSE_STEP * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(
            app.dirty,
            "visible active running workspace resumes redraws"
        );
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

        // A blink toggle inside the same pulse step dirties without advancing the pulse.
        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[2]);
        assert!(!app.blink_visible);
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 4);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[4]);
        assert!(!app.blink_visible, "pulse step must not reset blink");
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 4 + Duration::from_millis(99));
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[4]);
        assert!(!app.blink_visible);
        assert!(!app.dirty, "between pulse steps and before blink deadline");

        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL * 2);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[5]);
        assert!(app.blink_visible, "blink keeps its own 500 ms schedule");
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + WORKSPACE_PULSE_STEP * 6);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[6]);
        assert!(app.blink_visible);
        assert!(app.dirty);

        app.dirty = false;
        app.tick(start + CURSOR_BLINK_INTERVAL * 3);
        assert_eq!(app.workspace_pulse_level, WORKSPACE_PULSE_LEVELS[7]);
        assert!(!app.blink_visible);
        assert!(app.dirty);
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
                    Some(i18n::t(Lang::En, "error.startup_command_too_long"))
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
                    Some(i18n::t(Lang::Ru, "error.startup_command_too_long"))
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
        let (visible, max_scroll) = help_scroll_limits(app.lang(), &layout);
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
        for _ in 0..20 {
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

    #[test]
    fn help_scrollbar_is_clickable_and_draggable_with_the_mouse() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_help();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let track = help_scrollbar_track(app.lang(), &layout).expect("help scrollbar track");
        let (_, max_scroll) = help_scroll_limits(app.lang(), &layout);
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

        // Settings dialog hints are paged to the dialog width; click and wheel navigate them.
        app.open_settings();
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let dialog_width = layout.hint.width;
        let hints = hints_for(HintContext::Settings, app.lang(), &prefix);
        let pages = hint_pages(&hints, usize::from(dialog_width));
        assert!(pages.len() > 1);
        let span = crate::client::hints::hint_page_span(&hints, &pages[0]);
        let shift = (usize::from(dialog_width) - span) / 2;
        let ellipsis_col = layout.hint.x + u16::try_from(shift + span - 1).expect("col");
        assert_eq!(app.hint_page_for(HintContext::Settings, dialog_width), 0);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                ellipsis_col,
                layout.hint.y,
            ),
        );
        assert_eq!(app.hint_page_for(HintContext::Settings, dialog_width), 1);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::WheelUp, None, ellipsis_col, layout.hint.y),
        );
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
    fn settings_tooltip_requires_hover_delay_or_question_key() {
        use crate::client::settings::{FIELD_DEFAULT_SHELL, FIELD_LANGUAGE, FIELD_ON_CLOSE};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.open_settings();
        // Opening the screen no longer shows the tooltip automatically on focus.
        assert_eq!(settings_form(&app).tooltip_field(), None);

        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();

        // Hovering a row arms a 250 ms delay; the tooltip is still hidden before it elapses.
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
        assert_eq!(settings_form(&app).tooltip_field(), None);
        let deadline = settings_form(&app)
            .tooltip_deadline()
            .expect("pending hover");
        app.tick(deadline - Duration::from_millis(1));
        assert_eq!(settings_form(&app).tooltip_field(), None);
        app.dirty = false;
        app.tick(deadline);
        assert_eq!(settings_form(&app).tooltip_field(), Some(FIELD_ON_CLOSE));
        assert!(app.dirty);

        // Moving off the rows hides and cancels a pending delay.
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 0, 0));
        assert_eq!(settings_form(&app).hovered_field, None);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Move,
                None,
                rows[FIELD_ON_CLOSE].x + 1,
                rows[FIELD_ON_CLOSE].y,
            ),
        );
        let cancelled = settings_form(&app)
            .tooltip_deadline()
            .expect("pending hover");
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 0, 0));
        app.tick(cancelled);
        assert_eq!(settings_form(&app).tooltip_field(), None);

        // Switching rows directly hides the old tooltip and restarts the delay.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Move,
                None,
                rows[FIELD_ON_CLOSE].x + 1,
                rows[FIELD_ON_CLOSE].y,
            ),
        );
        let first = settings_form(&app)
            .tooltip_deadline()
            .expect("pending hover");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Move,
                None,
                rows[FIELD_DEFAULT_SHELL].x + 1,
                rows[FIELD_DEFAULT_SHELL].y,
            ),
        );
        let second = settings_form(&app)
            .tooltip_deadline()
            .expect("pending hover");
        app.tick(first);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        app.tick(second);
        assert_eq!(
            settings_form(&app).tooltip_field(),
            Some(FIELD_DEFAULT_SHELL)
        );

        // Keyboard navigation hides hover state and shows nothing until `?` is pressed.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).hovered_field, None);
        assert_eq!(settings_form(&app).active_field, FIELD_DEFAULT_SHELL);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        press_key(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert_eq!(
            settings_form(&app).tooltip_field(),
            Some(FIELD_DEFAULT_SHELL)
        );
        // Pressing `?` again hides it; navigating to another field also hides it.
        press_key(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        press_key(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert_eq!(
            settings_form(&app).tooltip_field(),
            Some(FIELD_DEFAULT_SHELL)
        );
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_ne!(settings_form(&app).active_field, FIELD_DEFAULT_SHELL);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        // `?` does not insert text into an active field and works on any focused field.
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_LANGUAGE);
        press_key(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert_eq!(settings_form(&app).tooltip_field(), Some(FIELD_LANGUAGE));
        // Shift+/ produces the same `?` chord when the backend reports the shifted key code.
        press_key(&mut app, KeyCode::Char('/'), KeyModifiers::SHIFT);
        assert_eq!(settings_form(&app).tooltip_field(), None);
        press_key(&mut app, KeyCode::Char('/'), KeyModifiers::SHIFT);
        assert_eq!(settings_form(&app).tooltip_field(), Some(FIELD_LANGUAGE));

        // Hovering a different row discards the keyboard tooltip immediately; once the hover
        // tooltip is shown, leaving the row hides it without bringing the old tooltip back.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Move,
                None,
                rows[FIELD_ON_CLOSE].x + 1,
                rows[FIELD_ON_CLOSE].y,
            ),
        );
        assert_eq!(settings_form(&app).tooltip_field(), None);
        let hover_deadline = settings_form(&app)
            .tooltip_deadline()
            .expect("pending hover");
        app.tick(hover_deadline);
        assert_eq!(settings_form(&app).tooltip_field(), Some(FIELD_ON_CLOSE));
        send_mouse(&mut app, mouse(MouseKindDto::Move, None, 0, 0));
        assert_eq!(settings_form(&app).tooltip_field(), None);
        app.tick(hover_deadline + Duration::from_secs(1));
        assert_eq!(settings_form(&app).tooltip_field(), None);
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

        // Mouse: outside click keeps the dialog open, No cancels, Yes accepts.
        let sent_before = transport.sent.borrow().len();
        open(&mut app);
        send_mouse(
            &mut app,
            mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0),
        );
        assert!(matches!(app.dialog, Some(DialogState::Confirm(_))));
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
