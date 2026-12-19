//! Multi-pane server core.
//!
//! All mutable server state lives in [`ServerState`] and is owned by [`run`]. Connections and
//! pane threads communicate with the core exclusively through [`ServerEvent`] messages on one
//! bounded queue, which removes the need for locks around state, PTYs and the terminal
//! emulators.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{mpsc, oneshot};

use crate::VERSION;
use crate::config::{Config, OnClose};
use crate::i18n;
use crate::input::{Route, encode_key, route_mouse};
use crate::layout::{
    Hit, LayoutSnapshot, Rect, compute_layout, find_neighbor, hit_test, ratio_from_pointer,
};
use crate::model::ops;
use crate::model::view::{find_tab_mut, pane_owner};
use crate::model::{
    Axis, Dir, Pane, PaneId, PersistedState, RATIO_EVEN, SplitNode, SplitPath, Tab, TabId,
    WorkspaceId,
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
    DEFAULT_COLS, DEFAULT_ROWS, MIN_COLS, MIN_ROWS, PaneEvent, PaneRuntime, SpawnSpec,
};

use super::session::ConnId;
use super::status::build_status_info;

/// Capacity of the pane outbox (server → attached client).
pub const OUTBOX_CAPACITY: usize = 1024;

/// Number of free outbox slots required before extracting new deltas; keeps `try_send` from
/// failing after damage has already been consumed.
pub const FLUSH_RESERVE_SLOTS: usize = 8;

const OUTBOX_RETRY_DELAY: Duration = Duration::from_millis(16);
const CLOSE_SEND_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_PANE_WAIT: Duration = Duration::from_millis(1500);
/// Lines scrolled per mouse wheel notch in the primary screen.
const WHEEL_SCROLL_LINES: i32 = 3;

