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
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::timeout;

use crate::config::Lang;
use crate::i18n;
use crate::protocol::{
    ClientKind, ClientMsg, DetachReason, ErrorCode, FrameError, MAX_CLIENT_FRAME_BYTES,
    MAX_HANDSHAKE_FRAME_BYTES, PROTOCOL_VERSION, ServerMsg, read_frame_async_limited,
    write_frame_async,
};

use super::core::{OUTBOX_CAPACITY, ServerEvent};

/// Unique identifier of a client connection within one server process.
pub type ConnId = u64;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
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

async fn control_reply<T>(
    conn: ConnId,
    core_tx: &mpsc::Sender<ServerEvent>,
    request: impl FnOnce(oneshot::Sender<T>) -> ServerEvent,
    response: impl FnOnce(T) -> ServerMsg,
) -> Option<ServerMsg> {
    let (reply, result) = oneshot::channel();
    let exchange = async {
        core_tx.send(request(reply)).await.ok()?;
        result.await.ok().map(response)
    };
    match timeout(CONTROL_TIMEOUT, exchange).await {
        Ok(Some(message)) => Some(message),
        Ok(None) => {
            tracing::debug!(conn, "control request cancelled");
            None
        }
        Err(_) => {
            tracing::warn!(conn, "control request timed out");
            None
        }
    }
}

async fn send_final(conn: ConnId, writer: &mut (impl AsyncWrite + Unpin), message: ServerMsg) {
    let send = async {
        write_frame_async(writer, &message).await?;
        writer.shutdown().await
    };
    match timeout(WRITE_TIMEOUT, send).await {
        Ok(Ok(())) => (),
        Ok(Err(error)) => tracing::debug!(conn, %error, "final reply failed"),
        Err(_) => tracing::warn!(conn, "final reply timed out"),
    }
}

async fn drain_outbox(
    conn: ConnId,
    mut writer: impl AsyncWrite + Unpin,
    mut rx: mpsc::Receiver<ServerMsg>,
    write_timeout: Duration,
) {
    // Idle sessions are unlimited. A partial frame cannot be retried on this stream.
    while let Some(message) = rx.recv().await {
        match timeout(write_timeout, write_frame_async(&mut writer, &message)).await {
            Ok(Ok(())) => (),
            Ok(Err(error)) => {
                tracing::debug!(conn, %error, "frame write failed");
                return;
            }
            Err(_) => {
                tracing::warn!(conn, "frame write timed out");
                return;
            }
        }
    }
    match timeout(write_timeout, writer.shutdown()).await {
        Ok(Ok(())) => (),
        Ok(Err(error)) => tracing::debug!(conn, %error, "socket shutdown failed"),
        Err(_) => tracing::warn!(conn, "socket shutdown timed out"),
    }
}

async fn handle_connection(stream: TokioStream, core_tx: mpsc::Sender<ServerEvent>) {
    let conn = next_conn_id();
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    let first = match timeout(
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
            send_final(conn, &mut write_half, fatal).await;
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
        send_final(conn, &mut write_half, fatal).await;
        return;
    }

    tracing::debug!(conn, pid = hello.pid, version = %hello.version, kind = ?hello.kind, "handshake received");

    let reply = match hello.kind {
        ClientKind::Status => {
            control_reply(
                conn,
                &core_tx,
                |reply| ServerEvent::StatusRequest { reply },
                |info| ServerMsg::Status(Box::new(info)),
            )
            .await
        }
        ClientKind::Kill => {
            control_reply(
                conn,
                &core_tx,
                |reply| ServerEvent::KillRequest { reply },
                |()| ServerMsg::Detached {
                    reason: DetachReason::Killed,
                },
            )
            .await
        }
        ClientKind::Attach { .. } => {
            let (tx, rx) = mpsc::channel::<ServerMsg>(OUTBOX_CAPACITY);
            // `closed_tx` is fired by the writer task; the core awaits `closed_rx` when it
            // needs to make sure a final frame (for example `Detached`) was flushed.
            let (closed_tx, closed_rx) = oneshot::channel::<()>();
            let connect = ServerEvent::Connect {
                conn,
                hello,
                tx,
                closed: closed_rx,
            };
            if core_tx.send(connect).await.is_err() {
                return;
            }

            let mut writer = tokio::spawn(async move {
                drain_outbox(conn, write_half, rx, WRITE_TIMEOUT).await;
                let _ = closed_tx.send(());
            });

            let finished = loop {
                let message = tokio::select! {
                    result = &mut writer => break Some(result),
                    result = read_frame_async_limited::<_, ClientMsg>(
                        &mut reader,
                        MAX_CLIENT_FRAME_BYTES,
                    ) => match result {
                        Ok(message) => message,
                        Err(FrameError::Eof) => break None,
                        Err(error) => {
                            tracing::debug!(conn, error = %error, "connection read ended");
                            break None;
                        }
                    },
                };
                if !forward_to_core(conn, message, &core_tx).await {
                    break None;
                }
            };

            let _ = core_tx.send(ServerEvent::Disconnected { conn }).await;
            // Hold the connection permit through the final Detached frame, even after EOF.
            let result = match finished {
                Some(result) => result,
                None => match timeout(WRITE_TIMEOUT, &mut writer).await {
                    Ok(result) => result,
                    Err(_) => {
                        tracing::warn!(conn, "client outbox did not drain");
                        writer.abort();
                        let _ = writer.await;
                        return;
                    }
                },
            };
            if let Err(error) = result {
                tracing::warn!(conn, %error, "client writer failed");
            }
            return;
        }
    };
    if let Some(message) = reply {
        send_final(conn, &mut write_half, message).await;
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
            let _ = core_tx.send(ServerEvent::DetachRequest { conn }).await;
            return false;
        }
        ClientMsg::Hello(_) => {
            tracing::debug!(conn, "ignoring duplicate hello");
            return true;
        }
    };
    core_tx.send(event).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::read_frame_async;

    #[tokio::test]
    async fn stalled_peer_releases_outbox_after_partial_frame() {
        let (writer, _unread) = tokio::io::duplex(1);
        let (tx, rx) = mpsc::channel(1);
        tx.send(ServerMsg::Detached {
            reason: DetachReason::Killed,
        })
        .await
        .unwrap();
        timeout(
            Duration::from_secs(2),
            drain_outbox(1, writer, rx, Duration::from_millis(10)),
        )
        .await
        .expect("blocked writer must exit");
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn closing_outbox_delivers_final_frame_before_eof() {
        let (writer, peer) = tokio::io::duplex(1);
        let (tx, rx) = mpsc::channel(1);
        tx.send(ServerMsg::Detached {
            reason: DetachReason::Killed,
        })
        .await
        .unwrap();
        drop(tx);
        let read = async {
            let mut reader = BufReader::new(peer);
            assert!(matches!(
                read_frame_async::<_, ServerMsg>(&mut reader).await,
                Ok(ServerMsg::Detached {
                    reason: DetachReason::Killed
                })
            ));
            assert!(matches!(
                read_frame_async::<_, ServerMsg>(&mut reader).await,
                Err(FrameError::Eof)
            ));
        };
        tokio::join!(drain_outbox(1, writer, rx, WRITE_TIMEOUT), read);
    }
}
