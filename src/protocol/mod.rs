//! Versioned client/server protocol.
//!
//! The transport is a byte stream (Unix socket or Windows named pipe) carrying newline-delimited
//! JSON frames: every frame is one compact JSON value followed by `\n`. Frames are rejected
//! before the whole frame is buffered when they exceed the applicable limit: [`MAX_FRAME_BYTES`]
//! for server-to-client frames, [`MAX_HANDSHAKE_FRAME_BYTES`] for the client `Hello` and
//! [`MAX_CLIENT_FRAME_BYTES`] for subsequent client-to-server frames.

use std::error::Error;
use std::fmt;
use std::io::{self, BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::config::Config;
use crate::layout::LayoutSnapshot;
use crate::model::{Axis, Dir, Edge, PaneId, PersistedState, Pos, TabId, WorkspaceId};

/// Protocol version negotiated in the `Hello`/`Welcome` handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum size of a single server -> client frame, including the trailing newline.
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Maximum size of the initial `Hello` frame sent by a client, including the trailing newline.
pub const MAX_HANDSHAKE_FRAME_BYTES: usize = 64 * 1024;

/// Maximum size of a client -> server frame after the handshake, including the trailing newline.
pub const MAX_CLIENT_FRAME_BYTES: usize = 1024 * 1024;

/// Attribute bits carried by [`CellWire`].
pub const ATTR_BOLD: u8 = 1;
pub const ATTR_ITALIC: u8 = 2;
pub const ATTR_UNDERLINE: u8 = 4;
pub const ATTR_DIM: u8 = 8;
pub const ATTR_STRIKE: u8 = 16;
pub const ATTR_REVERSE: u8 = 32;

/// Sentinel color value meaning "terminal default / transparent".
pub const DEFAULT_COLOR: u32 = 0xFFFF_FFFF;

/// Errors produced while encoding or decoding frames.
#[derive(Debug)]
pub enum FrameError {
    /// The peer closed the stream between frames.
    Eof,
    /// Underlying I/O error.
    Io(io::Error),
    /// A frame exceeded the reader's applicable size limit ([`MAX_FRAME_BYTES`],
    /// [`MAX_HANDSHAKE_FRAME_BYTES`] or [`MAX_CLIENT_FRAME_BYTES`]).
    TooLarge,
    /// The frame was not valid JSON for the expected type.
    Json(serde_json::Error),
    /// An empty line was received where a frame was expected.
    Empty,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Eof => write!(f, "connection closed"),
            FrameError::Io(e) => write!(f, "i/o error: {e}"),
            FrameError::TooLarge => write!(f, "frame exceeds the allowed size limit"),
            FrameError::Json(e) => write!(f, "invalid frame: {e}"),
            FrameError::Empty => write!(f, "empty frame"),
        }
    }
}

impl Error for FrameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            FrameError::Io(e) => Some(e),
            FrameError::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        FrameError::Io(error)
    }
}

impl From<serde_json::Error> for FrameError {
    fn from(error: serde_json::Error) -> Self {
        FrameError::Json(error)
    }
}

/// Converts a [`FrameError`] into an `io::Error` for writers.
fn frame_error_to_io(error: FrameError) -> io::Error {
    match error {
        FrameError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidData, other),
    }
}

/// Encodes `value` as a single NDJSON frame (compact JSON + `\n`).
pub fn encode_frame<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, FrameError> {
    encode_limited(value, MAX_FRAME_BYTES)
}

fn encode_limited<T: Serialize + ?Sized>(value: &T, limit: usize) -> Result<Vec<u8>, FrameError> {
    let mut out = serde_json::to_vec(value).map_err(FrameError::Json)?;
    out.push(b'\n');
    if out.len() > limit {
        return Err(FrameError::TooLarge);
    }
    Ok(out)
}

