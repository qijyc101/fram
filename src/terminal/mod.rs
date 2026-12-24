//! Pane runtime: PTY process + alacritty terminal emulator.
//!
//! [`spawn_pane`] starts a shell inside a portable PTY, wires up reader/writer/waiter threads and
//! creates a [`Term`](alacritty_terminal::term::Term) that consumes the PTY output. Asynchronous
//! notifications (output, exit, title changes, terminal replies) are delivered through one
//! bounded [`PaneEvent`] channel; PTY threads use `blocking_send` for backpressure while the
//! terminal listener inside the parser uses non-blocking `try_send`. Screen extraction lives in
//! [`extract`].

pub mod extract;
#[cfg(any(windows, test))]
pub(crate) mod grapheme;
pub mod osc7;

use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{Config as TermConfig, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::model::PaneId;
use crate::protocol::{CursorView, ExitInfo, MouseInput, PaneModes};

/// Smallest supported terminal width in cells.
pub const MIN_COLS: u16 = 2;
/// Smallest supported terminal height in cells.
pub const MIN_ROWS: u16 = 1;
/// Largest supported terminal width in cells.
pub const MAX_COLS: u16 = 1024;
/// Largest supported terminal height in cells.
pub const MAX_ROWS: u16 = 512;
/// Initial width used before a client attaches.
pub const DEFAULT_COLS: u16 = 80;
/// Initial height used before a client attaches.
pub const DEFAULT_ROWS: u16 = 24;
/// Capacity of the shared bounded pane event queue.
pub const PANE_EVENT_QUEUE_CAPACITY: usize = 256;
/// Capacity of a pane's bounded PTY input queue.
pub const PTY_INPUT_QUEUE_CAPACITY: usize = 1024;
const PTY_INPUT_BYTES: usize = 4 * 1024 * 1024;

const SCROLLBACK_LINES: usize = 10_000;
const READ_BUFFER_BYTES: usize = 32 * 1024;
const CELL_WIDTH_PX: u16 = 8;
const CELL_HEIGHT_PX: u16 = 16;
const TERM_NAME: &str = "xterm-256color";
const COLORTERM_VALUE: &str = "truecolor";
const TERM_PROGRAM_VALUE: &str = "fram";
const FRAM_ENV_VALUE: &str = "1";

static THREAD_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Clamps requested screen dimensions into the supported `MIN..=MAX` range.
pub fn clamp_screen_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(MIN_COLS, MAX_COLS),
        rows.clamp(MIN_ROWS, MAX_ROWS),
    )
}

/// Terminal dimensions for alacritty's [`Dimensions`] trait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for PaneSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Exit status of a pane's child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitStatusInfo {
    pub code: Option<u32>,
    pub signal: Option<String>,
}

/// Everything a pane runtime reports back to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneEvent {
    /// Raw bytes read from the PTY.
    Output {
        pane: PaneId,
        generation: u64,
        bytes: Vec<u8>,
    },
    /// The child process exited.
    Exited {
        pane: PaneId,
        generation: u64,
        status: ExitStatusInfo,
    },
    /// Writing input to the PTY failed; the writer thread stopped.
    WriteFailed {
        pane: PaneId,
        generation: u64,
        message: String,
    },
    /// OSC title change (`None` when the title was reset).
    Title {
        pane: PaneId,
        generation: u64,
        title: Option<String>,
    },
    /// Bytes the terminal wants to send back to the PTY (device attributes, color replies, ...).
    PtyWrite {
        pane: PaneId,
        generation: u64,
        bytes: Vec<u8>,
    },
    /// OSC 52 clipboard store requested by the pane application. On Windows the server writes
    /// this text to the system clipboard; the text is never logged.
    ClipboardStore {
        pane: PaneId,
        generation: u64,
        text: String,
    },
}

/// alacritty event listener that forwards terminal events into the pane event channel.
pub struct TermListener {
    pane: PaneId,
    generation: u64,
    tx: mpsc::Sender<PaneEvent>,
    /// Shared `(cols, rows)` of the pane, updated on resize.
    size_shared: Arc<Mutex<(u16, u16)>>,
}

impl TermListener {
    /// Forwards a terminal event without ever blocking the parser; dropped when the queue is full
    /// or the receiver is gone.
    fn emit(&self, event: PaneEvent) {
        match self.tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::debug!(
                    pane = self.pane,
                    "pane event queue full; terminal event dropped"
                );
            }
            Err(TrySendError::Closed(_)) => {
                tracing::debug!(pane = self.pane, "pane event receiver is gone");
            }
        }
    }

    fn current_size(&self) -> (u16, u16) {
        match self.size_shared.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }
}

