//! Client-side connection helpers: server autostart, attach handshake and control requests.

use std::fmt;
use std::io::{self, BufReader, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use interprocess::local_socket::Stream as LocalSocketStream;
use interprocess::local_socket::traits::Stream as _;

use crate::VERSION;
use crate::paths::Paths;
use crate::platform;
use crate::protocol::{
    ClientKind, ClientMsg, FrameError, Hello, PROTOCOL_VERSION, ServerMsg, SessionView, StatusInfo,
    read_frame_sync, write_client_frame,
};

const SERVER_START_TIMEOUT: Duration = Duration::from_secs(5);
const SPAWN_RETRY_DELAY: Duration = Duration::from_millis(25);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Blocking reader over a shared local socket stream.
pub struct StreamReader(Arc<LocalSocketStream>);

impl Read for StreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut stream: &LocalSocketStream = &self.0;
        stream.read(buf)
    }
}

/// Buffered frame reader handed to the network reader thread.
pub type FrameReader = BufReader<StreamReader>;

/// A client connection to the server.
#[derive(Clone)]
pub struct Conn {
    stream: Arc<LocalSocketStream>,
}

impl Conn {
    pub fn from_stream(stream: LocalSocketStream) -> Conn {
        Conn {
            stream: Arc::new(stream),
        }
    }

    /// Creates a new frame reader over the same socket. Buffered data is local to the reader.
    pub fn reader(&self) -> FrameReader {
        BufReader::new(StreamReader(Arc::clone(&self.stream)))
    }

    /// Sets a receive timeout (unsupported platforms silently keep the default).
    pub fn set_recv_timeout(&self, timeout: Option<Duration>) {
        if let Err(error) = self.stream.set_recv_timeout(timeout) {
            tracing::debug!(error = %error, "receive timeout is not supported on this platform");
        }
    }

    /// Writes one frame. Never use concurrently with another writer on the same connection.
    pub fn send(&self, message: &ClientMsg) -> Result<(), String> {
        self.send_checked(message).map_err(|e| e.to_string())
    }

    pub(super) fn send_checked(&self, message: &ClientMsg) -> Result<(), FrameError> {
        let mut stream: &LocalSocketStream = &self.stream;
        write_client_frame(&mut stream, message)
    }
}

impl fmt::Debug for Conn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conn").finish_non_exhaustive()
    }
}

/// Failure while connecting to an already running server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    NotRunning,
    Other(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::NotRunning => write!(f, "no server running"),
            ConnectError::Other(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ConnectError {}

fn make_hello(kind: ClientKind) -> Hello {
    Hello {
        protocol: PROTOCOL_VERSION,
        version: VERSION.to_string(),
        pid: std::process::id(),
        kind,
    }
}

/// Connects to an existing server without starting one.
pub fn connect_existing(paths: &Paths) -> Result<Conn, ConnectError> {
    platform::connect_sync(paths)
        .map(Conn::from_stream)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::AddrNotAvailable => ConnectError::NotRunning,
            _ => ConnectError::Other(error.to_string()),
        })
}

/// Connects to the running server, starting a detached server process if necessary.
pub fn ensure_server(paths: &Paths) -> Result<Conn, String> {
    if let Ok(stream) = platform::connect_sync(paths) {
        return Ok(Conn::from_stream(stream));
    }

    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate the fram executable: {e}"))?;
    platform::spawn_detached_server(&exe)
        .map_err(|e| format!("failed to start fram server: {e}"))?;

    let deadline = Instant::now() + SERVER_START_TIMEOUT;
    loop {
        match platform::connect_sync(paths) {
            Ok(stream) => {
                tracing::info!("started and connected to a new fram server");
                return Ok(Conn::from_stream(stream));
            }
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "could not connect to fram server ({error}); see logs in {}",
                        paths.logs_dir().display()
                    ));
                }
            }
        }
        std::thread::sleep(SPAWN_RETRY_DELAY);
    }
}

