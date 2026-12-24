//! Multi-pane server core.
//!
//! All mutable server state lives in [`ServerState`] and is owned by [`run`]. Connections and
//! pane threads communicate with the core exclusively through [`ServerEvent`] messages on one
//! bounded queue, which removes the need for locks around state, PTYs and the terminal
//! emulators.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use crate::VERSION;
use crate::config::DEFAULT_SIDEBAR_WIDTH;
use crate::config::{Config, OnClose};
use crate::i18n;
use crate::input::{Route, encode_key_for_pane, encode_mouse, route_mouse, wheel_arrow_bytes};
use crate::layout::floating::{
    DockPlacement, cascade_rect_ws, click_rect, configured_dimension, floating_is_fully_outside,
    resize_rect, resolve_dock, restore_floating_position,
};
use crate::layout::{
    ActiveDrag, BORDER_TOTAL, DividerTarget, DockPreview, EdgeMask, Hit, LayoutSnapshot,
    PaneLayout, Rect, SIDEBAR_COLLAPSE_COL, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_COLS, SIDEBAR_MIN_WIDTH,
    SignedPos, SignedRect, adjacent_vertical_divider, compute_layout_with, find_neighbor, hit_test,
    hit_test_ignoring_dividers, pane_title_span, ratio_from_pointer, signed_pane_title_span,
    signed_zoom_badge_rect, zoom_badge_rect,
};
use crate::model::ops;
use crate::model::persist as state_persist;
use crate::model::view::{find_tab_mut, pane_display_title, pane_owner, pane_title_custom};
use crate::model::{
    Axis, Dir, Edge, FloatingPane, Pane, PaneId, PersistedState, Pos, RATIO_EVEN,
    STARTUP_COMMAND_DELAY_MAX_MS, SplitNode, SplitPath, StartupCommandError, Tab, TabId,
    WorkspaceId, normalize_startup_command,
};
use crate::paths::Paths;
use crate::platform;
use crate::protocol::{
    Command, DetachReason, ErrorCode, ExitInfo, Hello, InputEvent, MouseButtonDto, MouseInput,
    MouseKindDto, PaneDelta, PaneRuntimeView, ServerMsg, SessionView, Snapshot, StatusInfo, Toast,
    ToastLevel,
};
use crate::terminal::extract;
use crate::terminal::{
    DEFAULT_COLS, DEFAULT_ROWS, PaneEvent, PaneRuntime, SpawnSpec, clamp_screen_size,
};

use super::persist::{DEFAULT_DEBOUNCE, PersistScheduler};
use super::session::ConnId;
use super::startup::{ShellStartupPlan, plan_shell_startup};
use super::status::build_status_info;

/// Capacity of the pane outbox (server → attached client).
pub const OUTBOX_CAPACITY: usize = 1024;
/// Maximum number of deferred toasts kept while no client is attached.
pub const MAX_PENDING_TOASTS: usize = 16;

/// Number of free outbox slots required before extracting new deltas; keeps `try_send` from
/// failing after damage has already been consumed.
pub const FLUSH_RESERVE_SLOTS: usize = 8;

const OUTBOX_RETRY_DELAY: Duration = Duration::from_millis(16);
/// Delay before retrying a failed debounced `state.json` save.
const PERSIST_RETRY_DELAY: Duration = Duration::from_secs(5);
const CLOSE_SEND_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_PANE_WAIT: Duration = Duration::from_millis(1500);
/// Lines scrolled per mouse wheel notch in the primary screen.
const WHEEL_SCROLL_LINES: i32 = 3;
/// Arrow key presses sent per wheel notch for alternate-screen scrolling.
const ALT_SCROLL_ARROWS: u16 = 3;
/// Bracketed paste marker emitted before pasted text when the inner app enabled the mode.
const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
/// Bracketed paste marker emitted after pasted text.
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";
/// Total byte length of the start and end bracketed paste markers.
const BRACKETED_PASTE_OVERHEAD: usize = BRACKETED_PASTE_START.len() + BRACKETED_PASTE_END.len();
/// Minimum pointer travel (cells) before dragging a tiled pane's title text detaches it.
const DETACH_DRAG_THRESHOLD: u16 = 2;
const MAX_PANES_PER_TAB: usize = 8;
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(450);
const DOUBLE_CLICK_COL_TOLERANCE: u16 = 1;

/// Mouse gesture currently in progress.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DragState {
    #[default]
    None,
    Divider {
        path: SplitPath,
        axis: Axis,
    },
    /// Drag of an internal divider junction, resizing all incident split ratios from one pointer.
    DividerJunction {
        dividers: Vec<DividerTarget>,
    },
    TabReorder {
        tab: TabId,
        moved: bool,
        start_col: u16,
    },
    WorkspaceReorder {
        workspace: WorkspaceId,
        moved: bool,
        start_row: u16,
    },
    FloatMove {
        pane: PaneId,
        grab_dx: i32,
        grab_dy: i32,
        moved: bool,
        start_col: u16,
        start_row: u16,
    },
    FloatResize {
        pane: PaneId,
        edges: EdgeMask,
        /// Workspace-relative signed floating geometry captured when the drag started.
        start_rect: SignedRect,
        start_col: u16,
        start_row: u16,
    },
    SidebarResize {
        /// Sidebar width when the drag started (to decide whether config.toml changed).
        start_width: u16,
        moved: bool,
    },
    /// Left drag started on a tiled pane's rendered title text; past the threshold the pane
    /// detaches into a floating pane.
    PaneTitleDrag {
        pane: PaneId,
        start_col: u16,
        start_row: u16,
        grab_dx: i32,
        grab_dy: i32,
        moved: bool,
    },
}

/// Anchor of a text selection drag inside a pane's content (content-local, zero-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionAnchor {
    pub pane: PaneId,
    pub col: u16,
    pub row: u16,
    /// Set once a drag event extends the selection beyond the initial press.
    pub dragged: bool,
}

/// Messages processed by the core actor.
#[derive(Debug)]
pub enum ServerEvent {
    /// A new connection completed its handshake and wants to attach.
    Connect {
        conn: ConnId,
        hello: Hello,
        tx: mpsc::Sender<ServerMsg>,
        /// Resolves when the connection writer task has flushed every queued frame (or the
        /// connection broke). The matching sender lives in the session writer task.
        closed: oneshot::Receiver<()>,
    },
    Input {
        conn: ConnId,
        event: InputEvent,
    },
    Resize {
        conn: ConnId,
        cols: u16,
        rows: u16,
    },
    Command {
        conn: ConnId,
        cmd: Command,
    },
    SetConfig {
        conn: ConnId,
        config: Box<Config>,
    },
    ResyncPane {
        conn: ConnId,
        pane: PaneId,
    },
    DetachRequest {
        conn: ConnId,
    },
    Disconnected {
        conn: ConnId,
    },
    StatusRequest {
        reply: oneshot::Sender<StatusInfo>,
    },
    KillRequest {
        reply: oneshot::Sender<()>,
    },
    Pane(PaneEvent),
    /// Delayed startup command for a pane runtime generation.
    StartupCommand {
        pane: PaneId,
        generation: u64,
        command: String,
    },
    SyncFlush {
        pane: PaneId,
        generation: u64,
        deadline: Instant,
    },
    /// Debounced `state.json` write timer ([`PersistScheduler`]).
    PersistTick {
        generation: u64,
    },
    Shutdown,
}

/// Currently attached TUI client.
#[derive(Debug)]
pub struct AttachedClient {
    pub conn: ConnId,
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    pub version: String,
    pub tx: mpsc::Sender<ServerMsg>,
    pub closed: Option<oneshot::Receiver<()>>,
}

/// Active docking destination for the floating pane being dragged (transient, not persisted).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DockCandidate {
    preview: DockPreview,
    placement: DockPlacement,
}

/// All state owned by the core actor.
pub struct ServerState {
    pub paths: Paths,
    pub config: Config,
    pub config_warning: Option<String>,
    pub state: PersistedState,
    pub session_id: u64,
    pub runtime: BTreeMap<PaneId, PaneRuntime>,
    /// Saved panes awaiting their tab's first display. Failed launches are not retried on redraw.
    pending_restore: BTreeSet<PaneId>,
    pub attached: Option<AttachedClient>,
    /// Layout computed for `state`, `config` and the attached client size.
    pub layout: LayoutSnapshot,
    /// Set whenever the model, config or client size changed since the last layout pass.
    pub layout_dirty: bool,
    /// Workspaces whose sessions were stopped but whose persisted layout is kept. Panes stay
    /// dormant (no runtime, listed in `pending_restore`) until the workspace is visited again:
    /// selecting it or one of its tabs, closing a tab that falls back to it, removing the active
    /// workspace to reveal it, or reattaching a client. Transient; not persisted.
    dormant_workspaces: BTreeSet<WorkspaceId>,
    pub dirty_panes: BTreeSet<PaneId>,
    pub force_full: BTreeSet<PaneId>,
    pub view_dirty: bool,
    pub started: Instant,
    pub shutdown: bool,
    pub generation_counter: u64,
    /// Sender used to schedule synchronized-update flush timers.
    pub core_tx: mpsc::Sender<ServerEvent>,
    /// Sorted-update deadline for which a timer is already scheduled, per pane.
    pub sync_scheduled: BTreeMap<PaneId, Instant>,
    pub drag: DragState,
    /// Transient docking destination for the floating pane being dragged (not persisted).
    dock_candidate: Option<DockCandidate>,
    /// Set after a consumed left press; suppress its drag and release.
    pub focus_click_suppress: bool,
    /// Pane (tiled or floating) transiently zoomed to fill the workspace (not persisted).
    pub zoomed_pane: Option<PaneId>,
    /// Last completed click on a tiled or floating pane title, for double-click zoom detection.
    title_click: Option<(PaneId, Pos, Instant)>,
    /// Prevents double-clicking a minimized title from opening two panes as the bar reflows.
    floating_restore_click: Option<(Pos, Instant)>,
    /// Active text selection drag in a pane's content, if any.
    pub selection_drag: Option<SelectionAnchor>,
    /// Shared pane-event channel endpoint; new pane reader/writer threads send here.
    pub pane_tx: mpsc::Sender<PaneEvent>,
    /// Debounced persistence scheduler for `state.json`.
    pub persist: PersistScheduler,
    /// Generation of the scheduled [`ServerEvent::PersistTick`] timer.
    pub persist_generation: u64,
    /// Deadline for which a persistence timer is currently scheduled.
    pub persist_timer_scheduled: Option<Instant>,
    /// Toasts queued while no client is attached; delivered after the next snapshot.
    pub pending_toasts: Vec<Toast>,
}

impl ServerState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: Paths,
        config: Config,
        config_warning: Option<String>,
        state: PersistedState,
        runtime: BTreeMap<PaneId, PaneRuntime>,
        generation_counter: u64,
        core_tx: mpsc::Sender<ServerEvent>,
        pane_tx: mpsc::Sender<PaneEvent>,
    ) -> ServerState {
        ServerState {
            paths,
            config,
            config_warning,
            state,
            session_id: 0,
            runtime,
            pending_restore: BTreeSet::new(),
            attached: None,
            layout: LayoutSnapshot::default(),
            layout_dirty: true,
            dormant_workspaces: BTreeSet::new(),
            dirty_panes: BTreeSet::new(),
            force_full: BTreeSet::new(),
            view_dirty: false,
            started: Instant::now(),
            shutdown: false,
            generation_counter,
            core_tx,
            sync_scheduled: BTreeMap::new(),
            drag: DragState::None,
            dock_candidate: None,
            focus_click_suppress: false,
            zoomed_pane: None,
            title_click: None,
            floating_restore_click: None,
            selection_drag: None,
            pane_tx,
            persist: PersistScheduler::new(DEFAULT_DEBOUNCE),
            persist_generation: 0,
            persist_timer_scheduled: None,
            pending_toasts: Vec::new(),
        }
    }
}

/// Runs the core actor until shutdown. Returns when the event queue is closed as well.
pub async fn run(
    mut state: ServerState,
    mut rx: mpsc::Receiver<ServerEvent>,
) -> Result<(), String> {
    loop {
        if state.shutdown {
            break;
        }

        let retry = flush(&mut state);
        if state.shutdown {
            break;
        }

        if retry {
            tokio::select! {
                event = rx.recv() => {
                    match event {
                        Some(event) => handle_event(&mut state, event).await,
                        None => break,
                    }
                }
                () = tokio::time::sleep(OUTBOX_RETRY_DELAY) => {}
            }
        } else {
            match rx.recv().await {
                Some(event) => handle_event(&mut state, event).await,
                None => break,
            }
        }
    }

    shutdown_cleanup(&mut state, &mut rx).await;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Layout synchronisation
// ---------------------------------------------------------------------------------------------

fn active_pane(state: &ServerState) -> Option<PaneId> {
    state.state.active_tab().and_then(|tab| tab.active_pane)
}

/// Minimum outer size (content minimum plus the two frame cells) of a pane.
fn min_outer_size(state: &ServerState) -> (u16, u16) {
    (
        state.config.min_pane_width.saturating_add(BORDER_TOTAL),
        state.config.min_pane_height.saturating_add(BORDER_TOTAL),
    )
}

/// Screen rectangle of the workspace area after syncing the layout, falling back to a default
/// screen when no client size is known yet (for example a command arriving before attach).
fn workspace_rect(state: &mut ServerState) -> Rect {
    sync_layout(state);
    if state.layout.workspace.is_empty() {
        Rect::new(0, 0, DEFAULT_COLS, DEFAULT_ROWS)
    } else {
        state.layout.workspace
    }
}

/// Workspace-relative rect for a pane becoming floating: at the screen-relative click position
/// `at` when given, otherwise cascaded by `index`.
fn floating_rect_for(
    ws_rect: Rect,
    at: Option<Pos>,
    index: usize,
    min_outer: (u16, u16),
    configured: (Option<u16>, Option<u16>),
) -> Rect {
    match at {
        Some(pos) => click_rect(
            ws_rect,
            Pos {
                x: pos.x.saturating_sub(ws_rect.x),
                y: pos.y.saturating_sub(ws_rect.y),
            },
            min_outer,
            configured,
        ),
        None => cascade_rect_ws(ws_rect, index, min_outer, configured),
    }
}

/// Moves `pane` to the top of its tab's floating z-order. Returns `true` when the order changed.
fn raise_floating(tab: &mut Tab, pane: PaneId) -> bool {
    let Some(index) = tab.floating.iter().position(|f| f.pane == pane) else {
        return false;
    };
    if index + 1 == tab.floating.len() {
        return false;
    }
    let entry = tab.floating.remove(index);
    for (position, floating) in tab.floating.iter_mut().enumerate() {
        floating.z = u32::try_from(position.saturating_add(1)).unwrap_or(u32::MAX);
    }
    let top = u32::try_from(tab.floating.len().saturating_add(1)).unwrap_or(u32::MAX);
    tab.floating.push(FloatingPane { z: top, ..entry });
    true
}

fn pane_visible(state: &ServerState, pane: PaneId) -> bool {
    state.layout.panes.iter().any(|p| p.pane == pane)
}

/// Minimizes the floating entry for `pane` in `tab`, returning `false` when the pane is absent
/// or already minimized. When it was the focused pane, focus falls back to the topmost
/// non-minimized floating pane, then to the last tiled leaf.
fn minimize_floating_entry(tab: &mut Tab, pane: PaneId) -> bool {
    let Some(entry) = tab.floating.iter_mut().find(|entry| entry.pane == pane) else {
        return false;
    };
    if entry.minimized {
        return false;
    }
    entry.minimized = true;
    if tab.active_pane == Some(pane) {
        tab.active_pane = tab
            .floating
            .iter()
            .rev()
            .find(|entry| !entry.minimized)
            .map(|entry| entry.pane)
            .or_else(|| ops::last_leaf(&tab.root));
    }
    true
}

fn sync_layout(state: &mut ServerState) {
    let (cols, rows) = match state.attached.as_ref() {
        Some(attached) => (attached.cols, attached.rows),
        None => {
            if state.layout.cols == 0 || state.layout.rows == 0 {
                (DEFAULT_COLS, DEFAULT_ROWS)
            } else {
                (state.layout.cols, state.layout.rows)
            }
        }
    };
    if !state.layout_dirty && state.layout.cols == cols && state.layout.rows == rows {
        return;
    }

    let pane_titles: BTreeMap<PaneId, String> = state
        .state
        .active_tab()
        .map(|tab| {
            tab.pane_ids()
                .into_iter()
                .filter_map(|pane| {
                    let meta = tab.panes.get(&pane)?;
                    let runtime = state.runtime.get(&pane);
                    let custom = pane_title_custom(meta);
                    let osc = runtime.and_then(|rt| rt.osc_title.as_deref());
                    let exited = runtime.is_some_and(|rt| rt.exited.is_some());
                    Some((
                        pane,
                        pane_display_title(custom, osc, exited, state.config.language),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut layout = loop {
        let layout = compute_layout_with(
            &state.state,
            &state.config,
            cols,
            rows,
            state.zoomed_pane,
            Some(&pane_titles),
        );
        let held_pane = match &state.drag {
            DragState::FloatMove { pane, .. } | DragState::FloatResize { pane, .. } => Some(*pane),
            _ => None,
        };
        let fully_outside = if state.attached.is_some() && layout.zoomed_pane.is_none() {
            layout
                .panes
                .iter()
                .find(|pane| {
                    pane.floating
                        && pane.frame.is_some()
                        && pane.outer.is_empty()
                        && held_pane != Some(pane.pane)
                })
                .map(|pane| pane.pane)
        } else {
            None
        };
        let Some(pane) = fully_outside else {
            break layout;
        };
        let minimized = state
            .state
            .active_tab_mut()
            .is_some_and(|tab| minimize_floating_entry(tab, pane));
        if !minimized {
            break layout;
        }
        state.view_dirty = true;
        mark_state_dirty(state);
    };
    layout.active_drag = active_drag_view(&state.drag);
    state.zoomed_pane = layout.zoomed_pane;
    layout.dock_preview = if state.zoomed_pane.is_some() {
        None
    } else {
        state
            .dock_candidate
            .as_ref()
            .map(|candidate| candidate.preview.clone())
    };
    let changed = layout != state.layout;
    state.layout = layout;
    state.layout_dirty = false;
    if changed {
        state.view_dirty = true;
    }

    // Covers attach, tab/workspace switches and automatic selection after a close.
    if state.attached.is_some() && !state.pending_restore.is_empty() {
        restore_active_tab(state);
    }

    let targets: Vec<(PaneId, u16, u16)> = state
        .layout
        .panes
        .iter()
        .filter(|pane| state.runtime.contains_key(&pane.pane))
        .map(|pane| {
            let (content_w, content_h) = pane.content_size();
            let (cols, rows) = clamp_screen_size(content_w, content_h);
            (pane.pane, cols, rows)
        })
        .collect();
    for (pane, cols, rows) in targets {
        resize_pane(state, pane, cols, rows);
    }
}

/// Recomputes the layout and marks every visible pane for a full redraw.
fn refresh_visible(state: &mut ServerState) {
    state.layout_dirty = true;
    sync_layout(state);
    let panes: Vec<PaneId> = state.layout.panes.iter().map(|pane| pane.pane).collect();
    for pane in panes {
        if let Some(rt) = state.runtime.get_mut(&pane)
            && rt.sync_pending()
        {
            rt.flush_sync();
        }
        if state.runtime.contains_key(&pane) {
            state.dirty_panes.insert(pane);
            state.force_full.insert(pane);
        }
    }
    state.view_dirty = true;
}

fn resize_pane(state: &mut ServerState, pane: PaneId, cols: u16, rows: u16) {
    let Some(rt) = state.runtime.get_mut(&pane) else {
        return;
    };
    match rt.resize(cols, rows) {
        Ok(true) => {
            let (new_cols, new_rows) = rt.size;
            tracing::debug!(pane, cols = new_cols, rows = new_rows, "pane resized");
            state.dirty_panes.insert(pane);
            state.force_full.insert(pane);
            state.view_dirty = true;
        }
        Ok(false) => {}
        Err(message) => {
            tracing::error!(pane, error = %message, "pane resize failed");
            state.dirty_panes.insert(pane);
            state.force_full.insert(pane);
            state.view_dirty = true;
            let text = format!(
                "{}: {message}",
                i18n::t(state.config.language, "toast.resize_failed")
            );
            enqueue_toast(state, ToastLevel::Error, text);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Flushing and views
// ---------------------------------------------------------------------------------------------

/// Pushes pending view/pane updates to the attached client.
///
/// Returns `true` when something is still pending because the outbox is full and the flush must
/// be retried after a short delay.
fn flush(state: &mut ServerState) -> bool {
    sync_layout(state);
    let Some(tx) = state.attached.as_ref().map(|client| client.tx.clone()) else {
        state.dirty_panes.clear();
        state.force_full.clear();
        state.view_dirty = false;
        return false;
    };
    if tx.is_closed() {
        return false;
    }
    let has_pending =
        state.view_dirty || !state.pending_toasts.is_empty() || !state.dirty_panes.is_empty();
    if !has_pending {
        return false;
    }
    if tx.capacity() < FLUSH_RESERVE_SLOTS {
        return true;
    }

    if state.view_dirty {
        let view = build_session_view(state);
        match tx.try_send(ServerMsg::View(Box::new(view))) {
            Ok(()) => state.view_dirty = false,
            Err(mpsc::error::TrySendError::Full(_)) => return true,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("view update dropped: client outbox closed");
                return false;
            }
        }
    }

    // Deferred toasts (startup recovery notices, "settings saved") follow the view update.
    if drain_pending_toasts(state, &tx) {
        return true;
    }

    if state.dirty_panes.is_empty() {
        return false;
    }

    let visible: BTreeSet<PaneId> = state.layout.panes.iter().map(|pane| pane.pane).collect();
    let dirty = std::mem::take(&mut state.dirty_panes);
    let mut iter = dirty.into_iter();
    while let Some(pane) = iter.next() {
        if !visible.contains(&pane) {
            // Not visible: drop the flag; the pane gets a forced full delta when it is shown.
            state.force_full.remove(&pane);
            continue;
        }
        if tx.capacity() < FLUSH_RESERVE_SLOTS {
            state.dirty_panes.insert(pane);
            state.dirty_panes.extend(iter);
            return true;
        }
        let force = state.force_full.contains(&pane);
        let Some(rt) = state.runtime.get_mut(&pane) else {
            state.force_full.remove(&pane);
            continue;
        };
        let Some(delta) = extract::pending_delta(rt, force || rt.force_full) else {
            state.force_full.remove(&pane);
            continue;
        };
        if let Err(error) = tx.try_send(ServerMsg::Pane(Box::new(delta))) {
            match error {
                mpsc::error::TrySendError::Full(_) => {
                    rt.force_full = true;
                    state.force_full.insert(pane);
                    state.dirty_panes.insert(pane);
                    state.dirty_panes.extend(iter);
                    return true;
                }
                mpsc::error::TrySendError::Closed(_) => {
                    // The connection is going away; a Disconnected event will follow.
                    tracing::debug!(pane, "pane delta dropped: client outbox closed");
                    return false;
                }
            }
        }
        state.force_full.remove(&pane);
    }

    false
}

/// Queues every deferred toast in order. Returns `true` when the outbox filled up mid-way and
/// the remaining toasts must be retried later.
fn drain_pending_toasts(state: &mut ServerState, tx: &mpsc::Sender<ServerMsg>) -> bool {
    if state.pending_toasts.is_empty() {
        return false;
    }
    let pending = std::mem::take(&mut state.pending_toasts);
    let mut iter = pending.into_iter();
    while let Some(toast) = iter.next() {
        match tx.try_send(ServerMsg::Toast(toast)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(message)) => {
                if let ServerMsg::Toast(toast) = message {
                    state.pending_toasts.push(toast);
                }
                state.pending_toasts.extend(iter);
                return true;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("pending toasts dropped: client outbox closed");
                return false;
            }
        }
    }
    false
}

fn build_session_view(state: &ServerState) -> SessionView {
    let active_tab = state.state.active_tab();
    let runtime = active_tab
        .map(Tab::pane_ids)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pane| {
            state.runtime.get(&pane).map(|rt| PaneRuntimeView {
                pane,
                osc_title: rt.osc_title.clone(),
                exited: rt.exited.clone(),
            })
        })
        .collect();
    let focused =
        active_tab.and_then(|tab| tab.active_pane.filter(|pane| tab.panes.contains_key(pane)));
    SessionView {
        config: state.config.clone(),
        config_warning: state.config_warning.clone(),
        state: state.state.clone(),
        runtime,
        running_workspaces: running_workspaces(state),
        focused,
        layout: state.layout.clone(),
    }
}

/// Workspaces that currently have at least one pane runtime whose shell has not exited,
/// in persisted workspace order.
fn running_workspaces(state: &ServerState) -> Vec<WorkspaceId> {
    let running: BTreeSet<WorkspaceId> = state
        .runtime
        .iter()
        .filter(|(_, rt)| rt.exited.is_none())
        .filter_map(|(pane, _)| pane_owner(&state.state, *pane))
        .map(|(workspace, _)| workspace)
        .collect();
    state
        .state
        .workspaces
        .iter()
        .map(|ws| ws.id)
        .filter(|workspace| running.contains(workspace))
        .collect()
}

fn build_snapshot(state: &mut ServerState) -> Snapshot {
    let view = build_session_view(state);
    let mut panes: Vec<PaneDelta> = Vec::new();
    let visible: Vec<PaneId> = state.layout.panes.iter().map(|pane| pane.pane).collect();
    for pane in visible {
        if let Some(rt) = state.runtime.get_mut(&pane) {
            rt.flush_sync();
            panes.push(extract::full_delta(rt));
        }
    }
    state.dirty_panes.clear();
    state.force_full.clear();
    state.view_dirty = false;
    Snapshot { view, panes }
}

// ---------------------------------------------------------------------------------------------
// Pane spawning and removal
// ---------------------------------------------------------------------------------------------

fn home_dir_or_dot() -> PathBuf {
    match platform::home_dir() {
        Ok(home) => home,
        Err(error) => {
            tracing::warn!(error = %error, "cannot determine home directory; using current directory");
            PathBuf::from(".")
        }
    }
}

fn dir_name_or_default(path: &Path, default: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(default)
        .to_string()
}

fn workspace_fallback_cwd(ws_path: &Path) -> PathBuf {
    if ws_path.is_dir() {
        ws_path.to_path_buf()
    } else {
        home_dir_or_dot()
    }
}

/// Resolves the working directory for a new pane.
///
/// A valid explicit `requested` directory wins. Otherwise the target pane's `base_cwd` (when it
/// still exists), then the workspace path, then the home directory are tried.
fn resolve_pane_cwd(requested: Option<&str>, base_cwd: Option<&Path>, ws_path: &Path) -> PathBuf {
    let fallback = || {
        base_cwd
            .filter(|path| path.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace_fallback_cwd(ws_path))
    };
    match requested.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => {
            let path = PathBuf::from(text);
            if path.is_dir() {
                path
            } else {
                tracing::warn!(
                    path = text,
                    "requested working directory is not usable; using fallback"
                );
                fallback()
            }
        }
        None => fallback(),
    }
}

fn layout_target_size(state: &ServerState, pane: PaneId) -> (u16, u16) {
    state
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)
        .map(|layout| {
            let (content_w, content_h) = layout.content_size();
            clamp_screen_size(content_w, content_h)
        })
        .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS))
}

/// Shell program and arguments used when a pane has no explicit `argv`: the configured
/// `default_shell` (one program, no extra arguments) or the platform shell (with its flags).
fn default_shell_command(config: &Config) -> (String, Vec<String>) {
    let shell = platform::default_shell();
    let configured = config.default_shell.trim();
    let program = if configured.is_empty() {
        shell.program
    } else {
        configured.to_string()
    };
    (program, shell.args)
}

/// Starts `program` for `pane_id` in `cwd` and registers its runtime under a fresh generation.
fn try_spawn_runtime(
    state: &mut ServerState,
    pane_id: PaneId,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    target: (u16, u16),
) -> Result<(), String> {
    let generation = state.generation_counter;
    state.generation_counter = state.generation_counter.saturating_add(1);
    let spec = SpawnSpec {
        pane: pane_id,
        program: program.clone(),
        args,
        cwd,
    };
    match crate::terminal::spawn_pane(spec, target, generation, state.pane_tx.clone()) {
        Ok(rt) => {
            tracing::info!(
                pane = pane_id,
                pid = ?rt.pid,
                program = %program,
                "pane shell started"
            );
            state.runtime.insert(pane_id, rt);
            state.dirty_panes.insert(pane_id);
            state.force_full.insert(pane_id);
            state.view_dirty = true;
            Ok(())
        }
        Err(error) => {
            tracing::error!(
                pane = pane_id,
                error = %error,
                program = %program,
                "failed to start pane shell"
            );
            Err(error.to_string())
        }
    }
}

/// Starts a shell for `pane_id` in `cwd` (or the explicit `argv` program) and registers its
/// runtime. Returns `false` after showing a toast when spawning failed.
fn spawn_pane_for(
    state: &mut ServerState,
    pane_id: PaneId,
    cwd: PathBuf,
    argv: &[String],
    target: (u16, u16),
) -> bool {
    let (program, args) = if let Some((first, rest)) = argv.split_first() {
        (first.clone(), rest.to_vec())
    } else {
        default_shell_command(&state.config)
    };

    match try_spawn_runtime(state, pane_id, program, args, cwd, target) {
        Ok(()) => true,
        Err(error) => {
            let message = format!(
                "{}: {error}",
                i18n::t(state.config.language, "error.spawn_failed")
            );
            enqueue_toast(state, ToastLevel::Error, message);
            false
        }
    }
}

/// Spawns a pane whose layout position has just been added to the state.
fn spawn_new_pane(state: &mut ServerState, pane_id: PaneId, cwd: PathBuf, argv: &[String]) -> bool {
    state.layout_dirty = true;
    sync_layout(state);
    let target = layout_target_size(state, pane_id);
    spawn_pane_for(state, pane_id, cwd, argv, target)
}

/// Mutates the persisted metadata of `pane` in any workspace/tab. Returns `true` if found.
fn with_pane_meta(
    state: &mut PersistedState,
    pane: PaneId,
    update: impl FnOnce(&mut Pane),
) -> bool {
    for ws in &mut state.workspaces {
        for tab in &mut ws.tabs {
            if let Some(meta) = tab.panes.get_mut(&pane) {
                update(meta);
                return true;
            }
        }
    }
    false
}

fn pane_spawn_info(
    state: &PersistedState,
    pane: PaneId,
) -> Option<(PathBuf, Vec<String>, Option<String>, u32)> {
    for ws in &state.workspaces {
        for tab in &ws.tabs {
            if let Some(meta) = tab.panes.get(&pane) {
                let startup_command = meta
                    .startup_command
                    .as_deref()
                    .and_then(|raw| normalize_startup_command(raw).ok().flatten());
                let delay_ms = meta
                    .startup_command_delay_ms
                    .min(STARTUP_COMMAND_DELAY_MAX_MS);
                return Some((
                    meta.cwd.clone(),
                    meta.argv.clone(),
                    startup_command,
                    delay_ms,
                ));
            }
        }
    }
    None
}

/// Resolves the working directory of a pane restored from saved state or restarted by the
/// user. A missing saved directory falls back to the owning workspace path, then home.
fn resolve_restored_cwd(pane: PaneId, saved_cwd: &Path, ws_path: &Path) -> PathBuf {
    if saved_cwd.is_dir() {
        saved_cwd.to_path_buf()
    } else if ws_path.is_dir() {
        tracing::warn!(
            pane,
            saved = %saved_cwd.display(),
            fallback = %ws_path.display(),
            "saved pane cwd is missing; using the workspace directory"
        );
        ws_path.to_path_buf()
    } else {
        let home = home_dir_or_dot();
        tracing::warn!(
            pane,
            saved = %saved_cwd.display(),
            fallback = %home.display(),
            "saved pane and workspace directories are missing; using home"
        );
        home
    }
}

fn write_startup_command(state: &ServerState, pane: PaneId, generation: u64, command: String) {
    let Some(rt) = state.runtime.get(&pane) else {
        tracing::debug!(pane, "startup command dropped: pane runtime is gone");
        return;
    };
    if rt.generation != generation {
        tracing::debug!(pane, "startup command dropped: pane runtime was replaced");
        return;
    }
    if rt.exited.is_some() {
        tracing::debug!(pane, "startup command dropped: pane shell already exited");
        return;
    }
    let mut bytes = command.into_bytes();
    bytes.push(b'\r');
    rt.write_input(&bytes);
    tracing::info!(pane, "queued pane startup command");
}

/// Schedules a pane's startup command after its configured per-pane delay. A delay of
/// zero queues it immediately; otherwise a timer event injects it only if the same pane runtime
/// generation is still alive.
fn schedule_startup_command(
    state: &ServerState,
    pane: PaneId,
    command: Option<String>,
    delay_ms: u32,
) {
    let Some(command) = command else {
        return;
    };
    let Some(rt) = state.runtime.get(&pane) else {
        return;
    };
    let generation = rt.generation;
    if delay_ms == 0 {
        write_startup_command(state, pane, generation, command);
        return;
    }
    tracing::debug!(pane, delay_ms, "scheduled pane startup command");
    let tx = state.core_tx.clone();
    let delay = Duration::from_millis(u64::from(delay_ms));
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = tx
            .send(ServerEvent::StartupCommand {
                pane,
                generation,
                command,
            })
            .await;
    });
}

/// Queue recovery notices and defer each saved pane until its tab is first shown.
pub fn initialize_runtime(state: &mut ServerState, warnings: Vec<String>) {
    let lang = state.config.language;
    if !warnings.is_empty() {
        let reset = state_persist::state_was_reset(&warnings);
        let key = if reset {
            "toast.state_reset"
        } else {
            "toast.state_repaired"
        };
        for warning in &warnings {
            tracing::warn!(warning = %warning, "state recovery notice");
        }
        queue_pending_toast(state, ToastLevel::Warn, i18n::t(lang, key).to_string());
    }

    state.pending_restore = state
        .state
        .workspaces
        .iter()
        .flat_map(|ws| &ws.tabs)
        .flat_map(|tab| tab.panes.keys().copied())
        .filter(|id| !state.runtime.contains_key(id))
        .collect();

    state.layout_dirty = true;
    state.view_dirty = true;
    // Persist the recovered state (cwd/argv fixes, a first state.json), debounced.
    mark_state_dirty(state);
}

/// All persisted pane ids of a workspace across every tab (tiled, floating and metadata-only).
fn workspace_pane_ids(state: &PersistedState, workspace: WorkspaceId) -> Vec<PaneId> {
    state
        .workspaces
        .iter()
        .find(|ws| ws.id == workspace)
        .map(|ws| {
            ws.tabs
                .iter()
                .flat_map(|tab| tab.panes.keys().copied())
                .collect()
        })
        .unwrap_or_default()
}

/// Clears the transient dormant marker of the currently active workspace.
fn wake_active_workspace(state: &mut ServerState) {
    if let Some(workspace) = state.state.active_workspace {
        state.dormant_workspaces.remove(&workspace);
    }
}

fn restore_active_tab(state: &mut ServerState) {
    if state
        .state
        .active_workspace
        .is_some_and(|workspace| state.dormant_workspaces.contains(&workspace))
    {
        return;
    }
    let Some(ws) = state.state.active_workspace() else {
        return;
    };
    let Some(tab) = ws.active_tab() else { return };
    let panes: Vec<_> = tab
        .panes
        .keys()
        .copied()
        .filter(|id| state.pending_restore.remove(id))
        .collect();
    if panes.is_empty() {
        return;
    }
    let path = ws.path.clone();
    for pane in panes {
        spawn_saved_pane(state, pane, &path, PaneLaunch::Restore);
    }
}

#[derive(Clone, Copy)]
enum PaneLaunch {
    Restore,
    Restart { skip_startup: bool },
}

/// Only automatic restore attempts explicit argv. A manual restart always opens a shell.
fn spawn_saved_pane(state: &mut ServerState, pane_id: PaneId, ws_path: &Path, launch: PaneLaunch) {
    let Some((saved_cwd, argv, startup_command, startup_delay_ms)) =
        pane_spawn_info(&state.state, pane_id)
    else {
        return;
    };

    let resolved_cwd = resolve_restored_cwd(pane_id, &saved_cwd, ws_path);
    if resolved_cwd != saved_cwd
        && with_pane_meta(&mut state.state, pane_id, |meta| {
            meta.cwd = resolved_cwd.clone();
        })
    {
        mark_state_dirty(state);
    }

    let target = layout_target_size(state, pane_id);
    if matches!(launch, PaneLaunch::Restore)
        && let Some((first, rest)) = argv.split_first()
    {
        let error = match try_spawn_runtime(
            state,
            pane_id,
            first.clone(),
            rest.to_vec(),
            resolved_cwd.clone(),
            target,
        ) {
            // The explicit program takes precedence over the pane startup command.
            Ok(()) => return,
            Err(error) => error,
        };
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.spawn_failed")
        );
        queue_pending_toast(state, ToastLevel::Error, message);
        tracing::warn!(
            pane = pane_id,
            "explicit pane argv failed; falling back to the default shell"
        );
        if with_pane_meta(&mut state.state, pane_id, |meta| meta.argv.clear()) {
            mark_state_dirty(state);
        }
    }

    let skip_startup = matches!(launch, PaneLaunch::Restart { skip_startup: true });
    let (program, base_args) = default_shell_command(&state.config);
    let ShellStartupPlan {
        args,
        injected_command,
    } = plan_shell_startup(
        &program,
        &base_args,
        startup_command,
        startup_delay_ms,
        skip_startup,
    );
    if let Err(error) = try_spawn_runtime(state, pane_id, program, args, resolved_cwd, target) {
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.spawn_failed")
        );
        queue_pending_toast(state, ToastLevel::Error, message);
        tracing::error!(pane = pane_id, "pane has no runtime after its shell failed");
        return;
    }
    if let Some(command) = injected_command {
        schedule_startup_command(state, pane_id, Some(command), startup_delay_ms);
    }
}