/// Mouse gesture currently in progress.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DragState {
    #[default]
    None,
    Divider {
        path: SplitPath,
        axis: Axis,
    },
    TabReorder {
        tab: TabId,
        moved: bool,
        start_col: u16,
    },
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
    SyncFlush {
        pane: PaneId,
        generation: u64,
        deadline: Instant,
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

/// All state owned by the core actor.
pub struct ServerState {
    pub paths: Paths,
    pub config: Config,
    pub config_warning: Option<String>,
    pub state: PersistedState,
    pub session_id: u64,
    pub runtime: BTreeMap<PaneId, PaneRuntime>,
    pub attached: Option<AttachedClient>,
    /// Layout computed for `state`, `config` and the attached client size.
    pub layout: LayoutSnapshot,
    /// Set whenever the model, config or client size changed since the last layout pass.
    pub layout_dirty: bool,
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
    /// Shared pane-event channel endpoint; new pane reader/writer threads send here.
    pub pane_tx: UnboundedSender<PaneEvent>,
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
        pane_tx: UnboundedSender<PaneEvent>,
    ) -> ServerState {
        ServerState {
            paths,
            config,
            config_warning,
            state,
            session_id: 0,
            runtime,
            attached: None,
            layout: LayoutSnapshot::default(),
            layout_dirty: true,
            dirty_panes: BTreeSet::new(),
            force_full: BTreeSet::new(),
            view_dirty: false,
            started: Instant::now(),
            shutdown: false,
            generation_counter,
            core_tx,
            sync_scheduled: BTreeMap::new(),
            drag: DragState::None,
            pane_tx,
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

fn pane_visible(state: &ServerState, pane: PaneId) -> bool {
    state.layout.panes.iter().any(|p| p.pane == pane)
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

    let layout = compute_layout(&state.state, &state.config, cols, rows);
    let changed = layout != state.layout;
    state.layout = layout;
    state.layout_dirty = false;
    if changed {
        state.view_dirty = true;
    }

    let targets: Vec<(PaneId, u16, u16)> = state
        .layout
        .panes
        .iter()
        .filter(|pane| state.runtime.contains_key(&pane.pane))
        .map(|pane| {
            (
                pane.pane,
                pane.content.w.max(MIN_COLS),
                pane.content.h.max(MIN_ROWS),
            )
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
    if tx.capacity() < FLUSH_RESERVE_SLOTS {
        return true;
    }

    if state.view_dirty {
        let view = build_session_view(state);
        if tx.try_send(ServerMsg::View(Box::new(view))).is_err() {
            return true;
        }
        state.view_dirty = false;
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
                    state.force_full.insert(pane);
                    state.dirty_panes.insert(pane);
                    state.dirty_panes.extend(iter);
                    return false;
                }
            }
        }
        state.force_full.remove(&pane);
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
        focused,
        layout: state.layout.clone(),
    }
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
            (
                layout.content.w.max(MIN_COLS),
                layout.content.h.max(MIN_ROWS),
            )
        })
        .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS))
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
    let shell = platform::default_shell();
    let (program, args) = if let Some((first, rest)) = argv.split_first() {
        (first.clone(), rest.to_vec())
    } else {
        let configured = state.config.default_shell.trim();
        let program = if configured.is_empty() {
            shell.program
        } else {
            configured.to_string()
        };
        (program, shell.args)
    };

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
            true
        }
        Err(error) => {
            tracing::error!(
                pane = pane_id,
                error = %error,
                program = %program,
                "failed to start pane shell"
            );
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

fn kill_runtime(state: &mut ServerState, pane: PaneId) {
    if let Some(mut rt) = state.runtime.remove(&pane) {
        tracing::info!(pane, pid = ?rt.pid, "terminating pane");
        rt.flush_sync();
        platform::terminate_pane(rt.killer.as_mut(), rt.pid);
    }
    state.dirty_panes.remove(&pane);
    state.force_full.remove(&pane);
    state.sync_scheduled.remove(&pane);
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
            let cols = cols.max(MIN_COLS);
            let rows = rows.max(MIN_ROWS);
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
                other => handle_command(state, other),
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
        ServerEvent::Shutdown => {
            tracing::info!("shutdown requested by signal");
            begin_shutdown(state).await;
        }
    }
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

    let cols = cols.max(MIN_COLS);
    let rows = rows.max(MIN_ROWS);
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
    state.drag = DragState::None;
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
    }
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
            let Some(rt) = state.runtime.get(&pane) else {
                return;
            };
            if let Some(bytes) = encode_key(&chord, rt.app_cursor()) {
                rt.write_input(&bytes);
            }
        }
        InputEvent::Paste { pane, text } => {
            let in_active_tab = |id: PaneId| {
                state
                    .state
                    .active_tab()
                    .is_some_and(|tab| tab.panes.contains_key(&id) || tab.pane_ids().contains(&id))
            };
            let target = pane
                .filter(|id| in_active_tab(*id) && state.runtime.contains_key(id))
                .or_else(|| active_pane(state).filter(|id| state.runtime.contains_key(id)));
            let Some(rt) = state.runtime.get(&target.unwrap_or_default()) else {
                return;
            };
            let payload = if rt.bracketed_paste() {
                let mut out = Vec::with_capacity(text.len() + 12);
                out.extend_from_slice(b"\x1b[200~");
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\x1b[201~");
                out
            } else {
                text.replace('\n', "\r").into_bytes()
            };
            rt.write_input(&payload);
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
    }
}

fn focus_pane(state: &mut ServerState, pane: PaneId) {
    let Some(tab) = state.state.active_tab_mut() else {
        return;
    };
    if !tab.panes.contains_key(&pane) {
        return;
    }
    if tab.active_pane != Some(pane) {
        tab.active_pane = Some(pane);
        state.view_dirty = true;
    }
}

fn clear_active_focus(state: &mut ServerState) {
    if let Some(tab) = state.state.active_tab_mut()
        && tab.active_pane.take().is_some()
    {
        state.view_dirty = true;
    }
}