impl EventListener for TermListener {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::Title(title) => {
                self.emit(PaneEvent::Title {
                    pane: self.pane,
                    generation: self.generation,
                    title: Some(title),
                });
            }
            TermEvent::ResetTitle => {
                self.emit(PaneEvent::Title {
                    pane: self.pane,
                    generation: self.generation,
                    title: None,
                });
            }
            TermEvent::PtyWrite(text) => {
                self.emit(PaneEvent::PtyWrite {
                    pane: self.pane,
                    generation: self.generation,
                    bytes: text.into_bytes(),
                });
            }
            TermEvent::ColorRequest(index, formatter) => {
                let rgb = default_rgb_for_request(index);
                let reply = formatter(rgb);
                self.emit(PaneEvent::PtyWrite {
                    pane: self.pane,
                    generation: self.generation,
                    bytes: reply.into_bytes(),
                });
            }
            TermEvent::TextAreaSizeRequest(formatter) => {
                let (cols, rows) = self.current_size();
                let reply = formatter(WindowSize {
                    num_lines: rows,
                    num_cols: cols,
                    cell_width: CELL_WIDTH_PX,
                    cell_height: CELL_HEIGHT_PX,
                });
                self.emit(PaneEvent::PtyWrite {
                    pane: self.pane,
                    generation: self.generation,
                    bytes: reply.into_bytes(),
                });
            }
            TermEvent::ClipboardStore(_kind, text) => {
                self.emit(PaneEvent::ClipboardStore {
                    pane: self.pane,
                    generation: self.generation,
                    text,
                });
            }
            // Bell, Wakeup, cursor blinking, mouse cursor, clipboard load (disabled), exit:
            // nothing to do.
            _ => {}
        }
    }
}

fn default_rgb_for_request(index: usize) -> Rgb {
    match index {
        256 => extract::rgb_from_u32(extract::DEFAULT_FG),
        257 => extract::rgb_from_u32(extract::DEFAULT_BG),
        258 => extract::rgb_from_u32(extract::DEFAULT_CURSOR),
        0..=255 => extract::rgb_from_u32(extract::xterm_256(index as u8)),
        _ => extract::rgb_from_u32(extract::DEFAULT_FG),
    }
}

/// Description of a pane process to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub pane: PaneId,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// Errors returned by [`spawn_pane`].
#[derive(Debug)]
pub enum PaneError {
    OpenPty(String),
    Spawn(String),
    Reader(String),
    Writer(String),
    Waiter(String),
}

impl std::fmt::Display for PaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PaneError::OpenPty(e) => write!(f, "failed to open pty: {e}"),
            PaneError::Spawn(e) => write!(f, "failed to spawn shell: {e}"),
            PaneError::Reader(e) => write!(f, "failed to start pty reader: {e}"),
            PaneError::Writer(e) => write!(f, "failed to start pty writer: {e}"),
            PaneError::Waiter(e) => write!(f, "failed to start pty waiter: {e}"),
        }
    }
}

impl std::error::Error for PaneError {}

/// A running pane: child process, PTY handles and the terminal emulator.
pub struct PaneRuntime {
    pub pane: PaneId,
    pub generation: u64,
    pub term: Term<TermListener>,
    pub parser: Processor,
    pub master: Box<dyn MasterPty + Send>,
    pub killer: Box<dyn ChildKiller + Send + Sync>,
    pub pid: Option<u32>,
    writer_tx: InputQueue,
    /// Current `(cols, rows)`.
    pub size: (u16, u16),
    pub sent_rev: u64,
    pub last_cursor: CursorView,
    pub last_modes: PaneModes,
    pub last_offset: u32,
    pub last_selection: bool,
    pub osc_title: Option<String>,
    pub cwd: PathBuf,
    /// Portable OSC 7 working-directory sniffer fed with every PTY output chunk.
    pub osc7: osc7::Osc7Sniffer,
    #[cfg(windows)]
    conpty_wheel: ConptyWheel,
    pub exited: Option<ExitInfo>,
    /// Deadline of a pending synchronized update (DCS 2026), if any.
    pub sync_deadline: Option<Instant>,
    /// Deadline for which a flush timer was already scheduled by the server.
    pub sync_scheduled: Option<Instant>,
    /// Set when a previously computed delta could not be queued; the next delta is forced full.
    pub force_full: bool,
    size_shared: Arc<Mutex<(u16, u16)>>,
}

