//! Client-side application state: viewports, prefix handling, menus, dialogs, toasts and
//! input routing.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::config::{Config, Lang};
use crate::i18n;
use crate::input::{
    PrefixAction, PrefixMachine, PrefixOutcome, key_event_to_chord, mouse_event_to_input,
    parse_chord,
};
use crate::layout::{self, Hit};
use crate::model::{Axis, PaneId, Pos};
use crate::protocol::{
    CellWire, ClientMsg, Command, CursorView, DeltaBody, ErrorCode, InputEvent, KeyChord, LineView,
    Mods, MouseButtonDto, MouseInput, MouseKindDto, MouseReporting, PaneDelta, PaneModes,
    ServerMsg, SessionView, Toast, ToastLevel,
};
use crate::terminal::extract::{DEFAULT_BG, DEFAULT_FG};
use crate::terminal::{MIN_COLS, MIN_ROWS};
use crate::theme;

use super::clipboard::ClipboardOps;
use super::connect::Conn;
use super::dialogs::{
    DialogState, NewWorkspaceDialog, RenameDialog, RenameTarget, TextInput, dialog_layout,
};
use super::menu::{
    DialogKind, MenuAction, MenuContext, MenuKind, MenuState, build_menu, menu_size,
};
use super::overlays::{rect_contains, toast_layout};
use super::settings::{self, SettingsForm, SettingsValue};

/// Prefix chord used when the configured one cannot be parsed.
pub const DEFAULT_PREFIX: &str = "C-b";
/// Maximum number of toasts kept on screen.
pub const MAX_TOASTS: usize = 4;
/// Lifetime of an info or warning toast.
pub const TOAST_TTL: Duration = Duration::from_secs(4);
/// Lifetime of an error toast.
pub const TOAST_ERROR_TTL: Duration = Duration::from_secs(8);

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

/// A blank cell used for padding.
pub fn blank_cell() -> CellWire {
    CellWire(" ".to_string(), DEFAULT_FG, DEFAULT_BG, 0)
}

/// Chrome colors derived from the view's configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub active_border: Color,
    pub inactive_border: Color,
}

impl Theme {
    pub fn from_config(config: &Config) -> Theme {
        Theme {
            active_border: theme_color(
                &config.active_border,
                "active_border",
                Color::Rgb(0x00, 0xCD, 0xCD),
            ),
            inactive_border: theme_color(
                &config.inactive_border,
                "inactive_border",
                Color::Rgb(0x7F, 0x7F, 0x7F),
            ),
        }
    }
}