fn handle_mouse(state: &mut ServerState, m: MouseInput) {
    sync_layout(state);
    let hit = hit_test(&state.layout, m.col, m.row);

    // Clicking a pane (border or content) focuses it, even if the application inside reports
    // mouse events.
    if m.kind == MouseKindDto::Down
        && m.button == Some(MouseButtonDto::Left)
        && let Some(pane) = hit_pane(&hit)
    {
        focus_pane(state, pane);
    }

    // A drag in progress keeps receiving drag events even when the pointer leaves the divider
    // band or the tab bar.
    match state.drag.clone() {
        DragState::Divider { path, axis }
            if m.kind == MouseKindDto::Drag && m.button == Some(MouseButtonDto::Left) =>
        {
            drag_divider(state, &path, axis, m.col, m.row);
            return;
        }
        DragState::TabReorder { tab, .. }
            if m.kind == MouseKindDto::Drag && m.button == Some(MouseButtonDto::Left) =>
        {
            drag_tab(state, tab, m.col);
            return;
        }
        _ => {}
    }

    let focused = active_pane(state);
    let modes = match &hit {
        Hit::PaneContent { pane, .. } => state.runtime.get(pane).map(PaneRuntime::modes),
        _ => None,
    };
    let route = route_mouse(&hit, focused, modes.as_ref(), m.mods, m.kind, m.button);

    match route {
        Route::Ignore => {}
        Route::TerminalReport => {
            tracing::debug!(kind = ?m.kind, "mouse reporting passthrough arrives in M4");
        }
        Route::TerminalLocal => {
            if let Hit::PaneContent { pane, .. } = &hit {
                handle_terminal_local_mouse(state, *pane, m.kind);
            }
        }
        Route::App => handle_app_mouse(state, &hit, &m),
    }

    if m.kind == MouseKindDto::Up {
        state.drag = DragState::None;
    }
}

fn hit_pane(hit: &Hit) -> Option<PaneId> {
    match hit {
        Hit::PaneContent { pane, .. }
        | Hit::PaneBorder { pane, .. }
        | Hit::FloatingHeader { pane }
        | Hit::FloatingButton { pane, .. } => Some(*pane),
        _ => None,
    }
}

fn handle_terminal_local_mouse(state: &mut ServerState, pane: PaneId, kind: MouseKindDto) {
    let delta = match kind {
        MouseKindDto::WheelUp => WHEEL_SCROLL_LINES,
        MouseKindDto::WheelDown => -WHEEL_SCROLL_LINES,
        _ => return,
    };
    let Some(rt) = state.runtime.get_mut(&pane) else {
        return;
    };
    if rt.in_alt_screen() {
        // Alternate-screen wheel handling belongs to M4.
        return;
    }
    rt.scroll_display(delta);
    state.dirty_panes.insert(pane);
}

fn handle_app_mouse(state: &mut ServerState, hit: &Hit, m: &MouseInput) {
    match hit {
        Hit::Divider { path, axis } => {
            if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left) {
                state.drag = DragState::Divider {
                    path: path.clone(),
                    axis: *axis,
                };
            }
        }
        Hit::Tab(tab) => handle_tab_mouse(state, *tab, m),
        Hit::TabClose(tab) => {
            if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left) {
                cmd_close_tab(state, *tab);
            }
        }
        Hit::TabAdd => {
            // The client opens the "+" menu locally.
        }
        Hit::SidebarItem(workspace) => {
            if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left) {
                let _ = select_workspace(state, *workspace);
            }
        }
        Hit::SidebarEmpty | Hit::TabBarEmpty | Hit::WorkspaceEmpty { .. } | Hit::Outside => {
            if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Left) {
                clear_active_focus(state);
            }
        }
        Hit::PaneBorder { .. } | Hit::PaneContent { .. } => {}
        // Floating drag/resize gestures arrive in M3.
        Hit::FloatingHeader { .. } | Hit::FloatingButton { .. } => {}
    }
}

