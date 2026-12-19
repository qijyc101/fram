//! Client-side application state: viewports, prefix handling, toasts and exit reasons.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEvent, KeyEventKind};

use crate::config::Lang;
use crate::i18n;
use crate::input::{key_event_to_chord, matches_chord, parse_chord};
use crate::model::PaneId;
use crate::protocol::{
    CellWire, ClientMsg, CursorView, DeltaBody, ErrorCode, InputEvent, KeyChord, KeyCodeDto,
    LineView, Mods, PaneDelta, PaneModes, ServerMsg, SessionView, Toast,
};
use crate::terminal::extract::{DEFAULT_BG, DEFAULT_FG};
use crate::terminal::{MIN_COLS, MIN_ROWS};

use super::connect::Conn;

/// Prefix chord used when the configured one cannot be parsed.
pub const DEFAULT_PREFIX: &str = "C-b";
/// Maximum number of toasts kept on screen.
pub const MAX_TOASTS: usize = 4;
/// Lifetime of a toast notification.
pub const TOAST_TTL: Duration = Duration::from_secs(4);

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
        code: KeyCodeDto::Char('b'),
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

/// Client application state.
pub struct ClientApp {
    pub view: SessionView,
    pub viewports: BTreeMap<PaneId, ViewportState>,
    pub prefix_pending: bool,
    pub prefix_chord: KeyChord,
    pub pending_resync: BTreeSet<PaneId>,
    pub toasts: Vec<ToastEntry>,
    pub should_quit: Option<ExitReason>,
    pub dirty: bool,
    /// Last known terminal `(cols, rows)`.
    pub size: (u16, u16),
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
        let prefix_chord = parse_chord(&view.config.prefix).unwrap_or_else(default_prefix_chord);
        ClientApp {
            view,
            viewports,
            prefix_pending: false,
            prefix_chord,
            pending_resync: BTreeSet::new(),
            toasts: Vec::new(),
            should_quit: None,
            dirty: true,
            size,
            transport,
        }
    }

    pub fn lang(&self) -> Lang {
        self.view.config.language
    }

    /// The focused pane, if it has a viewport; falls back to the first known viewport.
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.view
            .focused
            .filter(|pane| self.viewports.contains_key(pane))
            .or_else(|| self.viewports.keys().next().copied())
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
            ServerMsg::Toast(toast) => self.push_toast(toast),
            ServerMsg::ClipboardSet { text } => {
                tracing::debug!(
                    len = text.len(),
                    "clipboard update received (not supported in M0)"
                );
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
        self.refresh_prefix();
        self.dirty = true;
    }

    fn apply_view(&mut self, view: SessionView) {
        let live = known_panes(&view);
        self.view = view;
        self.viewports.retain(|pane, _| live.contains(pane));
        self.pending_resync.retain(|pane| live.contains(pane));
        self.refresh_prefix();
        self.dirty = true;
    }

    fn refresh_prefix(&mut self) {
        if let Some(chord) = parse_chord(&self.view.config.prefix) {
            self.prefix_chord = chord;
        }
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

    fn push_toast(&mut self, toast: Toast) {
        let expires_at = Instant::now() + TOAST_TTL;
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

    /// Applies a terminal event (key, paste, resize, focus).
    pub fn handle_term(&mut self, event: Event) {
        match event {
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    return;
                }
                self.handle_key(key);
            }
            Event::Paste(text) => {
                if !text.is_empty() {
                    self.send(ClientMsg::Input(InputEvent::Paste { pane: None, text }));
                }
            }
            Event::Resize(cols, rows) => {
                let cols = cols.max(MIN_COLS);
                let rows = rows.max(MIN_ROWS);
                self.size = (cols, rows);
                self.send(ClientMsg::Resize { cols, rows });
                self.dirty = true;
            }
            Event::FocusGained => {
                self.send(ClientMsg::Input(InputEvent::Focus { focused: true }));
            }
            Event::FocusLost => {
                self.send(ClientMsg::Input(InputEvent::Focus { focused: false }));
            }
            Event::Mouse(_) => {
                // Mouse-driven UI arrives in M1/M4; clicks are ignored in M0.
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        let chord = key_event_to_chord(&key);

        if self.prefix_pending {
            self.prefix_pending = false;
            self.dirty = true;
            if matches_chord(&chord, &self.prefix_chord) {
                // Prefix twice sends the prefix key itself to the terminal.
                let prefix = self.prefix_chord.clone();
                self.send(ClientMsg::Input(InputEvent::Key(prefix)));
            } else if is_detach_chord(&chord) {
                self.send(ClientMsg::Detach);
                self.should_quit = Some(ExitReason::Detached);
            }
            // Other prefix commands (tabs, splits, ...) are added in M1.
            return;
        }

        if matches_chord(&chord, &self.prefix_chord) {
            self.prefix_pending = true;
            self.dirty = true;
            return;
        }

        self.send(ClientMsg::Input(InputEvent::Key(chord)));
    }

    /// Marks the pending prefix state as expired (called by the renderer for hints).
    pub fn cancel_prefix(&mut self) {
        if self.prefix_pending {
            self.prefix_pending = false;
            self.dirty = true;
        }
    }
}

fn is_detach_chord(chord: &KeyChord) -> bool {
    matches!(chord.code, KeyCodeDto::Char('d'))
        && !chord.mods.ctrl
        && !chord.mods.alt
        && !chord.mods.super_key
}

/// All pane ids referenced by a session view (runtime panes and persisted panes).
pub fn known_panes(view: &SessionView) -> BTreeSet<PaneId> {
    let mut panes = BTreeSet::new();
    for runtime in &view.runtime {
        panes.insert(runtime.pane);
    }
    for workspace in &view.state.workspaces {
        for tab in &workspace.tabs {
            panes.extend(tab.panes.keys().copied());
            panes.extend(tab.pane_ids());
        }
    }
    panes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::PersistedState;
    use crate::protocol::{
        CursorShapeView, DeltaBody, LineUpdate, PaneRuntimeView, SessionView, ToastLevel,
    };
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

    fn session_view(prefix: &str) -> SessionView {
        let (state, _) =
            PersistedState::single_pane("ws", Path::new("/tmp/ws"), Path::new("/tmp/ws"));
        let pane_id = 3;
        SessionView {
            config: Config {
                prefix: prefix.to_string(),
                ..Config::default()
            },
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: pane_id,
                osc_title: None,
                exited: None,
            }],
            focused: Some(pane_id),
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

    fn app_with(transport: &RecordingTransport) -> ClientApp {
        let view = session_view("C-b");
        let delta = full_delta(3, 1, 10, 3, &["h", "i"]);
        ClientApp::new(view, vec![delta], Box::new(transport.clone()), (10, 3))
    }

    fn key(code: KeyCodeDto, ctrl: bool) -> KeyEvent {
        let mut modifiers = crossterm::event::KeyModifiers::NONE;
        if ctrl {
            modifiers |= crossterm::event::KeyModifiers::CONTROL;
        }
        let crossterm_code = match code {
            KeyCodeDto::Char('b') => crossterm::event::KeyCode::Char('b'),
            KeyCodeDto::Char('d') => crossterm::event::KeyCode::Char('d'),
            KeyCodeDto::Char('x') => crossterm::event::KeyCode::Char('x'),
            _ => crossterm::event::KeyCode::Null,
        };
        KeyEvent::new(crossterm_code, modifiers)
    }

    #[test]
    fn initial_viewport_comes_from_snapshot() {
        let transport = RecordingTransport::default();
        let app = app_with(&transport);
        let viewport = app.focused_viewport().expect("viewport");

        assert_eq!(viewport.cols, 10);
        assert_eq!(viewport.rows, 3);
        assert_eq!(viewport.lines.len(), 3);
        assert!(viewport.lines.iter().all(|row| row.len() == 10));
        assert_eq!(viewport.row_text(0), "hi        ");
        assert!(viewport.contains_text("hi"));
        assert_eq!(viewport.rev, 1);
    }

    #[test]
    fn partial_delta_updates_rows_and_cursor() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            2,
            10,
            3,
            &[(1, &["o", "k"])],
        ))));

        let viewport = app.focused_viewport().expect("viewport");
        assert_eq!(viewport.rev, 2);
        assert_eq!(viewport.row_text(1), "ok        ");
        assert_eq!(viewport.row_text(0), "hi        ");
        assert_eq!((viewport.cursor.row, viewport.cursor.col), (1, 2));
        assert_eq!(viewport.cursor.shape, CursorShapeView::Beam);
        assert!(viewport.modes.app_cursor);
        assert!(transport.sent.borrow().is_empty());
    }

    #[test]
    fn out_of_sequence_partial_requests_resync_once() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        // rev 5 skips revisions 2..4 -> resync requested.
        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            5,
            10,
            3,
            &[(0, &["x"])],
        ))));
        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            6,
            10,
            3,
            &[(0, &["y"])],
        ))));

        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], ClientMsg::ResyncPane { pane: 3 });
        assert_eq!(app.focused_viewport().expect("viewport").rev, 1);

        // A full delta with any revision is accepted and clears the pending resync.
        app.handle_server(ServerMsg::Pane(Box::new(full_delta(
            3,
            7,
            10,
            3,
            &["r", "e", "s"],
        ))));
        assert_eq!(
            app.focused_viewport().expect("viewport").row_text(0),
            "res       "
        );
        assert!(app.pending_resync.is_empty());

        // Subsequent partial with rev+1 works again.
        app.handle_server(ServerMsg::Pane(Box::new(partial_delta(
            3,
            8,
            10,
            3,
            &[(2, &["z"])],
        ))));
        assert_eq!(
            app.focused_viewport().expect("viewport").row_text(2),
            "z         "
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
            12,
            3,
            &[(0, &["x"])],
        ))));

        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(
            transport.sent.borrow()[0],
            ClientMsg::ResyncPane { pane: 3 }
        );
    }

    #[test]
    fn view_prunes_viewports_of_removed_panes() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);
        let mut view = session_view("C-a");
        view.runtime.clear();
        view.state.workspaces.clear();

        app.handle_server(ServerMsg::View(Box::new(view)));

        assert!(app.viewports.is_empty());
        assert_eq!(app.prefix_chord, parse_chord("C-a").expect("chord"));
    }

    #[test]
    fn toasts_accumulate_and_expire() {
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
    }

    #[test]
    fn typing_sends_keys_and_prefix_is_swallowed() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));
        app.handle_term(Event::Key(key(KeyCodeDto::Char('b'), true)));
        assert!(app.prefix_pending);
        assert_eq!(transport.sent.borrow().len(), 1);

        // The key following the prefix is consumed by the prefix handler.
        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));
        assert!(!app.prefix_pending);
        assert_eq!(transport.sent.borrow().len(), 1);

        // The next key goes to the terminal again.
        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));
        assert_eq!(transport.sent.borrow().len(), 2);
    }

    #[test]
    fn prefix_twice_sends_prefix_key() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_term(Event::Key(key(KeyCodeDto::Char('b'), true)));
        app.handle_term(Event::Key(key(KeyCodeDto::Char('b'), true)));

        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0],
            ClientMsg::Input(InputEvent::Key(default_prefix_chord()))
        );
        assert!(app.should_quit.is_none());
    }

    #[test]
    fn prefix_d_detaches() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_term(Event::Key(key(KeyCodeDto::Char('b'), true)));
        app.handle_term(Event::Key(key(KeyCodeDto::Char('d'), false)));

        assert_eq!(transport.sent.borrow().last(), Some(&ClientMsg::Detach));
        assert_eq!(app.should_quit, Some(ExitReason::Detached));
    }

    #[test]
    fn unknown_prefix_command_is_ignored() {
        let transport = RecordingTransport::default();
        let mut app = app_with(&transport);

        app.handle_term(Event::Key(key(KeyCodeDto::Char('b'), true)));
        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));
        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));

        // First x (after prefix) is swallowed, second x is forwarded.
        let sent = transport.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert!(
            matches!(&sent[0], ClientMsg::Input(InputEvent::Key(chord)) if chord.code == KeyCodeDto::Char('x'))
        );
        assert!(app.should_quit.is_none());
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
        assert_eq!(sent.len(), 4);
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

        app.handle_term(Event::Key(key(KeyCodeDto::Char('x'), false)));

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
}
