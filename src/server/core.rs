//! Single-actor server core.
//!
//! All mutable server state lives in [`ServerState`] and is owned by [`run`]. Connections and
//! pane threads communicate with the core exclusively through [`ServerEvent`] messages on one
//! bounded queue, which removes the need for locks around state, PTYs and the terminal emulators.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use crate::VERSION;
use crate::config::{Config, OnClose};
use crate::i18n;
use crate::input::encode_key;
use crate::model::{PaneId, PersistedState};
use crate::paths::Paths;
use crate::platform;
use crate::protocol::{
    Command, DetachReason, ErrorCode, ExitInfo, Hello, InputEvent, PROTOCOL_VERSION, PaneDelta,
    PaneRuntimeView, ServerMsg, SessionView, Snapshot, StatusInfo, Toast, ToastLevel,
};
use crate::terminal::extract;
use crate::terminal::{MIN_COLS, MIN_ROWS, PaneEvent, PaneRuntime};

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
    pub active_pane: PaneId,
    pub runtime: BTreeMap<PaneId, PaneRuntime>,
    pub attached: Option<AttachedClient>,
    pub layout_size: (u16, u16),
    pub dirty_panes: BTreeSet<PaneId>,
    pub view_dirty: bool,
    pub started: Instant,
    pub shutdown: bool,
    pub generation_counter: u64,
    /// Sender used to schedule synchronized-update flush timers.
    pub core_tx: mpsc::Sender<ServerEvent>,
    /// Sorted-update deadline for which a timer is already scheduled, per pane.
    pub sync_scheduled: BTreeMap<PaneId, Instant>,
}