fn drag_divider(state: &mut ServerState, path: &SplitPath, axis: Axis, col: u16, row: u16) {
    let Some(divider) = state
        .layout
        .dividers
        .iter()
        .find(|d| &d.path == path && d.axis == axis)
        .cloned()
    else {
        return;
    };
    let ratio = ratio_from_pointer(divider.split_rect, axis, col, row);
    if let Some(tab) = state.state.active_tab_mut()
        && let Some(SplitNode::Split { ratio: current, .. }) =
            ops::find_split_mut(&mut tab.root, path)
        && *current != ratio
    {
        *current = ratio;
        state.layout_dirty = true;
        state.view_dirty = true;
    }
}

fn handle_tab_mouse(state: &mut ServerState, tab: TabId, m: &MouseInput) {
    match (m.kind, m.button) {
        (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
            if select_tab(state, tab) {
                state.drag = DragState::TabReorder {
                    tab,
                    moved: false,
                    start_col: m.col,
                };
            }
        }
        (MouseKindDto::Down, Some(MouseButtonDto::Middle)) => cmd_close_tab(state, tab),
        _ => {}
    }
}

fn drag_tab(state: &mut ServerState, tab: TabId, col: u16) {
    let Some(ws) = state.state.active_workspace() else {
        return;
    };
    let Some(current_index) = ws.tabs.iter().position(|t| t.id == tab) else {
        return;
    };
    let mut best: Option<(u32, usize)> = None;
    for item in &state.layout.tab_items {
        let x0 = item.rect.x;
        let x1 = item.rect.right();
        let distance = if col < x0 {
            u32::from(x0 - col)
        } else if col >= x1 {
            u32::from(col - x1 + 1)
        } else {
            0
        };
        if let Some(index) = ws.tabs.iter().position(|t| t.id == item.tab)
            && best.is_none_or(|(best_distance, _)| distance < best_distance)
        {
            best = Some((distance, index));
        }
    }
    let Some((_, target_index)) = best else {
        return;
    };
    if target_index == current_index {
        return;
    }
    let Some(ws) = state.state.active_workspace_mut() else {
        return;
    };
    let moved = ws.tabs.remove(current_index);
    let insert_at = target_index.min(ws.tabs.len());
    ws.tabs.insert(insert_at, moved);
    if let DragState::TabReorder { moved, .. } = &mut state.drag {
        *moved = true;
    }
    state.layout_dirty = true;
    state.view_dirty = true;
}