fn kill_runtime(state: &mut ServerState, pane: PaneId) {
    state.pending_restore.remove(&pane);
    if let Some(mut rt) = state.runtime.remove(&pane) {
        rt.flush_sync();
        if rt.exited.is_none() {
            tracing::info!(pane, pid = ?rt.pid, "terminating pane");
            platform::terminate_pane(rt.killer.as_mut(), rt.pid);
        } else {
            tracing::debug!(pane, "pane already exited; skipping termination signal");
        }
    }
    state.dirty_panes.remove(&pane);
    state.force_full.remove(&pane);
    state.sync_scheduled.remove(&pane);
    if state
        .selection_drag
        .is_some_and(|anchor| anchor.pane == pane)
    {
        state.selection_drag = None;
    }
}

// ---------------------------------------------------------------------------------------------
// Toasts and event helpers
// ---------------------------------------------------------------------------------------------

fn is_attached_conn(state: &ServerState, conn: ConnId) -> bool {
    state
        .attached
        .as_ref()
        .is_some_and(|client| client.conn == conn)
}

fn generation_matches(state: &ServerState, pane: PaneId, generation: u64) -> bool {
    state
        .runtime
        .get(&pane)
        .is_some_and(|rt| rt.generation == generation)
}

async fn send_now(tx: &mpsc::Sender<ServerMsg>, message: ServerMsg, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, tx.send(message)).await,
        Ok(Ok(()))
    )
}

fn enqueue_toast(state: &ServerState, level: ToastLevel, message: String) {
    let Some(tx) = state.attached.as_ref().map(|client| client.tx.clone()) else {
        tracing::debug!(%message, "toast dropped: no client attached");
        return;
    };
    let toast = ServerMsg::Toast(Toast {
        level,
        message: message.clone(),
    });
    if let Err(e) = tx.try_send(toast) {
        tracing::warn!(error = %e, %message, "failed to queue toast");
    }
}

fn toast_key(state: &ServerState, level: ToastLevel, key: &'static str) {
    let message = i18n::t(state.config.language, key).to_string();
    enqueue_toast(state, level, message);
}

fn toast_error(state: &ServerState, message: String) {
    enqueue_toast(state, ToastLevel::Error, message);
}

fn queue_pending_toast(state: &mut ServerState, level: ToastLevel, message: String) {
    if state.pending_toasts.len() >= MAX_PENDING_TOASTS {
        state.pending_toasts.remove(0);
    }
    state.pending_toasts.push(Toast { level, message });
}

// ---------------------------------------------------------------------------------------------
// State persistence
// ---------------------------------------------------------------------------------------------

/// Marks `state.json` dirty and arms the debounced save timer when none is scheduled (or when
/// the new deadline is earlier than the pending timer, for example after a failed save retry).
fn mark_state_dirty(state: &mut ServerState) {
    state.persist.mark(Instant::now());
    if let Some(deadline) = state.persist.deadline()
        && state
            .persist_timer_scheduled
            .is_none_or(|scheduled| deadline < scheduled)
    {
        schedule_persist_tick(state, deadline);
    }
}

fn schedule_persist_tick(state: &mut ServerState, deadline: Instant) {
    state.persist_generation = state.persist_generation.wrapping_add(1);
    let generation = state.persist_generation;
    state.persist_timer_scheduled = Some(deadline);
    let tx = state.core_tx.clone();
    let when = tokio::time::Instant::from_std(deadline);
    tokio::spawn(async move {
        tokio::time::sleep_until(when).await;
        let _ = tx.send(ServerEvent::PersistTick { generation }).await;
    });
}

/// Writes `state.json` now. Returns `true` on success; on failure the scheduler stays dirty
/// (retried by the next mutation, detach or shutdown) and an error toast is queued.
fn save_state_now(state: &mut ServerState) -> bool {
    let path = state.paths.state_file();
    match state_persist::save_atomic(&path, &state.state) {
        Ok(()) => {
            state.persist.mark_clean();
            state.persist_timer_scheduled = None;
            tracing::debug!(path = %path.display(), "state saved");
            true
        }
        Err(error) => {
            tracing::error!(error = %error, "failed to save state file");
            let message = format!(
                "{}: {error}",
                i18n::t(state.config.language, "error.state_save_failed")
            );
            enqueue_toast(state, ToastLevel::Error, message);
            false
        }
    }
}

/// Saves pending changes immediately (client detach). Pending timer ticks become no-ops.
fn flush_state_now(state: &mut ServerState) {
    if !state.persist.is_dirty() {
        return;
    }
    state.persist_generation = state.persist_generation.wrapping_add(1);
    state.persist_timer_scheduled = None;
    if !save_state_now(state) {
        tracing::warn!("state flush failed; changes remain dirty for the next save");
        schedule_persist_retry(state, Instant::now());
    }
}

/// Postpones a failed save by [`PERSIST_RETRY_DELAY`] and arms the retry timer.
fn schedule_persist_retry(state: &mut ServerState, now: Instant) {
    state.persist.defer(now, PERSIST_RETRY_DELAY);
    if let Some(deadline) = state.persist.deadline() {
        schedule_persist_tick(state, deadline);
    }
}

/// Final state save during graceful shutdown (always writes, even when clean).
fn final_state_save(state: &mut ServerState) {
    let path = state.paths.state_file();
    match state_persist::save_atomic(&path, &state.state) {
        Ok(()) => {
            state.persist.mark_clean();
            state.persist_timer_scheduled = None;
            tracing::info!(path = %path.display(), "state saved on shutdown");
        }
        Err(error) => tracing::error!(error = %error, "failed to save state on shutdown"),
    }
}

// ---------------------------------------------------------------------------------------------
// Event handling
// ---------------------------------------------------------------------------------------------

async fn handle_event(state: &mut ServerState, event: ServerEvent) {
    match event {
        ServerEvent::Connect {
            conn,
            hello,
            tx,
            closed,
        } => match hello.kind {
            crate::protocol::ClientKind::Attach { cols, rows } => {
                handle_attach(state, conn, hello, cols, rows, tx, closed).await;
            }
            _ => {
                tracing::warn!(conn, "unexpected control connection through Connect");
                let _ = send_now(
                    &tx,
                    ServerMsg::Fatal {
                        code: ErrorCode::BadRequest,
                        message: "unexpected client kind".to_string(),
                    },
                    CLOSE_SEND_TIMEOUT,
                )
                .await;
            }
        },
        ServerEvent::Input { conn, event } => {
            if is_attached_conn(state, conn) {
                handle_input(state, event);
            }
        }
        ServerEvent::Resize { conn, cols, rows } => {
            let Some(attached) = state.attached.as_mut() else {
                return;
            };
            if attached.conn != conn {
                return;
            }
            let (cols, rows) = clamp_screen_size(cols, rows);
            attached.cols = cols;
            attached.rows = rows;
            state.layout_dirty = true;
            state.view_dirty = true;
            tracing::debug!(conn, cols, rows, "client resized");
        }
        ServerEvent::Command { conn, cmd } => {
            if !is_attached_conn(state, conn) {
                return;
            }
            match cmd {
                Command::Quit => {
                    tracing::info!(conn, "quit requested by client");
                    begin_shutdown(state).await;
                }
                Command::Detach => {
                    tracing::info!(conn, "detach requested by client menu");
                    close_attached(state, DetachReason::ClientRequest).await;
                    flush_state_now(state);
                }
                other => handle_command(state, other),
            }
        }
        ServerEvent::SetConfig { conn, config } => {
            if is_attached_conn(state, conn) {
                handle_set_config(state, *config);
            }
        }
        ServerEvent::ResyncPane { conn, pane } => {
            if !is_attached_conn(state, conn) {
                return;
            }
            sync_layout(state);
            if !pane_visible(state, pane) {
                tracing::debug!(pane, "resync requested for a non-visible pane");
                return;
            }
            let Some(rt) = state.runtime.get_mut(&pane) else {
                tracing::debug!(pane, "resync requested for unknown pane");
                return;
            };
            let delta = extract::full_delta(rt);
            let Some(tx) = state.attached.as_ref().map(|client| client.tx.clone()) else {
                return;
            };
            if let Err(error) = tx.try_send(ServerMsg::Pane(Box::new(delta))) {
                if matches!(error, mpsc::error::TrySendError::Full(_)) {
                    if let Some(rt) = state.runtime.get_mut(&pane) {
                        rt.force_full = true;
                    }
                    state.force_full.insert(pane);
                    state.dirty_panes.insert(pane);
                } else {
                    tracing::debug!(pane, "resync delta dropped: client outbox closed");
                }
            } else {
                state.force_full.remove(&pane);
            }
        }
        ServerEvent::DetachRequest { conn } => {
            if !is_attached_conn(state, conn) {
                return;
            }
            tracing::info!(conn, "client requested detach");
            close_attached(state, DetachReason::ClientRequest).await;
            if state.config.on_close == OnClose::Quit {
                begin_shutdown(state).await;
            } else {
                flush_state_now(state);
            }
        }
        ServerEvent::Disconnected { conn } => {
            if !is_attached_conn(state, conn) {
                return;
            }
            tracing::info!(conn, "client disconnected");
            close_attached(state, DetachReason::ClientRequest).await;
            if state.config.on_close == OnClose::Quit {
                begin_shutdown(state).await;
            } else {
                flush_state_now(state);
            }
        }
        ServerEvent::StatusRequest { reply } => {
            let info = build_status_info(state);
            if reply.send(info).is_err() {
                tracing::debug!("status requester went away");
            }
        }
        ServerEvent::KillRequest { reply } => {
            tracing::info!("kill requested by client");
            state.shutdown = true;
            close_attached(state, DetachReason::Killed).await;
            if reply.send(()).is_err() {
                tracing::debug!("kill requester went away");
            }
        }
        ServerEvent::Pane(event) => handle_pane_event(state, event),
        ServerEvent::StartupCommand {
            pane,
            generation,
            command,
        } => write_startup_command(state, pane, generation, command),
        ServerEvent::SyncFlush {
            pane,
            generation,
            deadline,
        } => {
            if state.sync_scheduled.get(&pane) != Some(&deadline) {
                return;
            }
            state.sync_scheduled.remove(&pane);
            let flushed = {
                let Some(rt) = state.runtime.get_mut(&pane) else {
                    return;
                };
                if rt.generation != generation {
                    return;
                }
                if rt.sync_pending() {
                    rt.flush_sync();
                    tracing::trace!(pane, "synchronized update flushed by timer");
                    true
                } else {
                    false
                }
            };
            if flushed && state.attached.is_some() && pane_visible(state, pane) {
                state.dirty_panes.insert(pane);
            }
        }
        ServerEvent::PersistTick { generation } => {
            if generation != state.persist_generation {
                return;
            }
            state.persist_timer_scheduled = None;
            let now = Instant::now();
            if state.persist.is_due(now) {
                if !save_state_now(state) {
                    tracing::warn!(
                        retry_in_ms = PERSIST_RETRY_DELAY.as_millis(),
                        "debounced state save failed; retrying later"
                    );
                    schedule_persist_retry(state, now);
                }
            } else if let Some(deadline) = state.persist.deadline() {
                // A newer mutation extended the debounce window while this timer was sleeping.
                schedule_persist_tick(state, deadline);
            }
        }
        ServerEvent::Shutdown => {
            tracing::info!("shutdown requested by signal");
            begin_shutdown(state).await;
        }
    }
}

/// Applies a client-provided configuration: sanitize, write `config.toml` preserving comments
/// and only switch the live configuration when the write succeeded.
fn handle_set_config(state: &mut ServerState, mut config: Config) {
    let warnings = config.sanitize();
    for warning in &warnings {
        tracing::warn!(warning = %warning, "configuration value was adjusted");
    }
    if let Err(error) = config.save_preserving(&state.paths.config_file()) {
        tracing::error!(error = %error, "failed to save configuration");
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.config_save_failed")
        );
        toast_error(state, message);
        return;
    }

    state.config = config;
    state.config_warning = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("; "))
    };
    state.layout_dirty = true;
    state.view_dirty = true;
    // Delivered by `flush` right after the View carrying the new configuration.
    let message = i18n::t(state.config.language, "toast.config_saved").to_string();
    queue_pending_toast(state, ToastLevel::Info, message);
}

async fn handle_attach(
    state: &mut ServerState,
    conn: ConnId,
    hello: Hello,
    cols: u16,
    rows: u16,
    tx: mpsc::Sender<ServerMsg>,
    closed: oneshot::Receiver<()>,
) {
    if hello.protocol != crate::protocol::PROTOCOL_VERSION {
        let message = format!(
            "{} (client {}, server {})",
            i18n::t(crate::config::Lang::En, "error.protocol_mismatch"),
            hello.protocol,
            crate::protocol::PROTOCOL_VERSION
        );
        let _ = send_now(
            &tx,
            ServerMsg::Fatal {
                code: ErrorCode::ProtocolMismatch,
                message,
            },
            CLOSE_SEND_TIMEOUT,
        )
        .await;
        return;
    }

    if let Some(existing) = &state.attached {
        tracing::info!(
            conn,
            pid = hello.pid,
            existing_conn = existing.conn,
            "rejecting attach: another client is already attached"
        );
        let message = i18n::t(state.config.language, "error.already_attached").to_string();
        let _ = send_now(
            &tx,
            ServerMsg::Fatal {
                code: ErrorCode::AlreadyAttached,
                message,
            },
            CLOSE_SEND_TIMEOUT,
        )
        .await;
        return;
    }

    let (cols, rows) = clamp_screen_size(cols, rows);
    state.session_id = state.session_id.wrapping_add(1);
    let session = state.session_id;
    state.attached = Some(AttachedClient {
        conn,
        pid: hello.pid,
        cols,
        rows,
        version: hello.version.clone(),
        tx: tx.clone(),
        closed: Some(closed),
    });
    state.layout_dirty = true;
    reset_drags(state);
    // Reattaching counts as visiting the active workspace, so its dormant tab starts fresh.
    wake_active_workspace(state);
    tracing::info!(
        conn,
        pid = hello.pid,
        version = %hello.version,
        cols,
        rows,
        session,
        "client attached"
    );

    // Compute the layout for the client size and resize every visible pane before snapshotting.
    sync_layout(state);

    let welcome = ServerMsg::Welcome {
        protocol: crate::protocol::PROTOCOL_VERSION,
        version: VERSION.to_string(),
        session,
    };
    if !send_now(&tx, welcome, CLOSE_SEND_TIMEOUT).await {
        tracing::warn!(conn, "failed to send welcome message");
        rollback_attach(state, conn);
        return;
    }

    let snapshot = build_snapshot(state);
    if !send_now(
        &tx,
        ServerMsg::Snapshot(Box::new(snapshot)),
        CLOSE_SEND_TIMEOUT,
    )
    .await
    {
        tracing::warn!(conn, "failed to send snapshot");
        rollback_attach(state, conn);
    }
}

/// Reverts a tentative attach whose handshake frames could not be delivered so a later client
/// can still attach. Pending toasts and configuration are preserved; the next attach recomputes
/// the layout and sends a fresh full snapshot.
fn rollback_attach(state: &mut ServerState, conn: ConnId) {
    if state
        .attached
        .as_ref()
        .is_some_and(|client| client.conn == conn)
    {
        state.attached = None;
    }
    reset_drags(state);
    state.dirty_panes.clear();
    state.force_full.clear();
    state.view_dirty = false;
    state.layout_dirty = true;
}

// ---------------------------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------------------------

fn handle_input(state: &mut ServerState, event: InputEvent) {
    match event {
        InputEvent::Key(chord) => {
            let Some(pane) = active_pane(state) else {
                tracing::trace!(?chord, "key dropped: no focused pane");
                return;
            };
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            // Typing into a terminal clears its selection so the highlight does not linger.
            if rt.clear_selection() {
                state.dirty_panes.insert(pane);
                state.force_full.insert(pane);
            }
            let vt_input = crate::platform::pane_uses_vt_input(rt.pid);
            if let Some(bytes) = encode_key_for_pane(
                &chord,
                rt.app_cursor(),
                rt.keyboard_disambiguate(),
                vt_input,
            ) {
                rt.write_input(&bytes);
            }
        }
        InputEvent::Focus { focused } => {
            let Some(pane) = active_pane(state) else {
                return;
            };
            let Some(rt) = state.runtime.get(&pane) else {
                return;
            };
            if rt.focus_events() {
                let sequence: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
                rt.write_input(sequence);
            }
        }
        InputEvent::Mouse(mouse) => handle_mouse(state, mouse),
        InputEvent::Paste { text } => {
            let Some(pane) = active_pane(state) else {
                return;
            };
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            if rt.clear_selection() {
                state.dirty_panes.insert(pane);
                state.force_full.insert(pane);
            }
            let bytes = encode_paste(&text, rt.bracketed_paste());
            if !bytes.is_empty() {
                rt.write_input(&bytes);
            }
        }
    }
}

/// Encodes pasted text for a pane: wrapped in bracketed-paste markers when the inner application
/// enabled that mode (an empty paste becomes an empty bracketed-paste packet), otherwise raw
/// UTF-8 bytes.
fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut bytes = Vec::with_capacity(text.len() + BRACKETED_PASTE_OVERHEAD);
        bytes.extend_from_slice(BRACKETED_PASTE_START);
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(BRACKETED_PASTE_END);
        bytes
    } else {
        text.as_bytes().to_vec()
    }
}

fn focus_pane(state: &mut ServerState, pane: PaneId) {
    if state.zoomed_pane.is_some_and(|zoomed| zoomed != pane) {
        return;
    }
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !tab.panes.contains_key(&pane) || tab.is_minimized(pane) {
        return;
    }
    if tab.active_pane != Some(pane) {
        tab.active_pane = Some(pane);
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

fn clear_active_focus(state: &mut ServerState) {
    if let Some(tab) = state.state.active_tab_mut()
        && tab.active_pane.take().is_some()
    {
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

/// Updates the transient docking candidate, dirtying the layout/view only when its preview
/// geometry changed (placement-only changes still update the stored target without a redraw).
fn set_dock_candidate(state: &mut ServerState, candidate: Option<DockCandidate>) {
    if state.dock_candidate == candidate {
        return;
    }
    let preview_changed = state
        .dock_candidate
        .as_ref()
        .map(|current| &current.preview)
        != candidate.as_ref().map(|next| &next.preview);
    state.dock_candidate = candidate;
    if preview_changed {
        state.layout_dirty = true;
        state.view_dirty = true;
    }
}

fn active_drag_view(drag: &DragState) -> Option<ActiveDrag> {
    match drag {
        DragState::Divider { path, axis } => Some(ActiveDrag::Divider {
            path: path.clone(),
            axis: *axis,
        }),
        DragState::DividerJunction { dividers } => Some(ActiveDrag::DividerJunction {
            dividers: dividers.clone(),
        }),
        DragState::FloatResize { pane, edges, .. } => Some(ActiveDrag::FloatingResize {
            pane: *pane,
            edges: *edges,
        }),
        DragState::FloatMove { pane, .. } | DragState::PaneTitleDrag { pane, .. } => {
            Some(ActiveDrag::PaneTitle { pane: *pane })
        }
        DragState::SidebarResize { .. } => Some(ActiveDrag::SidebarResize),
        DragState::None | DragState::TabReorder { .. } | DragState::WorkspaceReorder { .. } => None,
    }
}

/// Publishes the current drag projection into the layout snapshot, dirtying the view only when it
/// changed.
fn update_active_drag(state: &mut ServerState) {
    let next = active_drag_view(&state.drag);
    if state.layout.active_drag != next {
        state.layout.active_drag = next;
        state.view_dirty = true;
    }
}

/// Ends any mouse gesture in progress (application drags and text selection drags).
fn reset_drags(state: &mut ServerState) {
    state.drag = DragState::None;
    update_active_drag(state);
    state.selection_drag = None;
    state.focus_click_suppress = false;
    state.title_click = None;
    state.floating_restore_click = None;
    if state.dock_candidate.take().is_some() {
        state.layout_dirty = true;
        state.view_dirty = true;
    }
}

/// Rendered display title of a pane, matching the title text drawn on its top border.
fn pane_title_label(state: &ServerState, pane: PaneId) -> String {
    let custom = state
        .state
        .active_tab()
        .and_then(|tab| tab.panes.get(&pane))
        .and_then(pane_title_custom);
    let runtime = state.runtime.get(&pane);
    let osc = runtime.and_then(|rt| rt.osc_title.as_deref());
    let exited = runtime.is_some_and(|rt| rt.exited.is_some());
    pane_display_title(custom, osc, exited, state.config.language)
}

/// Screen rectangle of the title glyph cells drawn on `pane`'s top border, reserving room for the
/// zoom badge when the pane is zoomed and the badge is visible.
fn pane_title_span_for(state: &ServerState, pane: PaneId, outer: Rect) -> Option<Rect> {
    let label = pane_title_label(state, pane);
    let zoom_badge_width = if state.zoomed_pane == Some(pane) {
        let badge = i18n::t(state.config.language, "pane.zoomed_badge");
        zoom_badge_rect(outer, badge).map(|rect| rect.w)
    } else {
        None
    };
    pane_title_span(outer, &label, zoom_badge_width)
}

/// Signed screen rectangle of the title glyph cells drawn on a floating pane's top border.
///
/// Uses the pane's full signed outer frame so title presses on visible cells of a partially
/// offscreen floating pane resolve against its unclipped geometry.
fn signed_pane_title_span_for(
    state: &ServerState,
    pane: PaneId,
    layout_pane: &PaneLayout,
) -> Option<SignedRect> {
    let outer = layout_pane.signed_outer();
    let label = pane_title_label(state, pane);
    let zoom_badge_width = if state.zoomed_pane == Some(pane) {
        let badge = i18n::t(state.config.language, "pane.zoomed_badge");
        signed_zoom_badge_rect(outer, badge).map(|rect| rect.w)
    } else {
        None
    };
    signed_pane_title_span(outer, &label, zoom_badge_width)
}

/// Whether a tiled pane's rendered title can currently detach or zoom.
fn tiled_title_interactive(state: &ServerState, pane: PaneId) -> bool {
    let Some(tab) = state.state.active_tab() else {
        return false;
    };
    let tiled = ops::tiled_panes(&tab.root);
    (tiled.contains(&pane) && tiled.len() > 1)
        || (tab.panes.contains_key(&pane)
            && tab.pane_ids().len() > 1
            && !tab.is_minimized(pane)
            && tiled.contains(&pane))
}

/// Returns the tiled pane whose rendered title text lies under `(col, row)`, if any.
fn tiled_title_at(state: &ServerState, col: u16, row: u16) -> Option<PaneId> {
    state
        .layout
        .panes
        .iter()
        .filter(|layout| !layout.floating && layout.outer.y == row)
        .find_map(|layout| {
            let span = pane_title_span_for(state, layout.pane, layout.outer)?;
            span.contains(col, row).then_some(layout.pane)
        })
}

/// Returns the tiled pane whose title text lies under `(col, row)` for `hit`, if any.
fn tiled_title_click_target(state: &ServerState, hit: &Hit, col: u16, row: u16) -> Option<PaneId> {
    let Hit::PaneBorder {
        pane,
        floating: false,
        ..
    } = hit
    else {
        return None;
    };
    let outer = state
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == *pane && !layout.floating)?
        .outer;
    let span = pane_title_span_for(state, *pane, outer)?;
    (span.contains(col, row) && tiled_title_interactive(state, *pane)).then_some(*pane)
}

/// Returns whether `pointer` is on the rendered title glyphs of a floating pane.
fn floating_title_at(state: &ServerState, pane: PaneId, pointer: SignedPos) -> bool {
    state
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane && layout.floating)
        .and_then(|layout| signed_pane_title_span_for(state, pane, layout))
        .is_some_and(|span| span.contains(pointer))
}

/// Adds or removes a transient zoom for a tiled or floating pane in the active tab.
fn toggle_zoom(state: &mut ServerState, pane: PaneId) {
    if state.zoomed_pane == Some(pane) {
        clear_zoom(state);
        reset_drags(state);
        refresh_visible(state);
        return;
    }
    let valid = state.state.active_tab().is_some_and(|tab| {
        tab.panes.contains_key(&pane)
            && tab.pane_ids().len() > 1
            && !tab.is_minimized(pane)
            && (tab.is_floating(pane) || ops::tiled_panes(&tab.root).contains(&pane))
    });
    if !valid {
        if pane_owner(&state.state, pane).is_none() {
            toast_key(state, ToastLevel::Error, "error.pane_not_found");
        }
        return;
    }
    state.zoomed_pane = Some(pane);
    focus_pane(state, pane);
    reset_drags(state);
    refresh_visible(state);
}

/// Clears a transient zoom before a tab/workspace switch or structural layout change.
///
/// Panes hidden during zoom missed their incremental updates, so every pane of the restored tab
/// is marked for a full redraw.
fn clear_zoom(state: &mut ServerState) {
    if state.zoomed_pane.take().is_some() {
        set_dock_candidate(state, None);
        state.layout_dirty = true;
        state.view_dirty = true;
        let panes: Vec<PaneId> = state
            .state
            .active_tab()
            .map(Tab::pane_ids)
            .unwrap_or_default();
        for pane in panes {
            if state.runtime.contains_key(&pane) {
                state.dirty_panes.insert(pane);
                state.force_full.insert(pane);
            }
        }
    }
}

fn handle_mouse(state: &mut ServerState, m: MouseInput) {
    sync_layout(state);
    let pointer = SignedPos::from_wire(m.col, m.row);
    let left_down = m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left);
    let left_drag = m.kind == MouseKindDto::Drag && m.button == Some(MouseButtonDto::Left);
    let left_up = m.kind == MouseKindDto::Up && m.button == Some(MouseButtonDto::Left);

    // A consumed click swallows the rest of the gesture. A new press recovers if the previous
    // release was intercepted by a client-side overlay.
    if state.focus_click_suppress {
        if left_up || left_down {
            state.focus_click_suppress = false;
        }
        if !left_down {
            return;
        }
    }

    // A new left press while a previous gesture is still active abandons that gesture and any
    // transient docking preview before starting the new one.
    if left_down && !matches!(&state.drag, DragState::None) {
        reset_drags(state);
    }

    let hit = hit_test(&state.layout, m.col, m.row);
    let tiled_title = tiled_title_click_target(state, &hit, m.col, m.row).or_else(|| {
        if matches!(hit, Hit::DividerJunction { .. }) {
            tiled_title_at(state, m.col, m.row)
        } else {
            None
        }
    });

    if left_down {
        let last_restore = state.floating_restore_click.take();
        if let Hit::MinimizedPane(pane) = hit {
            let repeated_restore = last_restore.is_some_and(|(pos, at)| {
                pos.y == m.row && pos.x == m.col && at.elapsed() <= DOUBLE_CLICK_INTERVAL
            });
            if !repeated_restore {
                set_floating_minimized(state, pane, false);
                state.floating_restore_click = Some((Pos { x: m.col, y: m.row }, Instant::now()));
            }
            state.focus_click_suppress = true;
            return;
        }
    }

    // Clicks focus the hit pane and raise floating panes. Consume a focus-only click, except on
    // rendered floating and tiled titles: they also start a move or a double-click zoom.
    if left_down {
        let active_before = active_pane(state);
        if let Hit::Divider { .. } = hit {
            // A divider band covers the adjacent pane borders; focus the pane under the pointer
            // while still starting the divider drag below.
            let underlying = hit_test_ignoring_dividers(&state.layout, m.col, m.row);
            if let Some(pane) = hit_pane(&underlying) {
                focus_pane(state, pane);
            }
        } else if matches!(hit, Hit::DividerJunction { .. }) && tiled_title.is_none() {
            // A divider junction focuses the pane under the pointer like a divider band.
            let underlying = hit_test_ignoring_dividers(&state.layout, m.col, m.row);
            if let Some(pane) = hit_pane(&underlying) {
                focus_pane(state, pane);
            }
        } else if let Some(pane) = floating_hit_pane(state, &hit) {
            if let Some(tab) = state.state.active_tab_mut()
                && raise_floating(tab, pane)
            {
                state.layout_dirty = true;
                state.view_dirty = true;
                mark_state_dirty(state);
            }
            let on_title = floating_title_at(state, pane, pointer);
            if active_before != Some(pane) && !on_title {
                focus_pane(state, pane);
                reset_drags(state);
                state.focus_click_suppress = true;
                return;
            }
            focus_pane(state, pane);
        } else if let Some(pane) = hit_pane(&hit).or(tiled_title) {
            if active_before != Some(pane) {
                focus_pane(state, pane);
                reset_drags(state);
                if tiled_title == Some(pane) {
                    state.title_click = Some((pane, Pos { x: m.col, y: m.row }, Instant::now()));
                }
                state.focus_click_suppress = true;
                return;
            }
            focus_pane(state, pane);
        }
    }

    // A drag in progress keeps receiving drag/release events even when the pointer leaves the
    // region where it started.
    match state.drag.clone() {
        DragState::Divider { path, axis } if left_drag => {
            drag_dividers(state, &[DividerTarget { path, axis }], m.col, m.row);
            return;
        }
        DragState::DividerJunction { dividers } if left_drag => {
            drag_dividers(state, &dividers, m.col, m.row);
            return;
        }
        DragState::TabReorder { tab, start_col, .. } if left_drag => {
            drag_tab(state, tab, start_col, m.col);
            return;
        }
        DragState::TabReorder { tab, moved, .. } if left_up => {
            reset_drags(state);
            if !moved {
                let _ = select_tab(state, tab);
            }
            return;
        }
        DragState::WorkspaceReorder {
            workspace,
            start_row,
            ..
        } if left_drag => {
            drag_workspace(state, workspace, start_row, m.row);
            return;
        }
        DragState::WorkspaceReorder {
            workspace, moved, ..
        } if left_up => {
            reset_drags(state);
            if !moved {
                let _ = select_workspace(state, workspace);
            }
            return;
        }
        DragState::FloatMove {
            pane,
            grab_dx,
            grab_dy,
            ..
        } if left_drag => {
            drag_float_move(state, pane, grab_dx, grab_dy, pointer, m.mods.ctrl);
            return;
        }
        DragState::FloatResize {
            pane,
            edges,
            start_rect,
            start_col,
            start_row,
        } if left_drag => {
            drag_float_resize(
                state, pane, edges, start_rect, start_col, start_row, pointer,
            );
            return;
        }
        DragState::PaneTitleDrag {
            pane,
            start_col,
            start_row,
            grab_dx,
            grab_dy,
            moved,
        } if left_drag => {
            drag_pane_title(
                state, pane, start_col, start_row, grab_dx, grab_dy, moved, pointer, m.col, m.row,
            );
            return;
        }
        DragState::PaneTitleDrag {
            pane,
            start_col,
            start_row,
            moved,
            ..
        } if left_up => {
            let last_click = state.title_click.take();
            reset_drags(state);
            if !moved && (start_col, start_row) == (m.col, m.row) {
                let repeated = last_click.is_some_and(|(previous, pos, at)| {
                    previous == pane
                        && pos.y == m.row
                        && pos.x.abs_diff(m.col) <= DOUBLE_CLICK_COL_TOLERANCE
                        && at.elapsed() <= DOUBLE_CLICK_INTERVAL
                });
                if repeated {
                    toggle_zoom(state, pane);
                } else {
                    state.title_click = Some((pane, Pos { x: m.col, y: m.row }, Instant::now()));
                }
            }
            return;
        }
        DragState::FloatMove {
            pane,
            moved,
            start_col,
            start_row,
            ..
        } if left_up => {
            let placement = if m.mods.ctrl {
                state
                    .dock_candidate
                    .as_ref()
                    .map(|candidate| candidate.placement)
            } else {
                None
            };
            let last_click = state.title_click.take();
            reset_drags(state);
            match placement {
                Some(DockPlacement::WorkspaceEdge(edge)) => {
                    cmd_tile_back(state, pane, Some(edge));
                }
                Some(DockPlacement::PaneEdge { pane: target, edge }) => {
                    cmd_tile_back_at_pane(state, pane, target, edge);
                }
                None if moved && state.zoomed_pane != Some(pane) => {
                    let workspace = if state.layout.workspace.is_empty() {
                        Rect::new(0, 0, DEFAULT_COLS, DEFAULT_ROWS)
                    } else {
                        state.layout.workspace
                    };
                    let min_outer = min_outer_size(state);
                    let fully_outside = state
                        .state
                        .active_tab()
                        .and_then(|tab| tab.floating.iter().find(|entry| entry.pane == pane))
                        .is_some_and(|entry| {
                            floating_is_fully_outside(entry, workspace, min_outer)
                        });
                    if fully_outside {
                        set_floating_minimized(state, pane, true);
                    } else {
                        mark_state_dirty(state);
                    }
                }
                None if moved => {}
                None if (start_col, start_row) == (m.col, m.row) => {
                    let repeated = last_click.is_some_and(|(previous, pos, at)| {
                        previous == pane
                            && pos.y == m.row
                            && pos.x.abs_diff(m.col) <= DOUBLE_CLICK_COL_TOLERANCE
                            && at.elapsed() <= DOUBLE_CLICK_INTERVAL
                    });
                    if repeated {
                        toggle_zoom(state, pane);
                    } else {
                        state.title_click =
                            Some((pane, Pos { x: m.col, y: m.row }, Instant::now()));
                    }
                }
                None => {}
            }
            return;
        }
        DragState::FloatResize { .. } if left_up => {
            reset_drags(state);
            mark_state_dirty(state);
            return;
        }
        DragState::SidebarResize { .. } if left_drag => {
            drag_sidebar(state, m.col);
            return;
        }
        DragState::SidebarResize { start_width, moved } if left_up => {
            reset_drags(state);
            if state.config.sidebar_width != start_width {
                persist_config_or_toast(state);
            }
            if moved {
                mark_state_dirty(state);
            }
            return;
        }
        _ => {}
    }

    // A text selection drag receives the remaining drag and release events even when the pointer
    // leaves the pane; stale anchors on an unfocused pane are dropped.
    if let Some(anchor) = state.selection_drag {
        if active_pane(state) != Some(anchor.pane) {
            state.selection_drag = None;
        } else if left_drag {
            update_selection(state, anchor, m.col, m.row);
            return;
        } else if left_up {
            finish_selection(state, anchor, m.col, m.row);
            state.selection_drag = None;
            return;
        }
    }

    let focused = active_pane(state);
    let modes = match &hit {
        Hit::PaneContent { pane, .. } => state.runtime.get(pane).map(|rt| rt.mouse_modes(&m)),
        _ => None,
    };
    let route = route_mouse(&hit, focused, modes.as_ref(), m.mods, m.kind, m.button);

    // Any button press or release that is not a selection drag ends a stale anchor.
    if matches!(m.kind, MouseKindDto::Down | MouseKindDto::Up) {
        state.selection_drag = None;
    }

    match route {
        Route::Ignore => {}
        Route::TerminalReport => {
            if let Hit::PaneContent { pane, col, row } = hit
                && let Some(pane_modes) = modes.as_ref()
                && let Some(rt) = state.runtime.get(&pane)
                && let Some(bytes) = encode_mouse(&m, col, row, pane_modes)
            {
                rt.write_input(&bytes);
            }
        }
        Route::TerminalLocal => {
            if let Hit::PaneContent { pane, col, row } = hit {
                handle_terminal_local_mouse(state, pane, col, row, &m);
            }
        }
        Route::App => handle_app_mouse(state, &hit, &m),
    }

    if m.kind == MouseKindDto::Up {
        reset_drags(state);
    }
}

/// Saves `config.toml` preserving comments; logs and shows a localized error toast on failure.
fn persist_config_or_toast(state: &mut ServerState) {
    if let Err(error) = state.config.save_preserving(&state.paths.config_file()) {
        tracing::error!(error = %error, "failed to save configuration");
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.config_save_failed")
        );
        toast_error(state, message);
    }
}

/// Detaches a tiled pane into a floating pane once the title drag passes the threshold.
#[allow(clippy::too_many_arguments)]
fn drag_pane_title(
    state: &mut ServerState,
    pane: PaneId,
    start_col: u16,
    start_row: u16,
    grab_dx: i32,
    grab_dy: i32,
    moved: bool,
    pointer: SignedPos,
    col: u16,
    row: u16,
) {
    if moved {
        return;
    }
    let dist_x = (pointer.x - i32::from(start_col)).unsigned_abs();
    let dist_y = (pointer.y - i32::from(start_row)).unsigned_abs();
    let threshold = u32::from(DETACH_DRAG_THRESHOLD);
    if dist_x < threshold && dist_y < threshold {
        return;
    }
    // The last tiled pane of a tab can never be detached into a floating pane.
    let detachable = state.state.active_tab().is_some_and(|tab| {
        let tiled = ops::tiled_panes(&tab.root);
        tiled.contains(&pane) && tiled.len() > 1
    });
    if !detachable {
        return;
    }

    let workspace = state.layout.workspace;
    if workspace.is_empty() {
        return;
    }
    let Some(outer) = state
        .layout
        .panes
        .iter()
        .find(|pane_layout| pane_layout.pane == pane && !pane_layout.floating)
        .map(|pane_layout| pane_layout.outer)
    else {
        return;
    };
    let min_outer = min_outer_size(state);
    let w = configured_dimension(
        state.config.floating_width,
        outer.w,
        min_outer.0,
        workspace.w,
    );
    let h = configured_dimension(
        state.config.floating_height,
        outer.h,
        min_outer.1,
        workspace.h,
    );
    let grab_dx = grab_dx.clamp(0, i32::from(w.saturating_sub(1)));
    let grab_dy = grab_dy.clamp(0, i32::from(h.saturating_sub(1)));
    let new_x = pointer
        .x
        .saturating_sub(grab_dx)
        .saturating_sub(i32::from(workspace.x));
    let new_y = pointer
        .y
        .saturating_sub(grab_dy)
        .saturating_sub(i32::from(workspace.y));

    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !ops::remove_leaf(&mut tab.root, pane) {
        return;
    }
    let z = tab
        .floating
        .iter()
        .map(|entry| entry.z)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    tab.floating.push(FloatingPane {
        pane,
        x: new_x,
        y: new_y,
        w,
        h,
        z,
        minimized: false,
    });
    ops::normalize_floating_z(tab);
    tab.active_pane = Some(pane);
    clear_zoom(state);

    let new_outer_x = i32::from(workspace.x) + new_x;
    let new_outer_y = i32::from(workspace.y) + new_y;
    let new_grab_dx = pointer.x - new_outer_x;
    let new_grab_dy = pointer.y - new_outer_y;
    state.drag = DragState::FloatMove {
        pane,
        grab_dx: new_grab_dx,
        grab_dy: new_grab_dy,
        moved: true,
        start_col: col,
        start_row: row,
    };
    update_active_drag(state);
    state.layout_dirty = true;
    state.view_dirty = true;
    state.dirty_panes.insert(pane);
    state.force_full.insert(pane);
    mark_state_dirty(state);
}

