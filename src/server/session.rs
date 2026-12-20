//! Per-connection handling: handshake, reader loop and writer task.
//!
//! Every accepted connection reads a single [`ClientMsg::Hello`] first (within
//! [`HELLO_TIMEOUT`]). Control connections (`Status`, `Kill`) perform a request/response with
//! the core and close. `Attach` connections register with the core and then run a frame writer
//! task (draining the bounded outbox) while the connection task keeps reading client frames and
//! forwarding them to the core.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use interprocess::local_socket::tokio::{Listener as TokioListener, Stream as TokioStream};
use interprocess::local_socket::traits::tokio::Listener as _;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

use crate::config::Lang;
use crate::i18n;
use crate::protocol::{
    ClientKind, ClientMsg, DetachReason, ErrorCode, FrameError, MAX_CLIENT_FRAME_BYTES,
    MAX_HANDSHAKE_FRAME_BYTES, PROTOCOL_VERSION, ServerMsg, StatusInfo, read_frame_async_limited,
    write_frame_async,
};

use super::core::{OUTBOX_CAPACITY, ServerEvent};

/// Unique identifier of a client connection within one server process.
pub type ConnId = u64;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
/// Upper bound on concurrent connections; excess connections are dropped after accept.
const MAX_CONNECTIONS: usize = 64;

fn next_conn_id() -> ConnId {
    NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed)
}

/// Accepts incoming connections forever, spawning one task per connection.
pub async fn accept_loop(listener: TokioListener, core_tx: mpsc::Sender<ServerEvent>) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    tracing::debug!(
                        limit = MAX_CONNECTIONS,
                        "connection limit reached; dropping incoming connection"
                    );
                    drop(stream);
                    continue;
                };
                let tx = core_tx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    handle_connection(stream, tx).await;
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "accepting a connection failed");
                tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
            }
        }
    }
}