/// Validate the full wire representation before touching the connection.
pub fn write_client_frame(writer: &mut impl Write, message: &ClientMsg) -> Result<(), FrameError> {
    let limit = match message {
        ClientMsg::Hello(_) => MAX_HANDSHAKE_FRAME_BYTES,
        ClientMsg::Input(InputEvent::Paste { text }) if text.len() >= MAX_CLIENT_FRAME_BYTES => {
            return Err(FrameError::TooLarge);
        }
        _ => MAX_CLIENT_FRAME_BYTES,
    };
    let frame = encode_limited(message, limit)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Decodes one frame from `line` (a trailing `\n`/`\r` is ignored).
pub fn decode_frame<T: DeserializeOwned>(line: &[u8]) -> Result<T, FrameError> {
    let mut end = line.len();
    while end > 0 && matches!(line[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let trimmed = &line[..end];
    if trimmed.is_empty() {
        return Err(FrameError::Empty);
    }
    serde_json::from_slice(trimmed).map_err(FrameError::Json)
}

struct ReadStep {
    consumed: usize,
    complete: bool,
}

/// Scans the next buffered chunk into `buf` and decides what the reader loop should do.
///
/// This pure helper is shared by the blocking and async readers so both enforce identical limit
/// semantics: a frame whose bytes (including the trailing newline) exceed `max_bytes` is rejected
/// before more input is buffered. EOF completes a nonempty unterminated frame.
fn scan_chunk(
    buf: &mut Vec<u8>,
    available: &[u8],
    max_bytes: usize,
) -> Result<ReadStep, FrameError> {
    if available.is_empty() && buf.is_empty() {
        return Err(FrameError::Eof);
    }
    let newline = available.iter().position(|&b| b == b'\n');
    let consumed = newline.map_or(available.len(), |pos| pos + 1);
    if consumed > max_bytes.saturating_sub(buf.len()) {
        return Err(FrameError::TooLarge);
    }
    buf.extend_from_slice(&available[..consumed]);
    Ok(ReadStep {
        consumed,
        complete: newline.is_some() || available.is_empty(),
    })
}

/// Reads one frame from a blocking buffered reader using the default
/// [`MAX_FRAME_BYTES`] limit.
pub fn read_frame_sync<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: BufRead + ?Sized,
    T: DeserializeOwned,
{
    read_frame_sync_limited(reader, MAX_FRAME_BYTES)
}

/// Reads one frame from a blocking buffered reader without buffering more than `max_bytes`.
pub fn read_frame_sync_limited<R, T>(reader: &mut R, max_bytes: usize) -> Result<T, FrameError>
where
    R: BufRead + ?Sized,
    T: DeserializeOwned,
{
    let mut buf: Vec<u8> = Vec::new();

    loop {
        let step = {
            let available = match reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(FrameError::Io(error)),
            };
            scan_chunk(&mut buf, available, max_bytes)?
        };
        reader.consume(step.consumed);
        if step.complete {
            return decode_frame(&buf);
        }
    }
}

/// Writes one frame to a blocking writer and flushes it.
pub fn write_frame_sync<W, T>(writer: &mut W, value: &T) -> io::Result<()>
where
    W: Write + ?Sized,
    T: Serialize + ?Sized,
{
    let frame = encode_frame(value).map_err(frame_error_to_io)?;
    writer.write_all(&frame)?;
    writer.flush()
}

/// Async counterpart of [`read_frame_sync`], using the default [`MAX_FRAME_BYTES`] limit.
pub async fn read_frame_async<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: AsyncBufRead + Unpin + ?Sized,
    T: DeserializeOwned,
{
    read_frame_async_limited(reader, MAX_FRAME_BYTES).await
}

/// Async counterpart of [`read_frame_sync_limited`].
pub async fn read_frame_async_limited<R, T>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<T, FrameError>
where
    R: AsyncBufRead + Unpin + ?Sized,
    T: DeserializeOwned,
{
    let mut buf: Vec<u8> = Vec::new();

    loop {
        let step = {
            let available = match reader.fill_buf().await {
                Ok(chunk) => chunk,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(FrameError::Io(error)),
            };
            scan_chunk(&mut buf, available, max_bytes)?
        };
        reader.consume(step.consumed);
        if step.complete {
            return decode_frame(&buf);
        }
    }
}

/// Async counterpart of [`write_frame_sync`].
///
/// The returned future is `Send` whenever `T: Sync`, so it can be used from spawned tasks.
pub async fn write_frame_async<W, T>(writer: &mut W, value: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin + ?Sized,
    T: Serialize + ?Sized,
{
    let frame = encode_frame(value).map_err(frame_error_to_io)?;
    writer.write_all(&frame).await?;
    writer.flush().await
}

// ---------------------------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------------------------

/// Messages sent by the client to the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello(Hello),
    Input(InputEvent),
    Resize { cols: u16, rows: u16 },
    Command(Command),
    SetConfig(Box<Config>),
    ResyncPane { pane: PaneId },
    Detach,
}

/// First message of every connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub pid: u32,
    pub kind: ClientKind,
}

/// Role of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientKind {
    Attach { cols: u16, rows: u16 },
    Status,
    Kill,
}