/// Returns the floating pane a left click landed on, if any.
fn floating_hit_pane(state: &ServerState, hit: &Hit) -> Option<PaneId> {
    match hit {
        Hit::PaneBorder {
            pane,
            floating: true,
            ..
        } => Some(*pane),
        Hit::PaneContent { pane, .. } => state
            .layout
            .panes
            .iter()
            .any(|layout| layout.pane == *pane && layout.floating)
            .then_some(*pane),
        _ => None,
    }
}

fn hit_pane(hit: &Hit) -> Option<PaneId> {
    match hit {
        Hit::PaneContent { pane, .. } | Hit::PaneBorder { pane, .. } => Some(*pane),
        _ => None,
    }
}

/// Handles a mouse event inside pane content that belongs to the local terminal (mouse reporting
/// is off or Alt is held).
fn handle_terminal_local_mouse(
    state: &mut ServerState,
    pane: PaneId,
    col: u16,
    row: u16,
    m: &MouseInput,
) {
    match m.kind {
        MouseKindDto::WheelUp => local_wheel(state, pane, true),
        MouseKindDto::WheelDown => local_wheel(state, pane, false),
        MouseKindDto::Down if m.button == Some(MouseButtonDto::Left) => {
            start_selection(state, pane, col, row);
        }
        // Drags and releases of a selection are handled before routing through the active anchor.
        // Right clicks are ignored here: when local they open no fram menu and are not forwarded.
        // Other buttons, moves and horizontal wheels have no local action.
        MouseKindDto::Down
        | MouseKindDto::Up
        | MouseKindDto::Drag
        | MouseKindDto::Move
        | MouseKindDto::WheelLeft
        | MouseKindDto::WheelRight => {}
    }
}

/// Mouse wheel while the event is handled locally: scrollback in the primary screen, arrow keys
/// (when alternate scroll is enabled) in the alternate screen.
fn local_wheel(state: &mut ServerState, pane: PaneId, scroll_up: bool) {
    let Some(rt) = state.runtime.get_mut(&pane) else {
        return;
    };
    let modes = rt.modes();
    if modes.alt_screen {
        if modes.alternate_scroll {
            let bytes = wheel_arrow_bytes(scroll_up, ALT_SCROLL_ARROWS, modes.app_cursor);
            rt.write_input(&bytes);
        }
        return;
    }
    let delta = if scroll_up {
        WHEEL_SCROLL_LINES
    } else {
        -WHEEL_SCROLL_LINES
    };
    rt.scroll_display(delta);
    state.dirty_panes.insert(pane);
}

/// Clamps screen coordinates into the pane's content rectangle and returns zero-based local
/// coordinates. Returns `None` when the pane is not currently laid out.
fn clamp_to_pane_content(
    state: &ServerState,
    pane: PaneId,
    col: u16,
    row: u16,
) -> Option<(u16, u16)> {
    let layout = state
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)?;
    let content = layout.signed_content();
    if content.w == 0 || content.h == 0 {
        return None;
    }
    let pointer = SignedPos::from_wire(col, row);
    let max_x = content.right().saturating_sub(1);
    let max_y = content.bottom().saturating_sub(1);
    let x = pointer.x.clamp(content.x, max_x);
    let y = pointer.y.clamp(content.y, max_y);
    Some((
        u16::try_from(x.saturating_sub(content.x)).unwrap_or(0),
        u16::try_from(y.saturating_sub(content.y)).unwrap_or(0),
    ))
}

/// Starts a selection drag in `pane`, clearing any previous selection there.
fn start_selection(state: &mut ServerState, pane: PaneId, col: u16, row: u16) {
    let Some(rt) = state.runtime.get_mut(&pane) else {
        return;
    };
    let cleared = rt.clear_selection();
    state.selection_drag = Some(SelectionAnchor {
        pane,
        col,
        row,
        dragged: false,
    });
    if cleared {
        state.dirty_panes.insert(pane);
        state.force_full.insert(pane);
        tracing::debug!(pane, "selection cleared for a new drag");
    }
}

/// Updates the selection between `anchor` and the pointer, clamping the pointer to the pane.
fn update_selection(state: &mut ServerState, anchor: SelectionAnchor, col: u16, row: u16) {
    let Some((local_col, local_row)) = clamp_to_pane_content(state, anchor.pane, col, row) else {
        return;
    };
    let Some(rt) = state.runtime.get_mut(&anchor.pane) else {
        return;
    };
    rt.set_selection((anchor.col, anchor.row), (local_col, local_row));
    if let Some(current) = state.selection_drag.as_mut() {
        current.dragged = true;
    }
    state.dirty_panes.insert(anchor.pane);
    state.force_full.insert(anchor.pane);
}

/// Finalizes the selection on button release. The selection is visual only; nothing is copied.
///
/// A plain click without a drag only clears any previous selection (done on press) and does not
/// create a new one.
fn finish_selection(state: &mut ServerState, anchor: SelectionAnchor, col: u16, row: u16) {
    let end =
        clamp_to_pane_content(state, anchor.pane, col, row).unwrap_or((anchor.col, anchor.row));
    if !anchor.dragged && end == (anchor.col, anchor.row) {
        return;
    }
    let Some(rt) = state.runtime.get_mut(&anchor.pane) else {
        return;
    };
    rt.set_selection((anchor.col, anchor.row), end);
    if extract::selection_range(&rt.term).is_none() {
        rt.clear_selection();
    }
    state.dirty_panes.insert(anchor.pane);
    state.force_full.insert(anchor.pane);
}

fn handle_app_mouse(state: &mut ServerState, hit: &Hit, m: &MouseInput) {
    let left_down = m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left);
    let pointer = SignedPos::from_wire(m.col, m.row);
    match hit {
        Hit::Divider { path, axis } => {
            if left_down {
                state.drag = DragState::Divider {
                    path: path.clone(),
                    axis: *axis,
                };
                update_active_drag(state);
            }
        }
        Hit::DividerJunction { dividers } => {
            if left_down {
                if let Some(pane) = tiled_title_at(state, m.col, m.row) {
                    let Some(outer) = state
                        .layout
                        .panes
                        .iter()
                        .find(|layout| layout.pane == pane && !layout.floating)
                        .map(|layout| layout.outer)
                    else {
                        return;
                    };
                    state.drag = DragState::PaneTitleDrag {
                        pane,
                        start_col: m.col,
                        start_row: m.row,
                        grab_dx: i32::from(m.col) - i32::from(outer.x),
                        grab_dy: i32::from(m.row) - i32::from(outer.y),
                        moved: false,
                    };
                } else {
                    state.drag = DragState::DividerJunction {
                        dividers: dividers.clone(),
                    };
                }
                update_active_drag(state);
            }
        }
        Hit::Tab(tab) => handle_tab_mouse(state, *tab, m),
        Hit::TabClose(tab) => {
            if left_down {
                cmd_close_tab(state, *tab);
            }
        }
        Hit::TabAdd => {
            // The client opens the "+" menu locally.
        }
        Hit::HelpButton => {
            // The client opens the keyboard shortcuts help dialog locally.
        }
        Hit::SidebarItem(workspace) => {
            if left_down && state.state.workspaces.iter().any(|ws| ws.id == *workspace) {
                state.drag = DragState::WorkspaceReorder {
                    workspace: *workspace,
                    moved: false,
                    start_row: m.row,
                };
                update_active_drag(state);
            }
        }
        Hit::SidebarResize => {
            if left_down {
                state.drag = DragState::SidebarResize {
                    start_width: state.config.sidebar_width,
                    moved: false,
                };
                update_active_drag(state);
            }
        }
        Hit::SidebarToggle => {
            if left_down {
                if state.state.sidebar_collapsed {
                    state.state.sidebar_collapsed = false;
                    state.config.sidebar_width = DEFAULT_SIDEBAR_WIDTH;
                    persist_config_or_toast(state);
                } else {
                    state.state.sidebar_collapsed = true;
                }
                state.layout_dirty = true;
                state.view_dirty = true;
                mark_state_dirty(state);
            }
        }
        Hit::SidebarEmpty
        | Hit::TabBarEmpty
        | Hit::HintBar
        | Hit::WorkspaceEmpty { .. }
        | Hit::Outside => {
            if left_down {
                clear_active_focus(state);
            }
        }
        Hit::PaneBorder {
            pane,
            floating: true,
            edges,
        } => {
            if left_down {
                let Some(frame) = state
                    .layout
                    .panes
                    .iter()
                    .find(|layout| layout.pane == *pane && layout.floating)
                    .map(|layout| layout.signed_outer())
                else {
                    return;
                };
                if floating_title_at(state, *pane, pointer) {
                    state.drag = DragState::FloatMove {
                        pane: *pane,
                        grab_dx: pointer.x - frame.x,
                        grab_dy: pointer.y - frame.y,
                        moved: false,
                        start_col: m.col,
                        start_row: m.row,
                    };
                    update_active_drag(state);
                } else if state.zoomed_pane != Some(*pane) {
                    let workspace = state.layout.workspace;
                    let start_rect = SignedRect::new(
                        frame.x - i32::from(workspace.x),
                        frame.y - i32::from(workspace.y),
                        frame.w,
                        frame.h,
                    );
                    state.drag = DragState::FloatResize {
                        pane: *pane,
                        edges: *edges,
                        start_rect,
                        start_col: m.col,
                        start_row: m.row,
                    };
                    update_active_drag(state);
                }
            }
        }
        // Handled before the focus and drag routing so the click cannot reach the terminal.
        Hit::MinimizedPane(_) => {}
        Hit::PaneBorder {
            floating: false,
            pane,
            ..
        } => {
            if left_down {
                let outer = state
                    .layout
                    .panes
                    .iter()
                    .find(|layout| layout.pane == *pane && !layout.floating)
                    .map(|layout| layout.outer);
                let Some(outer) = outer else {
                    return;
                };
                if m.row != outer.y {
                    return;
                }
                let on_title = pane_title_span_for(state, *pane, outer)
                    .is_some_and(|span| span.contains(m.col, m.row));
                if on_title {
                    if tiled_title_interactive(state, *pane) {
                        state.drag = DragState::PaneTitleDrag {
                            pane: *pane,
                            start_col: m.col,
                            start_row: m.row,
                            grab_dx: i32::from(m.col) - i32::from(outer.x),
                            grab_dy: i32::from(m.row) - i32::from(outer.y),
                            moved: false,
                        };
                        update_active_drag(state);
                    }
                } else if let Some((path, axis)) =
                    adjacent_vertical_divider(&state.layout, m.col, m.row)
                        .map(|divider| (divider.path.clone(), divider.axis))
                {
                    // Non-title top border of a lower pane in a vertical split resizes the split.
                    state.drag = DragState::Divider { path, axis };
                    update_active_drag(state);
                }
            }
        }
        Hit::PaneContent { .. } => {}
    }
}

/// Resizes the sidebar live while its right border is dragged. Dragging past the collapse
/// threshold collapses the sidebar, keeping the last expanded width in the configuration.
fn drag_sidebar(state: &mut ServerState, col: u16) {
    let Some(attached) = state.attached.as_ref() else {
        return;
    };
    let cols = attached.cols;
    if cols < SIDEBAR_MIN_COLS {
        return;
    }
    let target_w = col.saturating_add(1);
    if target_w <= SIDEBAR_COLLAPSE_COL {
        if !state.state.sidebar_collapsed {
            state.state.sidebar_collapsed = true;
            state.layout_dirty = true;
            state.view_dirty = true;
            mark_state_dirty(state);
        }
        if let DragState::SidebarResize { moved, .. } = &mut state.drag {
            *moved = true;
        }
        return;
    }

    let max_width = (cols / 2).clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    let new_w = target_w.clamp(SIDEBAR_MIN_WIDTH, max_width);
    let mut changed = false;
    if state.state.sidebar_collapsed {
        state.state.sidebar_collapsed = false;
        mark_state_dirty(state);
        changed = true;
    }
    if state.config.sidebar_width != new_w {
        state.config.sidebar_width = new_w;
        changed = true;
    }
    if changed {
        state.layout_dirty = true;
        state.view_dirty = true;
    }
    if let DragState::SidebarResize { moved, .. } = &mut state.drag {
        *moved = true;
    }
}

fn drag_float_move(
    state: &mut ServerState,
    pane: PaneId,
    grab_dx: i32,
    grab_dy: i32,
    pointer: SignedPos,
    ctrl: bool,
) {
    let moved = match &mut state.drag {
        DragState::FloatMove {
            moved,
            start_col,
            start_row,
            ..
        } => {
            if pointer.x != i32::from(*start_col) || pointer.y != i32::from(*start_row) {
                *moved = true;
            }
            *moved
        }
        _ => false,
    };
    if state.zoomed_pane == Some(pane) {
        set_dock_candidate(state, None);
        return;
    }
    let workspace = state.layout.workspace;
    let min_outer = min_outer_size(state);
    let tiled: Vec<(PaneId, Rect)> = state
        .layout
        .panes
        .iter()
        .filter(|layout| !layout.floating)
        .map(|layout| (layout.pane, layout.outer))
        .collect();
    let (candidate, geometry_changed) = {
        let Some(tab) = state.state.active_tab_mut() else {
            return;
        };
        let Some(floating) = tab.floating.iter_mut().find(|f| f.pane == pane) else {
            return;
        };
        let new_x = pointer
            .x
            .saturating_sub(grab_dx)
            .saturating_sub(i32::from(workspace.x));
        let new_y = pointer
            .y
            .saturating_sub(grab_dy)
            .saturating_sub(i32::from(workspace.y));
        let geometry_changed = new_x != floating.x || new_y != floating.y;
        if geometry_changed {
            floating.x = new_x;
            floating.y = new_y;
        }
        let candidate = if ctrl && moved {
            resolve_dock(&tab.root, workspace, min_outer, pointer, &tiled).map(|resolved| {
                DockCandidate {
                    preview: DockPreview {
                        edge: resolved.placement.edge(),
                        rect: resolved.preview.rect,
                        panes: resolved.preview.panes,
                    },
                    placement: resolved.placement,
                }
            })
        } else {
            None
        };
        (candidate, geometry_changed)
    };
    set_dock_candidate(state, candidate);
    if geometry_changed {
        state.layout_dirty = true;
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

#[allow(clippy::too_many_arguments)]
fn drag_float_resize(
    state: &mut ServerState,
    pane: PaneId,
    edges: EdgeMask,
    start_rect: SignedRect,
    start_col: u16,
    start_row: u16,
    pointer: SignedPos,
) {
    if state.zoomed_pane == Some(pane) {
        return;
    }
    let workspace = state.layout.workspace;
    if workspace.is_empty() {
        return;
    }
    let min_outer = min_outer_size(state);
    let dx = pointer.x - i32::from(start_col);
    let dy = pointer.y - i32::from(start_row);
    let ws_w = workspace.w;
    let ws_h = workspace.h;
    let max_x = i32::from(ws_w.saturating_sub(start_rect.w)).max(0);
    let max_y = i32::from(ws_h.saturating_sub(start_rect.h)).max(0);
    let x = start_rect.x.clamp(0, max_x);
    let y = start_rect.y.clamp(0, max_y);
    let start = Rect::new(
        u16::try_from(x).unwrap_or(0),
        u16::try_from(y).unwrap_or(0),
        start_rect.w.min(ws_w),
        start_rect.h.min(ws_h),
    );
    let resized = resize_rect(start, edges, dx, dy, (ws_w, ws_h), min_outer);
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    let Some(floating) = tab.floating.iter_mut().find(|f| f.pane == pane) else {
        return;
    };
    if floating.x == i32::from(resized.x)
        && floating.y == i32::from(resized.y)
        && floating.w == resized.w
        && floating.h == resized.h
    {
        return;
    }
    floating.x = i32::from(resized.x);
    floating.y = i32::from(resized.y);
    floating.w = resized.w;
    floating.h = resized.h;
    state.layout_dirty = true;
    state.view_dirty = true;
    state.dirty_panes.insert(pane);
    state.force_full.insert(pane);
    mark_state_dirty(state);
}

/// Updates every incident split ratio of a divider target set from the same pointer position.
/// All targets are resolved against the pre-update layout snapshot before mutating the active tab,
/// so no ratio update changes another target's precomputed pointer ratio.
fn drag_dividers(state: &mut ServerState, targets: &[DividerTarget], col: u16, row: u16) {
    let updates: Vec<(SplitPath, u16)> = targets
        .iter()
        .filter_map(|target| {
            let divider = state
                .layout
                .dividers
                .iter()
                .find(|divider| divider.path == target.path && divider.axis == target.axis)?;
            Some((
                target.path.clone(),
                ratio_from_pointer(divider.split_rect, target.axis, col, row),
            ))
        })
        .collect();
    if updates.is_empty() {
        return;
    }
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    let mut changed = false;
    for (path, ratio) in updates {
        if let Some(SplitNode::Split { ratio: current, .. }) =
            ops::find_split_mut(&mut tab.root, &path)
            && *current != ratio
        {
            *current = ratio;
            changed = true;
        }
    }
    if changed {
        state.layout_dirty = true;
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

fn handle_tab_mouse(state: &mut ServerState, tab: TabId, m: &MouseInput) {
    match (m.kind, m.button) {
        // Selection happens on release (or on the first actual reorder) so pressing a tab in a
        // truncated strip never recenters the tab window before the drag begins.
        (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
            let exists = state
                .state
                .active_workspace()
                .is_some_and(|ws| ws.tabs.iter().any(|t| t.id == tab));
            if exists {
                state.drag = DragState::TabReorder {
                    tab,
                    moved: false,
                    start_col: m.col,
                };
                update_active_drag(state);
            }
        }
        (MouseKindDto::Down, Some(MouseButtonDto::Middle)) => cmd_close_tab(state, tab),
        _ => {}
    }
}

/// Horizontal distance in cells from column `col` to `rect` (zero when inside `rect`).
fn horizontal_distance(col: u16, rect: Rect) -> u32 {
    if col < rect.x {
        u32::from(rect.x - col)
    } else if col >= rect.right() {
        u32::from(col) - u32::from(rect.right()) + 1
    } else {
        0
    }
}

/// Vertical distance in cells from row `row` to `rect` (zero when inside `rect`).
fn vertical_distance(row: u16, rect: Rect) -> u32 {
    if row < rect.y {
        u32::from(rect.y - row)
    } else if row >= rect.bottom() {
        u32::from(row) - u32::from(rect.bottom()) + 1
    } else {
        0
    }
}

fn drag_tab(state: &mut ServerState, tab: TabId, start_col: u16, col: u16) {
    let (current_index, target_index, was_active) = {
        let Some(ws) = state.state.active_workspace() else {
            return;
        };
        let Some(current_index) = ws.tabs.iter().position(|t| t.id == tab) else {
            return;
        };
        let dragged_rect = state
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == tab)
            .map(|item| item.rect);
        let mut best: Option<(u32, usize)> = None;
        for item in &state.layout.tab_items {
            let distance = horizontal_distance(col, item.rect);
            if let Some(index) = ws.tabs.iter().position(|t| t.id == item.tab)
                && best.is_none_or(|(best_distance, _)| distance < best_distance)
            {
                best = Some((distance, index));
            }
        }
        let Some((_, nearest_index)) = best else {
            return;
        };
        let target = if nearest_index != current_index {
            nearest_index
        } else {
            let Some(rect) = dragged_rect else {
                return;
            };
            if col < rect.x {
                let Some(previous) = current_index.checked_sub(1) else {
                    return;
                };
                previous
            } else if col >= rect.right() {
                current_index.saturating_add(1)
            } else {
                return;
            }
        };
        (current_index, target, ws.active_tab == Some(tab))
    };
    if target_index == current_index {
        return;
    }
    let Some(ws) = state.state.active_workspace_mut() else {
        return;
    };
    if !ops::move_tab_to(ws, tab, target_index) {
        return;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
    if was_active {
        if let DragState::TabReorder { moved, .. } = &mut state.drag {
            *moved = true;
        }
    } else {
        // Dragging an inactive tab makes it active on the first real reorder; `select_tab`
        // resets drags, so restore the reorder gesture afterwards.
        let _ = select_tab(state, tab);
        state.drag = DragState::TabReorder {
            tab,
            moved: true,
            start_col,
        };
        update_active_drag(state);
    }
}

fn drag_workspace(state: &mut ServerState, workspace: WorkspaceId, start_row: u16, row: u16) {
    let (current_index, target_index, was_active) = {
        let Some(current_index) = state
            .state
            .workspaces
            .iter()
            .position(|ws| ws.id == workspace)
        else {
            return;
        };
        let dragged_rect = state
            .layout
            .sidebar_items
            .iter()
            .find(|item| item.workspace == workspace)
            .map(|item| item.rect);
        let mut best: Option<(u32, usize)> = None;
        for item in &state.layout.sidebar_items {
            let distance = vertical_distance(row, item.rect);
            if let Some(index) = state
                .state
                .workspaces
                .iter()
                .position(|ws| ws.id == item.workspace)
                && best.is_none_or(|(best_distance, _)| distance < best_distance)
            {
                best = Some((distance, index));
            }
        }
        let Some((_, nearest_index)) = best else {
            return;
        };
        let target = if nearest_index != current_index {
            nearest_index
        } else {
            let Some(rect) = dragged_rect else {
                return;
            };
            if row < rect.y {
                let Some(previous) = current_index.checked_sub(1) else {
                    return;
                };
                previous
            } else if row >= rect.bottom() {
                current_index.saturating_add(1)
            } else {
                return;
            }
        };
        (
            current_index,
            target,
            state.state.active_workspace == Some(workspace),
        )
    };
    if target_index == current_index {
        return;
    }
    if !ops::move_workspace_to(&mut state.state, workspace, target_index) {
        return;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
    if was_active {
        if let DragState::WorkspaceReorder { moved, .. } = &mut state.drag {
            *moved = true;
        }
    } else {
        // Dragging an inactive workspace selects it on the first real reorder; restore the
        // reorder gesture after `select_workspace` resets drags.
        let _ = select_workspace(state, workspace);
        state.drag = DragState::WorkspaceReorder {
            workspace,
            moved: true,
            start_row,
        };
        update_active_drag(state);
    }
}

fn select_tab(state: &mut ServerState, tab: TabId) -> bool {
    let Some(ws) = state.state.active_workspace_mut() else {
        return false;
    };
    let Some(index) = ws.tabs.iter().position(|t| t.id == tab) else {
        return false;
    };
    let workspace = ws.id;
    let previous = ws.active_tab;
    let changed = previous != Some(tab);

    if let Some(prev_tab) = previous.and_then(|id| ws.tabs.iter_mut().find(|t| t.id == id)) {
        prev_tab.active_pane = None;
    }
    if let Some(new_tab) = ws.tabs.get_mut(index) {
        new_tab.active_pane = None;
    }
    ws.active_tab = Some(tab);
    let woke = state.dormant_workspaces.remove(&workspace);

    reset_drags(state);
    mark_state_dirty(state);
    if changed {
        clear_zoom(state);
        refresh_visible(state);
    } else if woke {
        refresh_visible(state);
    } else {
        state.view_dirty = true;
    }
    true
}

fn select_workspace(state: &mut ServerState, ws_id: WorkspaceId) -> bool {
    if !state.state.workspaces.iter().any(|ws| ws.id == ws_id) {
        return false;
    }
    let changed = state.state.active_workspace != Some(ws_id);
    // Clicking the sidebar clears focus: on the previously active tab and on the selected one.
    if let Some(tab) = state.state.active_tab_mut() {
        tab.active_pane = None;
    }
    state.state.active_workspace = Some(ws_id);
    state.dormant_workspaces.remove(&ws_id);
    if let Some(tab) = state.state.active_tab_mut() {
        tab.active_pane = None;
    }
    reset_drags(state);
    if changed {
        clear_zoom(state);
    }
    mark_state_dirty(state);
    refresh_visible(state);
    true
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

fn handle_command(state: &mut ServerState, cmd: Command) {
    match cmd {
        Command::AddWorkspace { name, path } => cmd_add_workspace(state, name, path),
        Command::RemoveWorkspace { workspace } => cmd_remove_workspace(state, workspace),
        Command::RenameWorkspace { workspace, name } => {
            cmd_rename_workspace(state, workspace, name)
        }
        Command::SelectWorkspace { workspace } => {
            if !select_workspace(state, workspace) {
                toast_key(state, ToastLevel::Error, "error.workspace_not_found");
            }
        }
        Command::MoveWorkspace { workspace, dir } => cmd_move_workspace(state, workspace, dir),
        Command::StopWorkspaceSessions { workspace } => {
            cmd_stop_workspace_sessions(state, workspace)
        }
        Command::NewTab { workspace, cwd } => cmd_new_tab(state, workspace, cwd),
        Command::CloseTab { tab } => cmd_close_tab(state, tab),
        Command::SelectTab { tab } => cmd_select_tab(state, tab),
        Command::RenameTab { tab, title } => cmd_rename_tab(state, tab, title),
        Command::MoveTab { tab, dir } => cmd_move_tab(state, tab, dir),
        Command::SplitPane { pane, axis, cwd } => cmd_split_pane(state, pane, axis, cwd),
        Command::ClosePane { pane } => cmd_close_pane(state, pane),
        Command::FocusPane { pane } => cmd_focus_pane(state, pane),
        Command::FocusDir { dir } => cmd_focus_dir(state, dir),
        Command::RenamePane { pane, title } => cmd_rename_pane(state, pane, title),
        Command::SetStartupCommand {
            pane,
            command,
            delay_ms,
        } => cmd_set_startup_command(state, pane, command, delay_ms),
        Command::RestartPane { pane, skip_startup } => cmd_restart_pane(state, pane, skip_startup),
        Command::RestartTab { tab, skip_startup } => cmd_restart_tab(state, tab, skip_startup),
        Command::NewFloating { workspace, at, cwd } => cmd_new_floating(state, workspace, at, cwd),
        Command::MakeFloating { pane, at } => cmd_make_floating(state, pane, at),
        Command::TileBack { pane, zone } => cmd_tile_back(state, pane, zone),
        Command::ZoomPane { pane } => cmd_zoom_pane(state, pane),
        Command::SetFloatingMinimized { pane, minimized } => {
            cmd_set_floating_minimized(state, pane, minimized)
        }
        Command::Detach | Command::Quit => {
            // Handled asynchronously in `handle_event`.
        }
    }
}

fn cmd_add_workspace(state: &mut ServerState, name: Option<String>, path: String) {
    let lang = state.config.language;
    let raw = path.trim();
    if raw.is_empty() {
        let message = format!("{}: {raw:?}", i18n::t(lang, "error.path_not_found"));
        toast_error(state, message);
        return;
    }
    let mut resolved = PathBuf::from(raw);
    if resolved.is_relative()
        && let Ok(cwd) = std::env::current_dir()
    {
        resolved = cwd.join(resolved);
    }
    match std::fs::metadata(&resolved) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            let message = format!(
                "{}: {}",
                i18n::t(lang, "error.path_not_dir"),
                resolved.display()
            );
            toast_error(state, message);
            return;
        }
        Err(error) => {
            tracing::warn!(path = %resolved.display(), error = %error, "workspace path is not usable");
            let message = format!(
                "{}: {}",
                i18n::t(lang, "error.path_not_found"),
                resolved.display()
            );
            toast_error(state, message);
            return;
        }
    }

    let workspace_name = name
        .as_deref()
        .map(str::trim)
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| dir_name_or_default(&resolved, i18n::t(lang, "workspace.default_name")));

    let pane_id = ops::alloc_id(&mut state.state);
    ops::new_workspace(&mut state.state, workspace_name, resolved.clone(), pane_id);
    reset_drags(state);
    clear_zoom(state);
    mark_state_dirty(state);
    spawn_new_pane(state, pane_id, resolved, &[]);
    state.view_dirty = true;
}

fn cmd_stop_workspace_sessions(state: &mut ServerState, workspace: WorkspaceId) {
    if !state.state.workspaces.iter().any(|ws| ws.id == workspace) {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    }
    let panes = workspace_pane_ids(&state.state, workspace);
    // Late output, exit and delayed startup events from the removed runtimes keep their old
    // generation and are ignored once the panes are restored under fresh generations.
    for &pane in &panes {
        kill_runtime(state, pane);
    }
    state.pending_restore.extend(panes.iter().copied());
    state.dormant_workspaces.insert(workspace);
    if state
        .zoomed_pane
        .is_some_and(|zoomed| panes.contains(&zoomed))
    {
        clear_zoom(state);
    }
    let stopped_drag = match &state.drag {
        DragState::FloatMove { pane, .. }
        | DragState::FloatResize { pane, .. }
        | DragState::PaneTitleDrag { pane, .. } => panes.contains(pane),
        _ => false,
    };
    if stopped_drag {
        reset_drags(state);
    }
    if state
        .title_click
        .is_some_and(|(pane, _, _)| panes.contains(&pane))
    {
        state.title_click = None;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
}

fn cmd_remove_workspace(state: &mut ServerState, workspace: WorkspaceId) {
    let lang = state.config.language;
    if !state.state.workspaces.iter().any(|ws| ws.id == workspace) {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    }
    let was_active = state.state.active_workspace == Some(workspace);
    state.dormant_workspaces.remove(&workspace);
    let panes = ops::close_workspace(&mut state.state, workspace);
    for pane in panes {
        kill_runtime(state, pane);
    }
    reset_drags(state);
    if was_active {
        wake_active_workspace(state);
        clear_zoom(state);
    }
    state.layout_dirty = true;
    if state.state.workspaces.is_empty() {
        let home = home_dir_or_dot();
        let name = dir_name_or_default(&home, i18n::t(lang, "workspace.default_name"));
        let pane_id = ops::alloc_id(&mut state.state);
        ops::new_workspace(&mut state.state, name, home.clone(), pane_id);
        spawn_new_pane(state, pane_id, home, &[]);
    } else {
        refresh_visible(state);
    }
    mark_state_dirty(state);
    state.view_dirty = true;
}

fn cmd_rename_workspace(state: &mut ServerState, workspace: WorkspaceId, name: String) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        toast_key(state, ToastLevel::Error, "error.name_empty");
        return;
    }
    let mut changed = false;
    if let Some(ws) = state
        .state
        .workspaces
        .iter_mut()
        .find(|ws| ws.id == workspace)
    {
        if ws.name != trimmed {
            ws.name = trimmed.to_string();
            changed = true;
        }
    } else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    }
    if changed {
        state.layout_dirty = true;
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

fn cmd_move_workspace(state: &mut ServerState, workspace: WorkspaceId, dir: Dir) {
    let Some(index) = state
        .state
        .workspaces
        .iter()
        .position(|ws| ws.id == workspace)
    else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    let target = match dir {
        Dir::Up => index.checked_sub(1),
        Dir::Down => index.checked_add(1),
        Dir::Left | Dir::Right => return,
    };
    let Some(target) = target else {
        return;
    };
    if !ops::move_workspace_to(&mut state.state, workspace, target) {
        return;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
}

fn cmd_new_tab(state: &mut ServerState, workspace: Option<WorkspaceId>, cwd: Option<String>) {
    let target = workspace.or(state.state.active_workspace);
    let Some(ws_id) = target else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    let Some(ws) = state.state.workspaces.iter().find(|ws| ws.id == ws_id) else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    let ws_path = ws.path.clone();
    let pane_cwd = resolve_pane_cwd(cwd.as_deref(), None, &ws_path);

    if state.state.active_workspace != Some(ws_id) {
        clear_active_focus(state);
        state.state.active_workspace = Some(ws_id);
    }
    let pane_id = ops::alloc_id(&mut state.state);
    let tab_id = ops::alloc_id(&mut state.state);
    let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id) else {
        return;
    };
    if let Some(prev) = ws
        .active_tab
        .and_then(|id| ws.tabs.iter_mut().find(|tab| tab.id == id))
    {
        prev.active_pane = None;
    }
    let tab_id = ops::new_tab(ws, tab_id, None, pane_id);
    if let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
        && let Some(meta) = tab.panes.get_mut(&pane_id)
    {
        meta.cwd = pane_cwd.clone();
    }
    reset_drags(state);
    clear_zoom(state);
    mark_state_dirty(state);
    spawn_new_pane(state, pane_id, pane_cwd, &[]);
    state.view_dirty = true;
}

fn cmd_close_tab(state: &mut ServerState, tab: TabId) {
    let Some(ws) = state.state.active_workspace() else {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    };
    if !ws.tabs.iter().any(|t| t.id == tab) {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    }
    if ws.tabs.len() <= 1 {
        toast_key(state, ToastLevel::Error, "error.last_tab");
        return;
    }
    let Some(ws) = state.state.active_workspace_mut() else {
        return;
    };
    let was_active = ws.active_tab == Some(tab);
    let panes = ops::close_tab(ws, tab);
    for pane in panes {
        kill_runtime(state, pane);
    }
    reset_drags(state);
    state.layout_dirty = true;
    if was_active
        && let Some(ws) = state.state.active_workspace_mut()
        && let Some(active) = ws
            .active_tab
            .and_then(|id| ws.tabs.iter_mut().find(|t| t.id == id))
    {
        active.active_pane = None;
    }
    if was_active {
        wake_active_workspace(state);
        clear_zoom(state);
        refresh_visible(state);
    } else {
        state.view_dirty = true;
    }
    mark_state_dirty(state);
    state.view_dirty = true;
}

fn cmd_select_tab(state: &mut ServerState, tab: TabId) {
    if !select_tab(state, tab) {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
    }
}

fn cmd_rename_tab(state: &mut ServerState, tab: TabId, title: Option<String>) {
    let exists = state
        .state
        .active_workspace()
        .is_some_and(|ws| ws.tabs.iter().any(|t| t.id == tab));
    if !exists {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    }
    let normalized = title
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let mut changed = false;
    if let Some(ws) = state.state.active_workspace_mut()
        && let Some(t) = find_tab_mut(ws, tab)
        && t.title != normalized
    {
        t.title = normalized;
        changed = true;
    }
    if changed {
        // Tab widths depend on the custom title.
        state.layout_dirty = true;
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

fn cmd_move_tab(state: &mut ServerState, tab: TabId, dir: Dir) {
    let Some(ws) = state.state.active_workspace() else {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    };
    let Some(index) = ws.tabs.iter().position(|t| t.id == tab) else {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    };
    let target = match dir {
        Dir::Left => index.checked_sub(1),
        Dir::Right => index.checked_add(1),
        Dir::Up | Dir::Down => return,
    };
    let Some(target) = target else {
        return;
    };
    let Some(ws) = state.state.active_workspace_mut() else {
        return;
    };
    if !ops::move_tab_to(ws, tab, target) {
        return;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
}

fn cmd_split_pane(state: &mut ServerState, pane: Option<PaneId>, axis: Axis, cwd: Option<String>) {
    let Some(ws_idx) = state
        .state
        .active_workspace
        .and_then(|id| state.state.workspaces.iter().position(|ws| ws.id == id))
    else {
        return;
    };
    let Some(tab_idx) = state.state.workspaces[ws_idx].active_tab.and_then(|id| {
        state.state.workspaces[ws_idx]
            .tabs
            .iter()
            .position(|t| t.id == id)
    }) else {
        return;
    };
    let ws_path = state.state.workspaces[ws_idx].path.clone();
    let (target, target_cwd) = {
        let tab = &state.state.workspaces[ws_idx].tabs[tab_idx];
        if !has_pane_capacity(state, tab) {
            return;
        }
        let focused = tab.active_pane;
        let requested = pane.or(focused);
        let tiled = ops::tiled_panes(&tab.root);
        let target = requested
            .filter(|id| tiled.contains(id))
            .or_else(|| ops::last_leaf(&tab.root));
        let target_cwd = target
            .and_then(|id| tab.panes.get(&id))
            .map(|meta| meta.cwd.clone());
        (target, target_cwd)
    };
    clear_zoom(state);
    sync_layout(state);
    let available = match target {
        Some(target) => state
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == target && !pane.floating)
            .map_or(Rect::default(), |pane| pane.outer),
        None => state.layout.workspace,
    };
    let (min_w, min_h) = min_outer_size(state);
    let (required_w, required_h) = match (target, axis) {
        (Some(_), Axis::Horizontal) => (u32::from(min_w) * 2, u32::from(min_h)),
        (Some(_), Axis::Vertical) => (u32::from(min_w), u32::from(min_h) * 2),
        (None, _) => (u32::from(min_w), u32::from(min_h)),
    };
    if u32::from(available.w) < required_w || u32::from(available.h) < required_h {
        toast_key(state, ToastLevel::Warn, "error.split_no_space");
        return;
    }

    let pane_cwd = resolve_pane_cwd(cwd.as_deref(), target_cwd.as_deref(), &ws_path);
    let new_pane = ops::alloc_id(&mut state.state);
    let ws = &mut state.state.workspaces[ws_idx];
    let tab = &mut ws.tabs[tab_idx];
    tab.panes.insert(
        new_pane,
        Pane {
            id: new_pane,
            cwd: pane_cwd.clone(),
            argv: Vec::new(),
            startup_command: None,
            startup_command_delay_ms: 0,
            title: None,
        },
    );
    let inserted = match target {
        Some(target) => ops::split_leaf(&mut tab.root, target, axis, new_pane, RATIO_EVEN),
        None => ops::insert_root_pane(&mut tab.root, new_pane),
    };
    if !inserted {
        ops::insert_root_pane(&mut tab.root, new_pane);
    }
    tab.active_pane = Some(new_pane);

    reset_drags(state);
    mark_state_dirty(state);
    spawn_new_pane(state, new_pane, pane_cwd, &[]);
    state.view_dirty = true;
}

fn cmd_close_pane(state: &mut ServerState, pane: PaneId) {
    let Some((ws_id, tab_id)) = pane_owner(&state.state, pane) else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    let allowed = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.id == ws_id)
        .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == tab_id))
        .is_some_and(|tab| ops::can_remove_pane(tab, pane));
    if !allowed {
        toast_key(state, ToastLevel::Error, "error.last_pane");
        return;
    }
    let in_active_tab = state.state.active_workspace == Some(ws_id)
        && state.state.active_tab().is_some_and(|tab| tab.id == tab_id);
    kill_runtime(state, pane);
    reset_drags(state);

    if let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id)
        && let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
        && !ops::remove_pane_everywhere(tab, pane)
    {
        return;
    }
    if in_active_tab {
        clear_zoom(state);
    }
    state.layout_dirty = true;
    mark_state_dirty(state);
    if state.state.active_workspace == Some(ws_id) {
        refresh_visible(state);
    } else {
        state.view_dirty = true;
    }
}

fn cmd_focus_pane(state: &mut ServerState, pane: Option<PaneId>) {
    match pane {
        Some(pane) => focus_pane(state, pane),
        None => clear_active_focus(state),
    }
}

fn cmd_focus_dir(state: &mut ServerState, dir: Dir) {
    sync_layout(state);
    let rects: Vec<(PaneId, Rect)> = state
        .layout
        .panes
        .iter()
        .filter(|pane| !pane.content.is_empty())
        .map(|pane| (pane.pane, pane.content))
        .collect();
    if rects.is_empty() {
        return;
    }
    let current = active_pane(state);
    let from = match current.filter(|pane| rects.iter().any(|(id, _)| id == pane)) {
        Some(pane) => pane,
        None => {
            focus_pane(state, rects[0].0);
            return;
        }
    };
    if let Some(next) = find_neighbor(&rects, from, dir) {
        focus_pane(state, next);
    }
}

fn cmd_new_floating(
    state: &mut ServerState,
    workspace: Option<WorkspaceId>,
    at: Option<Pos>,
    cwd: Option<String>,
) {
    let target = workspace.or(state.state.active_workspace);
    let Some(ws_id) = target else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    let Some(tab) = state
        .state
        .active_tab()
        .filter(|_| state.state.active_workspace == Some(ws_id))
    else {
        tracing::warn!(
            workspace = ws_id,
            "new floating pane requested for an inactive workspace"
        );
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    if !has_pane_capacity(state, tab) {
        return;
    }
    let Some(ws_path) = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.id == ws_id)
        .map(|ws| ws.path.clone())
    else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    let ws_rect = workspace_rect(state);
    let min_outer = min_outer_size(state);
    let configured = (state.config.floating_width, state.config.floating_height);
    let pane_cwd = resolve_pane_cwd(cwd.as_deref(), None, &ws_path);
    let pane_id = ops::alloc_id(&mut state.state);
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    let index = tab.floating.len();
    let rect = floating_rect_for(ws_rect, at, index, min_outer, configured);
    let z = u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX);
    tab.panes.insert(
        pane_id,
        Pane {
            id: pane_id,
            cwd: pane_cwd.clone(),
            argv: Vec::new(),
            startup_command: None,
            startup_command_delay_ms: 0,
            title: None,
        },
    );
    tab.floating.push(FloatingPane {
        pane: pane_id,
        x: i32::from(rect.x),
        y: i32::from(rect.y),
        w: rect.w,
        h: rect.h,
        z,
        minimized: false,
    });
    tab.active_pane = Some(pane_id);
    ops::normalize_floating_z(tab);

    clear_zoom(state);
    reset_drags(state);
    mark_state_dirty(state);
    state.layout_dirty = true;
    state.view_dirty = true;
    spawn_new_pane(state, pane_id, pane_cwd, &[]);
    state.view_dirty = true;
}

