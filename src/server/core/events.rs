use super::*;

// ---------------------------------------------------------------------------------------------
// Event handling
// ---------------------------------------------------------------------------------------------

pub(super) async fn handle_event(state: &mut ServerState, event: ServerEvent) {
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
                request_state_save(state, SaveReason::Timer);
            } else if let Some(deadline) = state.persist.deadline() {
                // A newer mutation extended the debounce window while this timer was sleeping.
                schedule_persist_tick(state, deadline);
            }
        }
        ServerEvent::SaveFinished { revision, result } => finish_save(state, revision, result),
        ServerEvent::Shutdown => {
            tracing::info!("shutdown requested by signal");
            begin_shutdown(state).await;
        }
    }
}

/// Applies a client-provided configuration: sanitize, write `config.toml` preserving comments
/// and only switch the live configuration when the write succeeded.
pub(super) fn handle_set_config(state: &mut ServerState, config: Config) {
    state.saves.settings = Some(Box::new(config));
    start_save(state, false);
}

pub(super) fn apply_saved_config(state: &mut ServerState, config: Config, warning: Option<String>) {
    state.config = config;
    state.config_warning = warning;
    state.layout_dirty = true;
    state.view_dirty = true;
    // Delivered by `flush` right after the View carrying the new configuration.
    let message = i18n::t(state.config.language, "toast.config_saved").to_string();
    queue_pending_toast(state, ToastLevel::Info, message);
}

pub(super) async fn handle_attach(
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
