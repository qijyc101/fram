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
        other => return Err(unexpected_reply("handshake", &other)),
    }

    let second: ServerMsg =
        read_frame_sync(&mut reader).map_err(|e| format!("failed to read snapshot: {e}"))?;
    let snapshot = match second {
        ServerMsg::Snapshot(snapshot) => snapshot,
        ServerMsg::Fatal { message, .. } => return Err(message),
        other => return Err(unexpected_reply("snapshot", &other)),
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

// A snapshot can include terminal contents and startup commands. Never dump a
// response into a diagnostic, even when it arrives out of sequence.
fn unexpected_reply(stage: &str, message: &ServerMsg) -> String {
    let kind = match message {
        ServerMsg::Welcome { .. } => "welcome",
        ServerMsg::Snapshot(_) => "snapshot",
        ServerMsg::View(_) => "view",
        ServerMsg::Pane(_) => "pane",
        ServerMsg::Toast(_) => "toast",
        ServerMsg::Status(_) => "status",
        ServerMsg::Detached { .. } => "detached",
        ServerMsg::Fatal { .. } => "fatal",
    };
    format!("unexpected {stage} reply: {kind}")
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

fn control_request(paths: &Paths, kind: ClientKind) -> Result<Option<ServerMsg>, ConnectError> {
    let conn = connect_existing(paths)?;
    conn.set_recv_timeout(Some(CONTROL_TIMEOUT));
    let mut reader = conn.reader();
    conn.send(&ClientMsg::Hello(make_hello(kind)))
        .map_err(ConnectError::Other)?;
    read_control_reply(&mut reader)
}

fn read_control_reply(reader: &mut impl io::BufRead) -> Result<Option<ServerMsg>, ConnectError> {
    match read_frame_sync(reader) {
        Ok(ServerMsg::Fatal { message, .. }) => Err(ConnectError::Other(message)),
        Ok(message) => Ok(Some(message)),
        Err(FrameError::Eof) => Ok(None),
        Err(error) => Err(ConnectError::Other(describe_frame_error(error))),
    }
}

/// Requests status information (`fram ls`).
pub fn request_status(paths: &Paths) -> Result<StatusInfo, ConnectError> {
    match control_request(paths, ClientKind::Status)? {
        Some(ServerMsg::Status(info)) => Ok(*info),
        Some(other) => Err(ConnectError::Other(unexpected_reply("status", &other))),
        None => Err(ConnectError::Other(
            "server closed the connection".to_string(),
        )),
    }
}

/// Asks the server to shut down (`fram kill`).
pub fn request_kill(paths: &Paths) -> Result<(), ConnectError> {
    match control_request(paths, ClientKind::Kill)? {
        // The server may close the connection right after shutting down.
        Some(ServerMsg::Detached { .. }) | None => Ok(()),
        Some(other) => Err(ConnectError::Other(unexpected_reply("kill", &other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_reply_omits_payload() {
        let reply = ServerMsg::Welcome {
            protocol: PROTOCOL_VERSION,
            version: "private data".repeat(1000),
            session: 42,
        };
        assert_eq!(
            unexpected_reply("status", &reply),
            "unexpected status reply: welcome"
        );
    }

    #[test]
    fn control_eof_is_distinct_from_truncated_and_fatal_replies() {
        assert_eq!(read_control_reply(&mut io::empty()), Ok(None));
        assert!(read_control_reply(&mut &b"{\"t\":"[..]).is_err());
        let fatal = ServerMsg::Fatal {
            code: crate::protocol::ErrorCode::BadRequest,
            message: "request rejected".into(),
        };
        let bytes = crate::protocol::encode_frame(&fatal).unwrap();
        assert_eq!(
            read_control_reply(&mut bytes.as_slice()),
            Err(ConnectError::Other("request rejected".into()))
        );
    }
}