async fn handle_connection(stream: TokioStream, core_tx: mpsc::Sender<ServerEvent>) {
    let conn = next_conn_id();
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    let first = match tokio::time::timeout(
        HELLO_TIMEOUT,
        read_frame_async_limited::<_, ClientMsg>(&mut reader, MAX_HANDSHAKE_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(message)) => message,
        Ok(Err(FrameError::Eof)) => return,
        Ok(Err(error)) => {
            tracing::debug!(conn, error = %error, "handshake read failed");
            return;
        }
        Err(_) => {
            tracing::debug!(conn, "handshake timed out");
            return;
        }
    };

    let hello = match first {
        ClientMsg::Hello(hello) => hello,
        _ => {
            let fatal = ServerMsg::Fatal {
                code: ErrorCode::BadRequest,
                message: "expected hello".to_string(),
            };
            if let Err(e) = write_frame_async(&mut write_half, &fatal).await {
                tracing::debug!(conn, error = %e, "failed to write fatal frame");
            }
            let _ = write_half.shutdown().await;
            return;
        }
    };

    if hello.protocol != PROTOCOL_VERSION {
        let message = format!(
            "{} (client {}, server {})",
            i18n::t(Lang::En, "error.protocol_mismatch"),
            hello.protocol,
            PROTOCOL_VERSION
        );
        let fatal = ServerMsg::Fatal {
            code: ErrorCode::ProtocolMismatch,
            message,
        };
        if let Err(e) = write_frame_async(&mut write_half, &fatal).await {
            tracing::debug!(conn, error = %e, "failed to write protocol mismatch");
        }
        let _ = write_half.shutdown().await;
        return;
    }

    tracing::debug!(conn, pid = hello.pid, version = %hello.version, kind = ?hello.kind, "handshake received");

    match hello.kind {
        ClientKind::Status => {
            let (reply_tx, reply_rx) = oneshot::channel::<StatusInfo>();
            if core_tx
                .send(ServerEvent::StatusRequest { reply: reply_tx })
                .await
                .is_err()
            {
                return;
            }
            match tokio::time::timeout(CONTROL_TIMEOUT, reply_rx).await {
                Ok(Ok(info)) => {
                    if let Err(e) =
                        write_frame_async(&mut write_half, &ServerMsg::Status(Box::new(info))).await
                    {
                        tracing::debug!(conn, error = %e, "failed to write status reply");
                    }
                }
                Ok(Err(_)) => tracing::warn!(conn, "status request was cancelled"),
                Err(_) => tracing::warn!(conn, "status request timed out"),
            }
            let _ = write_half.shutdown().await;
        }
        ClientKind::Kill => {
            let (reply_tx, reply_rx) = oneshot::channel::<()>();
            if core_tx
                .send(ServerEvent::KillRequest { reply: reply_tx })
                .await
                .is_err()
            {
                return;
            }
            match tokio::time::timeout(CONTROL_TIMEOUT, reply_rx).await {
                Ok(Ok(())) => {
                    let reply = ServerMsg::Detached {
                        reason: DetachReason::Killed,
                    };
                    if let Err(e) = write_frame_async(&mut write_half, &reply).await {
                        tracing::debug!(conn, error = %e, "failed to write kill acknowledgement");
                    }
                }
                Ok(Err(_)) => tracing::debug!(conn, "kill request was cancelled"),
                Err(_) => tracing::warn!(conn, "kill request timed out"),
            }
            let _ = write_half.shutdown().await;
        }
        ClientKind::Attach { .. } => {
            let (tx, mut rx) = mpsc::channel::<ServerMsg>(OUTBOX_CAPACITY);
            // `closed_tx` is fired by the writer task; the core awaits `closed_rx` when it
            // needs to make sure a final frame (for example `Detached`) was flushed.
            let (closed_tx, closed_rx) = oneshot::channel::<()>();
            // `writer_done` wakes the reader loop as soon as the writer task finishes (write
            // error or outbox closed) so a half-open connection is torn down promptly.
            let (writer_done_tx, mut writer_done_rx) = watch::channel(false);
            let connect = ServerEvent::Connect {
                conn,
                hello,
                tx,
                closed: closed_rx,
            };
            if core_tx.send(connect).await.is_err() {
                return;
            }

            // Writer task: drains the core outbox into the socket. Signals `writer_done` and
            // `closed_tx` once all queued frames were flushed (or the connection broke).
            let writer = tokio::spawn(async move {
                while let Some(message) = rx.recv().await {
                    if let Err(e) = write_frame_async(&mut write_half, &message).await {
                        tracing::debug!(conn, error = %e, "frame write failed; closing connection");
                        break;
                    }
                }
                drop(rx);
                let _ = write_half.shutdown().await;
                let _ = writer_done_tx.send(true);
                let _ = closed_tx.send(());
            });

            loop {
                let message = tokio::select! {
                    _ = writer_done_rx.changed() => {
                        tracing::debug!(conn, "attach writer ended; closing connection");
                        break;
                    }
                    result = read_frame_async_limited::<_, ClientMsg>(
                        &mut reader,
                        MAX_CLIENT_FRAME_BYTES,
                    ) => match result {
                        Ok(message) => message,
                        Err(FrameError::Eof) => break,
                        Err(error) => {
                            tracing::debug!(conn, error = %error, "connection read ended");
                            break;
                        }
                    },
                };
                if !forward_to_core(conn, message, &core_tx).await {
                    break;
                }
            }

            let _ = core_tx.send(ServerEvent::Disconnected { conn }).await;
            // The writer task finishes on its own once the core drops the outbox sender. Do not
            // abort it: the final `Detached` frame must still be flushed.
            drop(writer);
        }
    }
}

/// Forwards a client message to the core. Returns `false` when the reader loop should stop.
async fn forward_to_core(
    conn: ConnId,
    message: ClientMsg,
    core_tx: &mpsc::Sender<ServerEvent>,
) -> bool {
    let event = match message {
        ClientMsg::Input(event) => ServerEvent::Input { conn, event },
        ClientMsg::Resize { cols, rows } => ServerEvent::Resize { conn, cols, rows },
        ClientMsg::Command(cmd) => ServerEvent::Command { conn, cmd },
        ClientMsg::ResyncPane { pane } => ServerEvent::ResyncPane { conn, pane },
        ClientMsg::SetConfig(config) => ServerEvent::SetConfig { conn, config },
        ClientMsg::Detach => {
            if core_tx
                .send(ServerEvent::DetachRequest { conn })
                .await
                .is_err()
            {
                return false;
            }
            return false;
        }
        ClientMsg::Hello(_) => {
            tracing::debug!(conn, "ignoring duplicate hello");
            return true;
        }
    };
    core_tx.send(event).await.is_ok()
}