/// Messages sent by the server to the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        protocol: u32,
        version: String,
        session: u64,
    },
    Snapshot(Box<Snapshot>),
    View(Box<SessionView>),
    Pane(Box<PaneDelta>),
    Toast(Toast),
    Status(Box<StatusInfo>),
    Detached {
        reason: DetachReason,
    },
    Fatal {
        code: ErrorCode,
        message: String,
    },
}

/// Complete initial state of an attached client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub view: SessionView,
    pub panes: Vec<PaneDelta>,
}

/// Client-visible view of the server state, including the computed layout geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionView {
    pub config: Config,
    pub config_warning: Option<String>,
    pub state: PersistedState,
    pub runtime: Vec<PaneRuntimeView>,
    /// Workspaces that currently have at least one live pane runtime, in workspace order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_workspaces: Vec<WorkspaceId>,
    pub focused: Option<PaneId>,
    #[serde(default)]
    pub layout: LayoutSnapshot,
}

/// Runtime-only information about a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRuntimeView {
    pub pane: PaneId,
    pub osc_title: Option<String>,
    pub exited: Option<ExitInfo>,
}

/// How a pane's shell ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitInfo {
    pub code: Option<u32>,
    pub signal: Option<String>,
}

/// Terminal screen update for one pane, as a full repaint or as changed rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneDelta {
    pub pane: PaneId,
    pub rev: u64,
    pub cols: u16,
    pub rows: u16,
    pub body: DeltaBody,
    pub cursor: CursorView,
    pub modes: PaneModes,
    pub display_offset: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeltaBody {
    Full { lines: Vec<LineView> },
    Partial { lines: Vec<LineUpdate> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineUpdate {
    pub row: u16,
    pub line: LineView,
}

/// One terminal row. `cells` has exactly `cols` entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineView {
    pub cells: Vec<CellWire>,
}

/// A single terminal cell: `(symbol, fg, bg, attrs)`.
///
/// * `symbol` — the grapheme rendered in this cell, or `""` for the trailing half of a wide
///   character (and other spacer cells).
/// * `fg` / `bg` — `0x00RRGGBB`, or [`DEFAULT_COLOR`] for the terminal default (transparent).
/// * `attrs` — bit flags [`ATTR_BOLD`], [`ATTR_ITALIC`], [`ATTR_UNDERLINE`], [`ATTR_DIM`],
///   [`ATTR_STRIKE`], [`ATTR_REVERSE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellWire(pub String, pub u32, pub u32, pub u8);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorView {
    pub row: u16,
    pub col: u16,
    pub visible: bool,
    pub shape: CursorShapeView,
}