/// ConPTY can hide native console mouse capture and the alternate screen from the
/// outer emulator. Codex for Windows probes these modes together during startup.
/// This is a compatibility hint, not a mouse enable sequence. Stop inferring capture
/// when the application produces real scrollback (inline mode) or ends the session.
#[cfg(windows)]
#[derive(Default)]
struct ConptyWheel {
    matched: usize,
    active: bool,
}

#[cfg(windows)]
impl ConptyWheel {
    fn observe(&mut self, bytes: &[u8], bracketed_paste: bool, history_grew: bool) {
        const PROBE: &[u8] = b"\x1b[?2004$p\x1b[?9001$p";
        if !bracketed_paste {
            *self = Self::default();
            return;
        }
        if !self.active {
            for &byte in bytes {
                if byte == PROBE[self.matched] {
                    self.matched += 1;
                    if self.matched == PROBE.len() {
                        self.matched = 0;
                        self.active = true;
                        break;
                    }
                } else {
                    self.matched = usize::from(byte == PROBE[0]);
                }
            }
        }
        if history_grew {
            self.active = false;
        }
    }

    fn for_event(&self, mut modes: PaneModes, event: &MouseInput) -> PaneModes {
        use crate::protocol::{MouseKindDto, MouseReporting};
        if self.active
            && modes.mouse_reporting == MouseReporting::Off
            && !event.mods.alt
            && matches!(event.kind, MouseKindDto::WheelUp | MouseKindDto::WheelDown)
        {
            modes.mouse_reporting = MouseReporting::Click;
            modes.mouse_sgr = true;
        }
        modes
    }
}

impl PaneRuntime {
    /// Queues input bytes for the PTY writer thread.
    pub fn write_input(&self, bytes: &[u8]) -> Result<(), InputError> {
        self.writer_tx.enqueue(bytes)
    }

    /// Resizes both the terminal emulator and the PTY.
    ///
    /// Returns `Ok(true)` when the size actually changed.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<bool, String> {
        let (cols, rows) = clamp_screen_size(cols, rows);
        if (cols, rows) == self.size {
            return Ok(false);
        }