fn theme_color(value: &str, field: &'static str, fallback: Color) -> Color {
    match theme::parse_color(value) {
        Some(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        None => {
            tracing::warn!(color = value, field, "invalid theme color; using fallback");
            fallback
        }
    }
}

/// How long a toast of the given level stays visible.
pub fn toast_ttl(level: ToastLevel) -> Duration {
    match level {
        ToastLevel::Info | ToastLevel::Warn => TOAST_TTL,
        ToastLevel::Error => TOAST_ERROR_TTL,
    }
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
    pub has_selection: bool,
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
            has_selection: delta.has_selection,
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
        self.has_selection = delta.has_selection;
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
    pub dialog: Option<DialogState>,
    pub theme: Theme,
    /// Configuration sent with the last save while waiting for the server's matching View.
    pub pending_config: Option<Config>,
    /// System clipboard operations (replaced with fakes in tests).
    pub clipboard: ClipboardOps,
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
        ClientApp {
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
            dialog: None,
            theme,
            pending_config: None,
            clipboard: ClipboardOps::default(),
            transport,
        }
    }

    pub fn lang(&self) -> Lang {
        self.view.config.language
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
            ServerMsg::ClipboardSet { text } => match (self.clipboard.copy)(&text) {
                Ok(()) => {
                    tracing::debug!(
                        len = text.len(),
                        "clipboard text copied to the OS clipboard"
                    );
                }
                Err(error) => {
                    tracing::error!(error = %error, "failed to copy clipboard text");
                    let message = i18n::t(self.lang(), "error.clipboard_copy_failed").to_string();
                    self.push_toast(Toast {
                        level: ToastLevel::Error,
                        message,
                    });
                }
            },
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
        self.pending_config = None;
        self.refresh_config();
        self.dirty = true;
    }

    fn apply_view(&mut self, view: SessionView) {
        let live = active_tab_panes(&view);
        let pending_applied = self.pending_config.as_ref() == Some(&view.config);
        self.view = view;
        self.viewports.retain(|pane, _| live.contains(pane));
        self.pending_resync.retain(|pane| live.contains(pane));
        // Any layout change invalidates an open menu.
        self.menu = None;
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

    /// Applies a terminal event (key, paste, resize, focus, mouse).
    pub fn handle_term(&mut self, event: Event) {
        match event {
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    return;
                }
                let chord = key_event_to_chord(&key);
                if is_settings_key(&chord) {
                    // F2 / Ctrl+, opens the settings screen unless another dialog is already
                    // open (then the key is ignored).
                    if self.dialog.is_none() {
                        self.open_settings();
                    }
                    return;
                }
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
                if self.dialog.is_some() {
                    self.handle_dialog_mouse(input);
                } else if self.menu.is_some() {
                    self.handle_menu_mouse(input);
                } else {
                    self.handle_mouse(input);
                }
            }
            Event::Paste(text) => {
                if self.dialog.is_some() {
                    self.handle_dialog_paste(&text);
                } else if self.menu.is_some() {
                    // Menus ignore pastes.
                } else if !text.is_empty() && self.view.focused.is_some() {
                    self.send(ClientMsg::Input(InputEvent::Paste { pane: None, text }));
                }
            }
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
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: true }));
                }
            }
            Event::FocusLost => {
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: false }));
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        let chord = key_event_to_chord(&key);

        match self.prefix.on_key(&chord) {
            PrefixOutcome::PrefixPressed => {
                self.dirty = true;
            }
            PrefixOutcome::ForwardToTerminal => {
                if self.view.focused.is_some() {
                    self.send(ClientMsg::Input(InputEvent::Key(chord)));
                }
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
            PrefixAction::ClosePane => {
                if let Some(pane) = self.view.focused {
                    self.send(ClientMsg::Command(Command::ClosePane { pane }));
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
            PrefixAction::CopySelection => {
                if let Some(pane) = self.view.focused {
                    self.send(ClientMsg::Command(Command::CopySelection { pane }));
                }
            }
            PrefixAction::Detach => {
                self.send(ClientMsg::Detach);
                self.should_quit = Some(ExitReason::Detached);
            }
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
                if matches!(hit, Hit::TabAdd) {
                    self.open_menu(MenuKind::TabsAdd, Pos { x: m.col, y: m.row });
                    return;
                }
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
            _ => {
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
        }
    }

    /// Whether mouse events inside `pane` belong to the local terminal (selection, scrollback,
    /// content menu): mouse reporting is off or Alt is held.
    fn content_mouse_is_local(&self, pane: PaneId, alt: bool) -> bool {
        let reporting = self
            .viewports
            .get(&pane)
            .map(|viewport| viewport.modes.mouse_reporting)
            .unwrap_or(MouseReporting::Off);
        reporting == MouseReporting::Off || alt
    }

    /// Motion events are only forwarded to applications that enabled motion reporting (1003);
    /// crossterm emits them for every pointer movement.
    fn handle_mouse_move(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        if let Hit::PaneContent { pane, .. } = hit
            && self
                .viewports
                .get(&pane)
                .is_some_and(|viewport| viewport.modes.mouse_reporting == MouseReporting::Motion)
        {
            self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
        }
    }

    /// Right click inside pane content opens the content menu only when the event is local;
    /// otherwise it belongs to the application inside the pane and is forwarded.
    fn handle_right_click(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        if let Hit::PaneContent { pane, .. } = hit {
            if self.content_mouse_is_local(pane, m.mods.alt) {
                self.open_menu(MenuKind::PaneContent { pane }, Pos { x: m.col, y: m.row });
            } else {
                self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
            }
            return;
        }
        self.open_context_menu(m);
    }

    fn open_context_menu(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        let kind = match hit {
            Hit::PaneBorder {
                pane,
                floating: true,
                ..
            }
            | Hit::FloatingHeader { pane } => Some(MenuKind::FloatingPane { pane }),
            Hit::PaneBorder {
                pane,
                floating: false,
                ..
            } => Some(MenuKind::PaneBorder { pane }),
            Hit::Tab(tab) => Some(MenuKind::Tab { tab }),
            Hit::TabAdd => Some(MenuKind::TabsAdd),
            Hit::TabBarEmpty => Some(MenuKind::TabBarEmpty),
            Hit::SidebarEmpty => Some(MenuKind::SidebarEmpty),
            Hit::SidebarItem(workspace) => Some(MenuKind::SidebarWorkspace { workspace }),
            Hit::WorkspaceEmpty { .. } => Some(MenuKind::WorkspaceEmpty {
                at: Pos { x: m.col, y: m.row },
            }),
            Hit::PaneContent { .. }
            | Hit::Divider { .. }
            | Hit::TabClose(_)
            | Hit::FloatingButton { .. }
            | Hit::Outside => None,
        };
        if let Some(kind) = kind {
            self.open_menu(kind, Pos { x: m.col, y: m.row });
        }
    }

    /// Opens a context menu anchored at `anchor`, placed so it never covers pane content.
    pub fn open_menu(&mut self, kind: MenuKind, anchor: Pos) {
        self.prefix.cancel();
        let focused_tiled = self.view.focused.filter(|pane| {
            self.view
                .layout
                .panes
                .iter()
                .any(|layout| layout.pane == *pane && !layout.floating)
        });
        let has_selection = match kind {
            MenuKind::PaneContent { pane } => self
                .viewports
                .get(&pane)
                .is_some_and(|viewport| viewport.has_selection),
            _ => false,
        };
        let ctx = MenuContext {
            focused_tiled,
            has_selection,
        };
        let items = build_menu(&kind, self.lang(), &ctx);
        if items.is_empty() {
            return;
        }
        let size = menu_size(&items);
        let screen = layout::Rect::new(0, 0, self.size.0, self.size.1);
        let forbidden: Vec<layout::Rect> = self
            .view
            .layout
            .panes
            .iter()
            .map(|pane| pane.content)
            .filter(|rect| !rect.is_empty())
            .collect();
        let placed = layout::place_menu(anchor, size, screen, &forbidden);
        let rect = Rect::new(placed.x, placed.y, placed.w, placed.h);
        self.menu = Some(MenuState::new(kind, items, rect));
        self.dialog = None;
        self.dirty = true;
    }

    fn activate_highlighted_menu_item(&mut self) {
        let action = self.menu.as_ref().and_then(MenuState::activate_selected);
        if let Some(action) = action {
            self.menu = None;
            self.perform_menu_action(action);
        }
    }

    fn perform_menu_action(&mut self, action: MenuAction) {
        self.dirty = true;
        match action {
            MenuAction::Command(command) => self.send(ClientMsg::Command(command)),
            MenuAction::OpenDialog(kind) => self.open_dialog(kind),
            MenuAction::Paste { pane } => self.paste_from_clipboard(pane),
            MenuAction::Detach => {
                self.send(ClientMsg::Detach);
                self.should_quit = Some(ExitReason::Detached);
            }
        }
    }

    /// Content-menu Paste: reads the OS clipboard and sends it to `pane`.
    fn paste_from_clipboard(&mut self, pane: PaneId) {
        match (self.clipboard.paste)() {
            Ok(Some(text)) if !text.is_empty() => {
                self.send(ClientMsg::Input(InputEvent::Paste {
                    pane: Some(pane),
                    text,
                }));
            }
            Ok(_) => {
                let message = i18n::t(self.lang(), "toast.clipboard_empty").to_string();
                self.push_toast(Toast {
                    level: ToastLevel::Info,
                    message,
                });
            }
            Err(error) => {
                tracing::error!(error = %error, "failed to read the OS clipboard");
                let message = i18n::t(self.lang(), "error.clipboard_paste_failed").to_string();
                self.push_toast(Toast {
                    level: ToastLevel::Error,
                    message,
                });
            }
        }
    }

    fn handle_menu_key(&mut self, key: &KeyEvent) {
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
            KeyCode::Enter => self.activate_highlighted_menu_item(),
            KeyCode::Char(' ')
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.activate_highlighted_menu_item();
            }
            _ => {}
        }
    }

    fn handle_menu_mouse(&mut self, m: MouseInput) {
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
                let index = self
                    .menu
                    .as_ref()
                    .and_then(|menu| menu.item_at(m.col, m.row));
                match index {
                    Some(index) => {
                        let action = self
                            .menu
                            .as_ref()
                            .and_then(|menu| menu.items.get(index))
                            .filter(|item| item.enabled)
                            .map(|item| item.action.clone());
                        if let Some(action) = action {
                            self.menu = None;
                            self.perform_menu_action(action);
                        }
                    }
                    None => {
                        self.menu = None;
                        self.dirty = true;
                    }
                }
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Right)) => {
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
                    input: TextInput::new(ws.name.clone()),
                    error: None,
                })
            }
            DialogKind::RenameTab(id) => {
                let Some(tab) = self
                    .view
                    .state
                    .active_workspace()
                    .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == id))
                else {
                    return;
                };
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Tab(id),
                    input: TextInput::new(tab.title.clone().unwrap_or_default()),
                    error: None,
                })
            }
            DialogKind::RenamePane(id) => {
                let Some(pane) = self
                    .view
                    .state
                    .active_tab()
                    .and_then(|tab| tab.panes.get(&id))
                else {
                    return;
                };
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Pane(id),
                    input: TextInput::new(pane.title.clone().unwrap_or_default()),
                    error: None,
                })
            }
        };
        self.menu = None;
        self.dialog = Some(dialog);
        self.dirty = true;
    }

    /// Opens the modal settings screen from the current configuration (closing any menu).
    pub fn open_settings(&mut self) {
        self.prefix.cancel();
        self.menu = None;
        self.pending_config = None;
        self.dialog = Some(DialogState::Settings(SettingsForm::from_config(
            &self.view.config,
        )));
        self.dirty = true;
    }

    fn close_dialog(&mut self) {
        self.dialog = None;
        self.pending_config = None;
        self.dirty = true;
    }

    fn handle_dialog_key(&mut self, key: &KeyEvent) {
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            self.handle_settings_key(key);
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
                if let Some(DialogState::NewWorkspace(dialog)) = self.dialog.as_mut() {
                    dialog.active_field = usize::from(dialog.active_field == 0);
                }
                self.dirty = true;
                return;
            }
            _ => {}
        }

        let blocked = key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
            || key.modifiers.contains(KeyModifiers::SUPER);
        let mut edited = false;
        let mut moved = false;
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        match key.code {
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

    fn handle_settings_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.close_dialog();
                return;
            }
            KeyCode::Enter => {
                self.submit_settings();
                return;
            }
            _ => {}
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let sup = key.modifiers.contains(KeyModifiers::SUPER);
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
                let active_toggle = form
                    .fields
                    .get(form.active_field)
                    .is_some_and(SettingsValue::is_toggle);
                if active_toggle {
                    let active = form.active_field;
                    form.toggle_field(active);
                    changed = true;
                } else if let Some(input) = form.active_text_mut() {
                    if forward {
                        input.right();
                    } else {
                        input.left();
                    }
                    navigated = true;
                }
            }
            KeyCode::Char(' ') if !ctrl && !alt && !sup => {
                if form.toggle_active() {
                    changed = true;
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

    fn handle_dialog_paste(&mut self, text: &str) {
        let mut changed = false;
        if let Some(dialog) = self.dialog.as_mut()
            && let Some(input) = dialog.active_input_mut()
        {
            input.insert_str(text);
            dialog.clear_error();
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
    }

    fn handle_dialog_mouse(&mut self, m: MouseInput) {
        if m.kind != MouseKindDto::Down || m.button != Some(MouseButtonDto::Left) {
            return;
        }
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let layout = dialog_layout(dialog, self.lang(), self.size);
        if rect_contains(layout.save, m.col, m.row) {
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
                form.toggle_field(index);
                form.clear_error();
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
            DialogState::Rename(mut rename) => {
                let text = rename.input.value.trim().to_string();
                match rename.target {
                    RenameTarget::Workspace(id) => {
                        if text.is_empty() {
                            rename.error = Some(i18n::t(lang, "error.name_required").to_string());
                            self.dialog = Some(DialogState::Rename(rename));
                            self.dirty = true;
                            return;
                        }
                        self.send(ClientMsg::Command(Command::RenameWorkspace {
                            workspace: id,
                            name: text,
                        }));
                    }
                    RenameTarget::Tab(id) => {
                        let title = if text.is_empty() { None } else { Some(text) };
                        self.send(ClientMsg::Command(Command::RenameTab { tab: id, title }));
                    }
                    RenameTarget::Pane(id) => {
                        let title = if text.is_empty() { None } else { Some(text) };
                        self.send(ClientMsg::Command(Command::RenamePane { pane: id, title }));
                    }
                }
            }
            DialogState::Settings(_) => {}
        }
        self.dirty = true;
    }
}

fn is_settings_key(chord: &KeyChord) -> bool {
    if chord.mods.alt || chord.mods.super_key {
        return false;
    }
    match chord.code {
        crate::protocol::KeyCodeDto::F(2) => true,
        crate::protocol::KeyCodeDto::Char(',') => chord.mods.ctrl,
        _ => false,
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

/// Returns `true` when a rename dialog's target still exists in the view.
fn dialog_target_exists(dialog: &DialogState, view: &SessionView) -> bool {
    let DialogState::Rename(rename) = dialog else {
        return true;
    };
    match rename.target {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::layout::{PaneLayout, compute_layout};
    use crate::model::ops;
    use crate::model::{PersistedState, TabId};
    use crate::protocol::{CursorShapeView, LineUpdate, PaneRuntimeView, SessionView};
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
            focused: Some(3),
            layout,
        }
    }

    fn cell(symbol: &str) -> CellWire {
        CellWire(symbol.to_string(), DEFAULT_FG, DEFAULT_BG, 0)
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
            has_selection: false,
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
            has_selection: false,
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

    fn crossterm_button(button: MouseButtonDto) -> crossterm::event::MouseButton {
        match button {
            MouseButtonDto::Left => crossterm::event::MouseButton::Left,
            MouseButtonDto::Right => crossterm::event::MouseButton::Right,
            MouseButtonDto::Middle => crossterm::event::MouseButton::Middle,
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
    fn view_closes_menu_and_keeps_valid_dialog() {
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

        app.handle_server(ServerMsg::View(Box::new(session_view("C-b", TEST_SIZE))));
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

        // The key following the prefix is consumed by the prefix handler; `z` is unbound.
        press_char(&mut app, 'z');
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

        // Paste is dropped without focus.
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
    fn settings_keys_open_and_cancel_the_settings_dialog() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        // F2 opens the settings screen; it is client-side only.
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        assert!(transport.sent.borrow().is_empty());
        // F2 while a dialog is open is ignored.
        let before = app.dialog.clone();
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
        assert_eq!(app.dialog, before);

        // Esc cancels without sending anything.
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(transport.sent.borrow().is_empty());

        // Ctrl+, also opens the settings screen.
        press_key(&mut app, KeyCode::Char(','), KeyModifiers::CONTROL);
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
        // The dialog swallows normal keys and prefix keys.
        press_char(&mut app, 'x');
        press_prefix(&mut app);
        press_key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(transport.sent.borrow().is_empty());

        // A plain comma is not a settings key and goes to the focused pane.
        press_key(&mut app, KeyCode::Char(','), KeyModifiers::NONE);
        assert!(app.dialog.is_none());
        assert_eq!(transport.sent.borrow().len(), 1);

        // F2 with a menu open closes the menu and opens the settings screen.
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
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
        assert!(app.menu.is_none());
        assert!(matches!(app.dialog, Some(DialogState::Settings(_))));
    }

    #[test]
    fn settings_navigation_and_validation_errors() {
        use crate::client::settings::{
            FIELD_ACTIVE_BORDER, FIELD_LANGUAGE, FIELD_MIN_PANE_WIDTH, FIELD_PREFIX,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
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
        assert_eq!(settings_form(&app).active_field, 9);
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

        // Invalid border color is reported on the active_border field.
        for _ in 0..(FIELD_ACTIVE_BORDER - FIELD_MIN_PANE_WIDTH) {
            press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, FIELD_ACTIVE_BORDER);
        clear_active_text(&mut app);
        type_text(&mut app, "neon");
        press_key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let (field, message) = settings_form(&app).error.clone().expect("color error");
        assert_eq!(field, FIELD_ACTIVE_BORDER);
        assert_eq!(message, i18n::t(Lang::En, "settings.error_color"));
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn settings_save_sends_config_and_matching_view_applies_it() {
        use crate::client::settings::{
            FIELD_ACTIVE_BORDER, FIELD_LANGUAGE, FIELD_SHOW_PATHS, FIELD_SIDEBAR_WIDTH,
        };
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);

        // Language: Space toggles English -> Русский on the first field.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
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
        // show_paths toggles with Space or Right.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_SHOW_PATHS);
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[FIELD_SHOW_PATHS],
            SettingsValue::Bool(false)
        );
        // Active border color.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(settings_form(&app).active_field, FIELD_ACTIVE_BORDER);
        clear_active_text(&mut app);
        type_text(&mut app, "lightblue");
        // Up from active_border back to prefix, change C-b to C-a.
        for _ in 0..(FIELD_ACTIVE_BORDER - 2) {
            press_key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        }
        assert_eq!(settings_form(&app).active_field, 2);
        clear_active_text(&mut app);
        type_text(&mut app, " C-a ");
        assert_eq!(settings_form(&app).text(2).expect("prefix").value, " C-a ");

        let expected = Config {
            language: Lang::Ru,
            prefix: "C-a".to_string(),
            sidebar_width: 30,
            show_paths: false,
            active_border: "lightblue".to_string(),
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
            app.theme.active_border,
            Color::Rgb(0x5C, 0x5C, 0xFF),
            "lightblue resolves to ANSI bright blue"
        );
        assert_eq!(app.prefix_chord, parse_chord("C-a").expect("chord"));
    }

    #[test]
    fn settings_error_toast_clears_pending_and_keeps_dialog_open() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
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
    fn settings_mouse_click_toggles_marks_and_saves() {
        use crate::client::settings::{FIELD_LANGUAGE, FIELD_SHOW_PATHS, FIELD_SIDEBAR_WIDTH};
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
        let layout = dialog_layout(app.dialog.as_ref().expect("dialog"), app.lang(), app.size);
        let rows = layout
            .settings
            .as_ref()
            .expect("settings layout")
            .rows
            .clone();
        assert_eq!(rows.len(), 10);

        // Click the language row: it becomes active and toggles to Russian.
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
        assert_eq!(
            settings_form(&app).fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::Ru)
        );
        // Click the show_paths row: toggles to false.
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

        // Click Save: sends the config derived from the toggles (language=ru, show_paths=false).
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
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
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
    fn settings_selected_language_cleared_on_cancel_and_snapshot() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        press_key(&mut app, KeyCode::F(2), KeyModifiers::NONE);
        // Toggle language twice with Left/Right and Space then cancel with Esc.
        press_key(&mut app, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::Ru)
        );
        press_key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).fields[0],
            SettingsValue::Language(Lang::En)
        );
        // Toggle on_close with Space and show_paths with Right.
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_key(&mut app, KeyCode::Down, KeyModifiers::NONE); // min width (text)
        press_key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        // Space in a text field inserts a space.
        press_key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        assert_eq!(
            settings_form(&app).text(3).expect("min width").value,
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
    fn paste_resize_and_focus_are_forwarded() {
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
        assert_eq!(sent.len(), 4, "move events are ignored in M1");
        assert!(
            matches!(&sent[0], ClientMsg::Input(InputEvent::Paste { pane: None, text }) if text == "echo hi\n")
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
    fn right_click_on_pane_border_opens_menu_that_never_covers_content() {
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
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
        let content = app.view.layout.panes[0].content;
        let content_ui = Rect::new(content.x, content.y, content.w, content.h);
        assert!(
            !ui_intersects(menu.rect, content_ui),
            "menu {:?} must not cover content {:?}",
            menu.rect,
            content_ui
        );
        assert!(transport.sent.borrow().is_empty(), "menu is client-side");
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
    fn right_click_on_pane_content_opens_menu_only_when_local() {
        // Mouse reporting off: right click is local and opens the content menu client-side.
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let content = app.view.layout.panes[0].content;
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                content.x + 1,
                content.y + 1,
            ),
        );
        let menu = app.menu.clone().expect("content menu open");
        assert_eq!(menu.kind, MenuKind::PaneContent { pane: 3 });
        let labels: Vec<&str> = menu.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, vec!["Copy", "Paste"]);
        assert!(
            !menu.items[0].enabled,
            "Copy is disabled without a selection"
        );
        assert!(menu.items[1].enabled, "Paste is always enabled");
        assert_eq!(
            menu.items[0].action,
            MenuAction::Command(Command::CopySelection { pane: 3 })
        );
        assert_eq!(menu.items[1].action, MenuAction::Paste { pane: 3 });
        assert!(transport.sent.borrow().is_empty(), "menu is client-side");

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

            // Alt override: right click stays local and opens the content menu.
            let transport = RecordingTransport::default();
            let mut app = app_with(&transport);
            set_mouse_reporting(&mut app, 3, reporting);
            send_mouse(&mut app, right_click_with_alt(content.x + 1, content.y + 1));
            let menu = app.menu.as_ref().expect("content menu open with Alt");
            assert_eq!(menu.kind, MenuKind::PaneContent { pane: 3 });
            assert!(transport.sent.borrow().is_empty(), "{reporting:?}");
        }
    }

    #[test]
    fn content_menu_copy_enables_with_selection_and_prefix_y_copies() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let content = app.view.layout.panes[0].content;
        // A full delta with has_selection = true enables Copy and selects it first.
        let mut delta = full_delta(3, 2, content.w, content.h, &["h", "i"]);
        delta.has_selection = true;
        app.handle_server(ServerMsg::Pane(Box::new(delta)));
        assert!(app.viewports[&3].has_selection);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                content.x + 1,
                content.y + 1,
            ),
        );
        let menu = app.menu.clone().expect("content menu open");
        assert!(menu.items[0].enabled);
        assert_eq!(menu.selected, 0);
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::CopySelection { pane: 3 }))
        );

        // A partial delta with has_selection = false disables Copy again.
        let mut clear = partial_delta(3, 3, content.w, content.h, &[]);
        clear.has_selection = false;
        app.handle_server(ServerMsg::Pane(Box::new(clear)));
        assert!(!app.viewports[&3].has_selection);
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                content.x + 1,
                content.y + 1,
            ),
        );
        let menu = app.menu.clone().expect("content menu open");
        assert!(!menu.items[0].enabled);
        assert_eq!(
            menu.selected, 1,
            "the first enabled item (Paste) is preselected"
        );
        app.handle_term(Event::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)));

        // Prefix y copies from the focused pane and does nothing without focus.
        let before = transport.sent.borrow().len();
        press_prefix(&mut app);
        press_char(&mut app, 'y');
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::CopySelection { pane: 3 }))
        );
        assert_eq!(transport.sent.borrow().len(), before + 1);
        app.view.focused = None;
        press_prefix(&mut app);
        press_char(&mut app, 'y');
        assert_eq!(transport.sent.borrow().len(), before + 1);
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

    #[derive(Default)]
    struct FakeClipboard {
        copy_result: Option<Result<(), String>>,
        copy_calls: Vec<String>,
        paste_result: Option<Result<Option<String>, String>>,
        paste_calls: usize,
    }

    thread_local! {
        static FAKE_CLIPBOARD: RefCell<FakeClipboard> = RefCell::new(FakeClipboard::default());
    }

    fn fake_copy(text: &str) -> Result<(), String> {
        FAKE_CLIPBOARD.with(|cell| {
            let mut fake = cell.borrow_mut();
            fake.copy_calls.push(text.to_string());
            fake.copy_result.clone().unwrap_or(Ok(()))
        })
    }

    fn fake_paste() -> Result<Option<String>, String> {
        FAKE_CLIPBOARD.with(|cell| {
            let mut fake = cell.borrow_mut();
            fake.paste_calls += 1;
            fake.paste_result.clone().unwrap_or(Ok(None))
        })
    }

    fn install_fake_clipboard(app: &mut ClientApp) {
        FAKE_CLIPBOARD.with(|cell| *cell.borrow_mut() = FakeClipboard::default());
        app.clipboard = crate::client::clipboard::ClipboardOps {
            copy: fake_copy,
            paste: fake_paste,
        };
    }

    #[test]
    fn clipboard_set_copies_to_os_clipboard_and_reports_failures() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        install_fake_clipboard(&mut app);
        app.handle_server(ServerMsg::ClipboardSet {
            text: "copied text".to_string(),
        });
        FAKE_CLIPBOARD.with(|cell| {
            let fake = cell.borrow();
            assert_eq!(fake.copy_calls, vec!["copied text".to_string()]);
        });
        assert!(app.toasts.is_empty(), "successful copy is silent");

        FAKE_CLIPBOARD.with(|cell| {
            cell.borrow_mut().copy_result = Some(Err("denied".to_string()));
        });
        app.handle_server(ServerMsg::ClipboardSet {
            text: "again".to_string(),
        });
        FAKE_CLIPBOARD.with(|cell| {
            assert_eq!(cell.borrow().copy_calls.len(), 2);
        });
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].toast.level, ToastLevel::Error);
        assert_eq!(
            app.toasts[0].toast.message,
            i18n::t(Lang::En, "error.clipboard_copy_failed")
        );
    }

    #[test]
    fn content_menu_paste_reads_clipboard_and_handles_empty_and_errors() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        install_fake_clipboard(&mut app);
        let content = app.view.layout.panes[0].content;
        let open_content_menu = |app: &mut ClientApp| {
            send_mouse(
                app,
                mouse(
                    MouseKindDto::Down,
                    Some(MouseButtonDto::Right),
                    content.x + 1,
                    content.y + 1,
                ),
            );
            assert!(matches!(
                app.menu.as_ref().map(|menu| menu.kind),
                Some(MenuKind::PaneContent { pane: 3 })
            ));
        };

        // Non-empty clipboard text -> Paste input targeting the menu's pane.
        FAKE_CLIPBOARD.with(|cell| {
            cell.borrow_mut().paste_result = Some(Ok(Some("hello\nworld".to_string())));
        });
        open_content_menu(&mut app);
        // Copy is disabled, so the first enabled item is Paste.
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(app.menu.is_none());
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Input(InputEvent::Paste {
                pane: Some(3),
                text: "hello\nworld".to_string(),
            }))
        );
        assert!(app.toasts.is_empty());

        // Empty clipboard (None and empty string) -> localized info toast, nothing sent.
        let sent_before = transport.sent.borrow().len();
        for result in [Ok(None), Ok(Some(String::new()))] {
            FAKE_CLIPBOARD.with(|cell| {
                cell.borrow_mut().paste_result = Some(result.clone());
            });
            open_content_menu(&mut app);
            app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
            let last = app.toasts.last().expect("toast");
            assert_eq!(last.toast.level, ToastLevel::Info);
            assert_eq!(
                last.toast.message,
                i18n::t(Lang::En, "toast.clipboard_empty")
            );
        }
        assert_eq!(transport.sent.borrow().len(), sent_before);

        // Clipboard read error -> localized error toast.
        FAKE_CLIPBOARD.with(|cell| {
            cell.borrow_mut().paste_result = Some(Err("no clipboard".to_string()));
        });
        open_content_menu(&mut app);
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        let last = app.toasts.last().expect("toast");
        assert_eq!(last.toast.level, ToastLevel::Error);
        assert_eq!(
            last.toast.message,
            i18n::t(Lang::En, "error.clipboard_paste_failed")
        );
        assert_eq!(transport.sent.borrow().len(), sent_before);
        FAKE_CLIPBOARD.with(|cell| assert_eq!(cell.borrow().paste_calls, 4));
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

        // Open again, move down three times (make floating, rename), activate with Space -> dialog opens.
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
        // Menu must stay off the pane content rect.
        let content = &app.view.layout.panes[0].content;
        let content_rect = Rect::new(content.x, content.y, content.w, content.h);
        assert!(!ui_intersects(menu.rect, content_rect));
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

    fn ui_intersects(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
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
        app.handle_term(Event::Paste("/sub".to_string()));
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
    fn rename_dialog_submits_and_allows_empty_title_for_tabs_and_panes() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        // Pane rename: prefill empty, type name.
        app.open_dialog(DialogKind::RenamePane(3));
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

        // Tab rename: empty title clears the custom title.
        let tab = app
            .view
            .state
            .active_workspace()
            .and_then(|ws| ws.active_tab)
            .expect("active tab");
        app.open_dialog(DialogKind::RenameTab(tab));
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            transport.sent.borrow().last(),
            Some(&ClientMsg::Command(Command::RenameTab { tab, title: None }))
        );

        // Workspace rename: empty name is rejected with an error.
        app.open_dialog(DialogKind::RenameWorkspace(1));
        if let Some(DialogState::Rename(rename)) = app.dialog.as_mut() {
            rename.input.clear();
        }
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        match app.dialog.as_ref() {
            Some(DialogState::Rename(rename)) => {
                assert_eq!(
                    rename.error.as_deref(),
                    Some(i18n::t(Lang::En, "error.name_required"))
                );
            }
            other => panic!("expected dialog to stay open, got {other:?}"),
        }
        app.handle_term(Event::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(transport.sent.borrow().last().is_some());
        assert_eq!(transport.sent.borrow().len(), 2);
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
        assert_eq!(menu.items.len(), 2);
        assert_eq!(menu.items[1].label, "New floating pane");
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
    fn right_click_on_floating_header_and_border_opens_floating_menu_off_content() {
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
        let labels: Vec<&str> = menu.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, vec!["Tile back", "Rename…", "Close pane"]);
        assert!(menu.rect.x + menu.rect.width <= TEST_SIZE.0);
        assert!(menu.rect.y + menu.rect.height <= TEST_SIZE.1);
        for pane in &app.view.layout.panes {
            let content = Rect::new(
                pane.content.x,
                pane.content.y,
                pane.content.w,
                pane.content.h,
            );
            assert!(
                !ui_intersects(menu.rect, content),
                "menu {:?} overlaps content {content:?}",
                menu.rect
            );
        }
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

        // Floating buttons open no menu; right click on floating content opens the content menu
        // when mouse reporting is off (it never reaches the server).
        let transport = RecordingTransport::default();
        let mut app = app_with_floating(&transport);
        let buttons = floating_layout.buttons.expect("buttons");
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                buttons.close.x,
                buttons.close.y,
            ),
        );
        assert!(app.menu.is_none());
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                floating_layout.content.x + 1,
                floating_layout.content.y + 1,
            ),
        );
        let content_menu = app.menu.as_ref().expect("floating content menu open");
        assert_eq!(content_menu.kind, MenuKind::PaneContent { pane: floating });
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
    fn clicking_a_toast_dismisses_it() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        app.push_toast(Toast {
            level: ToastLevel::Error,
            message: "boom".to_string(),
        });
        // Toast is drawn at the bottom-right of the 60x16 screen: " boom " is 6 wide.
        send_mouse(
            &mut app,
            mouse(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                TEST_SIZE.0 - 2,
                TEST_SIZE.1 - 1,
            ),
        );
        assert!(app.toasts.is_empty());
        assert!(
            transport.sent.borrow().is_empty(),
            "click on toast is swallowed"
        );
    }
}