impl Default for CursorView {
    fn default() -> Self {
        CursorView {
            row: 0,
            col: 0,
            visible: false,
            shape: CursorShapeView::Block,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorShapeView {
    #[default]
    Block,
    Underline,
    Beam,
    Hidden,
}

/// Terminal modes that influence input routing and rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PaneModes {
    pub mouse_reporting: MouseReporting,
    pub mouse_sgr: bool,
    pub mouse_utf8: bool,
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub app_cursor: bool,
    pub alternate_scroll: bool,
    pub focus_events: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MouseReporting {
    #[default]
    Off,
    Click,
    Drag,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButtonDto {
    Left,
    Middle,
    Right,
}

/// Input events forwarded from client to server.
///
/// Deviations from the original draft contract, required by serde:
/// * the internal tag is `e` instead of `t`, because `InputEvent` is nested inside the internally
///   tagged [`ClientMsg`] (which already uses `t`), and duplicate tag keys would serialize but
///   never deserialize;
/// * the focus variant is a struct variant (`{ focused: bool }`) because an internally tagged
///   newtype variant wrapping a primitive cannot be (de)serialized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "e", rename_all = "snake_case")]
pub enum InputEvent {
    Key(KeyChord),
    Mouse(MouseInput),
    Focus {
        focused: bool,
    },
    /// Text pasted from the client clipboard. An empty string is a paste request without text
    /// (for example an image-only clipboard); bracketed-paste-aware applications use it to read
    /// the clipboard themselves.
    Paste {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseInput {
    pub kind: MouseKindDto,
    pub button: Option<MouseButtonDto>,
    pub col: u16,
    pub row: u16,
    pub mods: Mods,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKindDto {
    Down,
    Up,
    Drag,
    Move,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

/// Keyboard modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

/// Platform-independent key code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", content = "v", rename_all = "snake_case")]
pub enum KeyCodeDto {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Esc,
    Delete,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
    Unknown,
}

/// A key press together with its modifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyChord {
    pub code: KeyCodeDto,
    pub mods: Mods,
}

/// Severity of a toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastLevel {
    Info,
    Warn,
    Error,
}

/// Transient notification shown by the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toast {
    pub level: ToastLevel,
    pub message: String,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// High-level commands. Workspace, tab, pane, split and floating-pane commands are executed by
/// the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "c", rename_all = "snake_case")]
pub enum Command {
    AddWorkspace {
        name: Option<String>,
        path: String,
    },
    RemoveWorkspace {
        workspace: WorkspaceId,
    },
    RenameWorkspace {
        workspace: WorkspaceId,
        name: String,
    },
    SelectWorkspace {
        workspace: WorkspaceId,
    },
    MoveWorkspace {
        workspace: WorkspaceId,
        dir: Dir,
    },
    StopWorkspaceSessions {
        workspace: WorkspaceId,
    },
    NewTab {
        workspace: Option<WorkspaceId>,
        cwd: Option<String>,
    },
    CloseTab {
        tab: TabId,
    },
    SelectTab {
        tab: TabId,
    },
    RenameTab {
        tab: TabId,
        title: Option<String>,
    },
    MoveTab {
        tab: TabId,
        dir: Dir,
    },
    SplitPane {
        pane: Option<PaneId>,
        axis: Axis,
        cwd: Option<String>,
    },
    ClosePane {
        pane: PaneId,
    },
    FocusPane {
        pane: Option<PaneId>,
    },
    FocusDir {
        dir: Dir,
    },
    RenamePane {
        pane: PaneId,
        title: Option<String>,
    },
    SetStartupCommand {
        pane: PaneId,
        command: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero_u32")]
        delay_ms: u32,
    },
    RestartPane {
        pane: PaneId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_startup: bool,
    },
    RestartTab {
        tab: TabId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_startup: bool,
    },
    NewFloating {
        workspace: Option<WorkspaceId>,
        at: Option<Pos>,
        cwd: Option<String>,
    },
    MakeFloating {
        pane: PaneId,
        at: Option<Pos>,
    },
    TileBack {
        pane: PaneId,
        zone: Option<Edge>,
    },
    ZoomPane {
        pane: PaneId,
    },
    SetFloatingMinimized {
        pane: PaneId,
        minimized: bool,
    },
    Detach,
    Quit,
}

/// Why the server detached a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachReason {
    ClientRequest,
    Shutdown,
    Killed,
    Replaced,
}

/// Machine-readable error code of a [`ServerMsg::Fatal`] response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ProtocolMismatch,
    AlreadyAttached,
    BadRequest,
    Internal,
}

/// Reply to a `Status` request (used by `fram ls`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub pid: u32,
    pub version: String,
    pub protocol: u32,
    pub uptime_secs: u64,
    pub attached: Option<AttachedInfo>,
    pub workspaces: Vec<WorkspaceStatus>,
    pub state_path: String,
    pub log_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedInfo {
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceStatus {
    pub name: String,
    pub path: String,
    pub active: bool,
    pub active_tab: Option<String>,
    pub tabs: usize,
    pub panes: Vec<PaneStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStatus {
    pub id: PaneId,
    pub title: String,
    pub cwd: String,
    pub floating: bool,
    pub exited: bool,
    pub pid: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn encode_appends_newline_and_is_compact() {
        let frame = encode_frame(&ClientMsg::Resize { cols: 80, rows: 24 }).expect("encode");

        assert_eq!(frame, b"{\"t\":\"resize\",\"cols\":80,\"rows\":24}\n");
    }

    #[test]
    fn decode_trims_trailing_newlines() {
        let msg: ClientMsg = decode_frame(b"{\"t\":\"detach\"}\r\n").expect("decode");

        assert_eq!(msg, ClientMsg::Detach);
    }

    #[test]
    fn decode_empty_line_is_empty_error() {
        assert!(matches!(
            decode_frame::<ClientMsg>(b"\n"),
            Err(FrameError::Empty)
        ));
        assert!(matches!(
            decode_frame::<ClientMsg>(b""),
            Err(FrameError::Empty)
        ));
    }

    #[test]
    fn decode_invalid_json_is_json_error() {
        assert!(matches!(
            decode_frame::<ClientMsg>(b"{not json}\n"),
            Err(FrameError::Json(_))
        ));
    }

    #[test]
    fn sync_roundtrip_multiple_frames() {
        let mut wire = Vec::new();
        let first = ClientMsg::Resize { cols: 50, rows: 12 };
        let second = ClientMsg::Detach;
        write_frame_sync(&mut wire, &first).expect("write first");
        write_frame_sync(&mut wire, &second).expect("write second");

        let mut reader = BufReader::new(&wire[..]);
        let got_first: ClientMsg = read_frame_sync(&mut reader).expect("read first");
        let got_second: ClientMsg = read_frame_sync(&mut reader).expect("read second");
        let eof = read_frame_sync::<_, ClientMsg>(&mut reader);

        assert_eq!(got_first, first);
        assert_eq!(got_second, second);
        assert!(matches!(eof, Err(FrameError::Eof)));
    }

    #[test]
    fn sync_reads_frame_without_trailing_newline_at_eof() {
        let mut reader = BufReader::new(&b"{\"t\":\"detach\"}"[..]);

        let msg: ClientMsg = read_frame_sync(&mut reader).expect("decode frame at eof");

        assert_eq!(msg, ClientMsg::Detach);
    }

    #[test]
    fn sync_frame_without_newline_smaller_than_limit_is_not_too_large() {
        let mut payload = vec![b' '; 16];
        payload.extend_from_slice(b"{\"t\":\"detach\"}");
        let mut reader = BufReader::new(&payload[..]);

        let msg: ClientMsg = read_frame_sync(&mut reader).expect("decode");

        assert_eq!(msg, ClientMsg::Detach);
    }

    #[test]
    fn client_writer_checks_escaped_frames_before_writing() {
        for limit in [MAX_HANDSHAKE_FRAME_BYTES, MAX_CLIENT_FRAME_BYTES] {
            let message = |padding| {
                let text = format!("🦀Я\"\n{}", "a".repeat(padding));
                if limit == MAX_HANDSHAKE_FRAME_BYTES {
                    ClientMsg::Hello(Hello {
                        protocol: PROTOCOL_VERSION,
                        version: text,
                        pid: 42,
                        kind: ClientKind::Status,
                    })
                } else {
                    ClientMsg::Input(InputEvent::Paste { text })
                }
            };
            let overhead = encode_frame(&message(0)).unwrap().len();
            for size in [limit - 1, limit, limit + 1] {
                let mut wire = Vec::new();
                let msg = message(size - overhead);
                let result = write_client_frame(&mut wire, &msg);
                if size > limit {
                    assert!(matches!(result, Err(FrameError::TooLarge)));
                    assert!(wire.is_empty());
                    write_client_frame(&mut wire, &ClientMsg::Detach).unwrap();
                    assert_eq!(decode_frame::<ClientMsg>(&wire).unwrap(), ClientMsg::Detach);
                } else {
                    result.unwrap();
                    assert_eq!(wire.len(), size);
                    assert_eq!(wire.last(), Some(&b'\n'));
                    assert_eq!(decode_frame::<ClientMsg>(&wire).unwrap(), msg);
                }
            }
        }
    }

    #[test]
    fn wire_shape_of_representative_messages() {
        let hello = ClientMsg::Hello(Hello {
            protocol: PROTOCOL_VERSION,
            version: "0.1.0".to_string(),
            pid: 42,
            kind: ClientKind::Attach { cols: 80, rows: 24 },
        });
        assert_eq!(
            serde_json::to_value(&hello).expect("json"),
            serde_json::json!({
                "t": "hello",
                "protocol": 1,
                "version": "0.1.0",
                "pid": 42,
                "kind": { "kind": "attach", "cols": 80, "rows": 24 }
            })
        );

        let key = ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::Char('a'),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        }));
        assert_eq!(
            serde_json::to_value(&key).expect("json"),
            serde_json::json!({
                "t": "input",
                "e": "key",
                "code": { "k": "char", "v": "a" },
                "mods": { "shift": false, "ctrl": true, "alt": false, "super_key": false }
            })
        );

        let focus = ClientMsg::Input(InputEvent::Focus { focused: true });
        assert_eq!(
            serde_json::to_value(&focus).expect("json"),
            serde_json::json!({ "t": "input", "e": "focus", "focused": true })
        );

        let quit = ClientMsg::Command(Command::Quit);
        assert_eq!(
            serde_json::to_value(&quit).expect("json"),
            serde_json::json!({ "t": "command", "c": "quit" })
        );

        for msg in [hello, key, focus, quit] {
            let frame = encode_frame(&msg).expect("encode");
            let decoded: ClientMsg = decode_frame(&frame).expect("decode");
            assert_eq!(decoded, msg);
        }
    }

    fn sample_delta() -> PaneDelta {
        PaneDelta {
            pane: 1,
            rev: 2,
            cols: 2,
            rows: 1,
            body: DeltaBody::Full {
                lines: vec![LineView {
                    cells: vec![CellWire("a".to_string(), 1, 2, 0), blank_cell()],
                }],
            },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        }
    }

    fn blank_cell() -> CellWire {
        CellWire(" ".to_string(), 0, 0, 0)
    }

    #[test]
    fn pane_delta_roundtrips_without_selection_flag() {
        let delta = sample_delta();
        let value = serde_json::to_value(&delta).expect("json");
        assert!(value.get("has_selection").is_none());
        let decoded: PaneDelta = serde_json::from_value(value).expect("decode");
        assert_eq!(decoded, delta);
    }
}