        // Resize the PTY first so that a PTY failure leaves the cached size and the emulator
        // grid consistent.
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("pty resize failed: {e}"))?;
        self.term.resize(PaneSize {
            cols: cols as usize,
            rows: rows as usize,
        });
        self.size = (cols, rows);
        match self.size_shared.lock() {
            Ok(mut guard) => *guard = (cols, rows),
            Err(poisoned) => *poisoned.into_inner() = (cols, rows),
        }
        Ok(true)
    }

    /// Feeds PTY output into the terminal emulator.
    pub fn feed(&mut self, bytes: &[u8]) {
        #[cfg(windows)]
        let history_before = self.term.grid().history_size();
        #[cfg(windows)]
        grapheme::advance(&mut self.term, &mut self.parser, bytes);
        #[cfg(not(windows))]
        self.parser.advance(&mut self.term, bytes);
        #[cfg(windows)]
        self.conpty_wheel.observe(
            bytes,
            self.bracketed_paste(),
            self.term.grid().history_size() > history_before,
        );
        self.sync_deadline = if self.parser.sync_bytes_count() > 0 {
            self.parser.sync_timeout().sync_timeout()
        } else {
            None
        };
    }

    /// Returns and clears the pending synchronized-update deadline.
    pub fn take_sync_deadline(&mut self) -> Option<Instant> {
        self.sync_deadline.take()
    }

    /// Returns `true` while a synchronized update (DEC 2026) is buffering output.
    pub fn sync_pending(&self) -> bool {
        self.parser.sync_bytes_count() > 0
    }

    /// Ends a pending synchronized update, applying all buffered bytes.
    pub fn flush_sync(&mut self) {
        if self.parser.sync_bytes_count() > 0 {
            #[cfg(windows)]
            grapheme::stop_sync(&mut self.term, &mut self.parser);
            #[cfg(not(windows))]
            self.parser.stop_sync(&mut self.term);
        }
        self.sync_deadline = None;
        self.sync_scheduled = None;
    }

    /// Whether the application enabled application cursor keys (DECCKM).
    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether the application asked for focus in/out events (DECSET 1004).
    pub fn focus_events(&self) -> bool {
        self.term.mode().contains(TermMode::FOCUS_IN_OUT)
    }

    /// Whether the application enabled bracketed paste mode (DECSET 2004).
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Whether the inner application enabled kitty keyboard protocol disambiguation
    /// (`CSI > 1 u`, or all-keys-as-escapes `CSI > 8 u`), in which modified keys like
    /// `Shift+Enter` are encoded as `CSI u` sequences.
    pub fn keyboard_disambiguate(&self) -> bool {
        let mode = *self.term.mode();
        mode.contains(TermMode::DISAMBIGUATE_ESC_CODES)
            || mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
    }

    /// Current terminal modes as sent to clients (mouse reporting, alt screen, ...).
    pub fn modes(&self) -> PaneModes {
        extract::modes_from_flags(*self.term.mode())
    }

    /// Input-only fallback. Do not advertise mouse capture to the client for clicks or drags.
    pub(crate) fn mouse_modes(&self, event: &MouseInput) -> PaneModes {
        let modes = self.modes();
        #[cfg(windows)]
        if self.display_offset() == 0 {
            return self.conpty_wheel.for_event(modes, event);
        }
        #[cfg(not(windows))]
        let _ = event;
        modes
    }

    /// Whether the alternate screen buffer is active (DECSET 47/1047/1049).
    pub fn in_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Current scrollback display offset (lines scrolled up from the bottom).
    pub fn display_offset(&self) -> u32 {
        self.term.grid().display_offset() as u32
    }

    /// Scrolls the viewport through scrollback history by `delta` lines (positive scrolls up).
    pub fn scroll_display(&mut self, delta: i32) {
        self.term
            .scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
    }

    /// Converts zero-based content-local viewport coordinates into a clamped grid point.
    ///
    /// The grid point accounts for the current scrollback display offset so selections made while
    /// scrolled back refer to the visible history lines.
    pub fn grid_point(&self, col: u16, row: u16) -> Point {
        let last_col = usize::from(self.size.0.max(1)) - 1;
        let last_row = i32::from(self.size.1.max(1)) - 1;
        let column = Column(usize::from(col).min(last_col));
        let screen_row = i32::from(row).clamp(0, last_row);
        let display_offset = self.term.grid().display_offset() as i32;
        Point::new(Line(screen_row - display_offset), column)
    }

    /// Sets a simple linear selection between two content-local viewport points.
    pub fn set_selection(&mut self, anchor: (u16, u16), end: (u16, u16)) {
        let a = self.grid_point(anchor.0, anchor.1);
        let b = self.grid_point(end.0, end.1);
        let (start, finish) = if a <= b { (a, b) } else { (b, a) };
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(finish, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Clears any active text selection. Returns `true` when one was present.
    pub fn clear_selection(&mut self) -> bool {
        self.term.selection.take().is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    Full,
    Closed,
    ByteLimit,
}

struct InputPacket {
    bytes: Vec<u8>,
    // Keep the reservation through write and flush, including when the PTY stalls.
    _budget: OwnedSemaphorePermit,
}

#[derive(Clone)]
struct InputQueue {
    tx: mpsc::Sender<InputPacket>,
    budget: Arc<Semaphore>,
}

impl InputQueue {
    fn new(capacity: usize, byte_limit: usize) -> (Self, mpsc::Receiver<InputPacket>) {
        let (tx, rx) = mpsc::channel(capacity);
        (
            Self {
                tx,
                budget: Arc::new(Semaphore::new(byte_limit)),
            },
            rx,
        )
    }

    fn enqueue(&self, bytes: &[u8]) -> Result<(), InputError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let slot = self.tx.try_reserve().map_err(|error| match error {
            TrySendError::Full(_) => InputError::Full,
            TrySendError::Closed(_) => InputError::Closed,
        })?;
        let count = u32::try_from(bytes.len()).map_err(|_| InputError::ByteLimit)?;
        let budget = self
            .budget
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| InputError::ByteLimit)?;
        slot.send(InputPacket {
            bytes: bytes.to_vec(),
            _budget: budget,
        });
        Ok(())
    }
}

/// Slot shared between the spawner and the waiter thread so a failed thread spawn can still
/// retrieve, kill and reap the child.
type ChildSlot = Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>;

/// Terminates and reaps a child process whose pane setup failed after spawning.
fn terminate_child(child: &mut (dyn Child + Send + Sync)) {
    if let Err(error) = child.kill() {
        tracing::debug!(error = %error, "failed to kill pane child after setup error");
    }
    if let Err(error) = child.wait() {
        tracing::debug!(error = %error, "failed to reap pane child after setup error");
    }
}