fn select_tab(state: &mut ServerState, tab: TabId) -> bool {
    let Some(ws) = state.state.active_workspace_mut() else {
        return false;
    };
    let Some(index) = ws.tabs.iter().position(|t| t.id == tab) else {
        return false;
    };
    let previous = ws.active_tab;
    let changed = previous != Some(tab);

    if let Some(prev_tab) = previous.and_then(|id| ws.tabs.iter_mut().find(|t| t.id == id)) {
        prev_tab.active_pane = None;
    }
    if let Some(new_tab) = ws.tabs.get_mut(index) {
        new_tab.active_pane = None;
    }
    ws.active_tab = Some(tab);

    state.drag = DragState::None;
    if changed {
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
    // Clicking the sidebar clears focus: on the previously active tab and on the selected one.
    if let Some(tab) = state.state.active_tab_mut() {
        tab.active_pane = None;
    }
    state.state.active_workspace = Some(ws_id);
    if let Some(tab) = state.state.active_tab_mut() {
        tab.active_pane = None;
    }
    state.drag = DragState::None;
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
        Command::NewTab { workspace, cwd } => cmd_new_tab(state, workspace, cwd),
        Command::CloseTab { tab } => cmd_close_tab(state, tab),
        Command::SelectTab { tab } => cmd_select_tab(state, tab),
        Command::RenameTab { tab, title } => cmd_rename_tab(state, tab, title),
        Command::SplitPane { pane, axis, cwd } => cmd_split_pane(state, pane, axis, cwd),
        Command::ClosePane { pane } => cmd_close_pane(state, pane),
        Command::FocusPane { pane } => cmd_focus_pane(state, pane),
        Command::FocusDir { dir } => cmd_focus_dir(state, dir),
        Command::RenamePane { pane, title } => cmd_rename_pane(state, pane, title),
        // Floating panes (M3) and clipboard commands (M4) are not available yet.
        Command::NewFloating { .. }
        | Command::MakeFloating { .. }
        | Command::TileBack { .. }
        | Command::CopySelection { .. } => {
            toast_key(state, ToastLevel::Warn, "error.not_supported");
        }
        Command::Quit => {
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
    state.drag = DragState::None;
    spawn_new_pane(state, pane_id, resolved, &[]);
    state.view_dirty = true;
}

fn cmd_remove_workspace(state: &mut ServerState, workspace: WorkspaceId) {
    let lang = state.config.language;
    if !state.state.workspaces.iter().any(|ws| ws.id == workspace) {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    }
    let panes = ops::close_workspace(&mut state.state, workspace);
    for pane in panes {
        kill_runtime(state, pane);
    }
    state.drag = DragState::None;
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
    state.view_dirty = true;
}

fn cmd_rename_workspace(state: &mut ServerState, workspace: WorkspaceId, name: String) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        toast_key(state, ToastLevel::Error, "error.name_empty");
        return;
    }
    let Some(ws) = state
        .state
        .workspaces
        .iter_mut()
        .find(|ws| ws.id == workspace)
    else {
        toast_key(state, ToastLevel::Error, "error.workspace_not_found");
        return;
    };
    if ws.name != trimmed {
        ws.name = trimmed.to_string();
        state.view_dirty = true;
    }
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
    let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id) else {
        return;
    };
    if let Some(prev) = ws
        .active_tab
        .and_then(|id| ws.tabs.iter_mut().find(|tab| tab.id == id))
    {
        prev.active_pane = None;
    }
    let tab_id = ops::new_tab(ws, None, pane_id);
    if let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
        && let Some(meta) = tab.panes.get_mut(&pane_id)
    {
        meta.cwd = pane_cwd.clone();
    }
    state.drag = DragState::None;
    spawn_new_pane(state, pane_id, pane_cwd, &[]);
    state.view_dirty = true;
}

fn cmd_close_tab(state: &mut ServerState, tab: TabId) {
    let exists = state
        .state
        .active_workspace()
        .is_some_and(|ws| ws.tabs.iter().any(|t| t.id == tab));
    if !exists {
        toast_key(state, ToastLevel::Error, "error.tab_not_found");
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
    state.drag = DragState::None;
    state.layout_dirty = true;
    if was_active
        && let Some(ws) = state.state.active_workspace_mut()
        && let Some(active) = ws
            .active_tab
            .and_then(|id| ws.tabs.iter_mut().find(|t| t.id == id))
    {
        active.active_pane = None;
    }
    let ws_empty = state
        .state
        .active_workspace()
        .is_some_and(|ws| ws.tabs.is_empty());
    if ws_empty {
        create_replacement_tab(state, None);
    } else if was_active {
        refresh_visible(state);
    } else {
        state.view_dirty = true;
    }
    state.view_dirty = true;
}

/// Creates a fresh single-pane tab in the active workspace (or `workspace`) and spawns its shell.
fn create_replacement_tab(
    state: &mut ServerState,
    workspace: Option<WorkspaceId>,
) -> Option<PaneId> {
    let ws_id = workspace.or(state.state.active_workspace)?;
    let ws_path = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.id == ws_id)
        .map(|ws| ws.path.clone())
        .unwrap_or_default();
    let pane_cwd = workspace_fallback_cwd(&ws_path);
    let pane_id = ops::alloc_id(&mut state.state);
    let ws = state
        .state
        .workspaces
        .iter_mut()
        .find(|ws| ws.id == ws_id)?;
    let tab_id = ops::new_tab(ws, None, pane_id);
    if let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
        && let Some(meta) = tab.panes.get_mut(&pane_id)
    {
        meta.cwd = pane_cwd.clone();
    }
    state.drag = DragState::None;
    spawn_new_pane(state, pane_id, pane_cwd, &[]);
    state.view_dirty = true;
    Some(pane_id)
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
    }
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

    state.drag = DragState::None;
    spawn_new_pane(state, new_pane, pane_cwd, &[]);
    state.view_dirty = true;
}