fn has_pane_capacity(state: &ServerState, tab: &Tab) -> bool {
    if tab.pane_ids().len() < MAX_PANES_PER_TAB {
        return true;
    }

    let message = i18n::t(state.config.language, "error.pane_limit")
        .replace("{limit}", &MAX_PANES_PER_TAB.to_string());
    enqueue_toast(state, ToastLevel::Warn, message);
    false
}

fn set_floating_minimized(state: &mut ServerState, pane: PaneId, minimized: bool) {
    if minimized {
        let Some(tab) = state.state.active_tab_mut() else {
            return;
        };
        if !minimize_floating_entry(tab, pane) {
            return;
        }
    } else {
        let can_restore = state.state.active_tab().is_some_and(|tab| {
            tab.floating
                .iter()
                .any(|entry| entry.pane == pane && entry.minimized)
        });
        if !can_restore {
            return;
        }
        let workspace = workspace_rect(state);
        let min_outer = min_outer_size(state);
        let Some(tab) = state.state.active_tab_mut() else {
            return;
        };
        let Some(entry) = tab.floating.iter_mut().find(|entry| entry.pane == pane) else {
            return;
        };
        let (x, y) = restore_floating_position(entry, workspace, min_outer);
        entry.x = x;
        entry.y = y;
        entry.minimized = false;
        raise_floating(tab, pane);
        tab.active_pane = Some(pane);
        if let Some(runtime) = state.runtime.get_mut(&pane) {
            runtime.flush_sync();
        }
        state.dirty_panes.insert(pane);
        state.force_full.insert(pane);
    }

    clear_zoom(state);
    reset_drags(state);
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
}

fn cmd_set_floating_minimized(state: &mut ServerState, pane: PaneId, minimized: bool) {
    let found = state
        .state
        .active_tab()
        .is_some_and(|tab| tab.floating.iter().any(|entry| entry.pane == pane));
    if !found {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    }
    set_floating_minimized(state, pane, minimized);
}

fn cmd_zoom_pane(state: &mut ServerState, pane: PaneId) {
    toggle_zoom(state, pane);
}

fn cmd_make_floating(state: &mut ServerState, pane: PaneId, at: Option<Pos>) {
    let Some(tab) = state.state.active_tab() else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    if tab.is_floating(pane) {
        return;
    }
    let tiled = ops::tiled_panes(&tab.root);
    if !tab.panes.contains_key(&pane) && !tiled.contains(&pane) {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    }
    if tiled.contains(&pane) && tiled.len() <= 1 {
        toast_key(state, ToastLevel::Error, "error.last_pane");
        return;
    }
    let index = tab.floating.len();
    let ws_rect = workspace_rect(state);
    let min_outer = min_outer_size(state);
    let configured = (state.config.floating_width, state.config.floating_height);
    let rect = floating_rect_for(ws_rect, at, index, min_outer, configured);
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !ops::make_floating(tab, pane, (rect.x, rect.y, rect.w, rect.h)) {
        // Not a tiled leaf (already floating or detached); ignore gracefully.
        return;
    }
    clear_zoom(state);
    reset_drags(state);
    state.dirty_panes.insert(pane);
    state.force_full.insert(pane);
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
}

fn cmd_tile_back(state: &mut ServerState, pane: PaneId, zone: Option<Edge>) {
    let Some(tab) = state.state.active_tab() else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    if !tab.is_floating(pane) {
        // Tiled panes are ignored; unknown panes report an error.
        if !tab.panes.contains_key(&pane) && !ops::tiled_panes(&tab.root).contains(&pane) {
            toast_key(state, ToastLevel::Error, "error.pane_not_found");
        }
        return;
    }
    clear_zoom(state);
    let fallback_axis = {
        sync_layout(state);
        state
            .state
            .active_tab()
            .and_then(|tab| ops::last_leaf(&tab.root))
            .and_then(|target| {
                state
                    .layout
                    .panes
                    .iter()
                    .find(|pane| pane.pane == target && !pane.floating)
            })
            .map(|pane| {
                if pane.outer.w >= pane.outer.h {
                    Axis::Horizontal
                } else {
                    Axis::Vertical
                }
            })
            .unwrap_or(Axis::Horizontal)
    };
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !ops::tile_back_with(tab, pane, zone, fallback_axis) {
        return;
    }
    finish_tile_back(state, pane);
}

/// Post-tile-back bookkeeping shared by workspace-edge and pane-relative drops.
fn finish_tile_back(state: &mut ServerState, pane: PaneId) {
    reset_drags(state);
    state.dirty_panes.insert(pane);
    state.force_full.insert(pane);
    state.layout_dirty = true;
    state.view_dirty = true;
    mark_state_dirty(state);
}

/// Tiles the floating `pane` back by splitting the tiled `target` at `edge`.
fn cmd_tile_back_at_pane(state: &mut ServerState, pane: PaneId, target: PaneId, edge: Edge) {
    let Some(tab) = state.state.active_tab() else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    if !tab.is_floating(pane) {
        // Tiled panes are ignored; unknown panes report an error.
        if !tab.panes.contains_key(&pane) && !ops::tiled_panes(&tab.root).contains(&pane) {
            toast_key(state, ToastLevel::Error, "error.pane_not_found");
        }
        return;
    }
    if !ops::tiled_panes(&tab.root).contains(&target) {
        return;
    }
    clear_zoom(state);
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !ops::tile_back_at_pane(tab, pane, target, edge) {
        return;
    }
    finish_tile_back(state, pane);
}

fn cmd_rename_pane(state: &mut ServerState, pane: PaneId, title: Option<String>) {
    let Some((ws_id, tab_id)) = pane_owner(&state.state, pane) else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    let normalized = title
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let mut changed = false;
    if let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id)
        && let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
        && let Some(meta) = tab.panes.get_mut(&pane)
        && meta.title != normalized
    {
        meta.title = normalized;
        changed = true;
    }
    if changed {
        state.layout_dirty = true;
        state.view_dirty = true;
        mark_state_dirty(state);
    }
}

fn cmd_set_startup_command(
    state: &mut ServerState,
    pane: PaneId,
    command: Option<String>,
    delay_ms: u32,
) {
    if pane_owner(&state.state, pane).is_none() {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    }
    if delay_ms > STARTUP_COMMAND_DELAY_MAX_MS {
        toast_key(state, ToastLevel::Error, "error.startup_command_delay");
        return;
    }
    let normalized = match command {
        None => None,
        Some(raw) => match normalize_startup_command(&raw) {
            Ok(value) => value,
            Err(StartupCommandError::ControlCharacter) => {
                toast_key(state, ToastLevel::Error, "error.startup_command_control");
                return;
            }
            Err(StartupCommandError::TooLong) => {
                toast_key(state, ToastLevel::Error, "error.startup_command_too_long");
                return;
            }
        },
    };
    let has_command = normalized.is_some();
    let mut changed = false;
    if with_pane_meta(&mut state.state, pane, |meta| {
        let mut pane_changed = false;
        if meta.startup_command != normalized {
            meta.startup_command = normalized;
            pane_changed = true;
        }
        if meta.startup_command_delay_ms != delay_ms {
            meta.startup_command_delay_ms = delay_ms;
            pane_changed = true;
        }
        if pane_changed {
            changed = true;
        }
    }) && changed
    {
        state.view_dirty = true;
        mark_state_dirty(state);
        tracing::info!(
            pane,
            status = if has_command { "set" } else { "cleared" },
            delay_ms,
            "pane startup command updated"
        );
    }
}

fn cmd_restart_pane(state: &mut ServerState, pane: PaneId, skip_startup: bool) {
    let Some(ws) = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.tabs.iter().any(|tab| tab.panes.contains_key(&pane)))
    else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    restart_panes(state, ws.path.clone(), &[pane], skip_startup);
}

fn cmd_restart_tab(state: &mut ServerState, tab: TabId, skip_startup: bool) {
    let Some((path, panes)) = state.state.active_workspace().and_then(|ws| {
        let target = ws.tabs.iter().find(|t| t.id == tab)?;
        Some((ws.path.clone(), target.pane_ids()))
    }) else {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
        return;
    };
    restart_panes(state, path, &panes, skip_startup);
}

fn restart_panes(state: &mut ServerState, path: PathBuf, panes: &[PaneId], skip_startup: bool) {
    reset_drags(state);
    for &pane in panes {
        tracing::info!(pane, "restarting pane shell");
        kill_runtime(state, pane);
        spawn_saved_pane(state, pane, &path, PaneLaunch::Restart { skip_startup });
    }
    state.view_dirty = true;
}

// ---------------------------------------------------------------------------------------------
// Pane events
// ---------------------------------------------------------------------------------------------

fn handle_pane_event(state: &mut ServerState, event: PaneEvent) {
    match event {
        PaneEvent::Output {
            pane,
            generation,
            bytes,
        } => {
            let (deadline, sync_pending, reported_cwd) = {
                let Some(rt) = state.runtime.get_mut(&pane) else {
                    return;
                };
                if rt.generation != generation {
                    return;
                }
                rt.feed(&bytes);
                let reported_cwd = rt.osc7.feed(&bytes);
                (rt.take_sync_deadline(), rt.sync_pending(), reported_cwd)
            };
            if let Some(cwd) = reported_cwd {
                apply_reported_cwd(state, pane, generation, cwd);
            }
            if state.attached.is_none() || !pane_visible(state, pane) {
                return;
            }
            state.dirty_panes.insert(pane);
            if let Some(deadline) = deadline {
                if state.sync_scheduled.get(&pane) != Some(&deadline) {
                    state.sync_scheduled.insert(pane, deadline);
                    schedule_sync_flush(state, pane, generation, deadline);
                }
            } else if !sync_pending {
                state.sync_scheduled.remove(&pane);
            }
        }
        PaneEvent::Exited {
            pane,
            generation,
            status,
        } => {
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            let exit = ExitInfo {
                code: status.code,
                signal: status.signal,
            };
            tracing::info!(pane, code = ?exit.code, signal = ?exit.signal, "pane shell exited");
            rt.exited = Some(exit);
            rt.flush_sync();
            state.dirty_panes.insert(pane);
            state.view_dirty = true;
            if state
                .state
                .active_tab()
                .is_some_and(|tab| tab.is_minimized(pane))
            {
                state.layout_dirty = true;
            }
            let text = i18n::t(state.config.language, "toast.pane_exited").to_string();
            enqueue_toast(state, ToastLevel::Info, text);
        }
        PaneEvent::WriteFailed {
            pane,
            generation,
            message,
        } => {
            if !generation_matches(state, pane, generation) {
                return;
            }
            tracing::error!(pane, error = %message, "writing to pane pty failed");
            let text = format!(
                "{}: {message}",
                i18n::t(state.config.language, "toast.pty_write_failed")
            );
            enqueue_toast(state, ToastLevel::Error, text);
        }
        PaneEvent::Title {
            pane,
            generation,
            title,
        } => {
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            let title = title.filter(|t| !t.is_empty());
            if rt.osc_title != title {
                tracing::debug!(pane, title = ?title, "pane title changed");
                rt.osc_title = title;
                state.view_dirty = true;
                if state
                    .state
                    .active_tab()
                    .is_some_and(|tab| tab.is_minimized(pane))
                {
                    state.layout_dirty = true;
                }
            }
        }
        PaneEvent::PtyWrite {
            pane,
            generation,
            bytes,
        } => {
            let Some(rt) = state.runtime.get(&pane) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            rt.write_input(&bytes);
        }
        PaneEvent::ClipboardStore {
            pane,
            generation,
            text,
        } => {
            if !generation_matches(state, pane, generation) {
                return;
            }
            if !crate::platform::clipboard_set_text(&text) {
                tracing::debug!(pane, "pane OSC 52 clipboard store failed");
            }
        }
    }
}

/// Applies a working directory reported through OSC 7 to both the runtime and the persisted
/// pane metadata (marking the state dirty so the new cwd is saved).
fn apply_reported_cwd(state: &mut ServerState, pane: PaneId, generation: u64, cwd: PathBuf) {
    let Some(rt) = state.runtime.get(&pane) else {
        return;
    };
    if rt.generation != generation || rt.cwd == cwd {
        return;
    }
    if cwd.as_os_str().is_empty() || cwd.to_str().is_none() {
        tracing::debug!(pane, path = %cwd.display(), "ignoring unusable OSC 7 cwd");
        return;
    }
    tracing::debug!(pane, cwd = %cwd.display(), "pane cwd updated through OSC 7");
    if let Some(rt) = state.runtime.get_mut(&pane) {
        rt.cwd = cwd.clone();
    }
    if with_pane_meta(&mut state.state, pane, |meta| meta.cwd = cwd) {
        mark_state_dirty(state);
        state.view_dirty = true;
    }
}

fn schedule_sync_flush(state: &ServerState, pane: PaneId, generation: u64, deadline: Instant) {
    let tx = state.core_tx.clone();
    let when = tokio::time::Instant::from_std(deadline);
    tokio::spawn(async move {
        tokio::time::sleep_until(when).await;
        let _ = tx
            .send(ServerEvent::SyncFlush {
                pane,
                generation,
                deadline,
            })
            .await;
    });
}

async fn begin_shutdown(state: &mut ServerState) {
    state.shutdown = true;
    close_attached(state, DetachReason::Shutdown).await;
}

async fn close_attached(state: &mut ServerState, reason: DetachReason) {
    let Some(mut attached) = state.attached.take() else {
        return;
    };
    let conn = attached.conn;
    let _ = send_now(
        &attached.tx,
        ServerMsg::Detached { reason },
        CLOSE_SEND_TIMEOUT,
    )
    .await;
    drop(attached.tx);
    if let Some(closed) = attached.closed.take()
        && tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, closed)
            .await
            .is_err()
    {
        tracing::debug!(conn, "timed out waiting for the client writer to flush");
    }
    state.dirty_panes.clear();
    state.force_full.clear();
    state.view_dirty = false;
    reset_drags(state);
    tracing::info!(conn, reason = ?reason, "client detached");
}