impl ServerState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: Paths,
        config: Config,
        config_warning: Option<String>,
        state: PersistedState,
        active_pane: PaneId,
        runtime: BTreeMap<PaneId, PaneRuntime>,
        generation_counter: u64,
        core_tx: mpsc::Sender<ServerEvent>,
    ) -> ServerState {
        let layout_size = runtime
            .get(&active_pane)
            .map(|rt| rt.size)
            .unwrap_or((80, 24));
        ServerState {
            paths,
            config,
            config_warning,
            state,
            session_id: 0,
            active_pane,
            runtime,
            attached: None,
            layout_size,
            dirty_panes: BTreeSet::new(),
            view_dirty: false,
            started: Instant::now(),
            shutdown: false,
            generation_counter,
            core_tx,
            sync_scheduled: BTreeMap::new(),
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

/// Pushes pending view/pane updates to the attached client.
///
/// Returns `true` when something is still pending because the outbox is full and the flush must
/// be retried after a short delay.
fn flush(state: &mut ServerState) -> bool {
    let Some(tx) = state.attached.as_ref().map(|client| client.tx.clone()) else {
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

    let dirty = std::mem::take(&mut state.dirty_panes);
    let mut iter = dirty.into_iter();
    while let Some(pane) = iter.next() {
        if tx.capacity() < FLUSH_RESERVE_SLOTS {
            state.dirty_panes.insert(pane);
            state.dirty_panes.extend(iter);
            return true;
        }
        let Some(rt) = state.runtime.get_mut(&pane) else {
            continue;
        };
        let force = rt.force_full;
        let Some(delta) = extract::pending_delta(rt, force) else {
            continue;
        };
        if let Err(error) = tx.try_send(ServerMsg::Pane(Box::new(delta))) {
            match error {
                mpsc::error::TrySendError::Full(_) => {
                    rt.force_full = true;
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
    }

    false
}

fn build_session_view(state: &ServerState) -> SessionView {
    let runtime = state
        .state
        .active_tab_pane_ids()
        .into_iter()
        .filter_map(|pane| {
            state.runtime.get(&pane).map(|rt| PaneRuntimeView {
                pane,
                osc_title: rt.osc_title.clone(),
                exited: rt.exited.clone(),
            })
        })
        .collect();
    let focused = state
        .runtime
        .contains_key(&state.active_pane)
        .then_some(state.active_pane);
    SessionView {
        config: state.config.clone(),
        config_warning: state.config_warning.clone(),
        state: state.state.clone(),
        runtime,
        focused,
    }
}

fn build_snapshot(state: &mut ServerState) -> Snapshot {
    let view = build_session_view(state);
    let mut panes: Vec<PaneDelta> = Vec::new();
    for pane in state.state.active_tab_pane_ids() {
        if let Some(rt) = state.runtime.get_mut(&pane) {
            panes.push(extract::full_delta(rt));
        }
    }
    state.dirty_panes.clear();
    state.view_dirty = false;
    Snapshot { view, panes }
}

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

fn resize_pane(state: &mut ServerState, pane: PaneId, cols: u16, rows: u16) {
    let Some(rt) = state.runtime.get_mut(&pane) else {
        return;
    };
    match rt.resize(cols, rows) {
        Ok(true) => {
            let (new_cols, new_rows) = rt.size;
            tracing::debug!(pane, cols = new_cols, rows = new_rows, "pane resized");
            state.dirty_panes.insert(pane);
        }
        Ok(false) => {}
        Err(message) => {
            tracing::error!(pane, error = %message, "pane resize failed");
            state.dirty_panes.insert(pane);
            let text = format!(
                "{}: {message}",
                i18n::t(state.config.language, "toast.resize_failed")
            );
            enqueue_toast(state, ToastLevel::Error, text);
        }
    }
}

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
            state.layout_size = (cols, rows);
            tracing::debug!(conn, cols, rows, "client resized");
            let pane = state.active_pane;
            resize_pane(state, pane, cols, rows);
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
                other => {
                    tracing::debug!(conn, command = ?other, "ignoring command not supported in M0");
                }
            }
        }
        ServerEvent::ResyncPane { conn, pane } => {
            if !is_attached_conn(state, conn) {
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
                    state.dirty_panes.insert(pane);
                } else {
                    tracing::debug!(pane, "resync delta dropped: client outbox closed");
                }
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
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            if rt.sync_pending() {
                rt.flush_sync();
                tracing::trace!(pane, "synchronized update flushed by timer");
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
    if hello.protocol != PROTOCOL_VERSION {
        let message = format!(
            "{} (client {}, server {})",
            i18n::t(crate::config::Lang::En, "error.protocol_mismatch"),
            hello.protocol,
            PROTOCOL_VERSION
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
    state.layout_size = (cols, rows);
    state.attached = Some(AttachedClient {
        conn,
        pid: hello.pid,
        cols,
        rows,
        version: hello.version.clone(),
        tx: tx.clone(),
        closed: Some(closed),
    });
    tracing::info!(
        conn,
        pid = hello.pid,
        version = %hello.version,
        cols,
        rows,
        session,
        "client attached"
    );

    let pane = state.active_pane;
    resize_pane(state, pane, cols, rows);

    let welcome = ServerMsg::Welcome {
        protocol: PROTOCOL_VERSION,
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

fn handle_input(state: &mut ServerState, event: InputEvent) {
    match event {
        InputEvent::Key(chord) => {
            let pane = state.active_pane;
            let Some(rt) = state.runtime.get(&pane) else {
                return;
            };
            if let Some(bytes) = encode_key(&chord, rt.app_cursor()) {
                rt.write_input(&bytes);
            }
        }
        InputEvent::Paste { pane, text } => {
            let target = pane
                .filter(|id| state.runtime.contains_key(id))
                .unwrap_or(state.active_pane);
            let Some(rt) = state.runtime.get(&target) else {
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
            let pane = state.active_pane;
            let Some(rt) = state.runtime.get(&pane) else {
                return;
            };
            if rt.focus_events() {
                let sequence: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
                rt.write_input(sequence);
            }
        }
        InputEvent::Mouse(_) => {
            // Mouse passthrough to applications is implemented in M4.
        }
    }
}

fn handle_pane_event(state: &mut ServerState, event: PaneEvent) {
    match event {
        PaneEvent::Output {
            pane,
            generation,
            bytes,
        } => {
            let Some(rt) = state.runtime.get_mut(&pane) else {
                return;
            };
            if rt.generation != generation {
                return;
            }
            rt.feed(&bytes);
            let deadline = rt.take_sync_deadline();
            let sync_pending = rt.sync_pending();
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
    state.view_dirty = false;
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