fn cmd_close_pane(state: &mut ServerState, pane: PaneId) {
    let Some((ws_id, tab_id)) = pane_owner(&state.state, pane) else {
        toast_key(state, ToastLevel::Error, "error.pane_not_found");
        return;
    };
    kill_runtime(state, pane);
    state.drag = DragState::None;

    let mut tab_empty = false;
    if let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id)
        && let Some(tab) = ws.tabs.iter_mut().find(|tab| tab.id == tab_id)
    {
        ops::remove_pane_everywhere(tab, pane);
        tab_empty = tab.root == SplitNode::Empty && tab.floating.is_empty() && tab.panes.is_empty();
    }
    state.layout_dirty = true;

    if !tab_empty {
        if state.state.active_workspace == Some(ws_id) {
            refresh_visible(state);
        } else {
            state.view_dirty = true;
        }
        return;
    }

    let was_active_tab = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.id == ws_id)
        .and_then(|ws| ws.active_tab)
        == Some(tab_id);
    if let Some(ws) = state.state.workspaces.iter_mut().find(|ws| ws.id == ws_id) {
        let _ = ops::close_tab(ws, tab_id);
        if was_active_tab
            && let Some(active) = ws
                .active_tab
                .and_then(|id| ws.tabs.iter_mut().find(|t| t.id == id))
        {
            active.active_pane = None;
        }
    }
    let ws_is_active = state.state.active_workspace == Some(ws_id);
    let ws_empty = state
        .state
        .workspaces
        .iter()
        .find(|ws| ws.id == ws_id)
        .is_some_and(|ws| ws.tabs.is_empty());
    if ws_empty {
        create_replacement_tab(state, Some(ws_id));
    } else if ws_is_active {
        refresh_visible(state);
    } else {
        state.view_dirty = true;
    }
    state.view_dirty = true;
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
        state.view_dirty = true;
    }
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
            let (deadline, sync_pending) = {
                let Some(rt) = state.runtime.get_mut(&pane) else {
                    return;
                };
                if rt.generation != generation {
                    return;
                }
                rt.feed(&bytes);
                (rt.take_sync_deadline(), rt.sync_pending())
            };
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
            let Some(tx) = state.attached.as_ref().map(|client| client.tx.clone()) else {
                return;
            };
            if let Err(error) = tx.try_send(ServerMsg::ClipboardSet { text }) {
                tracing::debug!(pane, error = %error, "clipboard data dropped");
            }
        }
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
    state.drag = DragState::None;
    tracing::info!(conn, reason = ?reason, "client detached");
}

async fn shutdown_cleanup(state: &mut ServerState, rx: &mut mpsc::Receiver<ServerEvent>) {
    close_attached(state, DetachReason::Shutdown).await;

    let pane_ids: Vec<PaneId> = state.runtime.keys().copied().collect();
    for pane in &pane_ids {
        if let Some(rt) = state.runtime.get_mut(pane) {
            tracing::info!(pane, pid = ?rt.pid, "terminating pane");
            rt.flush_sync();
            platform::terminate_pane(rt.killer.as_mut(), rt.pid);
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