async fn shutdown_cleanup(state: &mut ServerState, rx: &mut mpsc::Receiver<ServerEvent>) {
    final_state_save(state);
    close_attached(state, DetachReason::Shutdown).await;

    let pane_ids: Vec<PaneId> = state.runtime.keys().copied().collect();
    for pane in &pane_ids {
        if let Some(rt) = state.runtime.get_mut(pane) {
            rt.flush_sync();
            if rt.exited.is_none() {
                tracing::info!(pane, pid = ?rt.pid, "terminating pane");
                platform::terminate_pane(rt.killer.as_mut(), rt.pid);
            }
        }
    }

    let deadline = tokio::time::Instant::now() + SHUTDOWN_PANE_WAIT;
    loop {
        if state.runtime.values().all(|rt| rt.exited.is_some()) {
            break;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, rx.recv()).await {
            Ok(Some(ServerEvent::Pane(PaneEvent::Exited {
                pane,
                generation,
                status,
            }))) => {
                if let Some(rt) = state.runtime.get_mut(&pane)
                    && rt.generation == generation
                {
                    rt.exited = Some(ExitInfo {
                        code: status.code,
                        signal: status.signal,
                    });
                }
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        }
    }

    let remaining = state
        .runtime
        .values()
        .filter(|rt| rt.exited.is_none())
        .count();
    if remaining > 0 {
        tracing::warn!(
            remaining,
            "panes did not report exit before the shutdown deadline"
        );
    }
    state.runtime.clear();
    tracing::info!("fram server stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RATIO_MAX, RATIO_MIN};
    use crate::protocol::{ClientKind, ErrorCode, Hello, Mods, PROTOCOL_VERSION};

    fn test_state(config_dir: &Path) -> ServerState {
        let paths = Paths::from_config_dir(config_dir.to_path_buf());
        let (persisted, _pane) = PersistedState::single_pane("test", config_dir, config_dir);
        let (core_tx, _core_rx) = mpsc::channel(8);
        let (pane_tx, _pane_rx) = mpsc::channel(8);
        ServerState::new(
            paths,
            Config::default(),
            None,
            persisted,
            BTreeMap::new(),
            1,
            core_tx,
            pane_tx,
        )
    }

    #[test]
    fn encode_paste_wraps_bracketed_paste_and_keeps_empty_packets() {
        assert_eq!(encode_paste("hi", false), b"hi".to_vec());
        assert_eq!(encode_paste("hi", true), b"\x1b[200~hi\x1b[201~".to_vec());
        // An empty paste request becomes an empty bracketed-paste packet so bracketed-paste
        // applications (for example opencode) can read an image from the system clipboard.
        assert_eq!(encode_paste("", true), b"\x1b[200~\x1b[201~".to_vec());
        assert!(encode_paste("", false).is_empty());
    }

    #[test]
    fn failed_save_keeps_state_dirty_until_a_later_save_succeeds() {
        let temp = tempfile::tempdir().expect("temp dir");
        let blocker = temp.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").expect("write blocker file");
        let mut state = test_state(&blocker);
        state.persist.mark(Instant::now());

        assert!(!save_state_now(&mut state));
        assert!(state.persist.is_dirty());
        assert!(state.persist.deadline().is_some());

        std::fs::remove_file(&blocker).expect("remove blocker");
        std::fs::create_dir_all(&blocker).expect("create config dir");
        assert!(save_state_now(&mut state));
        assert!(!state.persist.is_dirty());
        assert_eq!(state.persist.deadline(), None);
        assert!(state.paths.state_file().exists());
    }

    #[tokio::test]
    async fn failed_persist_tick_keeps_dirty_and_schedules_a_retry() {
        let temp = tempfile::tempdir().expect("temp dir");
        let blocker = temp.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").expect("write blocker file");
        let mut state = test_state(&blocker);
        state.persist = PersistScheduler::new(Duration::ZERO);
        state.persist.mark(Instant::now());

        let generation = state.persist_generation;
        handle_event(&mut state, ServerEvent::PersistTick { generation }).await;

        assert!(state.persist.is_dirty());
        let retry_deadline = state
            .persist
            .deadline()
            .expect("retry deadline after a failed save");
        assert!(retry_deadline > Instant::now());
        assert!(retry_deadline <= Instant::now() + PERSIST_RETRY_DELAY);
        assert_eq!(state.persist_timer_scheduled, Some(retry_deadline));

        std::fs::remove_file(&blocker).expect("remove blocker");
        std::fs::create_dir_all(&blocker).expect("create config dir");
        assert!(save_state_now(&mut state));
        assert!(!state.persist.is_dirty());
        assert_eq!(state.persist_timer_scheduled, None);
    }

    #[tokio::test]
    async fn failed_attach_send_rolls_back_the_attachment() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        state.pending_toasts.push(Toast {
            level: ToastLevel::Info,
            message: "kept".to_string(),
        });
        state.drag = DragState::SidebarResize {
            start_width: 20,
            moved: true,
        };
        state.view_dirty = true;

        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let (_closed_tx, closed_rx) = oneshot::channel();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            version: "test".to_string(),
            pid: 1,
            kind: ClientKind::Attach { cols: 80, rows: 24 },
        };

        handle_attach(&mut state, 7, hello, 80, 24, tx, closed_rx).await;

        assert!(state.attached.is_none());
        assert!(state.layout_dirty);
        assert!(!state.view_dirty);
        assert!(state.dirty_panes.is_empty());
        assert!(state.force_full.is_empty());
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.pending_toasts.len(), 1);
        assert_eq!(state.pending_toasts[0].message, "kept");

        // A later attach (with a working outbox) succeeds.
        let (tx, mut rx) = mpsc::channel(OUTBOX_CAPACITY);
        let (_closed_tx, closed_rx) = oneshot::channel();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            version: "test".to_string(),
            pid: 1,
            kind: ClientKind::Attach { cols: 80, rows: 24 },
        };
        handle_attach(&mut state, 8, hello, 80, 24, tx, closed_rx).await;
        assert_eq!(state.attached.as_ref().map(|client| client.conn), Some(8));
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::Welcome { .. })));
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::Snapshot(_))));
    }

    #[test]
    fn flush_returns_false_when_outbox_is_closed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        state.attached = Some(AttachedClient {
            conn: 1,
            pid: 1,
            cols: 80,
            rows: 24,
            version: "test".to_string(),
            tx,
            closed: None,
        });
        state.view_dirty = true;
        state.pending_toasts.push(Toast {
            level: ToastLevel::Info,
            message: "pending".to_string(),
        });

        assert!(!flush(&mut state));
        assert!(state.view_dirty);
        assert_eq!(state.pending_toasts.len(), 1);
    }

    #[test]
    fn flush_without_pending_work_does_not_retry_on_a_full_outbox() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let (tx, _rx) = mpsc::channel(1);
        state.attached = Some(AttachedClient {
            conn: 1,
            pid: 1,
            cols: 80,
            rows: 24,
            version: "test".to_string(),
            tx,
            closed: None,
        });
        // Let the initial layout pass run once, then clear all pending update flags.
        sync_layout(&mut state);
        state.view_dirty = false;
        state.dirty_panes.clear();
        state.force_full.clear();

        assert!(!flush(&mut state));

        state.view_dirty = true;
        assert!(flush(&mut state));
    }

    #[test]
    fn attach_rejects_protocol_mismatch_without_attaching() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let (tx, mut rx) = mpsc::channel(4);
        let (_closed_tx, closed_rx) = oneshot::channel();
        let hello = Hello {
            protocol: PROTOCOL_VERSION + 1,
            version: "test".to_string(),
            pid: 1,
            kind: ClientKind::Attach { cols: 80, rows: 24 },
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(handle_attach(&mut state, 9, hello, 80, 24, tx, closed_rx));

        assert!(state.attached.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(ServerMsg::Fatal {
                code: ErrorCode::ProtocolMismatch,
                ..
            })
        ));
    }

    fn attach_test_client(state: &mut ServerState, capacity: usize) -> mpsc::Receiver<ServerMsg> {
        let (tx, rx) = mpsc::channel(capacity);
        state.attached = Some(AttachedClient {
            conn: 1,
            pid: 1,
            cols: 80,
            rows: 24,
            version: "test".to_string(),
            tx,
            closed: None,
        });
        rx
    }

    fn single_pane_id(state: &ServerState) -> PaneId {
        state
            .state
            .active_tab()
            .and_then(|tab| tab.active_pane)
            .expect("active pane")
    }

    fn pane_meta(state: &ServerState, pane: PaneId) -> &Pane {
        state
            .state
            .workspaces
            .iter()
            .flat_map(|ws| ws.tabs.iter())
            .find_map(|tab| tab.panes.get(&pane))
            .expect("pane metadata")
    }

    fn pane_meta_mut(state: &mut ServerState, pane: PaneId) -> &mut Pane {
        for ws in &mut state.state.workspaces {
            for tab in &mut ws.tabs {
                if let Some(meta) = tab.panes.get_mut(&pane) {
                    return meta;
                }
            }
        }
        panic!("pane metadata");
    }

    fn next_toast(rx: &mut mpsc::Receiver<ServerMsg>) -> Toast {
        match rx.try_recv() {
            Ok(ServerMsg::Toast(toast)) => toast,
            other => panic!("expected toast, got {other:?}"),
        }
    }

    fn add_test_tab(state: &mut ServerState, title: Option<&str>) -> TabId {
        let pane = ops::alloc_id(&mut state.state);
        let tab = ops::alloc_id(&mut state.state);
        let ws = state
            .state
            .active_workspace_mut()
            .expect("active workspace");
        ops::new_tab(ws, tab, title.map(str::to_string), pane)
    }

    fn add_test_workspace(state: &mut ServerState, name: &str) -> WorkspaceId {
        let pane = ops::alloc_id(&mut state.state);
        let path = PathBuf::from("/tmp").join(name);
        ops::new_workspace(&mut state.state, name.to_string(), path, pane)
    }

    fn clear_pending_updates(state: &mut ServerState) {
        state.layout_dirty = false;
        state.view_dirty = false;
        state.persist.mark_clean();
    }

    fn sorted_panes(ids: impl IntoIterator<Item = PaneId>) -> Vec<PaneId> {
        let mut ids: Vec<PaneId> = ids.into_iter().collect();
        ids.sort();
        ids
    }

    fn tab_order(state: &ServerState) -> Vec<TabId> {
        state
            .state
            .active_workspace()
            .map(|ws| ws.tabs.iter().map(|tab| tab.id).collect())
            .unwrap_or_default()
    }

    fn workspace_order(state: &ServerState) -> Vec<WorkspaceId> {
        state.state.workspaces.iter().map(|ws| ws.id).collect()
    }

    fn tab_rect(state: &ServerState, tab: TabId) -> Rect {
        state
            .layout
            .tab_items
            .iter()
            .find(|item| item.tab == tab)
            .expect("tab layout item")
            .rect
    }

    fn sidebar_rect(state: &ServerState, workspace: WorkspaceId) -> Rect {
        state
            .layout
            .sidebar_items
            .iter()
            .find(|item| item.workspace == workspace)
            .expect("sidebar layout item")
            .rect
    }

    fn tab_first_pane(state: &ServerState, tab: TabId) -> PaneId {
        state
            .state
            .workspaces
            .iter()
            .flat_map(|ws| ws.tabs.iter())
            .find(|candidate| candidate.id == tab)
            .and_then(|found| found.panes.keys().next().copied())
            .expect("tab pane")
    }

    fn set_active_tab(state: &mut ServerState, tab: TabId) {
        if let Some(ws) = state.state.active_workspace_mut() {
            ws.active_tab = Some(tab);
        }
        state.layout_dirty = true;
        sync_layout(state);
    }

    fn set_active_workspace(state: &mut ServerState, workspace: WorkspaceId) {
        state.state.active_workspace = Some(workspace);
        state.layout_dirty = true;
        sync_layout(state);
    }

    fn set_tab_active_pane(state: &mut ServerState, tab: TabId, pane: Option<PaneId>) {
        for ws in &mut state.state.workspaces {
            if let Some(found) = ws.tabs.iter_mut().find(|candidate| candidate.id == tab) {
                found.active_pane = pane;
            }
        }
    }

    fn mouse_left_mods(
        state: &mut ServerState,
        kind: MouseKindDto,
        col: u16,
        row: u16,
        mods: Mods,
    ) {
        handle_mouse(
            state,
            MouseInput {
                kind,
                button: Some(MouseButtonDto::Left),
                col,
                row,
                mods,
            },
        );
    }

    fn mouse_left(state: &mut ServerState, kind: MouseKindDto, col: u16, row: u16) {
        mouse_left_mods(state, kind, col, row, Mods::default());
    }

    fn mouse_left_ctrl(state: &mut ServerState, kind: MouseKindDto, col: u16, row: u16) {
        mouse_left_mods(
            state,
            kind,
            col,
            row,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        );
    }

    fn click_left(state: &mut ServerState, col: u16, row: u16) {
        mouse_left(state, MouseKindDto::Down, col, row);
        mouse_left(state, MouseKindDto::Up, col, row);
    }

    fn edge_mask(edges: &[Edge]) -> EdgeMask {
        let mut mask = EdgeMask::default();
        for edge in edges {
            mask.insert(*edge);
        }
        mask
    }

    fn set_active_pane(state: &mut ServerState, pane: PaneId) {
        state
            .state
            .active_tab_mut()
            .expect("active tab")
            .active_pane = Some(pane);
    }

    fn split_test_pane(state: &mut ServerState, target: PaneId, axis: Axis) -> PaneId {
        let template = pane_meta(state, target).clone();
        let pane = ops::alloc_id(&mut state.state);
        let tab = state.state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            Pane {
                id: pane,
                ..template
            },
        );
        assert!(ops::split_leaf(
            &mut tab.root,
            target,
            axis,
            pane,
            RATIO_EVEN
        ));
        state.layout_dirty = true;
        pane
    }

    fn add_test_floating(
        state: &mut ServerState,
        x: i32,
        y: i32,
        w: u16,
        h: u16,
        z: u32,
    ) -> PaneId {
        let template = state
            .state
            .active_tab()
            .and_then(|tab| tab.panes.values().next())
            .cloned()
            .expect("template pane");
        let pane = ops::alloc_id(&mut state.state);
        let tab = state.state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            Pane {
                id: pane,
                ..template
            },
        );
        tab.floating.push(FloatingPane {
            pane,
            x,
            y,
            w,
            h,
            z,
            minimized: false,
        });
        state.layout_dirty = true;
        pane
    }

    fn set_floating_geometry(
        state: &mut ServerState,
        pane: PaneId,
        x: i32,
        y: i32,
        w: u16,
        h: u16,
    ) {
        let entry = state
            .state
            .active_tab_mut()
            .and_then(|tab| tab.floating.iter_mut().find(|entry| entry.pane == pane))
            .expect("floating entry");
        entry.x = x;
        entry.y = y;
        entry.w = w;
        entry.h = h;
        state.layout_dirty = true;
        sync_layout(state);
    }

    fn pane_layout(state: &ServerState, pane: PaneId) -> PaneLayout {
        state
            .layout
            .panes
            .iter()
            .find(|layout| layout.pane == pane)
            .cloned()
            .expect("pane in layout")
    }

    fn pane_outer(state: &ServerState, pane: PaneId) -> Rect {
        pane_layout(state, pane).outer
    }

    fn pane_frame(state: &ServerState, pane: PaneId) -> SignedRect {
        pane_layout(state, pane).signed_outer()
    }

    fn floating_state_entry(state: &ServerState, pane: PaneId) -> FloatingPane {
        state
            .state
            .active_tab()
            .and_then(|tab| tab.floating.iter().find(|entry| entry.pane == pane))
            .cloned()
            .expect("floating entry")
    }

    fn title_cell(state: &ServerState, pane: PaneId) -> (u16, u16) {
        let layout = state
            .layout
            .panes
            .iter()
            .find(|layout| layout.pane == pane)
            .expect("pane in layout");
        let span = if layout.floating {
            signed_pane_title_span_for(state, pane, layout).expect("rendered title span")
        } else {
            let span = pane_title_span_for(state, pane, layout.outer).expect("rendered title span");
            SignedRect::from_rect(span)
        };
        (
            u16::try_from(span.x).unwrap_or(0),
            u16::try_from(span.y).unwrap_or(0),
        )
    }

    fn wire_coord(value: i32) -> u16 {
        u16::try_from(value.rem_euclid(1 << 16)).unwrap_or(0)
    }

    fn attached_floating_state(
        temp: &Path,
        x: i32,
        y: i32,
        w: u16,
        h: u16,
    ) -> (ServerState, mpsc::Receiver<ServerMsg>, PaneId, PaneId) {
        let (mut state, rx) = attach_layout_state(temp);
        let tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, x, y, w, h, 1);
        set_active_pane(&mut state, floating);
        state.layout_dirty = true;
        sync_layout(&mut state);
        (state, rx, tiled, floating)
    }

    fn attach_layout_state(temp: &Path) -> (ServerState, mpsc::Receiver<ServerMsg>) {
        let mut state = test_state(temp);
        let rx = attach_test_client(&mut state, 16);
        state.layout_dirty = true;
        sync_layout(&mut state);
        (state, rx)
    }

    #[tokio::test]
    async fn move_tab_command_reorders_preserves_active_focus_and_validates() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 8);
        let tab1 = state.state.active_tab().expect("tab1").id;
        let pane1 = single_pane_id(&state);
        let tab2 = add_test_tab(&mut state, Some("two"));
        let tab3 = add_test_tab(&mut state, Some("three"));
        set_active_tab(&mut state, tab1);
        set_tab_active_pane(&mut state, tab1, Some(pane1));
        clear_pending_updates(&mut state);

        // Wrong-axis and boundary moves are silent no-ops without dirtying state.
        cmd_move_tab(&mut state, tab1, Dir::Up);
        cmd_move_tab(&mut state, tab1, Dir::Down);
        cmd_move_tab(&mut state, tab1, Dir::Left);
        assert_eq!(tab_order(&state), vec![tab1, tab2, tab3]);
        assert!(!state.layout_dirty);
        assert!(!state.view_dirty);
        assert!(!state.persist.is_dirty());
        assert!(rx.try_recv().is_err());

        // Moving an inactive tab right keeps the active tab and its focus.
        let drag_before = DragState::SidebarResize {
            start_width: 20,
            moved: false,
        };
        state.drag = drag_before.clone();
        cmd_move_tab(&mut state, tab2, Dir::Right);
        assert_eq!(tab_order(&state), vec![tab1, tab3, tab2]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), Some(pane1));
        assert_eq!(state.drag, drag_before, "move commands do not reset drags");
        assert!(state.layout_dirty);
        assert!(state.view_dirty);
        assert!(state.persist.is_dirty());
        assert!(rx.try_recv().is_err());
        state.drag = DragState::None;
        clear_pending_updates(&mut state);

        // Moving left reverses it and moving the active tab preserves focus.
        cmd_move_tab(&mut state, tab2, Dir::Left);
        assert_eq!(tab_order(&state), vec![tab1, tab2, tab3]);
        clear_pending_updates(&mut state);
        cmd_move_tab(&mut state, tab1, Dir::Right);
        assert_eq!(tab_order(&state), vec![tab2, tab1, tab3]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), Some(pane1));
        assert!(state.layout_dirty && state.view_dirty && state.persist.is_dirty());

        // Moving right past the end and wrong-axis moves on existing tabs are no-ops.
        clear_pending_updates(&mut state);
        let before = state.state.clone();
        cmd_move_tab(&mut state, tab3, Dir::Right);
        cmd_move_tab(&mut state, tab3, Dir::Up);
        assert_eq!(state.state, before);
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
        assert!(rx.try_recv().is_err());

        // A missing tab (including one from another workspace) toasts and changes nothing.
        cmd_move_tab(&mut state, 9999, Dir::Left);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.tab_not_found")
        );
        assert_eq!(state.state, before);
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
    }

    #[tokio::test]
    async fn move_workspace_command_reorders_preserves_active_focus_and_validates() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 8);
        let ws0 = state.state.active_workspace.expect("ws0");
        let pane0 = single_pane_id(&state);
        let ws0_tab = state.state.active_tab().expect("tab").id;
        set_tab_active_pane(&mut state, ws0_tab, Some(pane0));
        let ws1 = add_test_workspace(&mut state, "one");
        let ws2 = add_test_workspace(&mut state, "two");
        set_active_workspace(&mut state, ws0);
        set_tab_active_pane(&mut state, ws0_tab, Some(pane0));
        clear_pending_updates(&mut state);

        // Wrong-axis and boundary moves are silent no-ops.
        cmd_move_workspace(&mut state, ws0, Dir::Left);
        cmd_move_workspace(&mut state, ws0, Dir::Right);
        cmd_move_workspace(&mut state, ws0, Dir::Up);
        assert_eq!(workspace_order(&state), vec![ws0, ws1, ws2]);
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
        assert!(rx.try_recv().is_err());

        // Moving an inactive workspace up keeps the active workspace and focus.
        cmd_move_workspace(&mut state, ws1, Dir::Up);
        assert_eq!(workspace_order(&state), vec![ws1, ws0, ws2]);
        assert_eq!(state.state.active_workspace, Some(ws0));
        assert_eq!(active_pane(&state), Some(pane0));
        assert!(state.layout_dirty && state.view_dirty && state.persist.is_dirty());
        assert!(rx.try_recv().is_err());
        clear_pending_updates(&mut state);

        cmd_move_workspace(&mut state, ws1, Dir::Down);
        assert_eq!(workspace_order(&state), vec![ws0, ws1, ws2]);
        clear_pending_updates(&mut state);

        // Moving the active workspace keeps it active with its focus intact.
        cmd_move_workspace(&mut state, ws0, Dir::Down);
        assert_eq!(workspace_order(&state), vec![ws1, ws0, ws2]);
        assert_eq!(state.state.active_workspace, Some(ws0));
        assert_eq!(active_pane(&state), Some(pane0));

        // Moving down past the end is a silent no-op.
        clear_pending_updates(&mut state);
        let before = state.state.clone();
        cmd_move_workspace(&mut state, ws2, Dir::Down);
        assert_eq!(state.state, before);
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
        assert!(rx.try_recv().is_err());

        // An unknown workspace toasts without mutation.
        cmd_move_workspace(&mut state, 9999, Dir::Up);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.workspace_not_found")
        );
        assert_eq!(state.state, before);
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
    }

    #[tokio::test]
    async fn tab_drag_reorders_activates_inactive_tab_and_resets_on_release() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let tab1 = state.state.active_tab().expect("tab1").id;
        let tab2 = add_test_tab(&mut state, None);
        let tab3 = add_test_tab(&mut state, None);
        let pane2 = tab_first_pane(&state, tab2);
        set_active_tab(&mut state, tab2);
        set_tab_active_pane(&mut state, tab2, Some(pane2));
        assert_eq!(state.layout.tab_items.len(), 3);

        // Pressing an inactive tab does not select it or recenter the strip before dragging.
        let rect1 = tab_rect(&state, tab1);
        let rect2 = tab_rect(&state, tab2);
        let start_col = rect1.x + 1;
        let row = rect1.y;
        mouse_left(&mut state, MouseKindDto::Down, start_col, row);
        assert_eq!(
            state.drag,
            DragState::TabReorder {
                tab: tab1,
                moved: false,
                start_col,
            }
        );
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab2));
        assert_eq!(active_pane(&state), Some(pane2));
        assert_eq!(tab_order(&state), vec![tab1, tab2, tab3]);

        // Dragging over tab2 swaps tab1 into tab2's slot and activates tab1 on the first reorder.
        let drag_col = rect2.x + 2;
        mouse_left(&mut state, MouseKindDto::Drag, drag_col, row);
        assert_eq!(tab_order(&state), vec![tab2, tab1, tab3]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), None, "switching tabs clears focus");
        assert_eq!(
            state.drag,
            DragState::TabReorder {
                tab: tab1,
                moved: true,
                start_col,
            }
        );
        assert!(state.view_dirty && state.persist.is_dirty());

        // Dragging back to the press column still follows the nearest tab after the reorder.
        mouse_left(&mut state, MouseKindDto::Drag, start_col, row);
        assert_eq!(tab_order(&state), vec![tab1, tab2, tab3]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        mouse_left(&mut state, MouseKindDto::Drag, drag_col, row);
        assert_eq!(tab_order(&state), vec![tab2, tab1, tab3]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));

        // Release ends the drag without selecting again or changing the order.
        mouse_left(&mut state, MouseKindDto::Up, drag_col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), None);
        assert_eq!(tab_order(&state), vec![tab2, tab1, tab3]);

        // Dragging the already active tab keeps its focus and does not re-select it.
        let pane1 = tab_first_pane(&state, tab1);
        set_tab_active_pane(&mut state, tab1, Some(pane1));
        sync_layout(&mut state);
        let rect1 = tab_rect(&state, tab1);
        let rect2 = tab_rect(&state, tab2);
        let start_col = rect1.x + 1;
        mouse_left(&mut state, MouseKindDto::Down, start_col, row);
        mouse_left(&mut state, MouseKindDto::Drag, rect2.x + 2, row);
        assert_eq!(tab_order(&state), vec![tab1, tab2, tab3]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), Some(pane1));
        assert!(matches!(
            state.drag,
            DragState::TabReorder {
                tab,
                moved: true,
                ..
            } if tab == tab1
        ));
        mouse_left(&mut state, MouseKindDto::Up, rect2.x + 2, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(active_pane(&state), Some(pane1));
    }

    #[tokio::test]
    async fn tab_click_selects_on_release_and_middle_click_still_closes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let tab1 = state.state.active_tab().expect("tab1").id;
        let pane1 = single_pane_id(&state);
        let tab2 = add_test_tab(&mut state, None);
        let pane2 = tab_first_pane(&state, tab2);
        set_active_tab(&mut state, tab1);
        set_tab_active_pane(&mut state, tab1, Some(pane1));
        sync_layout(&mut state);
        let rect2 = tab_rect(&state, tab2);
        let col = rect2.x + 1;
        let row = rect2.y;

        // Down only arms the gesture; release selects the tab and clears pane focus.
        mouse_left(&mut state, MouseKindDto::Down, col, row);
        assert_eq!(
            state.drag,
            DragState::TabReorder {
                tab: tab2,
                moved: false,
                start_col: col,
            }
        );
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab1));
        assert_eq!(active_pane(&state), Some(pane1));
        mouse_left(&mut state, MouseKindDto::Up, col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab2));
        assert_eq!(active_pane(&state), None);
        assert_eq!(tab1_active_pane(&state, tab1), None);

        // Clicking the already active tab also clears its focus.
        set_tab_active_pane(&mut state, tab2, Some(pane2));
        assert_eq!(active_pane(&state), Some(pane2));
        sync_layout(&mut state);
        let rect2 = tab_rect(&state, tab2);
        mouse_left(&mut state, MouseKindDto::Down, rect2.x + 1, rect2.y);
        mouse_left(&mut state, MouseKindDto::Up, rect2.x + 1, rect2.y);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab2));
        assert_eq!(active_pane(&state), None);
        assert_eq!(state.drag, DragState::None);

        // Middle click on an inactive tab closes it immediately without starting a drag.
        sync_layout(&mut state);
        let rect1 = tab_rect(&state, tab1);
        handle_mouse(
            &mut state,
            MouseInput {
                kind: MouseKindDto::Down,
                button: Some(MouseButtonDto::Middle),
                col: rect1.x + 1,
                row: rect1.y,
                mods: Default::default(),
            },
        );
        assert_eq!(state.drag, DragState::None);
        assert_eq!(tab_order(&state), vec![tab2]);
    }

    fn tab1_active_pane(state: &ServerState, tab: TabId) -> Option<PaneId> {
        state
            .state
            .workspaces
            .iter()
            .flat_map(|ws| ws.tabs.iter())
            .find(|candidate| candidate.id == tab)
            .and_then(|found| found.active_pane)
    }

    #[tokio::test]
    async fn truncated_tab_strip_drag_steps_one_slot_instead_of_jumping() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let mut tabs = vec![state.state.active_tab().expect("tab0").id];
        for _ in 0..7 {
            tabs.push(add_test_tab(&mut state, None));
        }
        let active = tabs[4];
        let dragged = tabs[5];
        set_active_tab(&mut state, active);
        assert!(state.layout.tab_items.len() < tabs.len());
        assert_eq!(
            state.layout.tab_items.first().map(|item| item.tab),
            Some(active)
        );
        assert_eq!(
            state.layout.tab_items.get(1).map(|item| item.tab),
            Some(dragged)
        );

        let active_rect = tab_rect(&state, active);
        let dragged_rect = tab_rect(&state, dragged);
        let start_col = dragged_rect.x + 2;
        let row = dragged_rect.y;
        mouse_left(&mut state, MouseKindDto::Down, start_col, row);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(active));

        // Dragging left onto the active tab swaps with the immediate predecessor only.
        mouse_left(&mut state, MouseKindDto::Drag, active_rect.x + 2, row);
        let mut expected = tabs.clone();
        expected.swap(4, 5);
        assert_eq!(tab_order(&state), expected);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(dragged));
        assert!(matches!(
            state.drag,
            DragState::TabReorder { tab, moved: true, .. } if tab == dragged
        ));

        // Dragging one cell left of the dragged tab steps past the visible window edge by one.
        sync_layout(&mut state);
        let dragged_rect = tab_rect(&state, dragged);
        assert_eq!(dragged_rect.x, active_rect.x);
        let edge_col = dragged_rect.x.saturating_sub(1);
        mouse_left(&mut state, MouseKindDto::Drag, edge_col, row);
        let moved = expected.remove(4);
        expected.insert(3, moved);
        assert_eq!(tab_order(&state), expected);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(dragged));

        // Release resets the gesture without selecting or reordering again.
        mouse_left(&mut state, MouseKindDto::Up, edge_col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(tab_order(&state), expected);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(dragged));
    }

    #[tokio::test]
    async fn tab_drag_edges_and_unknown_targets_are_noops() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let tab1 = state.state.active_tab().expect("tab1").id;
        let pane1 = single_pane_id(&state);
        let tab2 = add_test_tab(&mut state, None);
        set_active_tab(&mut state, tab2);
        let pane2 = tab_first_pane(&state, tab2);
        set_tab_active_pane(&mut state, tab2, Some(pane2));
        clear_pending_updates(&mut state);

        // Active last tab dragged right past the end: clamped no-op, focus kept until release.
        let rect2 = tab_rect(&state, tab2);
        let start_col = rect2.x + 1;
        let row = rect2.y;
        mouse_left(&mut state, MouseKindDto::Down, start_col, row);
        mouse_left(&mut state, MouseKindDto::Drag, rect2.right() + 3, row);
        assert_eq!(tab_order(&state), vec![tab1, tab2]);
        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(tab2));
        assert_eq!(active_pane(&state), Some(pane2));
        assert_eq!(
            state.drag,
            DragState::TabReorder {
                tab: tab2,
                moved: false,
                start_col,
            }
        );
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());

        // First active tab dragged left past the start is also a no-op.
        mouse_left(&mut state, MouseKindDto::Up, start_col, row);
        set_active_tab(&mut state, tab1);
        set_tab_active_pane(&mut state, tab1, Some(pane1));
        clear_pending_updates(&mut state);
        let rect1 = tab_rect(&state, tab1);
        let start_col = rect1.x + 1;
        mouse_left(&mut state, MouseKindDto::Down, start_col, row);
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            rect1.x.saturating_sub(2),
            row,
        );
        assert_eq!(tab_order(&state), vec![tab1, tab2]);
        assert_eq!(active_pane(&state), Some(pane1));
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
        mouse_left(&mut state, MouseKindDto::Up, start_col, row);
        assert_eq!(state.drag, DragState::None);

        // Unknown tab ids in drags and stale releases are ignored safely.
        let before = state.state.clone();
        drag_tab(&mut state, 9999, 0, 10);
        state.drag = DragState::TabReorder {
            tab: 9999,
            moved: false,
            start_col: 0,
        };
        mouse_left(&mut state, MouseKindDto::Up, 0, 0);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state, before);
    }

    #[tokio::test]
    async fn workspace_drag_reorders_activates_and_preserves_focus() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let ws0 = state.state.active_workspace.expect("ws0");
        let pane0 = single_pane_id(&state);
        let ws0_tab = state.state.active_tab().expect("tab").id;
        set_tab_active_pane(&mut state, ws0_tab, Some(pane0));
        let ws1 = add_test_workspace(&mut state, "one");
        let ws2 = add_test_workspace(&mut state, "two");
        let ws3 = add_test_workspace(&mut state, "three");
        set_active_workspace(&mut state, ws0);
        set_tab_active_pane(&mut state, ws0_tab, Some(pane0));

        let rect1 = sidebar_rect(&state, ws1);
        let rect2 = sidebar_rect(&state, ws2);
        let col = rect1.x + 1;
        let start_row = rect1.y;
        mouse_left(&mut state, MouseKindDto::Down, col, start_row);
        assert_eq!(
            state.drag,
            DragState::WorkspaceReorder {
                workspace: ws1,
                moved: false,
                start_row,
            }
        );
        assert_eq!(state.state.active_workspace, Some(ws0));
        assert_eq!(active_pane(&state), Some(pane0));

        // Dragging onto ws2 moves ws1 down one slot and selects it on the first reorder.
        mouse_left(&mut state, MouseKindDto::Drag, col, rect2.y);
        assert_eq!(workspace_order(&state), vec![ws0, ws2, ws1, ws3]);
        assert_eq!(state.state.active_workspace, Some(ws1));
        assert_eq!(
            active_pane(&state),
            None,
            "switching workspaces clears focus"
        );
        assert_eq!(
            state.drag,
            DragState::WorkspaceReorder {
                workspace: ws1,
                moved: true,
                start_row,
            }
        );
        assert!(state.view_dirty && state.persist.is_dirty());

        // Dragging back to the press row still follows the nearest workspace after the reorder.
        mouse_left(&mut state, MouseKindDto::Drag, col, start_row);
        assert_eq!(workspace_order(&state), vec![ws0, ws1, ws2, ws3]);
        assert_eq!(state.state.active_workspace, Some(ws1));
        mouse_left(&mut state, MouseKindDto::Drag, col, rect2.y);
        assert_eq!(workspace_order(&state), vec![ws0, ws2, ws1, ws3]);
        assert_eq!(state.state.active_workspace, Some(ws1));

        // Release ends the drag without selecting again.
        mouse_left(&mut state, MouseKindDto::Up, col, rect2.y);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state.active_workspace, Some(ws1));
        assert_eq!(workspace_order(&state), vec![ws0, ws2, ws1, ws3]);

        // Dragging the already active workspace up keeps its focus.
        let active_tab = state.state.active_tab().expect("active tab").id;
        let ws1_pane = tab_first_pane(&state, active_tab);
        set_tab_active_pane(&mut state, active_tab, Some(ws1_pane));
        sync_layout(&mut state);
        let rect1 = sidebar_rect(&state, ws1);
        let rect2 = sidebar_rect(&state, ws2);
        let start_row = rect1.y;
        mouse_left(&mut state, MouseKindDto::Down, col, start_row);
        mouse_left(&mut state, MouseKindDto::Drag, col, rect2.y);
        assert_eq!(workspace_order(&state), vec![ws0, ws1, ws2, ws3]);
        assert_eq!(state.state.active_workspace, Some(ws1));
        assert_eq!(active_pane(&state), Some(ws1_pane));
        assert!(matches!(
            state.drag,
            DragState::WorkspaceReorder {
                workspace,
                moved: true,
                ..
            } if workspace == ws1
        ));
        mouse_left(&mut state, MouseKindDto::Up, col, rect2.y);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(active_pane(&state), Some(ws1_pane));

        // Active last workspace dragged past the bottom edge is a clamped no-op.
        set_active_workspace(&mut state, ws3);
        let ws3_tab = state.state.active_tab().expect("ws3 tab").id;
        let ws3_pane = tab_first_pane(&state, ws3_tab);
        set_tab_active_pane(&mut state, ws3_tab, Some(ws3_pane));
        clear_pending_updates(&mut state);
        let rect3 = sidebar_rect(&state, ws3);
        let start_row = rect3.y;
        let bottom_row = state.layout.sidebar.bottom().saturating_sub(1);
        mouse_left(&mut state, MouseKindDto::Down, col, start_row);
        mouse_left(&mut state, MouseKindDto::Drag, col, bottom_row);
        assert_eq!(workspace_order(&state), vec![ws0, ws1, ws2, ws3]);
        assert_eq!(state.state.active_workspace, Some(ws3));
        assert_eq!(active_pane(&state), Some(ws3_pane));
        assert_eq!(
            state.drag,
            DragState::WorkspaceReorder {
                workspace: ws3,
                moved: false,
                start_row,
            }
        );
        assert!(!state.layout_dirty && !state.view_dirty && !state.persist.is_dirty());
        mouse_left(&mut state, MouseKindDto::Up, col, bottom_row);
        assert_eq!(state.drag, DragState::None);
    }

    #[tokio::test]
    async fn workspace_click_selects_on_release_and_sidebar_edge_resizes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let _rx = attach_test_client(&mut state, 8);
        let ws0 = state.state.active_workspace.expect("ws0");
        let pane0 = single_pane_id(&state);
        let ws0_tab = state.state.active_tab().expect("tab").id;
        let ws1 = add_test_workspace(&mut state, "one");
        set_active_workspace(&mut state, ws0);
        set_tab_active_pane(&mut state, ws0_tab, Some(pane0));

        let rect1 = sidebar_rect(&state, ws1);
        let col = rect1.x + 1;
        let row = rect1.y;
        mouse_left(&mut state, MouseKindDto::Down, col, row);
        assert_eq!(
            state.drag,
            DragState::WorkspaceReorder {
                workspace: ws1,
                moved: false,
                start_row: row,
            }
        );
        assert_eq!(state.state.active_workspace, Some(ws0));
        assert_eq!(active_pane(&state), Some(pane0));
        mouse_left(&mut state, MouseKindDto::Up, col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state.active_workspace, Some(ws1));
        assert_eq!(active_pane(&state), None);
        assert_eq!(
            tab1_active_pane(&state, state.state.active_tab().expect("tab").id),
            None
        );

        // The rightmost sidebar column still starts a sidebar resize, not a workspace drag.
        sync_layout(&mut state);
        let resize_col = state.layout.sidebar.right().saturating_sub(1);
        mouse_left(&mut state, MouseKindDto::Down, resize_col, row);
        assert!(matches!(
            state.drag,
            DragState::SidebarResize { moved: false, .. }
        ));
        mouse_left(&mut state, MouseKindDto::Up, resize_col, row);
        assert_eq!(state.drag, DragState::None);

        // Unknown workspaces in direct drag calls and stale releases are ignored safely.
        let before = state.state.clone();
        drag_workspace(&mut state, 9999, 0, 5);
        state.drag = DragState::WorkspaceReorder {
            workspace: 9999,
            moved: false,
            start_row: 0,
        };
        mouse_left(&mut state, MouseKindDto::Up, col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.state, before);
    }

    #[test]
    fn split_rejects_insufficient_space_before_allocating_a_pane() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 4);
        state.config.min_pane_width = 28;
        state.config.min_pane_height = 10;
        let before = state.state.clone();

        for axis in [Axis::Horizontal, Axis::Vertical] {
            cmd_split_pane(&mut state, None, axis, None);
            assert_eq!(
                next_toast(&mut rx).message,
                "Cannot split pane: not enough space"
            );
            assert_eq!(state.state, before);
            assert!(state.runtime.is_empty());
        }
    }

    #[test]
    fn pane_limit_counts_tiled_visible_and_minimized_panes() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 4);
        let tiled = single_pane_id(&state);
        let meta = pane_meta(&state, tiled).clone();
        for index in 1..MAX_PANES_PER_TAB {
            let pane = ops::alloc_id(&mut state.state);
            let tab = state.state.active_tab_mut().unwrap();
            tab.panes.insert(
                pane,
                Pane {
                    id: pane,
                    ..meta.clone()
                },
            );
            tab.floating.push(FloatingPane {
                pane,
                x: 0,
                y: 0,
                w: 30,
                h: 10,
                z: index as u32,
                minimized: index % 2 == 0,
            });
        }
        let before = state.state.clone();

        cmd_split_pane(&mut state, Some(tiled), Axis::Horizontal, None);
        cmd_new_floating(&mut state, None, None, None);

        for _ in 0..2 {
            assert_eq!(
                next_toast(&mut rx).message,
                "Pane limit reached (8 per tab)"
            );
        }
        assert_eq!(state.state, before);
        assert!(state.runtime.is_empty());
    }

    #[tokio::test]
    async fn floating_title_double_click_toggles_zoom_and_command_minimize() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
        let (pane_tx, _pane_rx) = mpsc::channel(32);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);
        let tiled = single_pane_id(&state);

        cmd_new_floating(&mut state, None, None, None);
        let pane = active_pane(&state).unwrap();
        let generation = state.runtime[&pane].generation;
        sync_layout(&mut state);
        let floating = state
            .layout
            .panes
            .iter()
            .find(|p| p.pane == pane)
            .unwrap()
            .clone();
        focus_pane(&mut state, tiled);

        let click = |state: &mut ServerState, col, row| {
            for kind in [MouseKindDto::Down, MouseKindDto::Up] {
                handle_mouse(
                    state,
                    MouseInput {
                        kind,
                        button: Some(MouseButtonDto::Left),
                        col,
                        row,
                        mods: Default::default(),
                    },
                );
            }
        };
        let (title_x, title_y) = (floating.outer.x + 2, floating.outer.y);
        click(&mut state, title_x, title_y);
        assert_eq!(active_pane(&state), Some(pane));
        assert_eq!(state.zoomed_pane, None);
        assert!(pane_visible(&state, pane));

        // A double click on the floating title toggles the transient workspace zoom.
        click(&mut state, title_x, title_y);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(pane));
        assert_eq!(state.layout.zoomed_pane, Some(pane));
        assert_eq!(state.layout.panes.len(), 1);
        let zoomed = state.layout.panes[0].clone();
        assert_eq!(zoomed.pane, pane);
        assert!(zoomed.floating);
        assert_eq!(zoomed.outer, state.layout.workspace);
        assert!(zoomed.buttons.is_none());
        assert_eq!(active_pane(&state), Some(pane));
        assert!(state.layout.minimized_panes.is_empty());

        // Another double click restores the original floating geometry and tiled pane.
        click(&mut state, title_x, title_y);
        click(&mut state, title_x, title_y);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.zoomed_pane, None);
        assert!(state.layout.panes.contains(&floating));
        assert_eq!(active_pane(&state), Some(pane));

        // The command also toggles zoom for a floating pane without mutating its geometry.
        let before_zoom = state.state.clone();
        cmd_zoom_pane(&mut state, pane);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(pane));
        assert_eq!(state.layout.panes.len(), 1);
        assert_eq!(state.state, before_zoom);
        // Dragging the zoomed header or borders never mutates the saved floating geometry.
        let zoomed_outer = state.layout.panes[0].outer;
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            zoomed_outer.x + 2,
            zoomed_outer.y,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            zoomed_outer.x + 7,
            zoomed_outer.y + 3,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Up,
            zoomed_outer.x + 7,
            zoomed_outer.y + 3,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            zoomed_outer.x,
            zoomed_outer.y + 2,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            zoomed_outer.x + 4,
            zoomed_outer.y + 5,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Up,
            zoomed_outer.x + 4,
            zoomed_outer.y + 5,
        );
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(pane));
        assert_eq!(state.state, before_zoom);
        assert_eq!(state.layout.panes[0].outer, state.layout.workspace);
        cmd_zoom_pane(&mut state, pane);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert!(state.layout.panes.contains(&floating));

        // Minimizing via the context-menu command collapses the floating pane to a compact title
        // chip, including while zoomed (which clears the transient zoom).
        cmd_zoom_pane(&mut state, pane);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(pane));
        cmd_set_floating_minimized(&mut state, pane, true);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert!(!pane_visible(&state, pane));
        assert_eq!(active_pane(&state), Some(tiled));
        assert_eq!(state.runtime[&pane].generation, generation);
        let item = state.layout.minimized_panes[0].clone();
        assert_eq!(item.pane, pane);
        assert_eq!(item.rect.w, 7, "[Shell] is seven cells wide");
        assert_eq!(item.rect.right(), state.layout.hint_bar.right());
        assert!(state.layout.hint_area().right() < item.rect.x);

        // A minimized floating pane cannot zoom until it is restored.
        cmd_zoom_pane(&mut state, pane);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.minimized_panes.len(), 1);

        // Clicking the compact chip restores the pane without replacing its runtime.
        click(&mut state, item.rect.x, item.rect.y);
        sync_layout(&mut state);
        assert!(state.layout.minimized_panes.is_empty());
        assert_eq!(active_pane(&state), Some(pane));
        assert_eq!(state.runtime[&pane].generation, generation);
        assert!(state.force_full.contains(&pane));
        assert!(state.layout.panes.contains(&floating));

        // The context-menu protocol command toggles minimize and restore as well.
        cmd_set_floating_minimized(&mut state, pane, true);
        sync_layout(&mut state);
        assert!(!pane_visible(&state, pane));
        assert_eq!(state.layout.minimized_panes[0].pane, pane);
        cmd_set_floating_minimized(&mut state, pane, false);
        sync_layout(&mut state);
        assert!(pane_visible(&state, pane));
        assert!(state.layout.minimized_panes.is_empty());
        assert_eq!(active_pane(&state), Some(pane));
        assert_eq!(state.runtime[&pane].generation, generation);

        kill_runtime(&mut state, pane);
    }

    #[tokio::test]
    async fn zoom_pane_fills_workspace_toggles_by_title_and_command_and_restores_layout() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
        let (pane_tx, _pane_rx) = mpsc::channel(32);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);
        let left = single_pane_id(&state);
        spawn_new_pane(&mut state, left, temp.path().to_path_buf(), &[]);
        let click = |state: &mut ServerState, col, row| {
            for kind in [MouseKindDto::Down, MouseKindDto::Up] {
                handle_mouse(
                    state,
                    MouseInput {
                        kind,
                        button: Some(MouseButtonDto::Left),
                        col,
                        row,
                        mods: Default::default(),
                    },
                );
            }
        };

        // A tab with only one pane cannot be zoomed.
        sync_layout(&mut state);
        let single_outer = state.layout.panes[0].outer;
        click(&mut state, single_outer.x + 2, single_outer.y);
        click(&mut state, single_outer.x + 2, single_outer.y);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.zoomed_pane, None);

        cmd_split_pane(&mut state, Some(left), Axis::Horizontal, None);
        let right = active_pane(&state).unwrap();
        cmd_new_floating(&mut state, None, None, None);
        let floating = active_pane(&state).unwrap();
        cmd_set_floating_minimized(&mut state, floating, true);
        focus_pane(&mut state, right);
        sync_layout(&mut state);
        let normal_layout = state.layout.clone();
        assert_eq!(normal_layout.panes.len(), 2);
        assert_eq!(normal_layout.minimized_panes.len(), 1);
        let right_size_before_zoom = state.runtime[&right].size;

        // Double-clicking an inactive tiled title first focuses the pane and only then zooms it.
        let left_outer = normal_layout
            .panes
            .iter()
            .find(|pane| pane.pane == left)
            .unwrap()
            .outer;
        let title = pane_title_span_for(&state, left, left_outer).unwrap();
        click(&mut state, title.x, title.y);
        sync_layout(&mut state);
        assert_eq!(active_pane(&state), Some(left));
        assert_eq!(state.zoomed_pane, None);
        let saved_state = state.state.clone();
        click(&mut state, title.x, title.y);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        assert_eq!(state.layout.zoomed_pane, Some(left));
        assert_eq!(state.layout.panes.len(), 1);
        assert_eq!(state.layout.panes[0].pane, left);
        assert_eq!(state.layout.panes[0].outer, state.layout.workspace);
        assert_eq!(
            state.layout.panes[0].content,
            state.layout.workspace.shrink(BORDER_TOTAL / 2)
        );
        assert!(state.layout.panes[0].buttons.is_none());
        assert!(state.layout.dividers.is_empty());
        assert!(state.layout.minimized_panes.is_empty());
        assert_eq!(active_pane(&state), Some(left));
        assert_eq!(
            state.state, saved_state,
            "zoom never mutates persisted state"
        );
        assert!(state.force_full.contains(&left));
        assert_eq!(
            state.runtime[&right].size, right_size_before_zoom,
            "hidden panes are not resized while another pane is zoomed"
        );

        // Hidden panes cannot take focus; the zoomed pane resizes to the full workspace.
        focus_pane(&mut state, right);
        focus_pane(&mut state, floating);
        assert_eq!(active_pane(&state), Some(left));
        assert_eq!(
            state.runtime[&left].size,
            (state.layout.workspace.w - 2, state.layout.workspace.h - 2)
        );

        // Double-clicking the zoomed title restores the exact tiled/floating layout.
        click(&mut state, title.x, title.y);
        click(&mut state, title.x, title.y);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.zoomed_pane, None);
        assert_eq!(state.layout.panes, normal_layout.panes);
        assert_eq!(state.layout.dividers, normal_layout.dividers);
        assert_eq!(state.layout.minimized_panes, normal_layout.minimized_panes);
        assert!(state.force_full.contains(&right));
        assert!(state.force_full.contains(&floating));

        // The context-menu command toggles zoom for another tiled pane and ignores floating panes.
        cmd_zoom_pane(&mut state, right);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(right));
        assert_eq!(active_pane(&state), Some(right));
        assert_eq!(state.layout.panes.len(), 1);
        assert_eq!(state.layout.panes[0].pane, right);
        cmd_zoom_pane(&mut state, floating);
        assert_eq!(state.zoomed_pane, Some(right));
        cmd_zoom_pane(&mut state, right);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.panes.len(), 2);

        // Switching to a new tab clears the transient zoom.
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_new_tab(&mut state, None, None);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.zoomed_pane, None);

        let panes: Vec<PaneId> = state.runtime.keys().copied().collect();
        for pane in panes {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn zoom_clears_on_workspace_switch_and_structural_layout_changes() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
        let (pane_tx, _pane_rx) = mpsc::channel(32);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);
        let left = single_pane_id(&state);
        spawn_new_pane(&mut state, left, temp.path().to_path_buf(), &[]);
        cmd_split_pane(&mut state, Some(left), Axis::Horizontal, None);
        let right = active_pane(&state).unwrap();
        sync_layout(&mut state);
        assert_eq!(state.layout.panes.len(), 2);

        // Splitting the tree clears zoom.
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_split_pane(&mut state, Some(right), Axis::Vertical, None);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        let third = active_pane(&state).unwrap();
        assert_ne!(third, right);

        // Closing a pane in the active tab clears zoom.
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_close_pane(&mut state, third);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);

        // Making a tiled pane floating and tiling it back clear zoom.
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_make_floating(&mut state, right, None);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_tile_back(&mut state, right, None);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);

        // Creating a floating pane and minimizing it clear zoom too.
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_new_floating(&mut state, None, None, None);
        let floating = active_pane(&state).unwrap();
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_set_floating_minimized(&mut state, floating, true);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.minimized_panes[0].pane, floating);

        // Adding another workspace switches to it and clears zoom; switching back and forth
        // clears zoom on the workspace change as well.
        let first_workspace = state.state.active_workspace.unwrap();
        let second_dir = temp.path().join("second");
        std::fs::create_dir_all(&second_dir).unwrap();
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        cmd_add_workspace(
            &mut state,
            Some("second".to_string()),
            second_dir.to_string_lossy().into_owned(),
        );
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        let second_workspace = state.state.active_workspace.unwrap();
        assert_ne!(first_workspace, second_workspace);

        assert!(select_workspace(&mut state, first_workspace));
        sync_layout(&mut state);
        cmd_zoom_pane(&mut state, left);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(left));
        assert!(select_workspace(&mut state, second_workspace));
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);

        let panes: Vec<PaneId> = state.runtime.keys().copied().collect();
        for pane in panes {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn cmd_set_startup_command_sets_and_clears_command() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let pane = single_pane_id(&state);
        state.view_dirty = false;

        cmd_set_startup_command(
            &mut state,
            pane,
            Some("  cargo test --lib  ".to_string()),
            250,
        );

        assert_eq!(
            pane_meta(&state, pane).startup_command.as_deref(),
            Some("cargo test --lib")
        );
        assert_eq!(pane_meta(&state, pane).startup_command_delay_ms, 250);
        assert!(state.view_dirty);
        assert!(state.persist.is_dirty());
        assert!(state.persist.deadline().is_some());
        assert!(state.persist_timer_scheduled.is_some());
        assert!(state.runtime.is_empty());

        state.view_dirty = false;
        let deadline = state.persist.deadline();
        let generation = state.persist_generation;
        let scheduled = state.persist_timer_scheduled;
        cmd_set_startup_command(&mut state, pane, Some("cargo test --lib".to_string()), 250);
        assert!(!state.view_dirty);
        assert_eq!(state.persist.deadline(), deadline);
        assert_eq!(state.persist_generation, generation);
        assert_eq!(state.persist_timer_scheduled, scheduled);

        state.persist.mark_clean();
        state.persist_timer_scheduled = None;
        cmd_set_startup_command(&mut state, pane, None, 0);
        assert_eq!(pane_meta(&state, pane).startup_command, None);
        assert_eq!(pane_meta(&state, pane).startup_command_delay_ms, 0);
        assert!(state.view_dirty);
        assert!(state.persist.is_dirty());
        assert!(state.runtime.is_empty());
    }

    #[tokio::test]
    async fn cmd_set_startup_command_rejects_invalid_commands_without_changing_previous() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let pane = single_pane_id(&state);
        let mut rx = attach_test_client(&mut state, 8);
        cmd_set_startup_command(&mut state, pane, Some("echo ok".to_string()), 400);
        assert_eq!(
            pane_meta(&state, pane).startup_command.as_deref(),
            Some("echo ok")
        );
        state.persist.mark_clean();
        state.persist_timer_scheduled = None;
        state.view_dirty = false;

        cmd_set_startup_command(&mut state, pane, Some("echo hi\necho bye".to_string()), 0);
        assert_eq!(
            pane_meta(&state, pane).startup_command.as_deref(),
            Some("echo ok")
        );
        assert!(!state.persist.is_dirty());
        assert!(!state.view_dirty);
        assert!(state.runtime.is_empty());
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.startup_command_control")
        );

        let long = "x".repeat(crate::model::STARTUP_COMMAND_MAX_BYTES + 1);
        cmd_set_startup_command(&mut state, pane, Some(long), 0);
        assert_eq!(
            pane_meta(&state, pane).startup_command.as_deref(),
            Some("echo ok")
        );
        assert!(!state.persist.is_dirty());
        assert!(!state.view_dirty);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.startup_command_too_long")
        );
    }

    #[tokio::test]
    async fn cmd_set_startup_command_rejects_out_of_range_delay_without_mutation() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let pane = single_pane_id(&state);
        let mut rx = attach_test_client(&mut state, 8);
        cmd_set_startup_command(&mut state, pane, Some("echo ok".to_string()), 120);
        state.persist.mark_clean();
        state.persist_timer_scheduled = None;
        state.view_dirty = false;

        cmd_set_startup_command(
            &mut state,
            pane,
            Some("echo changed".to_string()),
            STARTUP_COMMAND_DELAY_MAX_MS + 1,
        );
        assert_eq!(
            pane_meta(&state, pane).startup_command.as_deref(),
            Some("echo ok")
        );
        assert_eq!(pane_meta(&state, pane).startup_command_delay_ms, 120);
        assert!(!state.persist.is_dirty());
        assert!(!state.view_dirty);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.startup_command_delay")
        );
    }

    #[test]
    fn cmd_set_startup_command_missing_pane_toasts_error_without_mutation() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 4);
        let before = state.state.clone();

        cmd_set_startup_command(&mut state, 999, Some("echo hi".to_string()), 0);

        assert_eq!(state.state, before);
        assert!(state.runtime.is_empty());
        assert!(!state.persist.is_dirty());
        assert!(!state.view_dirty);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.pane_not_found")
        );
    }

    #[test]
    fn cmd_restart_pane_missing_pane_toasts_error_without_mutation() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 4);
        let before = state.state.clone();
        let drag = DragState::SidebarResize {
            start_width: 20,
            moved: true,
        };
        state.drag = drag.clone();
        state.selection_drag = Some(SelectionAnchor {
            pane: 999,
            col: 0,
            row: 0,
            dragged: false,
        });

        cmd_restart_pane(&mut state, 999, false);

        assert_eq!(state.state, before);
        assert_eq!(state.drag, drag);
        assert!(state.selection_drag.is_some());
        assert!(state.runtime.is_empty());
        assert!(!state.persist.is_dirty());
        assert!(!state.view_dirty);
        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.pane_not_found")
        );
    }

    #[tokio::test]
    async fn restore_starts_tabs_once_and_restart_targets_only_the_requested_tab() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let first_ws = state.state.active_workspace.unwrap();
        let first_tab = state.state.active_tab().unwrap().id;
        let tiled = single_pane_id(&state);
        let floating = ops::alloc_id(&mut state.state);
        let mut meta = pane_meta(&state, tiled).clone();
        meta.id = floating;
        let tab = state.state.active_tab_mut().unwrap();
        tab.panes.insert(floating, meta);
        tab.floating.push(FloatingPane {
            pane: floating,
            x: 1,
            y: 1,
            w: 30,
            h: 10,
            z: 1,
            minimized: false,
        });
        let second_pane = ops::alloc_id(&mut state.state);
        let second_tab = ops::alloc_id(&mut state.state);
        ops::new_tab(
            state.state.active_workspace_mut().unwrap(),
            second_tab,
            None,
            second_pane,
        );
        let other = ops::alloc_id(&mut state.state);
        let other_ws =
            ops::new_workspace(&mut state.state, "other".into(), temp.path().into(), other);

        initialize_runtime(&mut state, vec![]);
        assert!(state.runtime.is_empty());
        let _client = attach_test_client(&mut state, 32);
        sync_layout(&mut state);
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![other]
        );
        let other_gen = state.runtime[&other].generation;
        assert!(select_workspace(&mut state, first_ws));
        assert_eq!(state.runtime.len(), 2);
        let second_gen = state.runtime[&second_pane].generation;
        assert!(select_tab(&mut state, first_tab));
        assert_eq!(state.runtime.len(), 4);
        assert!(state.pending_restore.is_empty());
        let tiled_gen = state.runtime[&tiled].generation;
        let floating_gen = state.runtime[&floating].generation;
        assert!(select_workspace(&mut state, other_ws));
        assert!(select_workspace(&mut state, first_ws));
        assert_eq!(state.runtime[&tiled].generation, tiled_gen);
        assert_eq!(state.runtime[&floating].generation, floating_gen);
        assert!(select_tab(&mut state, second_tab));
        let before = state.state.clone();
        handle_command(
            &mut state,
            Command::RestartTab {
                tab: first_tab,
                skip_startup: false,
            },
        );
        assert_eq!(state.state, before);
        assert_ne!(state.runtime[&tiled].generation, tiled_gen);
        assert_ne!(state.runtime[&floating].generation, floating_gen);
        assert_eq!(state.runtime[&second_pane].generation, second_gen);
        assert_eq!(state.runtime[&other].generation, other_gen);
        for id in [other, second_pane, tiled, floating] {
            kill_runtime(&mut state, id);
        }
    }

    #[tokio::test]
    async fn restart_runs_saved_command_after_delay_and_skip_is_one_shot() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = test_state(temp.path());
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let (tx, mut rx) = mpsc::channel(8);
        state.core_tx = tx;
        let pane = single_pane_id(&state);
        let meta = pane_meta_mut(&mut state, pane);
        meta.startup_command = Some("echo fram_ok > marker.txt".into());
        meta.startup_command_delay_ms = 25;
        let before = state.state.clone();

        cmd_restart_pane(&mut state, pane, false);
        let old = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(old, ServerEvent::StartupCommand { .. }));
        cmd_restart_pane(&mut state, pane, true);
        handle_event(&mut state, old).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err()
        );
        let marker = temp.path().join("marker.txt");
        assert!(!marker.exists());
        assert_eq!(state.state, before);

        let start = Instant::now();
        let tab = state.state.active_tab().unwrap().id;
        cmd_restart_tab(&mut state, tab, false);
        let current = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(25));
        assert!(
            matches!(current, ServerEvent::StartupCommand { generation, .. }
            if generation == state.runtime[&pane].generation)
        );
        handle_event(&mut state, current).await;
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == "fram_ok") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        kill_runtime(&mut state, pane);
        assert!(
            result.is_ok(),
            "the restarted shell did not run the saved command"
        );
    }

    #[test]
    fn pane_spawn_info_returns_normalized_startup_command_and_argv() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let pane = single_pane_id(&state);
        {
            let meta = pane_meta_mut(&mut state, pane);
            meta.argv = vec![
                "/bin/sh".to_string(),
                "-lc".to_string(),
                "echo explicit".to_string(),
            ];
            meta.startup_command = Some("  cargo run  ".to_string());
            meta.startup_command_delay_ms = 750;
        }

        let (cwd, argv, startup_command, delay_ms) =
            pane_spawn_info(&state.state, pane).expect("pane info");
        assert_eq!(cwd, temp.path().to_path_buf());
        assert_eq!(argv, vec!["/bin/sh", "-lc", "echo explicit"]);
        assert_eq!(startup_command.as_deref(), Some("cargo run"));
        assert_eq!(delay_ms, 750);
        assert!(pane_spawn_info(&state.state, 999).is_none());

        pane_meta_mut(&mut state, pane).startup_command_delay_ms =
            STARTUP_COMMAND_DELAY_MAX_MS + 500;
        let (_, _, _, delay_ms) = pane_spawn_info(&state.state, pane).expect("pane info");
        assert_eq!(delay_ms, STARTUP_COMMAND_DELAY_MAX_MS);

        for raw in [
            "   ".to_string(),
            "echo hi\necho bye".to_string(),
            "x".repeat(crate::model::STARTUP_COMMAND_MAX_BYTES + 1),
        ] {
            pane_meta_mut(&mut state, pane).startup_command = Some(raw);
            let (_, _, startup_command, _) =
                pane_spawn_info(&state.state, pane).expect("pane info");
            assert_eq!(startup_command, None);
        }

        pane_meta_mut(&mut state, pane).startup_command = None;
        let (_, _, startup_command, _) = pane_spawn_info(&state.state, pane).expect("pane info");
        assert_eq!(startup_command, None);
    }

    #[test]
    fn resolve_restored_cwd_falls_back_from_missing_saved_directory() {
        let temp = tempfile::tempdir().expect("temp dir");
        let saved = temp.path().join("saved");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&saved).expect("saved dir");
        std::fs::create_dir_all(&workspace).expect("workspace dir");

        assert_eq!(resolve_restored_cwd(1, &saved, &workspace), saved);

        let missing = temp.path().join("missing");
        assert_eq!(resolve_restored_cwd(1, &missing, &workspace), workspace);

        let missing_workspace = temp.path().join("missing-workspace");
        assert_eq!(
            resolve_restored_cwd(1, &missing, &missing_workspace),
            home_dir_or_dot()
        );
    }

    fn configure_test_shell(state: &mut ServerState) {
        state.config.default_shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into();
    }

    #[tokio::test]
    async fn stop_active_workspace_unloads_all_tabs_and_wakes_on_selection() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 64);

        let workspace = state.state.active_workspace.expect("workspace");
        let first_tab = state.state.active_tab().expect("tab").id;
        let tiled = single_pane_id(&state);
        spawn_new_pane(&mut state, tiled, temp.path().to_path_buf(), &[]);
        cmd_split_pane(&mut state, Some(tiled), Axis::Horizontal, None);
        let split = active_pane(&state).expect("split pane");
        cmd_new_floating(&mut state, None, None, None);
        let floating = active_pane(&state).expect("floating pane");
        cmd_new_tab(&mut state, None, None);
        let second_tab = state.state.active_tab().expect("second tab").id;
        let second_pane = single_pane_id(&state);
        let metadata_only = ops::alloc_id(&mut state.state);
        let mut meta = pane_meta(&state, second_pane).clone();
        meta.id = metadata_only;
        state
            .state
            .active_workspace_mut()
            .expect("workspace")
            .tabs
            .iter_mut()
            .find(|tab| tab.id == second_tab)
            .expect("second tab")
            .panes
            .insert(metadata_only, meta);

        assert!(select_tab(&mut state, first_tab));
        cmd_zoom_pane(&mut state, tiled);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(tiled));
        let old_generations: BTreeMap<PaneId, u64> = state
            .runtime
            .iter()
            .map(|(&pane, rt)| (pane, rt.generation))
            .collect();
        state.drag = DragState::FloatMove {
            pane: floating,
            grab_dx: 0,
            grab_dy: 0,
            moved: false,
            start_col: 0,
            start_row: 0,
        };
        state.selection_drag = Some(SelectionAnchor {
            pane: tiled,
            col: 0,
            row: 0,
            dragged: false,
        });
        state.title_click = Some((tiled, Pos { x: 0, y: 0 }, Instant::now()));
        state.dirty_panes.insert(tiled);
        state.force_full.insert(tiled);
        state.sync_scheduled.insert(tiled, Instant::now());
        let before = state.state.clone();
        clear_pending_updates(&mut state);

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });

        assert_eq!(
            state.state, before,
            "stopping sessions never edits persisted layout or tabs"
        );
        assert!(state.runtime.is_empty());
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([tiled, split, floating, second_pane, metadata_only,])
        );
        assert!(state.dormant_workspaces.contains(&workspace));
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.selection_drag, None);
        assert!(state.title_click.is_none());
        assert!(state.dirty_panes.is_empty());
        assert!(state.force_full.is_empty());
        assert!(state.sync_scheduled.is_empty());
        assert!(state.layout_dirty);
        assert!(state.view_dirty);
        assert!(
            !state.persist.is_dirty(),
            "stopping sessions does not schedule a save"
        );
        assert!(build_session_view(&state).running_workspaces.is_empty());

        sync_layout(&mut state);
        assert!(
            state.runtime.is_empty(),
            "a dormant workspace does not respawn on layout sync"
        );
        assert_eq!(state.pending_restore.len(), 5);

        // Selecting the already active stopped workspace wakes its active tab only.
        assert!(select_workspace(&mut state, workspace));
        assert!(!state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([tiled, split, floating])
        );
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([second_pane, metadata_only])
        );
        for pane in [tiled, split, floating] {
            assert_ne!(state.runtime[&pane].generation, old_generations[&pane]);
        }
        assert_eq!(
            build_session_view(&state).running_workspaces,
            vec![workspace]
        );

        // Stopping again and selecting the already active tab also wakes the workspace.
        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace));
        sync_layout(&mut state);
        assert!(state.runtime.is_empty());
        assert!(select_tab(&mut state, first_tab));
        assert!(!state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([tiled, split, floating])
        );
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([second_pane, metadata_only])
        );

        // Selecting the other tab restores its panes, including its metadata-only pane.
        assert!(select_tab(&mut state, second_tab));
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([tiled, split, floating, second_pane, metadata_only,])
        );
        assert!(state.pending_restore.is_empty());

        for pane in sorted_panes(state.runtime.keys().copied()) {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn stop_inactive_workspace_keeps_active_runtime_and_wakes_only_active_tab() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 64);

        let workspace_a = state.state.active_workspace.expect("workspace a");
        let pane_a = single_pane_id(&state);
        spawn_new_pane(&mut state, pane_a, temp.path().to_path_buf(), &[]);
        let second_dir = temp.path().join("second");
        std::fs::create_dir_all(&second_dir).expect("second workspace dir");
        cmd_add_workspace(
            &mut state,
            Some("second".to_string()),
            second_dir.to_string_lossy().into_owned(),
        );
        let workspace_b = state.state.active_workspace.expect("workspace b");
        let b_first_tab = state.state.active_tab().expect("b first tab").id;
        let b_tiled = single_pane_id(&state);
        cmd_split_pane(&mut state, Some(b_tiled), Axis::Horizontal, None);
        let b_split = active_pane(&state).expect("b split");
        cmd_new_floating(&mut state, None, None, None);
        let b_floating = active_pane(&state).expect("b floating");
        cmd_new_tab(&mut state, None, None);
        let b_second_tab = state.state.active_tab().expect("b second tab").id;
        let b_second_pane = single_pane_id(&state);
        let b_metadata_only = ops::alloc_id(&mut state.state);
        let mut b_meta = pane_meta(&state, b_second_pane).clone();
        b_meta.id = b_metadata_only;
        state
            .state
            .active_workspace_mut()
            .expect("workspace b")
            .tabs
            .iter_mut()
            .find(|tab| tab.id == b_second_tab)
            .expect("b second tab")
            .panes
            .insert(b_metadata_only, b_meta);
        assert!(select_tab(&mut state, b_first_tab));
        assert!(select_workspace(&mut state, workspace_a));
        let a_generation = state.runtime[&pane_a].generation;
        let b_old_generations: BTreeMap<PaneId, u64> = state
            .runtime
            .iter()
            .filter(|(pane, _)| *pane != &pane_a)
            .map(|(&pane, rt)| (pane, rt.generation))
            .collect();
        let before = state.state.clone();
        clear_pending_updates(&mut state);

        handle_command(
            &mut state,
            Command::StopWorkspaceSessions {
                workspace: workspace_b,
            },
        );

        assert_eq!(state.state, before);
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![pane_a]
        );
        assert_eq!(state.runtime[&pane_a].generation, a_generation);
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([b_tiled, b_split, b_floating, b_second_pane, b_metadata_only,])
        );
        assert!(state.dormant_workspaces.contains(&workspace_b));
        assert!(state.layout_dirty);
        assert!(state.view_dirty);
        assert!(!state.persist.is_dirty());
        assert_eq!(
            build_session_view(&state).running_workspaces,
            vec![workspace_a]
        );

        // Selecting the dormant workspace wakes only its active tab.
        assert!(select_workspace(&mut state, workspace_b));
        assert!(!state.dormant_workspaces.contains(&workspace_b));
        assert!(state.runtime.contains_key(&pane_a));
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([pane_a, b_tiled, b_split, b_floating])
        );
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([b_second_pane, b_metadata_only])
        );
        for pane in [b_tiled, b_split, b_floating] {
            assert_ne!(state.runtime[&pane].generation, b_old_generations[&pane]);
        }
        assert_eq!(
            build_session_view(&state).running_workspaces,
            vec![workspace_a, workspace_b]
        );

        // The other tab stays pending until it is selected.
        assert!(select_tab(&mut state, b_second_tab));
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([
                pane_a,
                b_tiled,
                b_split,
                b_floating,
                b_second_pane,
                b_metadata_only,
            ])
        );
        assert!(state.pending_restore.is_empty());

        for pane in sorted_panes(state.runtime.keys().copied()) {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn running_workspaces_ignores_exited_shells_and_raw_stop_clears_transients() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let mut rx = attach_test_client(&mut state, 32);

        let workspace = state.state.active_workspace.expect("workspace");
        let exited_pane = single_pane_id(&state);
        spawn_new_pane(&mut state, exited_pane, temp.path().to_path_buf(), &[]);
        assert_eq!(running_workspaces(&state), vec![workspace]);
        let exited_generation = state.runtime[&exited_pane].generation;
        state.view_dirty = false;
        handle_pane_event(
            &mut state,
            PaneEvent::Exited {
                pane: exited_pane,
                generation: exited_generation,
                status: crate::terminal::ExitStatusInfo {
                    code: Some(0),
                    signal: None,
                },
            },
        );
        assert!(state.view_dirty);
        assert_eq!(
            state.runtime[&exited_pane].exited,
            Some(ExitInfo {
                code: Some(0),
                signal: None,
            })
        );
        assert!(running_workspaces(&state).is_empty());
        assert!(build_session_view(&state).running_workspaces.is_empty());
        let exited_toast = next_toast(&mut rx);
        assert_eq!(exited_toast.level, ToastLevel::Info);

        // A live pane makes the workspace running again; the raw stop command unloads both
        // live and exited runtimes immediately.
        cmd_split_pane(&mut state, Some(exited_pane), Axis::Horizontal, None);
        let live_pane = active_pane(&state).expect("live pane");
        assert_eq!(running_workspaces(&state), vec![workspace]);
        state.selection_drag = Some(SelectionAnchor {
            pane: exited_pane,
            col: 0,
            row: 0,
            dragged: false,
        });
        state.drag = DragState::PaneTitleDrag {
            pane: live_pane,
            start_col: 0,
            start_row: 0,
            grab_dx: 0,
            grab_dy: 0,
            moved: false,
        };
        state.dirty_panes.insert(live_pane);
        state.force_full.insert(live_pane);
        state.sync_scheduled.insert(live_pane, Instant::now());
        let before = state.state.clone();
        clear_pending_updates(&mut state);

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });

        assert!(state.runtime.is_empty());
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([exited_pane, live_pane])
        );
        assert!(state.drag == DragState::None);
        assert_eq!(state.selection_drag, None);
        assert!(state.dirty_panes.is_empty());
        assert!(state.force_full.is_empty());
        assert!(state.sync_scheduled.is_empty());
        assert_eq!(state.state, before);
        assert!(state.layout_dirty && state.view_dirty);
        assert!(!state.persist.is_dirty());
        assert!(rx.try_recv().is_err(), "stop queues no success toast");
        assert!(running_workspaces(&state).is_empty());
    }

    #[tokio::test]
    async fn stop_workspace_sessions_rejects_unknown_workspace_without_mutation() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let mut rx = attach_test_client(&mut state, 8);
        let pane = single_pane_id(&state);
        spawn_new_pane(&mut state, pane, temp.path().to_path_buf(), &[]);
        let before = state.state.clone();
        clear_pending_updates(&mut state);

        handle_command(
            &mut state,
            Command::StopWorkspaceSessions { workspace: 9999 },
        );

        let toast = next_toast(&mut rx);
        assert_eq!(toast.level, ToastLevel::Error);
        assert_eq!(
            toast.message,
            i18n::t(state.config.language, "error.workspace_not_found")
        );
        assert_eq!(state.state, before);
        assert!(state.runtime.contains_key(&pane));
        assert!(state.pending_restore.is_empty());
        assert!(state.dormant_workspaces.is_empty());
        assert!(!state.layout_dirty);
        assert!(!state.view_dirty);
        assert!(!state.persist.is_dirty());
        kill_runtime(&mut state, pane);
    }

    #[tokio::test]
    async fn new_panes_in_dormant_workspace_start_without_reviving_stopped_panes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 64);

        let workspace = state.state.active_workspace.expect("workspace");
        let first_tab = state.state.active_tab().expect("first tab").id;
        let original = single_pane_id(&state);
        spawn_new_pane(&mut state, original, temp.path().to_path_buf(), &[]);
        let old_generation = state.runtime[&original].generation;

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace));

        // Splitting, adding a floating pane and creating a tab in the dormant workspace start
        // only the newly created panes; the stopped one stays pending.
        cmd_split_pane(&mut state, Some(original), Axis::Horizontal, None);
        let split = active_pane(&state).expect("split pane");
        assert_eq!(sorted_panes(state.runtime.keys().copied()), vec![split]);
        cmd_new_floating(&mut state, None, None, None);
        let floating = active_pane(&state).expect("floating pane");
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([split, floating])
        );
        cmd_new_tab(&mut state, None, None);
        let new_tab_pane = single_pane_id(&state);
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([split, floating, new_tab_pane])
        );
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            vec![original]
        );
        assert!(state.dormant_workspaces.contains(&workspace));
        sync_layout(&mut state);
        assert_eq!(
            sorted_panes(state.runtime.keys().copied()),
            sorted_panes([split, floating, new_tab_pane])
        );
        assert_eq!(running_workspaces(&state), vec![workspace]);

        // A real visit to the stopped tab wakes the workspace and restores the original pane.
        assert!(select_tab(&mut state, first_tab));
        assert!(!state.dormant_workspaces.contains(&workspace));
        assert!(state.runtime[&original].generation > old_generation);
        assert!(state.pending_restore.is_empty());
        for pane in sorted_panes(state.runtime.keys().copied()) {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn closing_active_tab_after_stop_wakes_fallback_tab() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);

        let workspace = state.state.active_workspace.expect("workspace");
        let first_tab = state.state.active_tab().expect("first tab").id;
        let first_pane = single_pane_id(&state);
        spawn_new_pane(&mut state, first_pane, temp.path().to_path_buf(), &[]);
        cmd_new_tab(&mut state, None, None);
        let second_tab = state.state.active_tab().expect("second tab").id;
        let second_pane = single_pane_id(&state);
        let first_generation = state.runtime[&first_pane].generation;

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            sorted_panes([first_pane, second_pane])
        );

        handle_command(&mut state, Command::CloseTab { tab: second_tab });

        assert_eq!(state.state.active_tab().map(|tab| tab.id), Some(first_tab));
        assert!(!state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![first_pane]
        );
        assert_ne!(state.runtime[&first_pane].generation, first_generation);
        assert!(state.pending_restore.is_empty());
        for pane in sorted_panes(state.runtime.keys().copied()) {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn removing_active_workspace_after_stop_wakes_fallback_neighbor() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);

        let workspace_a = state.state.active_workspace.expect("workspace a");
        let pane_a = single_pane_id(&state);
        spawn_new_pane(&mut state, pane_a, temp.path().to_path_buf(), &[]);
        let second_dir = temp.path().join("second");
        std::fs::create_dir_all(&second_dir).expect("second workspace dir");
        cmd_add_workspace(
            &mut state,
            Some("second".to_string()),
            second_dir.to_string_lossy().into_owned(),
        );
        let workspace_b = state.state.active_workspace.expect("workspace b");
        let b_first_tab = state.state.active_tab().expect("b first tab").id;
        let b_first = single_pane_id(&state);
        cmd_new_tab(&mut state, None, None);
        let b_second_pane = single_pane_id(&state);
        assert!(select_tab(&mut state, b_first_tab));
        assert!(select_workspace(&mut state, workspace_a));
        let b_generation = state.runtime[&b_first].generation;

        handle_command(
            &mut state,
            Command::StopWorkspaceSessions {
                workspace: workspace_b,
            },
        );
        handle_command(
            &mut state,
            Command::StopWorkspaceSessions {
                workspace: workspace_a,
            },
        );
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace_a));
        assert!(state.dormant_workspaces.contains(&workspace_b));

        handle_command(
            &mut state,
            Command::RemoveWorkspace {
                workspace: workspace_a,
            },
        );

        assert!(!state.state.workspaces.iter().any(|ws| ws.id == workspace_a));
        assert_eq!(state.state.active_workspace, Some(workspace_b));
        assert!(!state.dormant_workspaces.contains(&workspace_a));
        assert!(!state.dormant_workspaces.contains(&workspace_b));
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![b_first]
        );
        assert_ne!(state.runtime[&b_first].generation, b_generation);
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            vec![b_second_pane]
        );
        assert_eq!(running_workspaces(&state), vec![workspace_b]);
        for pane in sorted_panes(state.runtime.keys().copied()) {
            kill_runtime(&mut state, pane);
        }
    }

    #[tokio::test]
    async fn attaching_after_stop_wakes_active_workspace() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let workspace = state.state.active_workspace.expect("workspace");
        let pane = single_pane_id(&state);
        spawn_new_pane(&mut state, pane, temp.path().to_path_buf(), &[]);
        let old_generation = state.runtime[&pane].generation;

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace));

        let (tx, mut rx) = mpsc::channel(32);
        let (_closed_tx, closed_rx) = oneshot::channel();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            version: "test".to_string(),
            pid: 1,
            kind: ClientKind::Attach { cols: 80, rows: 24 },
        };
        handle_attach(&mut state, 5, hello, 80, 24, tx, closed_rx).await;

        assert!(state.attached.is_some());
        assert!(!state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![pane]
        );
        assert_ne!(state.runtime[&pane].generation, old_generation);
        assert!(state.pending_restore.is_empty());
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::Welcome { .. })));
        let snapshot = match rx.try_recv() {
            Ok(ServerMsg::Snapshot(snapshot)) => snapshot,
            other => panic!("expected snapshot, got {other:?}"),
        };
        assert_eq!(snapshot.view.running_workspaces, vec![workspace]);
        kill_runtime(&mut state, pane);
    }

    #[tokio::test]
    async fn stop_then_restore_uses_saved_cwd_and_argv() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let _rx = attach_test_client(&mut state, 32);

        let workspace = state.state.active_workspace.expect("workspace");
        let saved_dir = temp.path().join("saved");
        std::fs::create_dir_all(&saved_dir).expect("saved dir");
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let pane = single_pane_id(&state);
        {
            let meta = pane_meta_mut(&mut state, pane);
            meta.cwd = saved_dir.clone();
            meta.argv = vec![shell.to_string()];
        }
        spawn_new_pane(&mut state, pane, temp.path().to_path_buf(), &[]);
        let old_generation = state.runtime[&pane].generation;
        assert_eq!(state.runtime[&pane].cwd, temp.path());

        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert!(state.runtime.is_empty());

        // An invalid default shell proves the restored pane uses its saved argv.
        state.config.default_shell = "fram-missing-shell".into();
        assert!(select_workspace(&mut state, workspace));
        assert_eq!(
            state.runtime.keys().copied().collect::<Vec<_>>(),
            vec![pane]
        );
        assert_ne!(state.runtime[&pane].generation, old_generation);
        assert_eq!(state.runtime[&pane].cwd, saved_dir);
        assert!(state.pending_restore.is_empty());
        kill_runtime(&mut state, pane);
    }

    #[tokio::test]
    async fn stop_drops_old_generation_events_and_restores_delayed_startup_command() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        configure_test_shell(&mut state);
        let (pane_tx, _pane_rx) = mpsc::channel(1024);
        state.pane_tx = pane_tx;
        let (core_tx, mut core_rx) = mpsc::channel(8);
        state.core_tx = core_tx;
        let _rx = attach_test_client(&mut state, 32);

        let workspace = state.state.active_workspace.expect("workspace");
        let saved_dir = temp.path().join("saved");
        std::fs::create_dir_all(&saved_dir).expect("saved dir");
        let pane = single_pane_id(&state);
        {
            let meta = pane_meta_mut(&mut state, pane);
            meta.cwd = saved_dir.clone();
            meta.startup_command = Some("echo old > old.txt".to_string());
            meta.startup_command_delay_ms = 25;
        }
        let workspace_path = state
            .state
            .active_workspace()
            .expect("workspace")
            .path
            .clone();
        spawn_saved_pane(&mut state, pane, &workspace_path, PaneLaunch::Restore);
        let old_generation = state.runtime[&pane].generation;
        assert_eq!(state.runtime[&pane].cwd, saved_dir);
        let old_event = tokio::time::timeout(Duration::from_secs(3), core_rx.recv())
            .await
            .expect("old startup timer")
            .expect("old startup event");
        assert!(matches!(
            &old_event,
            ServerEvent::StartupCommand { pane: p, generation, command }
                if *p == pane
                    && *generation == old_generation
                    && command == "echo old > old.txt"
        ));

        pane_meta_mut(&mut state, pane).startup_command = Some("echo new > new.txt".to_string());
        let before = state.state.clone();
        clear_pending_updates(&mut state);
        handle_command(&mut state, Command::StopWorkspaceSessions { workspace });
        assert_eq!(state.state, before);
        assert!(state.runtime.is_empty());
        assert!(state.dormant_workspaces.contains(&workspace));
        assert_eq!(
            sorted_panes(state.pending_restore.iter().copied()),
            vec![pane]
        );
        assert!(!state.persist.is_dirty());

        let start = Instant::now();
        assert!(select_workspace(&mut state, workspace));
        let new_generation = state.runtime[&pane].generation;
        assert_ne!(new_generation, old_generation);
        assert_eq!(state.runtime[&pane].cwd, saved_dir);
        let new_event = tokio::time::timeout(Duration::from_secs(3), core_rx.recv())
            .await
            .expect("new startup timer")
            .expect("new startup event");
        assert!(start.elapsed() >= Duration::from_millis(25));
        assert!(matches!(
            &new_event,
            ServerEvent::StartupCommand { pane: p, generation, command }
                if *p == pane
                    && *generation == new_generation
                    && command == "echo new > new.txt"
        ));

        // Old-generation terminal events from the stopped runtime are ignored.
        state.view_dirty = false;
        state.dirty_panes.clear();
        state.force_full.clear();
        let stale_status = crate::terminal::ExitStatusInfo {
            code: Some(0),
            signal: None,
        };
        handle_pane_event(
            &mut state,
            PaneEvent::Output {
                pane,
                generation: old_generation,
                bytes: b"stale".to_vec(),
            },
        );
        handle_pane_event(
            &mut state,
            PaneEvent::Title {
                pane,
                generation: old_generation,
                title: Some("stale".to_string()),
            },
        );
        handle_pane_event(
            &mut state,
            PaneEvent::Exited {
                pane,
                generation: old_generation,
                status: stale_status,
            },
        );
        assert!(state.runtime[&pane].osc_title.is_none());
        assert!(state.runtime[&pane].exited.is_none());
        assert!(!state.view_dirty);
        assert!(!state.dirty_panes.contains(&pane));

        // The stale delayed startup command is dropped; the new one runs in the new shell.
        handle_event(&mut state, old_event).await;
        handle_event(&mut state, new_event).await;
        let new_marker = saved_dir.join("new.txt");
        let old_marker = saved_dir.join("old.txt");
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read_to_string(&new_marker).is_ok_and(|s| s.trim() == "new") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        kill_runtime(&mut state, pane);
        assert!(
            result.is_ok(),
            "the restored shell did not run the saved startup command"
        );
        assert!(
            !old_marker.exists(),
            "the stale startup command must not reach the restored shell"
        );
    }

    #[test]
    fn active_drag_projection_publishes_only_on_change_and_reset_clears_immediately() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let path = SplitPath(vec![true]);
        let column = DividerTarget {
            path: SplitPath(vec![]),
            axis: Axis::Horizontal,
        };
        let row = DividerTarget {
            path: SplitPath(vec![true]),
            axis: Axis::Vertical,
        };
        let extra = DividerTarget {
            path: SplitPath(vec![false]),
            axis: Axis::Vertical,
        };
        let edges = edge_mask(&[Edge::Top, Edge::Left]);
        let cases = vec![
            (DragState::None, None),
            (
                DragState::Divider {
                    path: path.clone(),
                    axis: Axis::Horizontal,
                },
                Some(ActiveDrag::Divider {
                    path: path.clone(),
                    axis: Axis::Horizontal,
                }),
            ),
            (
                DragState::DividerJunction {
                    dividers: vec![column.clone(), row.clone()],
                },
                Some(ActiveDrag::DividerJunction {
                    dividers: vec![column.clone(), row.clone()],
                }),
            ),
            (
                DragState::DividerJunction {
                    dividers: vec![column.clone(), extra.clone(), row.clone()],
                },
                Some(ActiveDrag::DividerJunction {
                    dividers: vec![column.clone(), extra.clone(), row.clone()],
                }),
            ),
            (
                DragState::FloatMove {
                    pane: 1,
                    grab_dx: 2,
                    grab_dy: 3,
                    moved: false,
                    start_col: 4,
                    start_row: 5,
                },
                Some(ActiveDrag::PaneTitle { pane: 1 }),
            ),
            (
                DragState::PaneTitleDrag {
                    pane: 2,
                    start_col: 4,
                    start_row: 5,
                    grab_dx: 2,
                    grab_dy: 0,
                    moved: false,
                },
                Some(ActiveDrag::PaneTitle { pane: 2 }),
            ),
            (
                DragState::FloatResize {
                    pane: 3,
                    edges,
                    start_rect: SignedRect::new(1, 2, 30, 10),
                    start_col: 4,
                    start_row: 5,
                },
                Some(ActiveDrag::FloatingResize { pane: 3, edges }),
            ),
            (
                DragState::SidebarResize {
                    start_width: 24,
                    moved: false,
                },
                Some(ActiveDrag::SidebarResize),
            ),
            (
                DragState::TabReorder {
                    tab: 7,
                    moved: false,
                    start_col: 1,
                },
                None,
            ),
            (
                DragState::WorkspaceReorder {
                    workspace: 8,
                    moved: false,
                    start_row: 1,
                },
                None,
            ),
        ];

        for (drag, expected) in cases {
            state.drag = drag.clone();
            state.layout.active_drag = None;
            state.view_dirty = false;
            update_active_drag(&mut state);
            assert_eq!(
                state.layout.active_drag, expected,
                "projection for {drag:?}"
            );
            assert_eq!(
                state.view_dirty,
                expected.is_some(),
                "view dirty only when projection appears for {drag:?}"
            );
            state.view_dirty = false;
            update_active_drag(&mut state);
            assert!(
                !state.view_dirty,
                "unchanged projection must not dirty the view for {drag:?}"
            );
        }

        // Clearing a previously published drag dirties the view once.
        state.drag = DragState::FloatResize {
            pane: 3,
            edges,
            start_rect: SignedRect::new(1, 2, 30, 10),
            start_col: 4,
            start_row: 5,
        };
        update_active_drag(&mut state);
        assert!(state.layout.active_drag.is_some());
        state.view_dirty = false;
        state.layout_dirty = false;
        reset_drags(&mut state);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert!(state.view_dirty, "reset publishes the cleared drag");
        assert!(
            !state.layout_dirty,
            "clearing the drag does not require recomputing geometry"
        );

        // sync_layout stamps the active drag into an unchanged recomputation without a diff.
        state.drag = DragState::SidebarResize {
            start_width: 24,
            moved: false,
        };
        update_active_drag(&mut state);
        assert_eq!(
            build_session_view(&state).layout.active_drag,
            Some(ActiveDrag::SidebarResize)
        );
        state.view_dirty = false;
        state.layout_dirty = true;
        sync_layout(&mut state);
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::SidebarResize),
            "layout recomputation preserves the active drag"
        );
        assert!(
            !state.view_dirty,
            "preserved projection creates no layout diff"
        );
    }

    #[tokio::test]
    async fn floating_title_moves_and_non_title_borders_resize_diagonally_and_clamp() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let _tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, 6, 4, 30, 10, 1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        let workspace = state.layout.workspace;
        let min_outer = min_outer_size(&state);
        let outer = pane_outer(&state, floating);
        assert_eq!(outer, Rect::new(workspace.x + 6, workspace.y + 4, 30, 10));
        let blank_col = outer.x + 10;
        assert!(
            !pane_title_span_for(&state, floating, outer)
                .expect("title span")
                .contains(blank_col, outer.y)
        );

        // Blank top border starts a top-edge resize; upward motion lowers y and grows height
        // while the bottom edge stays anchored.
        clear_pending_updates(&mut state);
        mouse_left(&mut state, MouseKindDto::Down, blank_col, outer.y);
        let top_edges = edge_mask(&[Edge::Top]);
        assert_eq!(
            state.drag,
            DragState::FloatResize {
                pane: floating,
                edges: top_edges,
                start_rect: SignedRect::new(6, 4, 30, 10),
                start_col: blank_col,
                start_row: outer.y,
            }
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::FloatingResize {
                pane: floating,
                edges: top_edges,
            })
        );
        assert_eq!(
            build_session_view(&state).layout.active_drag,
            state.layout.active_drag
        );
        assert!(state.view_dirty);
        assert_eq!(
            floating_state_entry(&state, floating).y,
            4,
            "press does not move the pane"
        );
        mouse_left(&mut state, MouseKindDto::Drag, blank_col, outer.y - 3);
        let resized = floating_state_entry(&state, floating);
        assert_eq!((resized.x, resized.y, resized.w, resized.h), (6, 1, 30, 13));
        assert_eq!(
            resized.y + i32::from(resized.h),
            4 + 10,
            "bottom stays anchored"
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::FloatingResize {
                pane: floating,
                edges: top_edges,
            })
        );
        sync_layout(&mut state);
        let resized_outer = pane_outer(&state, floating);
        assert_eq!(resized_outer.y, outer.y - 3);
        assert_eq!(resized_outer.bottom(), outer.bottom());
        mouse_left(&mut state, MouseKindDto::Up, blank_col, outer.y - 3);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert!(state.view_dirty);
        assert_eq!(build_session_view(&state).layout.active_drag, None);

        // Blank top border horizontal motion is ignored (never moves the window).
        set_floating_geometry(&mut state, floating, 6, 4, 30, 10);
        set_active_pane(&mut state, floating);
        let outer = pane_outer(&state, floating);
        let blank_col = outer.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, blank_col, outer.y);
        mouse_left(&mut state, MouseKindDto::Drag, blank_col + 5, outer.y);
        mouse_left(&mut state, MouseKindDto::Up, blank_col + 5, outer.y);
        assert_eq!(
            (
                floating_state_entry(&state, floating).x,
                floating_state_entry(&state, floating).y
            ),
            (6, 4),
            "non-title border drag never moves the floating pane"
        );

        // Pressing rendered title glyphs moves the window by the pointer delta.
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        assert!(matches!(
            state.drag,
            DragState::FloatMove { pane, .. } if pane == floating
        ));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: floating })
        );
        mouse_left(&mut state, MouseKindDto::Drag, title_col + 4, title_row + 2);
        let moved = floating_state_entry(&state, floating);
        assert_eq!(
            (moved.x, moved.y, moved.w, moved.h),
            (10, 6, 30, 10),
            "title drag moves by the pointer delta"
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: floating })
        );
        mouse_left(&mut state, MouseKindDto::Up, title_col + 4, title_row + 2);
        assert_eq!(state.layout.active_drag, None);
        assert_eq!(state.drag, DragState::None);

        // Top border clamp at the workspace top and minimum height, keeping the bottom anchored
        // while shrinking.
        set_floating_geometry(&mut state, floating, 6, 4, 30, 10);
        set_active_pane(&mut state, floating);
        let outer = pane_outer(&state, floating);
        let blank_col = outer.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, blank_col, outer.y);
        mouse_left(&mut state, MouseKindDto::Drag, blank_col, 0);
        let clamped_top = floating_state_entry(&state, floating);
        assert_eq!(clamped_top.y, 0);
        sync_layout(&mut state);
        assert_eq!(pane_outer(&state, floating).y, workspace.y);
        mouse_left(&mut state, MouseKindDto::Up, blank_col, 0);
        assert_eq!(state.layout.active_drag, None);

        set_floating_geometry(&mut state, floating, 6, 4, 30, 10);
        set_active_pane(&mut state, floating);
        let outer = pane_outer(&state, floating);
        let blank_col = outer.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, blank_col, outer.y);
        let far_below = outer.bottom().saturating_add(20);
        mouse_left(&mut state, MouseKindDto::Drag, blank_col, far_below);
        let clamped_min = floating_state_entry(&state, floating);
        assert_eq!(clamped_min.h, min_outer.1);
        assert_eq!(clamped_min.y + i32::from(clamped_min.h), 4 + 10);
        assert_eq!((clamped_min.x, clamped_min.w), (6, 30));
        mouse_left(&mut state, MouseKindDto::Up, blank_col, far_below);

        // Every corner combines both axes and anchors the opposite corner.
        let corners = [
            (false, false, -2, -3, (6, 1, 32, 13)),
            (true, false, 4, -2, (8, 2, 34, 12)),
            (false, true, -2, 4, (6, 4, 32, 14)),
            (true, true, 3, 2, (8, 4, 33, 12)),
        ];
        for (right, bottom, dx, dy, expected) in corners {
            set_floating_geometry(&mut state, floating, 8, 4, 30, 10);
            set_active_pane(&mut state, floating);
            reset_drags(&mut state);
            let outer = pane_outer(&state, floating);
            let press_col = if right { outer.right() - 1 } else { outer.x };
            let press_row = if bottom { outer.bottom() - 1 } else { outer.y };
            let mut edges = vec![if bottom { Edge::Bottom } else { Edge::Top }];
            edges.push(if right { Edge::Right } else { Edge::Left });
            mouse_left(&mut state, MouseKindDto::Down, press_col, press_row);
            let mask = edge_mask(&edges);
            assert_eq!(
                state.drag,
                DragState::FloatResize {
                    pane: floating,
                    edges: mask,
                    start_rect: SignedRect::new(8, 4, 30, 10),
                    start_col: press_col,
                    start_row: press_row,
                },
                "corner edges {edges:?}"
            );
            let drag_col = u16::try_from(i32::from(press_col) + dx).expect("drag col");
            let drag_row = u16::try_from(i32::from(press_row) + dy).expect("drag row");
            mouse_left(&mut state, MouseKindDto::Drag, drag_col, drag_row);
            let entry = floating_state_entry(&state, floating);
            assert_eq!(
                (entry.x, entry.y, entry.w, entry.h),
                expected,
                "corner {edges:?}"
            );
            assert_eq!(
                state.layout.active_drag,
                Some(ActiveDrag::FloatingResize {
                    pane: floating,
                    edges: mask,
                })
            );
            mouse_left(&mut state, MouseKindDto::Up, drag_col, drag_row);
            assert_eq!(state.layout.active_drag, None);
        }

        // Left, right and bottom edge drags keep their previous single-axis behavior.
        let single_edges = [
            (false, false, -4, 2, 0, 4, (4, 4, 34, 10)),
            (true, false, 5, 0, 3, 4, (8, 4, 35, 10)),
            (false, true, 2, 2, 3, 4, (8, 4, 30, 12)),
        ];
        for (right, bottom, dx, dy, press_dx, press_dy, expected) in single_edges {
            set_floating_geometry(&mut state, floating, 8, 4, 30, 10);
            set_active_pane(&mut state, floating);
            reset_drags(&mut state);
            let outer = pane_outer(&state, floating);
            let press_col = if right {
                outer.right() - 1
            } else if bottom {
                outer.x + press_dx
            } else {
                outer.x
            };
            let press_row = if bottom {
                outer.bottom() - 1
            } else {
                outer.y + press_dy
            };
            mouse_left(&mut state, MouseKindDto::Down, press_col, press_row);
            assert!(matches!(
                state.drag,
                DragState::FloatResize { pane, .. } if pane == floating
            ));
            let drag_col = u16::try_from(i32::from(press_col) + dx).expect("drag col");
            let drag_row = u16::try_from(i32::from(press_row) + dy).expect("drag row");
            mouse_left(&mut state, MouseKindDto::Drag, drag_col, drag_row);
            let entry = floating_state_entry(&state, floating);
            assert_eq!(
                (entry.x, entry.y, entry.w, entry.h),
                expected,
                "single edge right={right} bottom={bottom}"
            );
            mouse_left(&mut state, MouseKindDto::Up, drag_col, drag_row);
            assert_eq!(state.layout.active_drag, None);
        }
    }

    #[tokio::test]
    async fn floating_inactive_first_click_focuses_and_zoomed_edges_do_not_resize() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let low = add_test_floating(&mut state, 1, 1, 24, 8, 1);
        let high = add_test_floating(&mut state, 28, 10, 24, 8, 2);
        set_active_pane(&mut state, tiled);
        sync_layout(&mut state);

        // Inactive first click on a non-title border focuses and raises without starting a drag.
        let low_outer = pane_outer(&state, low);
        let blank_col = low_outer.x + 12;
        let before = floating_state_entry(&state, low);
        let before_geometry = (before.x, before.y, before.w, before.h);
        mouse_left(&mut state, MouseKindDto::Down, blank_col, low_outer.y);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert!(state.focus_click_suppress);
        assert_eq!(active_pane(&state), Some(low));
        let tab = state.state.active_tab().expect("tab");
        assert_eq!(
            tab.floating
                .iter()
                .find(|entry| entry.pane == low)
                .map(|e| e.z),
            Some(2)
        );
        assert_eq!(
            tab.floating
                .iter()
                .find(|entry| entry.pane == high)
                .map(|e| e.z),
            Some(1)
        );
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            blank_col + 2,
            low_outer.y + 2,
        );
        mouse_left(&mut state, MouseKindDto::Up, blank_col + 2, low_outer.y + 2);
        let consumed = floating_state_entry(&state, low);
        assert_eq!(
            (consumed.x, consumed.y, consumed.w, consumed.h),
            before_geometry,
            "consumed focus click does not resize or move"
        );
        assert_eq!(state.layout.active_drag, None);

        // With the pane active, a second press on the blank border starts a top resize.
        sync_layout(&mut state);
        let low_outer = pane_outer(&state, low);
        let blank_col = low_outer.x + 12;
        mouse_left(&mut state, MouseKindDto::Down, blank_col, low_outer.y);
        let top_edges = edge_mask(&[Edge::Top]);
        assert!(matches!(
            state.drag,
            DragState::FloatResize { pane, edges, .. } if pane == low && edges == top_edges
        ));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::FloatingResize {
                pane: low,
                edges: top_edges,
            })
        );
        mouse_left(&mut state, MouseKindDto::Up, blank_col, low_outer.y);
        assert_eq!(state.layout.active_drag, None);

        // An inactive floating title press raises, focuses and immediately starts moving.
        set_active_pane(&mut state, tiled);
        reset_drags(&mut state);
        sync_layout(&mut state);
        let high_before = floating_state_entry(&state, high);
        let (title_col, title_row) = title_cell(&state, high);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        assert_eq!(active_pane(&state), Some(high));
        assert!(!state.focus_click_suppress);
        assert!(matches!(
            state.drag,
            DragState::FloatMove { pane, .. } if pane == high
        ));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: high })
        );
        assert_eq!(
            state
                .state
                .active_tab()
                .and_then(|tab| tab.floating.iter().find(|e| e.pane == high))
                .map(|e| e.z),
            Some(2),
            "title press raises the inactive floating pane"
        );
        mouse_left(&mut state, MouseKindDto::Drag, title_col - 3, title_row - 2);
        let moved = floating_state_entry(&state, high);
        assert_eq!(
            (moved.x, moved.y, moved.w, moved.h),
            (
                high_before.x.saturating_sub(3),
                high_before.y.saturating_sub(2),
                high_before.w,
                high_before.h
            )
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: high })
        );
        mouse_left(&mut state, MouseKindDto::Up, title_col - 3, title_row - 2);
        assert_eq!(state.layout.active_drag, None);
        assert_eq!(state.drag, DragState::None);

        // Zoomed floating borders never start resize drags or change the saved geometry.
        let saved = floating_state_entry(&state, high);
        cmd_zoom_pane(&mut state, high);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(high));
        let zoom_outer = pane_outer(&state, high);
        assert_eq!(zoom_outer, state.layout.workspace);
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            zoom_outer.x,
            zoom_outer.y + 2,
        );
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            zoom_outer.x + 3,
            zoom_outer.y + 5,
        );
        assert_eq!(state.drag, DragState::None);
        assert_eq!(floating_state_entry(&state, high), saved);
        mouse_left(
            &mut state,
            MouseKindDto::Up,
            zoom_outer.x + 3,
            zoom_outer.y + 5,
        );
        sync_layout(&mut state);
        let zoom_outer = pane_outer(&state, high);
        let blank_col = zoom_outer.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, blank_col, zoom_outer.y);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        mouse_left(&mut state, MouseKindDto::Up, blank_col, zoom_outer.y);
        assert_eq!(floating_state_entry(&state, high), saved);

        // Double-clicking the zoomed title toggles the zoom back off.
        let (title_col, title_row) = title_cell(&state, high);
        click_left(&mut state, title_col, title_row);
        assert_eq!(state.zoomed_pane, Some(high));
        click_left(&mut state, title_col, title_row);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);
        assert_eq!(state.layout.zoomed_pane, None);
        assert_eq!(floating_state_entry(&state, high), saved);
        assert_eq!(state.layout.active_drag, None);
    }

    #[tokio::test]
    async fn floating_title_drag_requires_ctrl_and_motion_for_preview() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, 6, 4, 30, 10, 1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        let workspace = state.layout.workspace;
        let min_outer = min_outer_size(&state);
        assert_eq!(pane_outer(&state, tiled), workspace);

        // Ctrl+click on the title before any motion neither previews nor docks.
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left_ctrl(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Up, title_col, title_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));

        // Plain title drag over the tiled pane moves the frame but never previews.
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        let interior_col = workspace.x + 12;
        let interior_row = workspace.y + 8;
        mouse_left(&mut state, MouseKindDto::Drag, interior_col, interior_row);
        assert!(
            state.dock_candidate.is_none(),
            "drag without Ctrl never creates a dock candidate"
        );
        let moved = floating_state_entry(&state, floating);
        assert_eq!((moved.x, moved.y), (10, 8));
        // Releasing without Ctrl keeps the pane floating at its moved geometry.
        mouse_left(&mut state, MouseKindDto::Up, interior_col, interior_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        assert_eq!(state.state.active_tab().expect("tab").floating.len(), 1);
        assert_eq!(floating_state_entry(&state, floating).y, 8);
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(
            pane_outer(&state, floating),
            Rect::new(workspace.x + 10, workspace.y + 8, 30, 10)
        );

        // A stationary Ctrl drag before any pointer motion never creates a candidate, even
        // though the title cell lies over the tiled pane.
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, title_col, title_row);
        assert!(state.dock_candidate.is_none());
        assert!(matches!(
            state.drag,
            DragState::FloatMove { moved: false, .. }
        ));

        // Once moved while Ctrl is held, the tiled pane under the pointer previews live.
        let preview_col = workspace.x + 16;
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, preview_col, interior_row);
        let expected_preview = crate::layout::floating::dock_preview_at_pane(
            &state.state.active_tab().expect("tab").root,
            workspace,
            min_outer,
            tiled,
            Edge::Left,
        )
        .expect("left pane preview");
        assert_eq!(
            state
                .dock_candidate
                .as_ref()
                .map(|candidate| candidate.placement),
            Some(DockPlacement::PaneEdge {
                pane: tiled,
                edge: Edge::Left
            })
        );
        sync_layout(&mut state);
        assert_eq!(
            state.layout.dock_preview,
            Some(DockPreview {
                edge: Edge::Left,
                rect: expected_preview.rect,
                panes: expected_preview.panes,
            })
        );

        // Releasing Ctrl clears the preview live while the drag continues.
        let plain_col = workspace.x + 18;
        mouse_left(&mut state, MouseKindDto::Drag, plain_col, interior_row);
        assert!(state.dock_candidate.is_none());
        sync_layout(&mut state);
        assert!(state.layout.dock_preview.is_none());
        // Holding Ctrl again restores the candidate.
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, plain_col, interior_row);
        assert!(state.dock_candidate.is_some());
        // Releasing the button without Ctrl must not dock even though a candidate is stored.
        mouse_left(&mut state, MouseKindDto::Up, plain_col, interior_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(
            pane_outer(&state, floating),
            Rect::new(workspace.x + 16, workspace.y + 8, 30, 10)
        );

        // Holding Ctrl through the release docks into the stored preview.
        let (title_col, title_row) = title_cell(&state, floating);
        let dock_col = workspace.x + 14;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, dock_col, interior_row);
        let preview_rect = state
            .dock_candidate
            .as_ref()
            .expect("Ctrl drag previews before docking")
            .preview
            .rect;
        mouse_left_ctrl(&mut state, MouseKindDto::Up, dock_col, interior_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.floating.is_empty());
        assert_eq!(
            tab.root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: RATIO_EVEN,
                first: Box::new(SplitNode::leaf(floating)),
                second: Box::new(SplitNode::leaf(tiled)),
            }
        );
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(pane_outer(&state, floating), preview_rect);
    }

    #[tokio::test]
    async fn zoomed_floating_ctrl_title_drag_never_previews_or_docks() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, 6, 4, 30, 10, 1);
        set_active_pane(&mut state, floating);
        cmd_zoom_pane(&mut state, floating);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(floating));
        let workspace = state.layout.workspace;
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        let band_col = workspace.x;
        let band_row = workspace.y + 8;
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, band_col, band_row);
        assert!(state.dock_candidate.is_none());
        assert!(matches!(
            state.drag,
            DragState::FloatMove { moved: true, .. }
        ));
        mouse_left_ctrl(&mut state, MouseKindDto::Up, band_col, band_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
        assert_eq!(state.zoomed_pane, Some(floating));
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        let entry = floating_state_entry(&state, floating);
        assert_eq!((entry.x, entry.y, entry.w, entry.h), (6, 4, 30, 10));

        // A drag to a fully outside position that would auto-minimize an unzoomed pane has no
        // effect while zoomed either.
        let (title_col, title_row) = title_cell(&state, floating);
        let frame = pane_frame(&state, floating);
        let grab_dx = i32::from(title_col) - frame.x;
        let outside_col = wire_coord(i32::from(workspace.x) + grab_dx - 30);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, outside_col, title_row);
        assert!(state.dock_candidate.is_none());
        mouse_left_ctrl(&mut state, MouseKindDto::Up, outside_col, title_row);
        assert_eq!(state.drag, DragState::None);
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y, entry.w, entry.h, entry.minimized),
            (6, 4, 30, 10, false)
        );
        assert_eq!(state.zoomed_pane, Some(floating));
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(state.layout.zoomed_pane, Some(floating));
    }

    #[tokio::test]
    async fn floating_resize_drag_never_previews_or_docks_even_with_ctrl() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, 6, 4, 30, 10, 1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        let workspace = state.layout.workspace;
        let outer = pane_outer(&state, floating);
        let press_col = outer.right() - 1;
        let press_row = outer.y + 3;
        mouse_left_ctrl(&mut state, MouseKindDto::Down, press_col, press_row);
        assert!(matches!(
            state.drag,
            DragState::FloatResize { pane, .. } if pane == floating
        ));
        let drag_col = workspace.right().saturating_sub(1);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, drag_col, press_row);
        assert!(state.dock_candidate.is_none());
        mouse_left_ctrl(&mut state, MouseKindDto::Up, drag_col, press_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
        sync_layout(&mut state);
        assert_eq!(state.layout.dock_preview, None);
        let resized = floating_state_entry(&state, floating);
        assert_eq!((resized.x, resized.y, resized.h), (6, 4, 10));
        assert!(resized.w > 30);
    }

    #[tokio::test]
    async fn tiled_title_drag_detaches_and_lower_border_resizes_split() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let top = single_pane_id(&state);
        let bottom = split_test_pane(&mut state, top, Axis::Vertical);
        set_active_pane(&mut state, bottom);
        sync_layout(&mut state);
        let min_outer = min_outer_size(&state);
        let top_outer = pane_outer(&state, top);
        let bottom_outer = pane_outer(&state, bottom);
        let divider = state.layout.dividers[0].clone();
        assert_eq!(divider.axis, Axis::Vertical);
        assert_eq!(divider.path, SplitPath(vec![]));
        assert_eq!(bottom_outer.y, divider.band.y + 1);

        // A non-title cell on the lower pane's top border starts a divider drag upward.
        let border_col = bottom_outer.x + 20;
        let border_row = bottom_outer.y;
        clear_pending_updates(&mut state);
        mouse_left(&mut state, MouseKindDto::Down, border_col, border_row);
        assert_eq!(
            state.drag,
            DragState::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            }
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            })
        );
        assert_eq!(
            build_session_view(&state).layout.active_drag,
            state.layout.active_drag
        );
        assert!(state.view_dirty);
        let drag_row = border_row - 1;
        mouse_left(&mut state, MouseKindDto::Drag, border_col, drag_row);
        let expected_ratio =
            ratio_from_pointer(divider.split_rect, Axis::Vertical, border_col, drag_row);
        assert_ne!(expected_ratio, RATIO_EVEN);
        match state.state.active_tab().expect("tab").root {
            SplitNode::Split { ratio, .. } => assert_eq!(ratio, expected_ratio),
            ref other => panic!("expected split root, got {other:?}"),
        }
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            })
        );
        mouse_left(&mut state, MouseKindDto::Up, border_col, drag_row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        let resized_top = pane_outer(&state, top);
        let resized_bottom = pane_outer(&state, bottom);
        assert!(resized_top.h < top_outer.h, "divider moved upward");
        assert!(resized_bottom.y < bottom_outer.y);
        assert!(resized_top.h >= min_outer.1);
        assert!(resized_bottom.h >= min_outer.1);

        // A rendered title glyph on the same lower border row starts a title drag, not a resize.
        let ratio_before = match state.state.active_tab().expect("tab").root {
            SplitNode::Split { ratio, .. } => ratio,
            ref other => panic!("expected split root, got {other:?}"),
        };
        let bottom_outer = pane_outer(&state, bottom);
        let (title_col, title_row) = title_cell(&state, bottom);
        assert_eq!(title_row, bottom_outer.y);
        set_active_pane(&mut state, bottom);
        reset_drags(&mut state);
        state.title_click = None;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        assert_eq!(
            state.drag,
            DragState::PaneTitleDrag {
                pane: bottom,
                start_col: title_col,
                start_row: title_row,
                grab_dx: i32::from(title_col) - i32::from(bottom_outer.x),
                grab_dy: 0,
                moved: false,
            }
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: bottom })
        );
        mouse_left(&mut state, MouseKindDto::Drag, title_col + 1, title_row + 1);
        assert!(matches!(
            state.drag,
            DragState::PaneTitleDrag { pane, moved: false, .. } if pane == bottom
        ));
        match state.state.active_tab().expect("tab").root {
            SplitNode::Split { ratio, .. } => assert_eq!(ratio, ratio_before),
            ref other => panic!("expected split root, got {other:?}"),
        }
        assert!(state.state.active_tab().expect("tab").floating.is_empty());
        mouse_left(&mut state, MouseKindDto::Up, title_col + 1, title_row + 1);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);

        // Double-clicking the lower title toggles zoom without resizing the split.
        reset_drags(&mut state);
        state.title_click = None;
        let (title_col, title_row) = title_cell(&state, bottom);
        click_left(&mut state, title_col, title_row);
        assert_eq!(state.zoomed_pane, None);
        click_left(&mut state, title_col, title_row);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(bottom));
        match state.state.active_tab().expect("tab").root {
            SplitNode::Split { ratio, .. } => assert_eq!(ratio, ratio_before),
            ref other => panic!("expected split root, got {other:?}"),
        }
        cmd_zoom_pane(&mut state, bottom);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);

        // Dragging the title glyphs past the threshold detaches the tiled pane to floating.
        set_active_pane(&mut state, bottom);
        reset_drags(&mut state);
        state.title_click = None;
        let (title_col, title_row) = title_cell(&state, bottom);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: bottom })
        );
        mouse_left(&mut state, MouseKindDto::Drag, title_col + 3, title_row + 2);
        let tab = state.state.active_tab().expect("tab");
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, bottom);
        assert_eq!(tab.root, SplitNode::leaf(top));
        assert_eq!(tab.active_pane, Some(bottom));
        assert!(matches!(
            state.drag,
            DragState::FloatMove { pane, moved: true, .. } if pane == bottom
        ));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: bottom }),
            "detaching into FloatMove keeps the title drag projection"
        );
        assert!(state.layout_dirty);
        mouse_left(&mut state, MouseKindDto::Up, title_col + 3, title_row + 2);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        sync_layout(&mut state);
        let floating_outer = pane_outer(&state, bottom);
        assert!(floating_outer.w > 0 && floating_outer.h > 0);
        let top_outer = pane_outer(&state, top);
        assert_eq!(top_outer, state.layout.workspace);
        assert_eq!(
            state
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count(),
            1
        );
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
    }

    #[test]
    fn tiled_outer_borders_never_start_drags() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let top = single_pane_id(&state);
        let bottom = split_test_pane(&mut state, top, Axis::Vertical);
        sync_layout(&mut state);
        let top_outer = pane_outer(&state, top);
        let bottom_outer = pane_outer(&state, bottom);
        let cases = [
            (top, top_outer.x + 20, top_outer.y),
            (top, top_outer.x, top_outer.y + 2),
            (top, top_outer.right() - 1, top_outer.y + 2),
            (bottom, bottom_outer.x + 20, bottom_outer.bottom() - 1),
            (bottom, bottom_outer.x, bottom_outer.y + 2),
            (bottom, bottom_outer.right() - 1, bottom_outer.y + 2),
        ];
        for (pane, col, row) in cases {
            set_active_pane(&mut state, pane);
            reset_drags(&mut state);
            let hit = hit_test(&state.layout, col, row);
            assert!(
                matches!(
                    hit,
                    Hit::PaneBorder {
                        floating: false,
                        ..
                    }
                ),
                "expected tiled border at ({col},{row}), got {hit:?}"
            );
            mouse_left(&mut state, MouseKindDto::Down, col, row);
            assert_eq!(state.drag, DragState::None, "border ({col},{row})");
            assert_eq!(state.layout.active_drag, None);
            mouse_left(&mut state, MouseKindDto::Up, col, row);
        }
    }

    #[test]
    fn single_pane_tiled_title_does_not_start_a_drag_or_publish_active_drag() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let pane = single_pane_id(&state);
        set_active_pane(&mut state, pane);
        reset_drags(&mut state);
        sync_layout(&mut state);
        let (col, row) = title_cell(&state, pane);

        mouse_left(&mut state, MouseKindDto::Down, col, row);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        mouse_left(&mut state, MouseKindDto::Drag, col + 4, row + 2);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert_eq!(state.state.active_tab().expect("tab").floating.len(), 0);
        mouse_left(&mut state, MouseKindDto::Up, col + 4, row + 2);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
    }

    #[tokio::test]
    async fn divider_junction_drag_updates_all_ratios_and_nested_columns() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let left = single_pane_id(&state);
        let right = split_test_pane(&mut state, left, Axis::Horizontal);
        let _bottom = split_test_pane(&mut state, right, Axis::Vertical);
        sync_layout(&mut state);
        let column_target = DividerTarget {
            path: SplitPath(vec![]),
            axis: Axis::Horizontal,
        };
        let row_target = DividerTarget {
            path: SplitPath(vec![true]),
            axis: Axis::Vertical,
        };
        let column_divider = state
            .layout
            .dividers
            .iter()
            .find(|divider| {
                divider.path == column_target.path && divider.axis == column_target.axis
            })
            .cloned()
            .expect("column divider");
        let row_divider = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.path == row_target.path && divider.axis == row_target.axis)
            .cloned()
            .expect("row divider");
        let col = column_divider.band.x + 1;
        let row = row_divider.band.y;
        assert_eq!(
            hit_test(&state.layout, col, row),
            Hit::DividerJunction {
                dividers: vec![column_target.clone(), row_target.clone()],
            }
        );
        clear_pending_updates(&mut state);
        mouse_left(&mut state, MouseKindDto::Down, col, row);
        assert_eq!(
            state.drag,
            DragState::DividerJunction {
                dividers: vec![column_target.clone(), row_target.clone()],
            }
        );
        let expected_active = ActiveDrag::DividerJunction {
            dividers: vec![column_target.clone(), row_target.clone()],
        };
        assert_eq!(state.layout.active_drag, Some(expected_active.clone()));
        assert_eq!(
            build_session_view(&state).layout.active_drag,
            Some(expected_active.clone())
        );
        assert!(state.view_dirty);

        let workspace = state.layout.workspace;
        let target_col = workspace.x + 14;
        let target_row = workspace.y + 6;
        let expected_column = ratio_from_pointer(
            column_divider.split_rect,
            Axis::Horizontal,
            target_col,
            target_row,
        );
        let expected_row = ratio_from_pointer(
            row_divider.split_rect,
            Axis::Vertical,
            target_col,
            target_row,
        );
        assert_ne!(expected_column, RATIO_EVEN);
        assert_ne!(expected_row, RATIO_EVEN);
        mouse_left(&mut state, MouseKindDto::Drag, target_col, target_row);
        let root = &state.state.active_tab().expect("tab").root;
        match root {
            SplitNode::Split {
                ratio,
                second,
                axis,
                ..
            } => {
                assert_eq!(*axis, Axis::Horizontal);
                assert_eq!(*ratio, expected_column);
                match &**second {
                    SplitNode::Split { ratio, axis, .. } => {
                        assert_eq!(*axis, Axis::Vertical);
                        assert_eq!(*ratio, expected_row);
                    }
                    other => panic!("expected nested row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        assert_eq!(state.layout.active_drag, Some(expected_active.clone()));

        // Changing only the row moves only the nested row ratio.
        let target_row = workspace.y + 12;
        let expected_row2 = ratio_from_pointer(
            row_divider.split_rect,
            Axis::Vertical,
            target_col,
            target_row,
        );
        mouse_left(&mut state, MouseKindDto::Drag, target_col, target_row);
        let root = &state.state.active_tab().expect("tab").root;
        match root {
            SplitNode::Split { ratio, second, .. } => {
                assert_eq!(*ratio, expected_column);
                match &**second {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, expected_row2),
                    other => panic!("expected nested row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }

        // Extreme pointers clamp both ratios and the layout keeps every pane above minimum size.
        let min_outer = min_outer_size(&state);
        mouse_left(&mut state, MouseKindDto::Drag, 0, 0);
        let root = &state.state.active_tab().expect("tab").root;
        match root {
            SplitNode::Split { ratio, second, .. } => {
                assert_eq!(*ratio, RATIO_MIN);
                match &**second {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, RATIO_MIN),
                    other => panic!("expected nested row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        sync_layout(&mut state);
        for pane in state.layout.panes.iter().filter(|pane| !pane.floating) {
            assert!(pane.outer.w >= min_outer.0);
            assert!(pane.outer.h >= min_outer.1);
        }
        mouse_left(&mut state, MouseKindDto::Drag, 79, 23);
        let root = &state.state.active_tab().expect("tab").root;
        match root {
            SplitNode::Split { ratio, second, .. } => {
                assert_eq!(*ratio, RATIO_MAX);
                match &**second {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, RATIO_MAX),
                    other => panic!("expected nested row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        mouse_left(&mut state, MouseKindDto::Up, 79, 23);
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);

        // Nested row dividers differ per column: the intersection picks the right child's path.
        let temp2 = tempfile::tempdir().expect("second temp dir");
        let (mut state, _rx) = attach_layout_state(temp2.path());
        let left_pane = single_pane_id(&state);
        let right_pane = split_test_pane(&mut state, left_pane, Axis::Horizontal);
        let _left_bottom = split_test_pane(&mut state, left_pane, Axis::Vertical);
        let _right_bottom = split_test_pane(&mut state, right_pane, Axis::Vertical);
        if let SplitNode::Split {
            ratio,
            first,
            second,
            ..
        } = &mut state.state.active_tab_mut().expect("tab").root
        {
            *ratio = RATIO_EVEN;
            if let SplitNode::Split { ratio, .. } = first.as_mut() {
                *ratio = 300;
            }
            if let SplitNode::Split { ratio, .. } = second.as_mut() {
                *ratio = 700;
            }
        }
        state.layout_dirty = true;
        sync_layout(&mut state);
        let column = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![]))
            .cloned()
            .expect("root column divider");
        let left_row = state
            .layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == Axis::Vertical && divider.path == SplitPath(vec![false])
            })
            .cloned()
            .expect("left nested row divider");
        let right_row = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![true]))
            .cloned()
            .expect("right nested row divider");
        assert_ne!(left_row.band.y, right_row.band.y);
        let left_column_target = DividerTarget {
            path: SplitPath(vec![]),
            axis: Axis::Horizontal,
        };
        assert_eq!(
            hit_test(&state.layout, column.band.x, left_row.band.y),
            Hit::DividerJunction {
                dividers: vec![
                    left_column_target.clone(),
                    DividerTarget {
                        path: SplitPath(vec![false]),
                        axis: Axis::Vertical,
                    },
                ],
            }
        );
        assert_eq!(
            hit_test(&state.layout, column.band.x + 1, right_row.band.y),
            Hit::DividerJunction {
                dividers: vec![
                    left_column_target,
                    DividerTarget {
                        path: SplitPath(vec![true]),
                        axis: Axis::Vertical,
                    },
                ],
            }
        );
        let press_col = column.band.x;
        let press_row = left_row.band.y;
        mouse_left(&mut state, MouseKindDto::Down, press_col, press_row);
        let workspace = state.layout.workspace;
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            workspace.x + 10,
            workspace.y + 8,
        );
        let root = &state.state.active_tab().expect("tab").root;
        let left_ratio = match root {
            SplitNode::Split { first, .. } => match &**first {
                SplitNode::Split { ratio, .. } => *ratio,
                other => panic!("expected left row split, got {other:?}"),
            },
            other => panic!("expected root split, got {other:?}"),
        };
        let right_ratio = match root {
            SplitNode::Split { second, .. } => match &**second {
                SplitNode::Split { ratio, .. } => *ratio,
                other => panic!("expected right row split, got {other:?}"),
            },
            other => panic!("expected root split, got {other:?}"),
        };
        assert_ne!(left_ratio, 300, "left nested row divider moved");
        assert_eq!(right_ratio, 700, "right nested row divider stays untouched");
        mouse_left(
            &mut state,
            MouseKindDto::Up,
            workspace.x + 10,
            workspace.y + 8,
        );
        assert_eq!(state.layout.active_drag, None);

        // The right T junction groups only the root divider and the right nested divider;
        // dragging it leaves the left nested ratio untouched.
        let left_before = match &state.state.active_tab().expect("tab").root {
            SplitNode::Split { first, .. } => match &**first {
                SplitNode::Split { ratio, .. } => *ratio,
                other => panic!("expected left row split, got {other:?}"),
            },
            other => panic!("expected root split, got {other:?}"),
        };
        let right_before = match &state.state.active_tab().expect("tab").root {
            SplitNode::Split { second, .. } => match &**second {
                SplitNode::Split { ratio, .. } => *ratio,
                other => panic!("expected right row split, got {other:?}"),
            },
            other => panic!("expected root split, got {other:?}"),
        };
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            right_row.band.x,
            right_row.band.y,
        );
        mouse_left(
            &mut state,
            MouseKindDto::Drag,
            workspace.x + 40,
            workspace.y + 10,
        );
        let root = &state.state.active_tab().expect("tab").root;
        match root {
            SplitNode::Split {
                ratio: root_ratio,
                first,
                second,
                ..
            } => {
                assert_ne!(*root_ratio, RATIO_EVEN, "root ratio moved at the right T");
                match &**first {
                    SplitNode::Split { ratio, .. } => {
                        assert_eq!(*ratio, left_before, "left nested ratio stays untouched")
                    }
                    other => panic!("expected left row split, got {other:?}"),
                }
                match &**second {
                    SplitNode::Split { ratio, .. } => {
                        assert_ne!(*ratio, right_before, "right nested ratio moved")
                    }
                    other => panic!("expected right row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        mouse_left(
            &mut state,
            MouseKindDto::Up,
            workspace.x + 40,
            workspace.y + 10,
        );
        assert_eq!(state.layout.active_drag, None);
    }

    #[test]
    fn divider_junction_t_covers_all_four_band_cells() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let left = single_pane_id(&state);
        let right = split_test_pane(&mut state, left, Axis::Horizontal);
        let _bottom = split_test_pane(&mut state, right, Axis::Vertical);
        sync_layout(&mut state);
        let column = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![]))
            .cloned()
            .expect("root horizontal divider");
        let row = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![true]))
            .cloned()
            .expect("right vertical divider");
        let expected = Hit::DividerJunction {
            dividers: vec![
                DividerTarget {
                    path: column.path.clone(),
                    axis: column.axis,
                },
                DividerTarget {
                    path: row.path.clone(),
                    axis: row.axis,
                },
            ],
        };
        for col in column.band.x..column.band.right() {
            for row_index in row.band.y..row.band.bottom() {
                assert_eq!(
                    hit_test(&state.layout, col, row_index),
                    expected,
                    "junction cell ({col},{row_index})"
                );
            }
        }
        // Cells on the root divider away from the nested vertical band stay a single divider.
        assert_eq!(
            hit_test(&state.layout, column.band.x, column.band.y),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
            }
        );
        // A standalone lower-row-only vertical band cell falls through to the pane border.
        let strip_col = row.band.x.saturating_add(5);
        assert!(matches!(
            hit_test(&state.layout, strip_col, row.band.y.saturating_add(1)),
            Hit::PaneBorder {
                floating: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn aligned_four_pane_junction_drags_all_three_ratios_and_four_panes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let left = single_pane_id(&state);
        let right = split_test_pane(&mut state, left, Axis::Horizontal);
        let _left_bottom = split_test_pane(&mut state, left, Axis::Vertical);
        let _right_bottom = split_test_pane(&mut state, right, Axis::Vertical);
        sync_layout(&mut state);
        let column = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![]))
            .cloned()
            .expect("root horizontal divider");
        let left_row = state
            .layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == Axis::Vertical && divider.path == SplitPath(vec![false])
            })
            .cloned()
            .expect("left vertical divider");
        let right_row = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![true]))
            .cloned()
            .expect("right vertical divider");
        let targets = vec![
            DividerTarget {
                path: column.path.clone(),
                axis: column.axis,
            },
            DividerTarget {
                path: left_row.path.clone(),
                axis: left_row.axis,
            },
            DividerTarget {
                path: right_row.path.clone(),
                axis: right_row.axis,
            },
        ];
        let expected_hit = Hit::DividerJunction {
            dividers: targets.clone(),
        };
        for col in column.band.x..column.band.right() {
            for row_index in left_row.band.y..left_row.band.bottom() {
                assert_eq!(
                    hit_test(&state.layout, col, row_index),
                    expected_hit,
                    "2x2 center cell ({col},{row_index})"
                );
            }
        }
        let panes_before: Vec<Rect> = state.layout.panes.iter().map(|pane| pane.outer).collect();
        let press_col = column.band.x;
        let press_row = left_row.band.y;
        mouse_left(&mut state, MouseKindDto::Down, press_col, press_row);
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::DividerJunction {
                dividers: targets.clone(),
            })
        );
        let workspace = state.layout.workspace;
        let target_col = workspace.x + 14;
        let target_row = workspace.y + 5;
        let expected_root =
            ratio_from_pointer(column.split_rect, Axis::Horizontal, target_col, target_row);
        let expected_left =
            ratio_from_pointer(left_row.split_rect, Axis::Vertical, target_col, target_row);
        let expected_right =
            ratio_from_pointer(right_row.split_rect, Axis::Vertical, target_col, target_row);
        mouse_left(&mut state, MouseKindDto::Drag, target_col, target_row);
        match &state.state.active_tab().expect("tab").root {
            SplitNode::Split {
                ratio: root_ratio,
                first,
                second,
                ..
            } => {
                assert_eq!(*root_ratio, expected_root);
                match &**first {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, expected_left),
                    other => panic!("expected left row split, got {other:?}"),
                }
                match &**second {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, expected_right),
                    other => panic!("expected right row split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::DividerJunction { dividers: targets })
        );
        sync_layout(&mut state);
        let panes_after: Vec<Rect> = state.layout.panes.iter().map(|pane| pane.outer).collect();
        assert_eq!(panes_before.len(), 4);
        assert_eq!(panes_after.len(), 4);
        for (index, (before, after)) in panes_before.iter().zip(&panes_after).enumerate() {
            assert_ne!(before, after, "pane {index} resized by the junction drag");
        }
        mouse_left(&mut state, MouseKindDto::Up, target_col, target_row);
        assert_eq!(state.layout.active_drag, None);
    }

    #[tokio::test]
    async fn transposed_aligned_four_pane_junction_drags_all_three_ratios() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let top = single_pane_id(&state);
        let bottom = split_test_pane(&mut state, top, Axis::Vertical);
        let _top_right = split_test_pane(&mut state, top, Axis::Horizontal);
        let _bottom_right = split_test_pane(&mut state, bottom, Axis::Horizontal);
        sync_layout(&mut state);
        let row = state
            .layout
            .dividers
            .iter()
            .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![]))
            .cloned()
            .expect("root vertical divider");
        let top_column = state
            .layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![false])
            })
            .cloned()
            .expect("top horizontal divider");
        let bottom_column = state
            .layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![true])
            })
            .cloned()
            .expect("bottom horizontal divider");
        let targets = vec![
            DividerTarget {
                path: row.path.clone(),
                axis: row.axis,
            },
            DividerTarget {
                path: top_column.path.clone(),
                axis: top_column.axis,
            },
            DividerTarget {
                path: bottom_column.path.clone(),
                axis: bottom_column.axis,
            },
        ];
        let expected_hit = Hit::DividerJunction {
            dividers: targets.clone(),
        };
        for col in top_column.band.x..top_column.band.right() {
            for row_index in row.band.y..row.band.bottom() {
                assert_eq!(
                    hit_test(&state.layout, col, row_index),
                    expected_hit,
                    "2x2 center cell ({col},{row_index})"
                );
            }
        }
        let press_col = top_column.band.x;
        let press_row = row.band.y;
        mouse_left(&mut state, MouseKindDto::Down, press_col, press_row);
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::DividerJunction {
                dividers: targets.clone(),
            })
        );
        let workspace = state.layout.workspace;
        let target_col = workspace.x + 14;
        let target_row = workspace.y + 4;
        let expected_root =
            ratio_from_pointer(row.split_rect, Axis::Vertical, target_col, target_row);
        let expected_top = ratio_from_pointer(
            top_column.split_rect,
            Axis::Horizontal,
            target_col,
            target_row,
        );
        let expected_bottom = ratio_from_pointer(
            bottom_column.split_rect,
            Axis::Horizontal,
            target_col,
            target_row,
        );
        mouse_left(&mut state, MouseKindDto::Drag, target_col, target_row);
        match &state.state.active_tab().expect("tab").root {
            SplitNode::Split {
                ratio: root_ratio,
                first,
                second,
                ..
            } => {
                assert_eq!(*root_ratio, expected_root);
                match &**first {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, expected_top),
                    other => panic!("expected top column split, got {other:?}"),
                }
                match &**second {
                    SplitNode::Split { ratio, .. } => assert_eq!(*ratio, expected_bottom),
                    other => panic!("expected bottom column split, got {other:?}"),
                }
            }
            other => panic!("expected root split, got {other:?}"),
        }
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::DividerJunction { dividers: targets })
        );
        mouse_left(&mut state, MouseKindDto::Up, target_col, target_row);
        assert_eq!(state.layout.active_drag, None);
    }

    #[tokio::test]
    async fn active_drag_views_update_on_start_end_and_clear_on_commands() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let mut rx = attach_test_client(&mut state, 32);
        state.layout_dirty = true;
        sync_layout(&mut state);
        let floating = add_test_floating(&mut state, 4, 3, 24, 8, 1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        while rx.try_recv().is_ok() {}

        // Starting and ending a title press with no geometry change still sends view updates.
        let before = floating_state_entry(&state, floating);
        clear_pending_updates(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: floating })
        );
        assert!(state.view_dirty);
        let _ = flush(&mut state);
        match rx.try_recv() {
            Ok(ServerMsg::View(view)) => assert_eq!(
                view.layout.active_drag,
                Some(ActiveDrag::PaneTitle { pane: floating })
            ),
            other => panic!("expected view update with active drag, got {other:?}"),
        }
        assert!(!state.view_dirty);
        assert_eq!(floating_state_entry(&state, floating), before);
        update_active_drag(&mut state);
        assert!(
            !state.view_dirty,
            "republishing the same drag projection is a no-op"
        );
        mouse_left(&mut state, MouseKindDto::Up, title_col, title_row);
        assert_eq!(state.layout.active_drag, None);
        assert!(state.view_dirty);
        assert_eq!(floating_state_entry(&state, floating), before);
        let _ = flush(&mut state);
        match rx.try_recv() {
            Ok(ServerMsg::View(view)) => assert_eq!(view.layout.active_drag, None),
            other => panic!("expected view update clearing active drag, got {other:?}"),
        }
        assert!(!state.view_dirty);

        // A floating border press publishes the resize edges before any motion.
        reset_drags(&mut state);
        clear_pending_updates(&mut state);
        let outer = pane_outer(&state, floating);
        let right_edge = edge_mask(&[Edge::Right]);
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            outer.right() - 1,
            outer.y + 3,
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::FloatingResize {
                pane: floating,
                edges: right_edge,
            })
        );
        assert_eq!(
            build_session_view(&state).layout.active_drag,
            state.layout.active_drag
        );
        let _ = flush(&mut state);
        match rx.try_recv() {
            Ok(ServerMsg::View(view)) => assert_eq!(
                view.layout.active_drag,
                Some(ActiveDrag::FloatingResize {
                    pane: floating,
                    edges: right_edge,
                })
            ),
            other => panic!("expected floating resize view update, got {other:?}"),
        }

        // A zoom command resets the active drag and publishes its removal.
        handle_command(&mut state, Command::ZoomPane { pane: floating });
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert_eq!(state.zoomed_pane, Some(floating));
        clear_pending_updates(&mut state);
        handle_command(&mut state, Command::ZoomPane { pane: floating });
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, None);

        // Starting a drag while zoomed and unzooming via the command clears the drag too.
        let (zoom_title_col, zoom_title_row) = title_cell(&state, floating);
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            zoom_title_col,
            zoom_title_row,
        );
        assert!(matches!(state.drag, DragState::FloatMove { .. }));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: floating })
        );

        // Clear the previous zoom title click so the command path is deterministic.
        reset_drags(&mut state);
        handle_command(&mut state, Command::ZoomPane { pane: floating });
        assert_eq!(state.zoomed_pane, Some(floating));
        sync_layout(&mut state);
        let (zoom_title_col, zoom_title_row) = title_cell(&state, floating);
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            zoom_title_col,
            zoom_title_row,
        );
        assert!(matches!(state.drag, DragState::FloatMove { .. }));
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane: floating })
        );
        handle_command(&mut state, Command::ZoomPane { pane: floating });
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
        assert_eq!(state.zoomed_pane, None);

        // Switching tabs via command clears an active drag and its projection.
        sync_layout(&mut state);
        let tab1 = state.state.active_tab().expect("tab1").id;
        let tab2 = add_test_tab(&mut state, None);
        set_active_tab(&mut state, tab1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        reset_drags(&mut state);
        let outer = pane_outer(&state, floating);
        mouse_left(
            &mut state,
            MouseKindDto::Down,
            outer.right() - 1,
            outer.y + 3,
        );
        assert!(matches!(state.drag, DragState::FloatResize { .. }));
        assert!(state.layout.active_drag.is_some());
        handle_command(&mut state, Command::SelectTab { tab: tab2 });
        assert_eq!(state.drag, DragState::None);
        assert_eq!(state.layout.active_drag, None);
    }

    #[tokio::test]
    async fn context_menu_floating_commands_minimize_restore_and_close_without_prompt() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, mut rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let floating = add_test_floating(&mut state, 5, 4, 24, 8, 1);
        set_active_pane(&mut state, floating);
        sync_layout(&mut state);
        while rx.try_recv().is_ok() {}

        handle_command(
            &mut state,
            Command::SetFloatingMinimized {
                pane: floating,
                minimized: true,
            },
        );
        sync_layout(&mut state);
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == floating)
        );
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
        assert_eq!(active_pane(&state), Some(tiled));
        assert!(
            rx.try_recv().is_err(),
            "minimize command shows no confirmation or toast"
        );

        handle_command(
            &mut state,
            Command::SetFloatingMinimized {
                pane: floating,
                minimized: false,
            },
        );
        sync_layout(&mut state);
        assert!(state.layout.minimized_panes.is_empty());
        assert!(
            state
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == floating && pane.floating)
        );
        assert_eq!(active_pane(&state), Some(floating));
        assert!(!floating_state_entry(&state, floating).minimized);

        clear_pending_updates(&mut state);
        handle_command(&mut state, Command::ClosePane { pane: floating });
        sync_layout(&mut state);
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.floating.is_empty());
        assert!(!tab.panes.contains_key(&floating));
        assert!(
            state
                .layout
                .panes
                .iter()
                .all(|pane| pane.pane == tiled && !pane.floating)
        );
        assert!(
            rx.try_recv().is_err(),
            "close-pane command shows no confirmation or toast"
        );

        let second = add_test_workspace(&mut state, "second");
        handle_command(&mut state, Command::RemoveWorkspace { workspace: second });
        assert!(state.state.workspaces.iter().all(|ws| ws.id != second));
        assert!(
            rx.try_recv().is_err(),
            "remove-workspace command shows no confirmation or toast"
        );
    }

    #[test]
    fn junction_title_glyphs_take_priority_over_junction_drag() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let pane = single_pane_id(&state);
        set_active_pane(&mut state, pane);
        sync_layout(&mut state);
        let outer = pane_outer(&state, pane);
        let divider_targets = vec![
            DividerTarget {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
            },
            DividerTarget {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            },
        ];
        let hit = Hit::DividerJunction {
            dividers: divider_targets.clone(),
        };
        let (title_col, title_row) = title_cell(&state, pane);
        let down = MouseInput {
            kind: MouseKindDto::Down,
            button: Some(MouseButtonDto::Left),
            col: title_col,
            row: title_row,
            mods: Default::default(),
        };
        handle_app_mouse(&mut state, &hit, &down);
        assert_eq!(
            state.drag,
            DragState::PaneTitleDrag {
                pane,
                start_col: title_col,
                start_row: title_row,
                grab_dx: 2,
                grab_dy: 0,
                moved: false,
            }
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::PaneTitle { pane })
        );
        assert_eq!(state.layout.active_drag, active_drag_view(&state.drag));

        // A non-title cell on the same border starts the all-target junction drag.
        reset_drags(&mut state);
        let blank_col = outer.x + 10;
        let down = MouseInput {
            col: blank_col,
            ..down
        };
        handle_app_mouse(&mut state, &hit, &down);
        assert_eq!(
            state.drag,
            DragState::DividerJunction {
                dividers: divider_targets.clone(),
            }
        );
        assert_eq!(
            state.layout.active_drag,
            Some(ActiveDrag::DividerJunction {
                dividers: divider_targets,
            })
        );
    }

    #[tokio::test]
    async fn floating_ctrl_dock_prefers_workspace_edges_reachable_and_wraps_pointer() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, tiled, floating) = attached_floating_state(temp.path(), 6, 4, 30, 10);
        let workspace = state.layout.workspace;
        let reset_pane = |state: &mut ServerState| {
            set_floating_geometry(state, floating, 6, 4, 30, 10);
            reset_drags(state);
            state.title_click = None;
        };

        // Last workspace column over the tiled pane selects Right, not a pane split.
        let (title_col, title_row) = title_cell(&state, floating);
        let frame = pane_frame(&state, floating);
        let grab_dx = i32::from(title_col) - frame.x;
        let grab_dy = i32::from(title_row) - frame.y;
        assert_eq!((grab_dx, grab_dy), (2, 0));
        let right_col = workspace.right() - 1;
        let row = workspace.y + 8;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, right_col, row);
        assert_eq!(
            state.dock_candidate.as_ref().map(|c| c.placement),
            Some(DockPlacement::WorkspaceEdge(Edge::Right))
        );
        let entry = floating_state_entry(&state, floating);
        let expected_x = i32::from(right_col) - grab_dx - i32::from(workspace.x);
        let expected_y = i32::from(row) - grab_dy - i32::from(workspace.y);
        assert_eq!((entry.x, entry.y), (expected_x, expected_y));
        mouse_left(&mut state, MouseKindDto::Up, right_col, row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y, entry.minimized),
            (expected_x, expected_y, false),
            "a partially offscreen release keeps the pane floating"
        );
        sync_layout(&mut state);
        assert_eq!(
            pane_frame(&state, floating),
            SignedRect::new(
                i32::from(workspace.x) + expected_x,
                i32::from(workspace.y) + expected_y,
                30,
                10
            )
        );
        assert!(pane_layout(&state, floating).frame.is_some());
        assert_eq!(state.layout.dock_preview, None);

        // Last workspace row selects Bottom.
        reset_pane(&mut state);
        sync_layout(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        let bottom_row = workspace.bottom() - 1;
        let col = workspace.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, col, bottom_row);
        assert_eq!(
            state.dock_candidate.as_ref().map(|c| c.placement),
            Some(DockPlacement::WorkspaceEdge(Edge::Bottom))
        );
        let entry = floating_state_entry(&state, floating);
        let expected_x = i32::from(col) - grab_dx - i32::from(workspace.x);
        let expected_y = i32::from(bottom_row) - grab_dy - i32::from(workspace.y);
        assert_eq!((entry.x, entry.y), (expected_x, expected_y));
        mouse_left(&mut state, MouseKindDto::Up, col, bottom_row);
        assert_eq!(state.drag, DragState::None);
        assert!(!floating_state_entry(&state, floating).minimized);

        // A pointer outside the screen right still selects the right workspace edge.
        reset_pane(&mut state);
        sync_layout(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        let outside_right = workspace.right() + 5;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, outside_right, row);
        assert_eq!(
            state.dock_candidate.as_ref().map(|c| c.placement),
            Some(DockPlacement::WorkspaceEdge(Edge::Right))
        );
        // Return to the visible right band before releasing without Ctrl so the pane stays
        // partially visible instead of auto-minimizing.
        mouse_left(&mut state, MouseKindDto::Drag, right_col, row);
        assert!(state.dock_candidate.is_none());
        mouse_left(&mut state, MouseKindDto::Up, right_col, row);
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            entry.x,
            i32::from(right_col) - grab_dx - i32::from(workspace.x)
        );
        assert!(!entry.minimized);

        // Wrapped negative wire coordinates select Left and move geometry negative.
        reset_pane(&mut state);
        sync_layout(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        let wrapped_left = wire_coord(-1);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, wrapped_left, row);
        assert_eq!(
            state.dock_candidate.as_ref().map(|c| c.placement),
            Some(DockPlacement::WorkspaceEdge(Edge::Left))
        );
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y),
            (
                -1 - grab_dx - i32::from(workspace.x),
                i32::from(row) - grab_dy - i32::from(workspace.y)
            )
        );
        assert!(entry.x < 0);
        mouse_left(&mut state, MouseKindDto::Up, wrapped_left, row);
        assert_eq!(state.drag, DragState::None);
        assert!(!floating_state_entry(&state, floating).minimized);

        // Wrapped negative rows select Top and move geometry negative.
        reset_pane(&mut state);
        sync_layout(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        let wrapped_top = wire_coord(-1);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, col, wrapped_top);
        assert_eq!(
            state.dock_candidate.as_ref().map(|c| c.placement),
            Some(DockPlacement::WorkspaceEdge(Edge::Top))
        );
        let entry = floating_state_entry(&state, floating);
        assert_eq!(entry.y, -1 - grab_dy - i32::from(workspace.y));
        assert!(entry.y < 0);
        mouse_left(&mut state, MouseKindDto::Up, col, wrapped_top);
        assert_eq!(state.drag, DragState::None);
        assert!(!floating_state_entry(&state, floating).minimized);

        // An interior pointer over the tiled pane still targets a pane split.
        reset_pane(&mut state);
        sync_layout(&mut state);
        let (title_col, title_row) = title_cell(&state, floating);
        let col = workspace.x + 10;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, col, row);
        assert!(
            matches!(
                state.dock_candidate.as_ref().map(|c| c.placement),
                Some(DockPlacement::PaneEdge { pane, .. }) if pane == tiled
            ),
            "interior pointer over the tiled pane still targets a pane split"
        );
        mouse_left(&mut state, MouseKindDto::Up, col, row);
        assert_eq!(state.drag, DragState::None);
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
    }

    #[tokio::test]
    async fn floating_plain_drag_unclamps_signed_geometry_and_partial_release_stays_floating() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, _tiled, floating) = attached_floating_state(temp.path(), 6, 4, 30, 10);
        let workspace = state.layout.workspace;
        let (title_col, title_row) = title_cell(&state, floating);
        let frame = pane_frame(&state, floating);
        let grab_dx = i32::from(title_col) - frame.x;
        let grab_dy = i32::from(title_row) - frame.y;

        // Drag left into the workspace's outer band: the stored position is unclamped signed.
        let left_band = workspace.x;
        let row = workspace.y + 8;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, left_band, row);
        let entry = floating_state_entry(&state, floating);
        let expected_x = i32::from(left_band) - grab_dx - i32::from(workspace.x);
        let expected_y = i32::from(row) - grab_dy - i32::from(workspace.y);
        assert_eq!((entry.x, entry.y), (expected_x, expected_y));
        assert_eq!(expected_x, -2);
        assert!(state.persist.is_dirty());
        sync_layout(&mut state);
        let frame = pane_frame(&state, floating);
        assert_eq!(
            frame,
            SignedRect::new(
                i32::from(workspace.x) + expected_x,
                i32::from(workspace.y) + expected_y,
                30,
                10
            )
        );
        let layout = pane_layout(&state, floating);
        assert_eq!(layout.frame, Some(frame));
        assert_eq!(
            layout.outer,
            Rect::new(workspace.x, workspace.y + 8, 28, 10),
            "the clipped visible rectangle stays inside the workspace"
        );

        // Releasing while the frame still intersects the workspace keeps it floating.
        mouse_left(&mut state, MouseKindDto::Up, left_band, row);
        assert_eq!(state.drag, DragState::None);
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y, entry.w, entry.h, entry.minimized),
            (-2, 8, 30, 10, false)
        );
        assert_eq!(active_pane(&state), Some(floating));
        assert!(state.persist.is_dirty());
        sync_layout(&mut state);
        assert!(state.layout.minimized_panes.is_empty());
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(pane_frame(&state, floating), frame);

        // The title hit area follows the full signed frame even when partially offscreen.
        mouse_left(&mut state, MouseKindDto::Down, workspace.x, workspace.y + 8);
        assert_eq!(
            state.drag,
            DragState::FloatMove {
                pane: floating,
                grab_dx: 2,
                grab_dy: 0,
                moved: false,
                start_col: workspace.x,
                start_row: workspace.y + 8,
            }
        );
        mouse_left(&mut state, MouseKindDto::Up, workspace.x, workspace.y + 8);
        assert_eq!(state.drag, DragState::None);
        let entry = floating_state_entry(&state, floating);
        assert_eq!((entry.x, entry.y, entry.minimized), (-2, 8, false));

        // Persisted state records the signed moved geometry.
        assert!(save_state_now(&mut state));
        let (saved, _warnings) =
            state_persist::load_or_default(&state.paths.state_file(), PathBuf::from("."));
        let saved_entry = saved
            .active_tab()
            .and_then(|tab| tab.floating.iter().find(|entry| entry.pane == floating))
            .cloned()
            .expect("saved floating entry");
        assert_eq!(
            (saved_entry.x, saved_entry.y, saved_entry.w, saved_entry.h),
            (-2, 8, 30, 10)
        );

        // Wrapped wire coordinates normalize to signed negatives and are not clamped either.
        set_floating_geometry(&mut state, floating, 6, 4, 30, 10);
        reset_drags(&mut state);
        state.title_click = None;
        let (title_col, title_row) = title_cell(&state, floating);
        let wrapped = wire_coord(-1);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, wrapped, row);
        let entry = floating_state_entry(&state, floating);
        let expected_x = -1 - grab_dx - i32::from(workspace.x);
        let expected_y = i32::from(row) - grab_dy - i32::from(workspace.y);
        assert_eq!((entry.x, entry.y), (expected_x, expected_y));
        mouse_left(&mut state, MouseKindDto::Up, wrapped, row);
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y, entry.minimized),
            (expected_x, expected_y, false)
        );
        sync_layout(&mut state);
        let layout = pane_layout(&state, floating);
        assert_eq!(
            layout.frame,
            Some(SignedRect::new(
                i32::from(workspace.x) + expected_x,
                i32::from(workspace.y) + expected_y,
                30,
                10
            ))
        );
        assert_eq!(layout.outer, Rect::new(workspace.x, workspace.y + 8, 3, 10));
    }

    #[tokio::test]
    async fn floating_offscreen_release_auto_minimizes_with_focus_fallback_and_keeps_geometry() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let low = add_test_floating(&mut state, 4, 4, 24, 8, 1);
        let high = add_test_floating(&mut state, 30, 8, 20, 8, 2);
        set_active_pane(&mut state, high);
        state.layout_dirty = true;
        sync_layout(&mut state);
        let workspace = state.layout.workspace;

        // Drag the focused top floating pane fully outside on the left.
        let (title_col, title_row) = title_cell(&state, high);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, 0, title_row);
        let moved = floating_state_entry(&state, high);
        assert_eq!((moved.x, moved.y), (-26, 8));
        assert!(!moved.minimized);
        // While it is the actively dragged pane, layout sync must not auto-minimize it.
        sync_layout(&mut state);
        assert!(!floating_state_entry(&state, high).minimized);
        let layout = pane_layout(&state, high);
        assert!(layout.frame.is_some());
        assert!(layout.outer.is_empty());

        mouse_left(&mut state, MouseKindDto::Up, 0, title_row);
        assert_eq!(state.drag, DragState::None);
        let minimized = floating_state_entry(&state, high);
        assert_eq!(
            (minimized.x, minimized.y, minimized.w, minimized.h),
            (-26, 8, 20, 8)
        );
        assert!(minimized.minimized, "fully outside release auto-minimizes");
        assert_eq!(
            active_pane(&state),
            Some(low),
            "focus falls back to the topmost visible floating pane"
        );
        assert!(state.persist.is_dirty());
        sync_layout(&mut state);
        assert!(state.layout.panes.iter().all(|pane| pane.pane != high));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == high)
        );

        // Dragging the remaining floating pane so its frame only touches the workspace edge
        // (zero intersection) also minimizes it; focus then falls back to the tiled leaf.
        let (title_col, title_row) = title_cell(&state, low);
        let touch_col = u16::try_from(i32::from(workspace.x) + 2 - 24).expect("touch col");
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, touch_col, title_row);
        let moving = floating_state_entry(&state, low);
        assert_eq!((moving.x, moving.y), (-24, 4));
        assert!(!moving.minimized);
        mouse_left(&mut state, MouseKindDto::Up, touch_col, title_row);
        assert_eq!(state.drag, DragState::None);
        let minimized_low = floating_state_entry(&state, low);
        assert_eq!(
            (
                minimized_low.x,
                minimized_low.y,
                minimized_low.w,
                minimized_low.h
            ),
            (-24, 4, 24, 8)
        );
        assert!(minimized_low.minimized);
        assert_eq!(active_pane(&state), Some(tiled));
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.floating.iter().all(|entry| entry.minimized));
        sync_layout(&mut state);
        assert!(state.layout.panes.iter().all(|pane| !pane.floating));
        assert_eq!(state.layout.panes.len(), 1);
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == low)
        );
    }

    #[tokio::test]
    async fn floating_ctrl_release_without_candidate_minimizes_but_candidate_docks() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, tiled, floating) = attached_floating_state(temp.path(), 6, 4, 30, 10);
        let workspace = state.layout.workspace;
        let (title_col, title_row) = title_cell(&state, floating);
        let frame = pane_frame(&state, floating);
        let grab_dx = i32::from(title_col) - frame.x;
        let grab_dy = i32::from(title_row) - frame.y;
        let outside_pointer = i32::from(workspace.x) + grab_dx - 30;
        assert_eq!(outside_pointer, -4);
        let outside_col = wire_coord(outside_pointer);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, outside_col, title_row);
        assert!(state.dock_candidate.is_none());
        let moved = floating_state_entry(&state, floating);
        assert_eq!(
            (moved.x, moved.y),
            (
                outside_pointer - grab_dx - i32::from(workspace.x),
                i32::from(title_row) - grab_dy - i32::from(workspace.y)
            )
        );
        assert!(!moved.minimized);
        // Releasing with Ctrl held but no stored candidate auto-minimizes instead of docking.
        mouse_left_ctrl(&mut state, MouseKindDto::Up, outside_col, title_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let entry = floating_state_entry(&state, floating);
        assert_eq!(
            (entry.x, entry.y, entry.w, entry.h, entry.minimized),
            (-30, 4, 30, 10, true)
        );
        assert_eq!(active_pane(&state), Some(tiled));
        sync_layout(&mut state);
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == floating)
        );

        // A Ctrl drag released with an edge candidate docks instead of minimizing, even when
        // the dragged frame is entirely outside the workspace.
        let temp2 = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, tiled, floating) = attached_floating_state(temp2.path(), 6, 4, 30, 10);
        let workspace = state.layout.workspace;
        let (title_col, title_row) = title_cell(&state, floating);
        let outside_right = workspace.right() + 5;
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, outside_right, title_row);
        let candidate = state.dock_candidate.as_ref().expect("right candidate");
        assert_eq!(
            candidate.placement,
            DockPlacement::WorkspaceEdge(Edge::Right)
        );
        let preview_rect = candidate.preview.rect;
        let moved = floating_state_entry(&state, floating);
        assert!(moved.x > i32::from(workspace.w));
        assert!(!moved.minimized);
        mouse_left_ctrl(&mut state, MouseKindDto::Up, outside_right, title_row);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.floating.is_empty());
        assert_eq!(
            tab.root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: RATIO_EVEN,
                first: Box::new(SplitNode::leaf(tiled)),
                second: Box::new(SplitNode::leaf(floating)),
            }
        );
        sync_layout(&mut state);
        assert!(state.layout.minimized_panes.is_empty());
        assert_eq!(state.layout.dock_preview, None);
        assert_eq!(state.layout.panes.len(), 2);
        assert!(state.layout.panes.iter().all(|pane| !pane.floating));
        assert_eq!(pane_outer(&state, floating), preview_rect);
    }

    #[tokio::test]
    async fn floating_resize_snaps_partially_offscreen_pane_inside_without_docking() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, tiled, floating) =
            attached_floating_state(temp.path(), -10, 4, 30, 10);
        let workspace = state.layout.workspace;
        let layout = pane_layout(&state, floating);
        let frame = layout.signed_outer();
        assert_eq!(
            frame,
            SignedRect::new(
                i32::from(workspace.x) - 10,
                i32::from(workspace.y) + 4,
                30,
                10
            )
        );
        assert_eq!(layout.frame, Some(frame));
        assert_eq!(
            layout.outer,
            Rect::new(workspace.x, workspace.y + 4, 20, 10)
        );

        // Ctrl press/drag on the visible top border snaps the clamped start rect inside the
        // workspace and never previews docking.
        let press_col = workspace.x + 5;
        let press_row = workspace.y + 4;
        mouse_left_ctrl(&mut state, MouseKindDto::Down, press_col, press_row);
        let top_edges = edge_mask(&[Edge::Top]);
        assert_eq!(
            state.drag,
            DragState::FloatResize {
                pane: floating,
                edges: top_edges,
                start_rect: SignedRect::new(-10, 4, 30, 10),
                start_col: press_col,
                start_row: press_row,
            }
        );
        assert_eq!(
            floating_state_entry(&state, floating).x,
            -10,
            "press does not snap yet"
        );
        mouse_left_ctrl(&mut state, MouseKindDto::Drag, press_col + 3, press_row - 1);
        assert!(state.dock_candidate.is_none());
        let snapped = floating_state_entry(&state, floating);
        assert_eq!((snapped.x, snapped.y, snapped.w, snapped.h), (0, 3, 30, 11));
        sync_layout(&mut state);
        let layout = pane_layout(&state, floating);
        assert_eq!(
            layout.frame, None,
            "snapped pane is fully inside the workspace"
        );
        assert_eq!(
            layout.outer,
            Rect::new(workspace.x, workspace.y + 3, 30, 11)
        );
        assert_eq!(state.layout.dock_preview, None);
        mouse_left_ctrl(&mut state, MouseKindDto::Up, press_col + 3, press_row - 1);
        assert_eq!(state.drag, DragState::None);
        assert!(state.dock_candidate.is_none());
        let tab = state.state.active_tab().expect("tab");
        assert!(tab.is_floating(floating));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
        assert!(!floating_state_entry(&state, floating).minimized);
        assert!(state.persist.is_dirty());
    }

    #[tokio::test]
    async fn minimized_floating_restore_clamps_inside_raises_and_noops_for_visible_pane() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp.path());
        let tiled = single_pane_id(&state);
        let offscreen = add_test_floating(&mut state, -40, 8, 30, 10, 1);
        let other = add_test_floating(&mut state, 28, 10, 20, 8, 2);
        {
            let tab = state.state.active_tab_mut().expect("tab");
            let entry = tab
                .floating
                .iter_mut()
                .find(|entry| entry.pane == offscreen)
                .expect("offscreen entry");
            entry.minimized = true;
        }
        set_active_pane(&mut state, tiled);
        state.layout_dirty = true;
        sync_layout(&mut state);
        let workspace = state.layout.workspace;
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == offscreen)
        );
        clear_pending_updates(&mut state);

        // Restoring a pane that is not minimized is a silent no-op.
        handle_command(
            &mut state,
            Command::SetFloatingMinimized {
                pane: other,
                minimized: false,
            },
        );
        assert!(!state.persist.is_dirty());
        assert!(!state.layout_dirty);
        assert_eq!(active_pane(&state), Some(tiled));
        let other_entry = floating_state_entry(&state, other);
        assert_eq!(
            (other_entry.x, other_entry.y, other_entry.minimized),
            (28, 10, false)
        );

        // Command restore clamps the offscreen entry fully inside near the left edge, raises
        // and focuses it.
        handle_command(
            &mut state,
            Command::SetFloatingMinimized {
                pane: offscreen,
                minimized: false,
            },
        );
        let restored = floating_state_entry(&state, offscreen);
        assert!(!restored.minimized);
        assert_eq!(
            (restored.x, restored.y, restored.w, restored.h),
            (0, 8, 30, 10)
        );
        assert_eq!(restored.z, 2);
        assert_eq!(floating_state_entry(&state, other).z, 1);
        assert_eq!(active_pane(&state), Some(offscreen));
        assert!(state.persist.is_dirty());
        sync_layout(&mut state);
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .all(|item| item.pane != offscreen)
        );
        let layout = pane_layout(&state, offscreen);
        assert_eq!(layout.frame, None);
        assert_eq!(
            layout.outer,
            Rect::new(workspace.x, workspace.y + 8, 30, 10)
        );
        assert_eq!(active_pane(&state), Some(offscreen));

        // Chip click restore clamps a partially offscreen minimized entry inside the workspace.
        {
            let tab = state.state.active_tab_mut().expect("tab");
            let entry = tab
                .floating
                .iter_mut()
                .find(|entry| entry.pane == offscreen)
                .expect("offscreen entry");
            entry.x = 50;
            entry.y = -5;
            entry.minimized = true;
        }
        set_active_pane(&mut state, tiled);
        state.layout_dirty = true;
        sync_layout(&mut state);
        clear_pending_updates(&mut state);
        let chip = state
            .layout
            .minimized_panes
            .iter()
            .find(|item| item.pane == offscreen)
            .expect("minimized chip")
            .rect;
        click_left(&mut state, chip.x, chip.y);
        let restored = floating_state_entry(&state, offscreen);
        assert!(!restored.minimized);
        assert_eq!(
            (restored.x, restored.y, restored.w, restored.h),
            (26, 0, 30, 10)
        );
        assert_eq!(
            active_pane(&state),
            Some(offscreen),
            "chip click restores and focuses the pane"
        );
        assert!(state.persist.is_dirty());
        sync_layout(&mut state);
        let layout = pane_layout(&state, offscreen);
        assert_eq!(layout.frame, None);
        assert_eq!(
            layout.outer,
            Rect::new(workspace.x + 26, workspace.y, 30, 10)
        );
    }

    #[tokio::test]
    async fn sync_layout_auto_minimizes_on_screen_resize_and_skips_held_drag_panes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, _tiled, floating) = attached_floating_state(temp.path(), 30, 4, 20, 8);
        let original = floating_state_entry(&state, floating);
        assert!(!original.minimized);
        clear_pending_updates(&mut state);

        // Shrinking the attached screen moves the stored frame outside the new workspace.
        {
            let attached = state.attached.as_mut().expect("attached");
            attached.cols = 50;
            attached.rows = 12;
        }
        sync_layout(&mut state);
        let minimized = floating_state_entry(&state, floating);
        assert_eq!(
            (minimized.x, minimized.y, minimized.w, minimized.h),
            (30, 4, 20, 8),
            "auto-minimize preserves the stored signed geometry"
        );
        assert!(minimized.minimized);
        assert!(state.persist.is_dirty());
        assert!(state.view_dirty);
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == floating)
        );

        // Verify an actively dragged pane is not auto-minimized by layout sync until its
        // gesture ends.
        let temp2 = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, _tiled, floating) =
            attached_floating_state(temp2.path(), 6, 4, 30, 10);
        let workspace = state.layout.workspace;
        let (title_col, title_row) = title_cell(&state, floating);
        let frame = pane_frame(&state, floating);
        let grab_dx = i32::from(title_col) - frame.x;
        let grab_dy = i32::from(title_row) - frame.y;
        assert_eq!((grab_dx, grab_dy), (2, 0));
        let outside_pointer = i32::from(workspace.x) + grab_dx - 30;
        let outside_col = wire_coord(outside_pointer);
        mouse_left(&mut state, MouseKindDto::Down, title_col, title_row);
        mouse_left(&mut state, MouseKindDto::Drag, outside_col, title_row);
        assert!(matches!(
            state.drag,
            DragState::FloatMove { pane, .. } if pane == floating
        ));
        sync_layout(&mut state);
        assert!(
            !floating_state_entry(&state, floating).minimized,
            "the actively dragged FloatMove pane is not auto-minimized"
        );
        let dragging_layout = pane_layout(&state, floating);
        assert!(dragging_layout.frame.is_some());
        assert!(dragging_layout.outer.is_empty());
        mouse_left(&mut state, MouseKindDto::Up, outside_col, title_row);
        assert!(floating_state_entry(&state, floating).minimized);
        set_floating_minimized(&mut state, floating, false);
        sync_layout(&mut state);
        assert!(!floating_state_entry(&state, floating).minimized);
        let entry = floating_state_entry(&state, floating);
        assert_eq!((entry.x, entry.y), (0, 4));

        // Directly hold a FloatResize drag while the pane is outside: layout sync skips it.
        {
            let tab = state.state.active_tab_mut().expect("tab");
            let entry = tab
                .floating
                .iter_mut()
                .find(|entry| entry.pane == floating)
                .expect("floating entry");
            entry.x = -40;
            entry.y = 4;
            entry.w = 30;
            entry.h = 10;
        }
        state.drag = DragState::FloatResize {
            pane: floating,
            edges: edge_mask(&[Edge::Left]),
            start_rect: SignedRect::new(-40, 4, 30, 10),
            start_col: 0,
            start_row: 0,
        };
        state.layout_dirty = true;
        sync_layout(&mut state);
        assert!(!floating_state_entry(&state, floating).minimized);
        assert!(pane_layout(&state, floating).frame.is_some());
        reset_drags(&mut state);
        state.layout_dirty = true;
        sync_layout(&mut state);
        assert!(floating_state_entry(&state, floating).minimized);
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
    }

    #[tokio::test]
    async fn sync_layout_auto_minimizes_on_attach_and_tab_switch() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut state = test_state(temp.path());
        let floating = add_test_floating(&mut state, 60, 4, 20, 8, 1);
        sync_layout(&mut state);
        assert!(
            !floating_state_entry(&state, floating).minimized,
            "layout sync without an attached client does not auto-minimize"
        );
        clear_pending_updates(&mut state);
        let _rx = attach_test_client(&mut state, 16);
        state.layout_dirty = true;
        sync_layout(&mut state);
        assert!(floating_state_entry(&state, floating).minimized);
        assert!(state.persist.is_dirty());
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == floating)
        );

        // Switching to a tab whose stored floating pane is outside the workspace auto-minimizes
        // it on the layout refresh.
        let temp2 = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx) = attach_layout_state(temp2.path());
        let tab1 = state.state.active_tab().expect("tab1").id;
        let tab2 = add_test_tab(&mut state, None);
        assert_eq!(state.state.active_tab().expect("active tab").id, tab2);
        let offscreen = add_test_floating(&mut state, 120, 4, 20, 8, 1);
        set_active_tab(&mut state, tab1);
        let tab2_entry = |state: &ServerState| {
            state
                .state
                .active_workspace()
                .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == tab2))
                .and_then(|tab| tab.floating.iter().find(|entry| entry.pane == offscreen))
                .cloned()
                .expect("tab2 floating entry")
        };
        assert!(!tab2_entry(&state).minimized);
        clear_pending_updates(&mut state);
        assert!(select_tab(&mut state, tab2));
        let entry = tab2_entry(&state);
        assert_eq!((entry.x, entry.y, entry.w, entry.h), (120, 4, 20, 8));
        assert!(entry.minimized, "tab switch auto-minimizes offscreen panes");
        assert!(state.persist.is_dirty());
        assert!(state.layout.panes.iter().all(|pane| pane.pane != offscreen));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == offscreen)
        );
    }

    #[tokio::test]
    async fn zoomed_floating_pane_defers_auto_minimize_until_unzoomed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (mut state, _rx, _tiled, floating) = attached_floating_state(temp.path(), 6, 4, 30, 10);
        cmd_zoom_pane(&mut state, floating);
        sync_layout(&mut state);
        assert_eq!(state.zoomed_pane, Some(floating));

        set_floating_geometry(&mut state, floating, -40, 4, 30, 10);
        let entry = floating_state_entry(&state, floating);
        assert_eq!((entry.x, entry.y), (-40, 4));
        assert!(!entry.minimized, "zoomed layout defers auto-minimize");
        assert_eq!(state.zoomed_pane, Some(floating));
        assert_eq!(state.layout.panes.len(), 1);
        assert_eq!(state.layout.panes[0].pane, floating);
        assert_eq!(state.layout.panes[0].outer, state.layout.workspace);

        cmd_zoom_pane(&mut state, floating);
        assert_eq!(state.zoomed_pane, None);
        let entry = floating_state_entry(&state, floating);
        assert_eq!((entry.x, entry.y, entry.minimized), (-40, 4, true));
        sync_layout(&mut state);
        assert!(state.layout.zoomed_pane.is_none());
        assert!(state.layout.panes.iter().all(|pane| pane.pane != floating));
        assert!(
            state
                .layout
                .minimized_panes
                .iter()
                .any(|item| item.pane == floating)
        );
        assert!(state.persist.is_dirty());
    }

    #[tokio::test]
    async fn partially_clipped_floating_pane_uses_full_content_size_and_selection_clamp() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (state, _rx, _tiled, floating) = attached_floating_state(temp.path(), -10, 4, 30, 10);
        let workspace = state.layout.workspace;
        let layout = pane_layout(&state, floating);
        assert_eq!(
            layout.frame,
            Some(SignedRect::new(
                i32::from(workspace.x) - 10,
                i32::from(workspace.y) + 4,
                30,
                10
            ))
        );
        assert_eq!(
            layout.content,
            Rect::new(workspace.x, workspace.y + 5, 19, 8),
            "the legacy clipped content rectangle is 19x8"
        );
        assert_eq!(layout.content_size(), (28, 8));
        assert_eq!(layout_target_size(&state, floating), (28, 8));

        // Selection clamping maps the pointer onto the full signed content rectangle.
        assert_eq!(
            clamp_to_pane_content(&state, floating, workspace.x, workspace.y + 5),
            Some((9, 0))
        );
        assert_eq!(
            clamp_to_pane_content(&state, floating, 60, 18),
            Some((27, 7))
        );
        assert_eq!(
            clamp_to_pane_content(&state, floating, wire_coord(-1), wire_coord(-1)),
            Some((0, 0)),
            "wrapped negative wire coordinates clamp to the content origin"
        );
    }
}