/// Result of a successful attach handshake.
pub struct Attached {
    pub conn: Conn,
    pub reader: FrameReader,
    pub view: SessionView,
    pub panes: Vec<crate::protocol::PaneDelta>,
}

/// Connects (starting the server if needed), sends `Hello(Attach)` and reads `Welcome` and
/// `Snapshot`. The returned reader must be reused for all subsequent frames so no buffered bytes
/// are lost.
pub fn attach(paths: &Paths, cols: u16, rows: u16) -> Result<Attached, String> {
    let conn = ensure_server(paths)?;
    conn.set_recv_timeout(Some(HANDSHAKE_TIMEOUT));
    let mut reader = conn.reader();

    conn.send(&ClientMsg::Hello(make_hello(ClientKind::Attach {
        cols,
        rows,
    })))?;

    let first: ServerMsg =
        read_frame_sync(&mut reader).map_err(|e| format!("handshake failed: {e}"))?;
    match first {
        ServerMsg::Welcome {
            protocol,
            version,
            session,
        } => {
            if protocol != PROTOCOL_VERSION {
                return Err(format!(
                    "protocol version mismatch: server {protocol}, client {PROTOCOL_VERSION}"
                ));
            }
            tracing::info!(server_version = %version, session, "attached to fram server");
        }
        ServerMsg::Fatal { message, .. } => return Err(message),
        other => return Err(format!("unexpected handshake reply: {other:?}")),
    }

    let second: ServerMsg =
        read_frame_sync(&mut reader).map_err(|e| format!("failed to read snapshot: {e}"))?;
    let snapshot = match second {
        ServerMsg::Snapshot(snapshot) => snapshot,
        other => return Err(format!("unexpected reply instead of snapshot: {other:?}")),
    };
    conn.set_recv_timeout(None);

    let snapshot = *snapshot;
    Ok(Attached {
        conn,
        reader,
        view: snapshot.view,
        panes: snapshot.panes,
    })
}

fn describe_frame_error(error: FrameError) -> String {
    match &error {
        FrameError::Io(io_error)
            if matches!(
                io_error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            "timed out waiting for the fram server".to_string()
        }
        _ => error.to_string(),
    }
}

/// Requests status information (`fram ls`).
pub fn request_status(paths: &Paths) -> Result<StatusInfo, ConnectError> {
    let conn = connect_existing(paths)?;
    conn.set_recv_timeout(Some(CONTROL_TIMEOUT));
    let mut reader = conn.reader();
    conn.send(&ClientMsg::Hello(make_hello(ClientKind::Status)))
        .map_err(ConnectError::Other)?;
    match read_frame_sync::<_, ServerMsg>(&mut reader) {
        Ok(ServerMsg::Status(info)) => Ok(*info),
        Ok(ServerMsg::Fatal { message, .. }) => Err(ConnectError::Other(message)),
        Ok(other) => Err(ConnectError::Other(format!(
            "unexpected status reply: {other:?}"
        ))),
        Err(FrameError::Eof) => Err(ConnectError::Other(
            "server closed the connection".to_string(),
        )),
        Err(error) => Err(ConnectError::Other(describe_frame_error(error))),
    }
}

/// Asks the server to shut down (`fram kill`).
pub fn request_kill(paths: &Paths) -> Result<(), ConnectError> {
    let conn = connect_existing(paths)?;
    conn.set_recv_timeout(Some(CONTROL_TIMEOUT));
    let mut reader = conn.reader();
    conn.send(&ClientMsg::Hello(make_hello(ClientKind::Kill)))
        .map_err(ConnectError::Other)?;
    match read_frame_sync::<_, ServerMsg>(&mut reader) {
        Ok(ServerMsg::Detached { .. }) => Ok(()),
        Ok(ServerMsg::Fatal { message, .. }) => Err(ConnectError::Other(message)),
        Ok(other) => Err(ConnectError::Other(format!(
            "unexpected kill reply: {other:?}"
        ))),
        // The server may close the connection right after shutting down.
        Err(FrameError::Eof) => Ok(()),
        Err(error) => Err(ConnectError::Other(describe_frame_error(error))),
    }
}