/// Spawns a pane: opens a PTY, starts `spec.program`, and creates the terminal emulator.
pub fn spawn_pane(
    spec: SpawnSpec,
    size: (u16, u16),
    generation: u64,
    tx: mpsc::Sender<PaneEvent>,
) -> Result<PaneRuntime, PaneError> {
    let (cols, rows) = clamp_screen_size(size.0, size.1);
    let pty_size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(pty_size)
        .map_err(|e| PaneError::OpenPty(e.to_string()))?;

    let mut command = CommandBuilder::new(spec.program.as_str());
    for arg in &spec.args {
        command.arg(arg.as_str());
    }
    command.cwd(&spec.cwd);
    command.env("TERM", TERM_NAME);
    command.env("COLORTERM", COLORTERM_VALUE);
    command.env("TERM_PROGRAM", TERM_PROGRAM_VALUE);
    command.env("FRAM", FRAM_ENV_VALUE);

    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| PaneError::Spawn(e.to_string()))?;
    // Closing the slave side makes the reader observe EOF once the child exits.
    drop(pair.slave);

    let pid = child.process_id();
    let killer = child.clone_killer();
    let mut reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(e) => {
            terminate_child(&mut *child);
            return Err(PaneError::Reader(e.to_string()));
        }
    };
    let mut writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(e) => {
            drop(reader);
            terminate_child(&mut *child);
            return Err(PaneError::Writer(e.to_string()));
        }
    };

    let pane = spec.pane;

    let (writer_tx, mut writer_rx) = InputQueue::new(PTY_INPUT_QUEUE_CAPACITY, PTY_INPUT_BYTES);
    #[cfg(windows)]
    let mut initial_writer = Some(writer_tx.clone());

    // Reader thread: PTY output -> PaneEvent::Output.
    let reader_tx = tx.clone();
    let reader_name = thread_name("pty-read", pane);
    if let Err(e) = std::thread::Builder::new()
        .name(reader_name)
        .spawn(move || {
            let mut buf = vec![0u8; READ_BUFFER_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let output = &buf[..n];
                        // portable-pty requests cursor inheritance. A fresh grid starts at 1,1.
                        // Answer ConPTY's opening query even when the core is busy replacing
                        // this pane: closing the pseudoconsole can block awaiting the reply.
                        #[cfg(windows)]
                        let output = match (initial_writer.take(), output.strip_prefix(b"\x1b[6n"))
                        {
                            (Some(tx), Some(rest)) => {
                                if let Err(reason) = tx.enqueue(b"\x1b[1;1R") {
                                    tracing::warn!(
                                        pane,
                                        ?reason,
                                        "could not queue initial cursor reply"
                                    );
                                }
                                rest
                            }
                            _ => output,
                        };
                        if output.is_empty() {
                            continue;
                        }
                        let bytes = output.to_vec();
                        if reader_tx
                            .blocking_send(PaneEvent::Output {
                                pane,
                                generation,
                                bytes,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        tracing::debug!(pane, error = %e, "pty read ended");
                        break;
                    }
                }
            }
        })
    {
        drop(writer);
        terminate_child(&mut *child);
        return Err(PaneError::Reader(e.to_string()));
    }

    // Writer thread: channel -> PTY input.
    let writer_events = tx.clone();
    let writer_name = thread_name("pty-write", pane);
    if let Err(e) = std::thread::Builder::new()
        .name(writer_name)
        .spawn(move || {
            while let Some(packet) = writer_rx.blocking_recv() {
                let result = writer
                    .write_all(&packet.bytes)
                    .and_then(|()| writer.flush());
                drop(packet);
                if let Err(e) = result {
                    drop(writer_rx);
                    let _ = writer_events.blocking_send(PaneEvent::WriteFailed {
                        pane,
                        generation,
                        message: e.to_string(),
                    });
                    break;
                }
            }
        })
    {
        terminate_child(&mut *child);
        return Err(PaneError::Writer(e.to_string()));
    }

    // Waiter thread: child exit -> PaneEvent::Exited. The child is kept in a shared slot until
    // the thread starts so a failed thread spawn can still kill and reap it.
    let waiter_tx = tx.clone();
    let waiter_name = thread_name("pty-wait", pane);
    let waiter_child: ChildSlot = Arc::new(Mutex::new(Some(child)));
    let child_slot = Arc::clone(&waiter_child);
    if let Err(e) = std::thread::Builder::new()
        .name(waiter_name)
        .spawn(move || {
            let child = match child_slot.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let Some(mut child) = child else {
                return;
            };
            let status = match child.wait() {
                Ok(status) => ExitStatusInfo {
                    code: Some(status.exit_code()),
                    signal: status.signal().map(str::to_owned),
                },
                Err(e) => {
                    tracing::warn!(pane, error = %e, "failed to wait for pane shell");
                    ExitStatusInfo {
                        code: None,
                        signal: None,
                    }
                }
            };
            let _ = waiter_tx.blocking_send(PaneEvent::Exited {
                pane,
                generation,
                status,
            });
        })
    {
        let child = match waiter_child.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(mut child) = child {
            terminate_child(&mut *child);
        }
        return Err(PaneError::Waiter(e.to_string()));
    }

    let size_shared = Arc::new(Mutex::new((cols, rows)));
    let listener = TermListener {
        pane,
        generation,
        tx: tx.clone(),
        size_shared: Arc::clone(&size_shared),
    };
    let term_config = default_term_config();
    let term = Term::new(
        term_config,
        &PaneSize {
            cols: cols as usize,
            rows: rows as usize,
        },
        listener,
    );
    let parser = Processor::new();

    let runtime = PaneRuntime {
        pane,
        generation,
        term,
        parser,
        master: pair.master,
        killer,
        pid,
        writer_tx,
        size: (cols, rows),
        sent_rev: 0,
        last_cursor: CursorView::default(),
        last_modes: PaneModes::default(),
        last_offset: 0,
        last_selection: false,
        osc_title: None,
        cwd: spec.cwd,
        osc7: osc7::Osc7Sniffer::new(),
        #[cfg(windows)]
        conpty_wheel: ConptyWheel::default(),
        exited: None,
        sync_deadline: None,
        sync_scheduled: None,
        force_full: false,
        size_shared,
    };

    Ok(runtime)
}

