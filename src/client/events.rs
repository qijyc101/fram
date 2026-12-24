//! Background input and network threads feeding the client event loop.
//!
//! On Windows the input thread reads raw console VT bytes through [`super::win_input`]; on Unix
//! it blocks in crossterm's event reader.

use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;

#[cfg(not(windows))]
use crossterm::event;
use crossterm::event::Event;

use crate::protocol::{FrameError, ServerMsg, read_frame_sync};

use super::connect::FrameReader;

/// Events consumed by the client main loop.
#[derive(Debug)]
pub enum ClientEvent {
    /// A terminal event (key, resize, focus, mouse).
    Term(Event),
    #[cfg(windows)]
    PasteTooLarge,
    /// A frame received from the server.
    Server(ServerMsg),
    /// The connection to the server ended.
    ConnLost(String),
    /// Reading terminal input failed.
    InputFailed(String),
}

/// Spawns the blocking terminal input reader thread.
///
/// On Windows raw console VT input is read and parsed by [`super::win_input`]. On Unix the
/// thread blocks in `crossterm::event::read()`. Sends block when the bounded event queue is
/// full, providing natural backpressure.
pub fn spawn_input_thread(tx: SyncSender<ClientEvent>) -> Option<JoinHandle<()>> {
    #[cfg(windows)]
    {
        super::win_input::spawn_input_thread(tx)
    }
    #[cfg(not(windows))]
    {
        std::thread::Builder::new()
            .name("fram-input".to_string())
            .spawn(move || input_thread_loop(&tx))
            .ok()
    }
}

/// Reads events until the channel closes or reading fails.
#[cfg(not(windows))]
fn input_thread_loop(tx: &SyncSender<ClientEvent>) {
    loop {
        match event::read() {
            Ok(event) => {
                if tx.send(ClientEvent::Term(event)).is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = tx.send(ClientEvent::InputFailed(error.to_string()));
                break;
            }
        }
    }
}

/// Spawns the blocking frame reader thread owning `reader` (which may already hold buffered
/// bytes from the handshake).
///
/// Sends block when the bounded event queue is full, providing natural backpressure.
pub fn spawn_net_reader(
    mut reader: FrameReader,
    tx: SyncSender<ClientEvent>,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("fram-net".to_string())
        .spawn(move || {
            loop {
                match read_frame_sync::<_, ServerMsg>(&mut reader) {
                    Ok(message) => {
                        if tx.send(ClientEvent::Server(message)).is_err() {
                            break;
                        }
                    }
                    Err(FrameError::Eof) => {
                        let _ = tx.send(ClientEvent::ConnLost(
                            "server closed the connection".to_string(),
                        ));
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(ClientEvent::ConnLost(error.to_string()));
                        break;
                    }
                }
            }
        })
        .ok()
}