fn default_term_config() -> TermConfig {
    TermConfig {
        scrolling_history: SCROLLBACK_LINES,
        osc52: default_osc52(),
        // Let inner applications enable the kitty keyboard protocol so keys such as
        // Shift+Enter can be forwarded unambiguously (alacritty tracks the push/pop stack).
        kitty_keyboard: true,
        ..TermConfig::default()
    }
}

/// OSC 52 policy for pane terminals.
///
/// On Windows, pane applications without their own clipboard integration (for example ttt) copy
/// through OSC 52 stores, which the server forwards to the system clipboard. OSC 52 load stays
/// disabled on every platform, and Unix keeps both store and load disabled (the outer terminal
/// handles clipboard integration there).
fn default_osc52() -> Osc52 {
    #[cfg(windows)]
    {
        Osc52::OnlyCopy
    }
    #[cfg(not(windows))]
    {
        Osc52::Disabled
    }
}

fn thread_name(prefix: &str, pane: PaneId) -> String {
    let unique = THREAD_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("fram-{prefix}-{pane}-{unique}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn conpty_probe_handles_chunk_boundaries_and_returns_to_local_scrollback() {
        let probe = b"\x1b[?2004$p\x1b[?9001$p";
        for split in 0..=probe.len() {
            let mut wheel = ConptyWheel::default();
            wheel.observe(b"\x1b[?2004h\x1b[?1004l", true, false);
            assert!(!wheel.active);
            wheel.observe(&probe[..split], true, false);
            wheel.observe(&probe[split..], true, false);
            assert!(wheel.active, "split at {split}");
            wheel.observe(b"\x1b]0;new title\x07", true, false);
            assert!(wheel.active);
            wheel.observe(b"\x1b[?2004l", false, false);
            assert!(!wheel.active);
        }
        let mut wheel = ConptyWheel::default();
        wheel.observe(b"\x1b[?9001$p", true, false);
        assert!(!wheel.active);
        wheel.observe(probe, true, false);
        wheel.observe(b"\r\n", true, true);
        assert!(!wheel.active, "inline output has its own scrollback");
    }

    #[cfg(windows)]
    #[test]
    fn conpty_fallback_only_forwards_vertical_wheel_in_the_focused_pane() {
        use crate::input::{Route, encode_mouse, route_mouse};
        use crate::layout::Hit;
        use crate::protocol::{Mods, MouseKindDto, MouseReporting};
        let wheel = ConptyWheel {
            active: true,
            ..Default::default()
        };
        let mut event = MouseInput {
            kind: MouseKindDto::WheelUp,
            button: None,
            col: 29,
            row: 8,
            mods: Mods::default(),
        };
        let hit = Hit::PaneContent {
            pane: 3,
            col: 4,
            row: 5,
        };
        let modes = wheel.for_event(PaneModes::default(), &event);
        for (focus, route) in [
            (Some(3), Route::TerminalReport),
            (Some(4), Route::Ignore),
            (None, Route::Ignore),
        ] {
            assert_eq!(
                route_mouse(&hit, focus, Some(&modes), event.mods, event.kind, None),
                route
            );
        }
        assert_eq!(
            encode_mouse(&event, 4, 5, &modes).unwrap(),
            b"\x1b[<64;5;6M"
        );
        event.kind = MouseKindDto::WheelDown;
        assert_eq!(
            encode_mouse(&event, 4, 5, &wheel.for_event(PaneModes::default(), &event)).unwrap(),
            b"\x1b[<65;5;6M"
        );
        event.mods.alt = true;
        assert_eq!(
            wheel.for_event(PaneModes::default(), &event),
            PaneModes::default()
        );
        event.mods.alt = false;
        let explicit = PaneModes {
            mouse_reporting: MouseReporting::Drag,
            ..Default::default()
        };
        assert_eq!(wheel.for_event(explicit.clone(), &event), explicit);
        for kind in [
            MouseKindDto::Down,
            MouseKindDto::Drag,
            MouseKindDto::Move,
            MouseKindDto::WheelLeft,
        ] {
            event.kind = kind;
            assert_eq!(
                wheel.for_event(PaneModes::default(), &event),
                PaneModes::default()
            );
        }
    }

    #[test]
    fn pane_size_reports_viewport_dimensions() {
        let size = PaneSize { cols: 80, rows: 24 };

        assert_eq!(size.columns(), 80);
        assert_eq!(size.screen_lines(), 24);
        assert_eq!(size.total_lines(), 24);
        assert_eq!(size.history_size(), 0);
    }

    #[test]
    fn default_color_requests_resolve_to_rgb() {
        assert_eq!(default_rgb_for_request(0), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(
            default_rgb_for_request(256),
            extract::rgb_from_u32(extract::DEFAULT_FG)
        );
        assert_eq!(
            default_rgb_for_request(257),
            extract::rgb_from_u32(extract::DEFAULT_BG)
        );
        assert_eq!(
            default_rgb_for_request(258),
            extract::rgb_from_u32(extract::DEFAULT_CURSOR)
        );
        assert_eq!(
            default_rgb_for_request(9999),
            extract::rgb_from_u32(extract::DEFAULT_FG)
        );
    }

    #[test]
    fn spawn_errors_display_with_context() {
        let message = PaneError::Spawn("boom".to_string()).to_string();

        assert!(message.contains("spawn"));
        assert!(message.contains("boom"));
    }

    #[test]
    fn clamp_screen_size_respects_min_and_max_bounds() {
        assert_eq!(clamp_screen_size(0, 0), (MIN_COLS, MIN_ROWS));
        assert_eq!((MIN_COLS, MIN_ROWS), clamp_screen_size(MIN_COLS, MIN_ROWS));
        assert_eq!((MAX_COLS, MAX_ROWS), clamp_screen_size(MAX_COLS, MAX_ROWS));
        assert_eq!((MAX_COLS, MAX_ROWS), clamp_screen_size(u16::MAX, u16::MAX));
        assert_eq!(clamp_screen_size(80, 24), (80, 24));
        assert_eq!(clamp_screen_size(1, 2), (MIN_COLS, 2));
        assert_eq!(clamp_screen_size(64, 4096), (64, MAX_ROWS));
    }

    #[test]
    fn pty_input_queue_reserves_slots_and_bytes_per_runtime() {
        let (tx, mut rx) = InputQueue::new(1, 5);
        let (other, mut other_rx) = InputQueue::new(1, 5);
        assert_eq!(tx.enqueue(b"first"), Ok(()));
        assert_eq!(tx.enqueue(b"x"), Err(InputError::Full));
        assert_eq!(tx.enqueue(b""), Ok(()));
        assert_eq!(other.enqueue(b"other"), Ok(()));
        assert_eq!(other_rx.try_recv().unwrap().bytes, b"other");
        let writing = rx.try_recv().unwrap();
        assert_eq!(writing.bytes, b"first");
        assert_eq!(tx.clone().enqueue(b"x"), Err(InputError::ByteLimit));
        drop(writing);
        assert_eq!(tx.enqueue(b"123456"), Err(InputError::ByteLimit));
        assert_eq!(tx.enqueue(b"again"), Ok(()));
        drop(rx);
        assert_eq!(tx.budget.available_permits(), 5);
        assert_eq!(tx.enqueue(b"x"), Err(InputError::Closed));
    }

    #[test]
    fn terminal_listener_emit_does_not_block_when_queue_is_full_or_closed() {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(PaneEvent::Title {
            pane: 1,
            generation: 1,
            title: Some("filled".to_string()),
        })
        .expect("fill the queue");
        let listener = TermListener {
            pane: 1,
            generation: 1,
            tx,
            size_shared: Arc::new(Mutex::new((80, 24))),
        };

        listener.emit(PaneEvent::Title {
            pane: 1,
            generation: 1,
            title: Some("dropped when full".to_string()),
        });
        drop(rx);
        listener.emit(PaneEvent::Title {
            pane: 1,
            generation: 1,
            title: Some("dropped when closed".to_string()),
        });
    }

    #[test]
    fn kitty_keyboard_protocol_modes_are_tracked() {
        let (tx, _rx) = mpsc::channel(PANE_EVENT_QUEUE_CAPACITY);
        let listener = TermListener {
            pane: 1,
            generation: 1,
            tx,
            size_shared: Arc::new(Mutex::new((80, 24))),
        };
        let mut term = Term::new(
            default_term_config(),
            &PaneSize { cols: 80, rows: 24 },
            listener,
        );
        let mut parser: Processor = Processor::new();
        let mode = |term: &Term<TermListener>| *term.mode();

        assert!(!mode(&term).contains(TermMode::KITTY_KEYBOARD_PROTOCOL));
        parser.advance(&mut term, b"\x1b[>1u");
        assert!(mode(&term).contains(TermMode::DISAMBIGUATE_ESC_CODES));
        parser.advance(&mut term, b"\x1b[<1u");
        assert!(!mode(&term).contains(TermMode::KITTY_KEYBOARD_PROTOCOL));
    }

    #[test]
    fn terminal_listener_forwards_clipboard_store() {
        let (tx, mut rx) = mpsc::channel(PANE_EVENT_QUEUE_CAPACITY);
        let listener = TermListener {
            pane: 7,
            generation: 2,
            tx,
            size_shared: Arc::new(Mutex::new((80, 24))),
        };

        listener.send_event(TermEvent::ClipboardStore(
            alacritty_terminal::term::ClipboardType::Clipboard,
            "copied text".to_string(),
        ));

        assert_eq!(
            rx.try_recv(),
            Ok(PaneEvent::ClipboardStore {
                pane: 7,
                generation: 2,
                text: "copied text".to_string(),
            })
        );
    }

    #[test]
    fn default_term_config_osc52_policy() {
        #[cfg(windows)]
        assert_eq!(default_term_config().osc52, Osc52::OnlyCopy);
        #[cfg(not(windows))]
        assert_eq!(default_term_config().osc52, Osc52::Disabled);
    }

    #[test]
    fn default_config_term_emits_clipboard_store_for_osc52() {
        let events = Arc::new(Mutex::new(Vec::new()));

        #[derive(Clone)]
        struct RecordingListener(Arc<Mutex<Vec<TermEvent>>>);

        impl EventListener for RecordingListener {
            fn send_event(&self, event: TermEvent) {
                if let Ok(mut guard) = self.0.lock() {
                    guard.push(event);
                }
            }
        }

        let mut term = Term::new(
            default_term_config(),
            &PaneSize { cols: 80, rows: 24 },
            RecordingListener(Arc::clone(&events)),
        );
        let mut parser: Processor = Processor::new();
        // "hi" in base64 is "aGk=".
        parser.advance(&mut term, b"\x1b]52;c;aGk=\x07");

        let stored = events
            .lock()
            .map(|guard| {
                guard.iter().any(|event| {
                    matches!(
                        event,
                        TermEvent::ClipboardStore(_, text) if text == "hi"
                    )
                })
            })
            .expect("events lock");
        #[cfg(windows)]
        assert!(stored);
        #[cfg(not(windows))]
        assert!(!stored);
    }

    #[test]
    fn spawn_pane_rejects_missing_program() {
        let (tx, _rx) = mpsc::channel(PANE_EVENT_QUEUE_CAPACITY);
        let spec = SpawnSpec {
            pane: 1,
            program: "fram-definitely-not-an-installed-program".to_string(),
            args: Vec::new(),
            cwd: std::env::temp_dir(),
        };

        let result = spawn_pane(spec, (80, 24), 1, tx);

        assert!(matches!(result, Err(PaneError::Spawn(_))));
    }
}
