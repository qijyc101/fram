//! Windows raw console VT input reader and parser.
//!
//! The Windows client enables `ENABLE_VIRTUAL_TERMINAL_INPUT` on the console input handle,
//! switches the console input code page to UTF-8, and writes Win32 input mode (`ESC [ ? 9001 h`)
//! to the outer terminal. The outer terminal then delivers input as raw UTF-8 VT bytes: text and
//! control bytes, legacy CSI/SS3 key sequences, Win32 input mode key records
//! (`ESC [ Vk;Sc;Uc;Kd;Cs;Rc _`), SGR mouse reports, focus events and real bracketed paste markers
//! (`ESC [ 200 ~` ... `ESC [ 201 ~`, including an empty packet for an image-only clipboard). This
//! module converts those bytes into crossterm events, matching how a normal terminal behaves. It
//! keeps no keyboard-layout tables and never inspects or logs clipboard contents.

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};

use super::events::ClientEvent;

/// Byte value of the Escape control character.
const ESC: u8 = 0x1b;
/// Maximum bytes buffered for an incomplete CSI/SS3 or Escape sequence before treating the
/// leading Escape as a literal key press.
const MAX_ESCAPE_SEQUENCE_BYTES: usize = 64;
/// Maximum copies emitted for a Win32 input record repeat count.
const MAX_KEY_REPEAT: u32 = 32;
/// Size of the buffer used by the blocking console read helper thread.
const CONSOLE_READ_BUFFER_BYTES: usize = 4096;
/// Capacity of the raw byte chunk queue between the console reader and the parser thread.
const RAW_CHUNK_QUEUE_CAPACITY: usize = 64;
/// Wait before treating an incomplete ambiguous prefix (a lone Escape, partial UTF-8 or partial
/// CSI/SS3 sequence) as literal input. Bracketed paste bodies have no short timeout.
const ESCAPE_AMBIGUITY_TIMEOUT: Duration = Duration::from_millis(20);

/// CSI parameter of the bracketed paste start marker (`ESC [ 200 ~`).
const PASTE_START_PARAM: u32 = 200;
/// Bytes of the bracketed paste end marker (`ESC [ 201 ~`).
const PASTE_END_MARKER: &[u8] = b"\x1b[201~";
/// CSI final byte of a Win32 input mode key record.
const WIN32_INPUT_FINAL: u8 = b'_';
/// Control state bits of a Win32 input record: right Alt, left Alt, right Ctrl, left Ctrl, Shift.
const WIN32_ALT_STATE: u32 = 0x0001 | 0x0002;
const WIN32_CONTROL_STATE: u32 = 0x0004 | 0x0008;
const WIN32_SHIFT_STATE: u32 = 0x0010;

/// Virtual key codes mapped directly to special keys.
const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0d;
const VK_ESCAPE: u32 = 0x1b;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_INSERT: u32 = 0x2d;
const VK_DELETE: u32 = 0x2e;
const VK_F1: u32 = 0x70;
const VK_F24: u32 = 0x87;
const VK_LETTER_FIRST: u32 = 0x41;
const VK_LETTER_LAST: u32 = 0x5a;
const VK_LOWER_LETTER_FIRST: u32 = 0x61;
const VK_LOWER_LETTER_LAST: u32 = 0x7a;
const VK_DIGIT_FIRST: u32 = 0x30;
const VK_DIGIT_LAST: u32 = 0x39;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_LWIN: u32 = 0x5b;
const VK_RWIN: u32 = 0x5c;
const VK_APPS: u32 = 0x5d;

/// Message sent from the blocking console reader to the parser thread.
enum RawInput {
    Data(Vec<u8>),
    Failed(String),
}

/// Result of one parser step: bytes consumed or a request for more input.
enum Step {
    Consumed(usize),
    NeedMore,
}

/// Result of decoding one UTF-8 scalar from the start of a byte slice.
enum Utf8Step {
    Char(char, usize),
    Incomplete,
    Invalid,
}

const MAX_PASTE_BYTES: usize = crate::protocol::MAX_CLIENT_FRAME_BYTES;

/// Parser mode; bracketed paste bodies are collected separately from pending escape bytes.
#[derive(Debug, Default)]
enum InputMode {
    #[default]
    Ground,
    Paste(String),
    DiscardPaste,
}

/// Mutable parser state moved through the step functions.
#[derive(Debug, Default)]
struct ParserState {
    mode: InputMode,
    rejected_pastes: usize,
    /// High UTF-16 surrogate from a Win32 input record awaiting its low surrogate.
    pending_surrogate: Option<u16>,
}

/// Converts raw Windows console VT input bytes into crossterm events.
#[derive(Debug, Default)]
pub struct VtInputParser {
    pending: Vec<u8>,
    state: ParserState,
}

impl VtInputParser {
    /// Creates an empty parser in the ground state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends raw bytes and parses every complete event that can be produced.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        if bytes.is_empty() {
            return;
        }
        self.pending.extend_from_slice(bytes);
        self.parse_available(out);
    }

    /// Returns `true` when the buffered input is an incomplete ambiguous prefix that should be
    /// resolved by the short ambiguity timeout (never inside a bracketed paste body).
    pub fn has_ambiguous_prefix(&self) -> bool {
        !self.pending.is_empty() && matches!(&self.state.mode, InputMode::Ground)
    }

    /// Resolves an incomplete ambiguous prefix without losing input: a lone Escape becomes the
    /// Escape key and any following buffered bytes are decoded as literal characters.
    pub fn flush_ambiguous(&mut self, out: &mut Vec<Event>) {
        if !self.has_ambiguous_prefix() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        let mut start = 0usize;
        if pending.first() == Some(&ESC) {
            out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
            start = 1;
        }
        let tail = String::from_utf8_lossy(&pending[start..]);
        for ch in tail.chars() {
            if let Ok(byte) = u8::try_from(u32::from(ch))
                && (byte < 0x20 || byte == 0x7f)
            {
                if let Some(event) = event_from_control(byte, KeyModifiers::NONE) {
                    out.push(event);
                }
                continue;
            }
            out.push(key_event(KeyCode::Char(ch), KeyModifiers::NONE));
        }
    }

    fn parse_available(&mut self, out: &mut Vec<Event>) {
        let mut pending = std::mem::take(&mut self.pending);
        let mut state = std::mem::take(&mut self.state);
        let mut start = 0usize;
        while start < pending.len() {
            let in_paste = !matches!(&state.mode, InputMode::Ground);
            let step = if in_paste {
                parse_paste_step(&mut state, &pending[start..], out)
            } else {
                parse_ground_step(&mut state, &pending[start..], out)
            };
            match step {
                Step::Consumed(consumed) if consumed > 0 => start += consumed,
                _ => break,
            }
        }
        self.pending = pending.split_off(start);
        self.state = state;
    }
}

/// Spawns the Windows raw console input reader and parser thread.
///
/// The returned handle owns the parser thread; the blocking `ReadFile` helper thread is spawned
/// inside it. Events are sent through the bounded client queue, so full queues provide natural
/// backpressure.
pub fn spawn_input_thread(tx: SyncSender<ClientEvent>) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("fram-input".to_string())
        .spawn(move || run_input_thread(tx))
        .ok()
}

fn run_input_thread(tx: SyncSender<ClientEvent>) {
    let (_reader, rx) = match spawn_console_reader() {
        Ok(spawned) => spawned,
        Err(error) => {
            let _ = tx.send(ClientEvent::InputFailed(format!(
                "failed to start console input reader: {error}"
            )));
            return;
        }
    };
    let mut parser = VtInputParser::new();
    let mut events = Vec::new();
    loop {
        let received = if parser.has_ambiguous_prefix() {
            match rx.recv_timeout(ESCAPE_AMBIGUITY_TIMEOUT) {
                Ok(raw) => raw,
                Err(RecvTimeoutError::Timeout) => {
                    parser.flush_ambiguous(&mut events);
                    if !forward_events(&tx, &mut events) {
                        break;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = tx.send(ClientEvent::InputFailed(
                        "console input channel closed".to_string(),
                    ));
                    break;
                }
            }
        } else {
            match rx.recv() {
                Ok(raw) => raw,
                Err(_) => {
                    let _ = tx.send(ClientEvent::InputFailed(
                        "console input channel closed".to_string(),
                    ));
                    break;
                }
            }
        };
        match received {
            RawInput::Data(bytes) => {
                parser.feed(&bytes, &mut events);
                for _ in 0..std::mem::take(&mut parser.state.rejected_pastes) {
                    if tx.send(ClientEvent::PasteTooLarge).is_err() {
                        return;
                    }
                }
                if !forward_events(&tx, &mut events) {
                    break;
                }
            }
            RawInput::Failed(detail) => {
                parser.flush_ambiguous(&mut events);
                let _ = forward_events(&tx, &mut events);
                let _ = tx.send(ClientEvent::InputFailed(detail));
                break;
            }
        }
    }
}

fn forward_events(tx: &SyncSender<ClientEvent>, events: &mut Vec<Event>) -> bool {
    for event in events.drain(..) {
        if tx.send(ClientEvent::Term(event)).is_err() {
            return false;
        }
    }
    true
}

fn spawn_console_reader() -> io::Result<(JoinHandle<()>, Receiver<RawInput>)> {
    let handle = ConsoleHandle(console_input_handle()?);
    let (tx, rx) = mpsc::sync_channel::<RawInput>(RAW_CHUNK_QUEUE_CAPACITY);
    let reader = std::thread::Builder::new()
        .name("fram-console".to_string())
        .spawn(move || read_console_loop(handle, &tx))?;
    Ok((reader, rx))
}

/// Wrapper making the process console input handle transferable to the reader thread.
struct ConsoleHandle(HANDLE);

// SAFETY: console handles are kernel handles valid for the whole process; `ReadFile` may be
// called from any thread with the console input handle and the handle stays owned by the process.
unsafe impl Send for ConsoleHandle {}

fn console_input_handle() -> io::Result<HANDLE> {
    // SAFETY: GetStdHandle has no pointer preconditions.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::other(
            "standard input is not a console input handle",
        ));
    }
    Ok(handle)
}

fn read_console_loop(handle: ConsoleHandle, tx: &SyncSender<RawInput>) {
    let handle = handle.0;
    let mut buffer = vec![0u8; CONSOLE_READ_BUFFER_BYTES];
    let chunk_capacity = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
    loop {
        let mut read = 0u32;
        // SAFETY: `handle` is the process console input handle; `buffer` is valid for writes of
        // `chunk_capacity` bytes and `read` is a valid out pointer.
        let ok = unsafe {
            ReadFile(
                handle,
                buffer.as_mut_ptr(),
                chunk_capacity,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            let _ = tx.send(RawInput::Failed(format!(
                "failed to read console input: {error}"
            )));
            return;
        }
        let count = usize::try_from(read).unwrap_or(0).min(buffer.len());
        if count == 0 {
            let _ = tx.send(RawInput::Failed("console input closed".to_string()));
            return;
        }
        if tx.send(RawInput::Data(buffer[..count].to_vec())).is_err() {
            return;
        }
    }
}

fn key_event(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn parse_ground_step(state: &mut ParserState, bytes: &[u8], out: &mut Vec<Event>) -> Step {
    let first = bytes[0];
    if first == ESC {
        return parse_escape_step(state, bytes, out);
    }
    if first < 0x20 || first == 0x7f {
        if let Some(event) = event_from_control(first, KeyModifiers::NONE) {
            out.push(event);
        }
        return Step::Consumed(1);
    }
    if first < 0x80 {
        out.push(key_event(
            KeyCode::Char(char::from(first)),
            KeyModifiers::NONE,
        ));
        return Step::Consumed(1);
    }
    match decode_utf8(bytes) {
        Utf8Step::Char(ch, len) => {
            out.push(key_event(KeyCode::Char(ch), KeyModifiers::NONE));
            Step::Consumed(len)
        }
        Utf8Step::Incomplete => Step::NeedMore,
        Utf8Step::Invalid => Step::Consumed(1),
    }
}

fn parse_escape_step(state: &mut ParserState, bytes: &[u8], out: &mut Vec<Event>) -> Step {
    if bytes.len() < 2 {
        return Step::NeedMore;
    }
    match bytes[1] {
        b'[' => parse_csi_step(state, bytes, out),
        b'O' => parse_ss3_step(bytes, out),
        ESC => {
            out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
            Step::Consumed(1)
        }
        second if second < 0x20 || second == 0x7f => {
            if let Some(event) = event_from_control(second, KeyModifiers::ALT) {
                out.push(event);
            }
            Step::Consumed(2)
        }
        second if second < 0x80 => {
            out.push(key_event(
                KeyCode::Char(char::from(second)),
                KeyModifiers::ALT,
            ));
            Step::Consumed(2)
        }
        _ => match decode_utf8(&bytes[1..]) {
            Utf8Step::Char(ch, len) => {
                out.push(key_event(KeyCode::Char(ch), KeyModifiers::ALT));
                Step::Consumed(1 + len)
            }
            Utf8Step::Incomplete => Step::NeedMore,
            Utf8Step::Invalid => {
                out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
                Step::Consumed(1)
            }
        },
    }
}

fn parse_csi_step(state: &mut ParserState, bytes: &[u8], out: &mut Vec<Event>) -> Step {
    let mut index = 2;
    while index < bytes.len() && index < MAX_ESCAPE_SEQUENCE_BYTES {
        let byte = bytes[index];
        if (0x40..=0x7e).contains(&byte) {
            let total = index + 1;
            let Ok(params) = std::str::from_utf8(&bytes[2..index]) else {
                return Step::Consumed(total);
            };
            return dispatch_csi(state, params, byte, total, out);
        }
        if !(0x20..=0x3f).contains(&byte) {
            out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
            return Step::Consumed(1);
        }
        index += 1;
    }
    if index < bytes.len() || bytes.len() >= MAX_ESCAPE_SEQUENCE_BYTES {
        out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
        return Step::Consumed(1);
    }
    Step::NeedMore
}

fn dispatch_csi(
    state: &mut ParserState,
    params: &str,
    final_byte: u8,
    total: usize,
    out: &mut Vec<Event>,
) -> Step {
    match final_byte {
        WIN32_INPUT_FINAL => {
            if let Some(record) = parse_win32_record(params) {
                push_win32_record(state, record, out);
            }
            Step::Consumed(total)
        }
        b'M' | b'm' => {
            if let Some(body) = params.strip_prefix('<')
                && let Some(mouse) = parse_sgr_mouse(body, final_byte == b'm')
            {
                out.push(Event::Mouse(mouse));
            }
            Step::Consumed(total)
        }
        b'~' => {
            handle_tilde_csi(state, params, out);
            Step::Consumed(total)
        }
        b'I' if params.is_empty() => {
            out.push(Event::FocusGained);
            Step::Consumed(total)
        }
        b'O' if params.is_empty() => {
            out.push(Event::FocusLost);
            Step::Consumed(total)
        }
        _ => {
            let Some(code) = final_key_code(final_byte) else {
                return Step::Consumed(total);
            };
            let mut modifiers = csi_modifiers(params);
            if final_byte == b'Z' {
                modifiers |= KeyModifiers::SHIFT;
            }
            out.push(key_event(code, modifiers));
            Step::Consumed(total)
        }
    }
}

fn parse_ss3_step(bytes: &[u8], out: &mut Vec<Event>) -> Step {
    let mut index = 2;
    while index < bytes.len() && index < MAX_ESCAPE_SEQUENCE_BYTES {
        let byte = bytes[index];
        if (0x40..=0x7e).contains(&byte) {
            let total = index + 1;
            let Ok(params) = std::str::from_utf8(&bytes[2..index]) else {
                return Step::Consumed(total);
            };
            let Some(code) = final_key_code(byte) else {
                return Step::Consumed(total);
            };
            let mut modifiers = csi_modifiers(params);
            if byte == b'Z' {
                modifiers |= KeyModifiers::SHIFT;
            }
            out.push(key_event(code, modifiers));
            return Step::Consumed(total);
        }
        if !(0x20..=0x3f).contains(&byte) {
            out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
            return Step::Consumed(1);
        }
        index += 1;
    }
    if index < bytes.len() || bytes.len() >= MAX_ESCAPE_SEQUENCE_BYTES {
        out.push(key_event(KeyCode::Esc, KeyModifiers::NONE));
        return Step::Consumed(1);
    }
    Step::NeedMore
}

fn final_key_code(final_byte: u8) -> Option<KeyCode> {
    match final_byte {
        b'A' => Some(KeyCode::Up),
        b'B' => Some(KeyCode::Down),
        b'C' => Some(KeyCode::Right),
        b'D' => Some(KeyCode::Left),
        b'F' => Some(KeyCode::End),
        b'H' => Some(KeyCode::Home),
        b'P' => Some(KeyCode::F(1)),
        b'Q' => Some(KeyCode::F(2)),
        b'R' => Some(KeyCode::F(3)),
        b'S' => Some(KeyCode::F(4)),
        b'Z' => Some(KeyCode::BackTab),
        _ => None,
    }
}

fn csi_modifiers(params: &str) -> KeyModifiers {
    let mut parts = params.split(';');
    let _first = parts.next();
    let Some(second) = parts.next() else {
        return KeyModifiers::empty();
    };
    let value = second.split(':').next().unwrap_or(second);
    value
        .parse::<u32>()
        .map(modifiers_from_csi_param)
        .unwrap_or_else(|_| KeyModifiers::empty())
}

fn modifiers_from_csi_param(param: u32) -> KeyModifiers {
    let bits = param.saturating_sub(1);
    let mut modifiers = KeyModifiers::empty();
    if bits & 0x1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if bits & 0x2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if bits & 0x4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if bits & 0x8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    modifiers
}

fn handle_tilde_csi(state: &mut ParserState, params: &str, out: &mut Vec<Event>) {
    let mut parts = params.split(';');
    let Some(code_text) = parts.next() else {
        return;
    };
    let Ok(code) = code_text.parse::<u32>() else {
        return;
    };
    if code == PASTE_START_PARAM {
        state.mode = InputMode::Paste(String::new());
        return;
    }
    let Some(key_code) = tilde_key_code(code) else {
        return;
    };
    let modifiers = parts
        .next()
        .and_then(|part| part.split(':').next())
        .and_then(|part| part.parse::<u32>().ok())
        .map(modifiers_from_csi_param)
        .unwrap_or_else(KeyModifiers::empty);
    out.push(key_event(key_code, modifiers));
}

fn tilde_key_code(code: u32) -> Option<KeyCode> {
    match code {
        1 | 7 => Some(KeyCode::Home),
        2 => Some(KeyCode::Insert),
        3 => Some(KeyCode::Delete),
        4 | 8 => Some(KeyCode::End),
        5 => Some(KeyCode::PageUp),
        6 => Some(KeyCode::PageDown),
        _ => crate::input::keys::FUNCTION_TILDE_CODES
            .iter()
            .position(|&value| u32::from(value) == code)
            .map(|index| KeyCode::F((index + 1) as u8)),
    }
}

/// Maps a control byte to a key code and the modifiers implied by that control byte.
fn control_key_code(byte: u8) -> Option<(KeyCode, KeyModifiers)> {
    match byte {
        0x00 => Some((KeyCode::Char(' '), KeyModifiers::CONTROL)),
        0x08 => Some((KeyCode::Backspace, KeyModifiers::CONTROL)),
        0x09 => Some((KeyCode::Tab, KeyModifiers::NONE)),
        0x0a => Some((KeyCode::Char('j'), KeyModifiers::CONTROL)),
        0x0d => Some((KeyCode::Enter, KeyModifiers::NONE)),
        0x01..=0x1a => {
            let offset = byte - 1;
            let ch = char::from(b'a'.checked_add(offset)?);
            Some((KeyCode::Char(ch), KeyModifiers::CONTROL))
        }
        0x1c..=0x1f => {
            let offset = byte - 0x1c;
            let ch = char::from(b'4'.checked_add(offset)?);
            Some((KeyCode::Char(ch), KeyModifiers::CONTROL))
        }
        0x7f => Some((KeyCode::Backspace, KeyModifiers::NONE)),
        _ => None,
    }
}

fn event_from_control(byte: u8, extra: KeyModifiers) -> Option<Event> {
    let (mut code, base) = control_key_code(byte)?;
    let mut modifiers = base | extra;
    if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
        code = KeyCode::BackTab;
    }
    if code == KeyCode::BackTab {
        modifiers |= KeyModifiers::SHIFT;
    }
    Some(key_event(code, modifiers))
}

fn decode_utf8(bytes: &[u8]) -> Utf8Step {
    let Some(&lead) = bytes.first() else {
        return Utf8Step::Incomplete;
    };
    let width = match lead {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Utf8Step::Invalid,
    };
    if bytes.len() < width {
        if bytes[1..].iter().any(|byte| byte & 0xc0 != 0x80) {
            return Utf8Step::Invalid;
        }
        return Utf8Step::Incomplete;
    }
    match std::str::from_utf8(&bytes[..width]) {
        Ok(text) => match text.chars().next() {
            Some(ch) => Utf8Step::Char(ch, width),
            None => Utf8Step::Invalid,
        },
        Err(_) => Utf8Step::Invalid,
    }
}

fn parse_sgr_mouse(body: &str, release: bool) -> Option<MouseEvent> {
    let mut parts = body.split(';');
    let code = parts.next()?.parse::<u32>().ok()?;
    let column = parts.next()?.parse::<u32>().ok()?;
    let row = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || code & 0x80 != 0 {
        return None;
    }
    let modifiers = sgr_mouse_modifiers(code);
    let button_bits = code & 0x3;
    let wheel = code & 0x40 != 0;
    let motion = code & 0x20 != 0;
    let kind = if wheel {
        if release {
            return None;
        }
        match button_bits {
            0 => MouseEventKind::ScrollUp,
            1 => MouseEventKind::ScrollDown,
            2 => MouseEventKind::ScrollLeft,
            3 => MouseEventKind::ScrollRight,
            _ => return None,
        }
    } else if release {
        MouseEventKind::Up(mouse_button(button_bits)?)
    } else if motion {
        match mouse_button(button_bits) {
            Some(button) => MouseEventKind::Drag(button),
            None => MouseEventKind::Moved,
        }
    } else {
        MouseEventKind::Down(mouse_button(button_bits)?)
    };
    Some(MouseEvent {
        kind,
        column: u16::try_from(column.saturating_sub(1)).unwrap_or(u16::MAX),
        row: u16::try_from(row.saturating_sub(1)).unwrap_or(u16::MAX),
        modifiers,
    })
}

fn sgr_mouse_modifiers(code: u32) -> KeyModifiers {
    let mut modifiers = KeyModifiers::empty();
    if code & 0x04 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if code & 0x08 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if code & 0x10 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    modifiers
}

fn mouse_button(bits: u32) -> Option<MouseButton> {
    match bits {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        _ => None,
    }
}

/// One decoded Win32 input mode key record.
struct Win32Record {
    virtual_key: u32,
    unicode_char: u32,
    key_down: u32,
    modifiers: KeyModifiers,
    repeat_count: u32,
}

fn parse_win32_record(params: &str) -> Option<Win32Record> {
    let mut parts = params.split(';');
    let virtual_key = parts.next()?.parse::<u32>().ok()?;
    let _scan_code = parts.next()?.parse::<u32>().ok()?;
    let unicode_char = parts.next()?.parse::<u32>().ok()?;
    let key_down = parts.next()?.parse::<u32>().ok()?;
    let control_state = parts.next()?.parse::<u32>().ok()?;
    let repeat_count = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Win32Record {
        virtual_key,
        unicode_char,
        key_down,
        modifiers: modifiers_from_win32_state(control_state),
        repeat_count,
    })
}

fn modifiers_from_win32_state(state: u32) -> KeyModifiers {
    let mut modifiers = KeyModifiers::empty();
    if state & WIN32_ALT_STATE != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if state & WIN32_CONTROL_STATE != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if state & WIN32_SHIFT_STATE != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    modifiers
}

enum Win32Key {
    Ignored,
    Surrogate(u16),
    Key(KeyEvent),
}

fn push_win32_record(state: &mut ParserState, record: Win32Record, out: &mut Vec<Event>) {
    if record.key_down == 0 {
        return;
    }
    let repeat = record.repeat_count.clamp(1, MAX_KEY_REPEAT);
    match win32_key(&record) {
        Win32Key::Ignored => {
            state.pending_surrogate = None;
        }
        Win32Key::Surrogate(unit) => {
            if (0xd800..=0xdbff).contains(&unit) {
                state.pending_surrogate = Some(unit);
                return;
            }
            let Some(high) = state.pending_surrogate.take() else {
                return;
            };
            if let Some(ch) = combine_surrogates(high, unit) {
                let event = key_event(KeyCode::Char(ch), record.modifiers);
                for _ in 0..repeat {
                    out.push(event.clone());
                }
            }
        }
        Win32Key::Key(key) => {
            state.pending_surrogate = None;
            let event = Event::Key(key);
            for _ in 0..repeat {
                out.push(event.clone());
            }
        }
    }
}

fn win32_key(record: &Win32Record) -> Win32Key {
    let modifiers = record.modifiers;
    if let Some(code) = special_key_code(record.virtual_key, modifiers) {
        return Win32Key::Key(KeyEvent::new(code, modifiers));
    }
    if matches!(
        record.virtual_key,
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN | VK_APPS
    ) {
        return Win32Key::Ignored;
    }
    win32_char(record)
}

fn special_key_code(virtual_key: u32, modifiers: KeyModifiers) -> Option<KeyCode> {
    match virtual_key {
        VK_BACK => Some(KeyCode::Backspace),
        VK_TAB if modifiers.contains(KeyModifiers::SHIFT) => Some(KeyCode::BackTab),
        VK_TAB => Some(KeyCode::Tab),
        VK_RETURN => Some(KeyCode::Enter),
        VK_ESCAPE => Some(KeyCode::Esc),
        VK_PRIOR => Some(KeyCode::PageUp),
        VK_NEXT => Some(KeyCode::PageDown),
        VK_END => Some(KeyCode::End),
        VK_HOME => Some(KeyCode::Home),
        VK_LEFT => Some(KeyCode::Left),
        VK_UP => Some(KeyCode::Up),
        VK_RIGHT => Some(KeyCode::Right),
        VK_DOWN => Some(KeyCode::Down),
        VK_INSERT => Some(KeyCode::Insert),
        VK_DELETE => Some(KeyCode::Delete),
        VK_F1..=VK_F24 => {
            let number = u8::try_from(virtual_key - VK_F1 + 1).ok()?;
            Some(KeyCode::F(number))
        }
        _ => None,
    }
}

fn win32_char(record: &Win32Record) -> Win32Key {
    let modifiers = record.modifiers;
    let shift = modifiers.contains(KeyModifiers::SHIFT);
    let unicode_char = record.unicode_char;
    if modifiers.contains(KeyModifiers::CONTROL) && (1..=26).contains(&unicode_char) {
        let from_vk = vk_letter(record.virtual_key, shift);
        let from_uc = u8::try_from(unicode_char)
            .ok()
            .and_then(|value| value.checked_sub(1))
            .and_then(|offset| b'a'.checked_add(offset))
            .map(char::from);
        let ch = from_vk
            .or(from_uc)
            .map(|ch| if shift { ch.to_ascii_uppercase() } else { ch });
        if let Some(ch) = ch {
            return Win32Key::Key(KeyEvent::new(KeyCode::Char(ch), modifiers));
        }
    }
    if unicode_char == 0 {
        let ch = vk_letter(record.virtual_key, shift)
            .or_else(|| vk_digit(record.virtual_key, shift))
            .or_else(|| (record.virtual_key == VK_SPACE).then_some(' '));
        return match ch {
            Some(ch) => Win32Key::Key(KeyEvent::new(KeyCode::Char(ch), modifiers)),
            None => Win32Key::Ignored,
        };
    }
    if let Ok(unit) = u16::try_from(unicode_char) {
        if (0xd800..=0xdfff).contains(&unit) {
            return Win32Key::Surrogate(unit);
        }
        if unit < 0x20 || unit == 0x7f {
            return match event_from_control(unit as u8, modifiers) {
                Some(Event::Key(key)) => Win32Key::Key(key),
                _ => Win32Key::Ignored,
            };
        }
    }
    match char::from_u32(unicode_char) {
        Some(ch) if !ch.is_control() => Win32Key::Key(KeyEvent::new(KeyCode::Char(ch), modifiers)),
        _ => Win32Key::Ignored,
    }
}

fn vk_letter(virtual_key: u32, shift: bool) -> Option<char> {
    let offset = match virtual_key {
        VK_LETTER_FIRST..=VK_LETTER_LAST => virtual_key - VK_LETTER_FIRST,
        VK_LOWER_LETTER_FIRST..=VK_LOWER_LETTER_LAST => virtual_key - VK_LOWER_LETTER_FIRST,
        _ => return None,
    };
    let offset = u8::try_from(offset).ok()?;
    let ch = char::from(b'a'.checked_add(offset)?);
    Some(if shift { ch.to_ascii_uppercase() } else { ch })
}

fn vk_digit(virtual_key: u32, shift: bool) -> Option<char> {
    if shift {
        return None;
    }
    let offset = match virtual_key {
        VK_DIGIT_FIRST..=VK_DIGIT_LAST => virtual_key - VK_DIGIT_FIRST,
        _ => return None,
    };
    let offset = u8::try_from(offset).ok()?;
    Some(char::from(b'0'.checked_add(offset)?))
}

fn combine_surrogates(high: u16, low: u16) -> Option<char> {
    char::decode_utf16([high, low]).next()?.ok()
}

fn parse_paste_step(state: &mut ParserState, bytes: &[u8], out: &mut Vec<Event>) -> Step {
    if matches!(&state.mode, InputMode::DiscardPaste) {
        // Keep only a potential marker prefix. Never interpret discarded bytes as keys.
        if bytes.starts_with(PASTE_END_MARKER) {
            state.mode = InputMode::Ground;
            return Step::Consumed(PASTE_END_MARKER.len());
        }
        if PASTE_END_MARKER.starts_with(bytes) {
            return Step::NeedMore;
        }
        return Step::Consumed(
            bytes[1..]
                .iter()
                .position(|&b| b == ESC)
                .map_or(bytes.len(), |i| i + 1),
        );
    }
    if !matches!(&state.mode, InputMode::Paste(_)) {
        return parse_ground_step(state, bytes, out);
    }
    let first = bytes[0];
    if first == ESC {
        let compared = bytes.len().min(PASTE_END_MARKER.len());
        if bytes[..compared] == PASTE_END_MARKER[..compared] {
            if bytes.len() < PASTE_END_MARKER.len() {
                return Step::NeedMore;
            }
            if let InputMode::Paste(text) = std::mem::replace(&mut state.mode, InputMode::Ground) {
                out.push(Event::Paste(normalize_paste_text(&text)));
            }
            state.pending_surrogate = None;
            return Step::Consumed(PASTE_END_MARKER.len());
        }
        if bytes.len() >= 2 && bytes[1] == b'[' {
            match parse_paste_csi(bytes) {
                PasteCsi::NeedMore => return Step::NeedMore,
                PasteCsi::Record(record, total) => {
                    apply_paste_record(state, &record);
                    return Step::Consumed(total);
                }
                PasteCsi::NotRecord => {}
            }
        }
        append_paste_char(state, '\x1b');
        return Step::Consumed(1);
    }
    if first < 0x80 {
        append_paste_char(state, char::from(first));
        return Step::Consumed(1);
    }
    match decode_utf8(bytes) {
        Utf8Step::Char(ch, len) => {
            append_paste_char(state, ch);
            Step::Consumed(len)
        }
        Utf8Step::Incomplete => Step::NeedMore,
        Utf8Step::Invalid => Step::Consumed(1),
    }
}

enum PasteCsi {
    NeedMore,
    Record(Win32Record, usize),
    NotRecord,
}

fn parse_paste_csi(bytes: &[u8]) -> PasteCsi {
    let mut index = 2;
    while index < bytes.len() && index < MAX_ESCAPE_SEQUENCE_BYTES {
        let byte = bytes[index];
        if (0x40..=0x7e).contains(&byte) {
            if byte != WIN32_INPUT_FINAL {
                return PasteCsi::NotRecord;
            }
            let Ok(params) = std::str::from_utf8(&bytes[2..index]) else {
                return PasteCsi::NotRecord;
            };
            return match parse_win32_record(params) {
                Some(record) => PasteCsi::Record(record, index + 1),
                None => PasteCsi::NotRecord,
            };
        }
        if !(0x20..=0x3f).contains(&byte) {
            return PasteCsi::NotRecord;
        }
        index += 1;
    }
    if index < bytes.len() || bytes.len() >= MAX_ESCAPE_SEQUENCE_BYTES {
        PasteCsi::NotRecord
    } else {
        PasteCsi::NeedMore
    }
}

fn apply_paste_record(state: &mut ParserState, record: &Win32Record) {
    if record.key_down == 0 {
        return;
    }
    let repeat = record.repeat_count.clamp(1, MAX_KEY_REPEAT);
    if let Ok(unit) = u16::try_from(record.unicode_char) {
        if (0xd800..=0xdbff).contains(&unit) {
            state.pending_surrogate = Some(unit);
            return;
        }
        if (0xdc00..=0xdfff).contains(&unit) {
            let Some(high) = state.pending_surrogate.take() else {
                return;
            };
            if let Some(ch) = combine_surrogates(high, unit) {
                append_paste_char_repeated(state, ch, repeat);
            }
            return;
        }
    }
    state.pending_surrogate = None;
    let ch = match record.unicode_char {
        0 => match record.virtual_key {
            VK_RETURN => Some('\r'),
            VK_TAB => Some('\t'),
            _ => None,
        },
        value => char::from_u32(value),
    };
    if let Some(ch) = ch {
        append_paste_char_repeated(state, ch, repeat);
    }
}

fn append_paste_char(state: &mut ParserState, ch: char) {
    append_paste_char_repeated(state, ch, 1);
}

fn append_paste_char_repeated(state: &mut ParserState, ch: char, repeat: u32) {
    if let InputMode::Paste(text) = &mut state.mode {
        if repeat as usize > (MAX_PASTE_BYTES - text.len()) / ch.len_utf8() {
            state.mode = InputMode::DiscardPaste;
            state.pending_surrogate = None;
            state.rejected_pastes += 1;
            return;
        }
        for _ in 0..repeat {
            text.push(ch);
        }
    }
}

fn normalize_paste_text(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(ch);
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_paste_discards_until_fragmented_end_and_resumes_keys() {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\x1b[200~", &mut out);
        parser.feed(&vec![b'a'; MAX_PASTE_BYTES - 4], &mut out);
        parser.feed(b"\x1b[0;0;1072;1;0;2_", &mut out);
        assert!(matches!(&parser.state.mode, InputMode::Paste(s) if s.len() == MAX_PASTE_BYTES));
        parser.feed("🙂".as_bytes(), &mut out);
        for _ in 0..128 {
            parser.feed(&[b'x'; 16384], &mut out);
            parser.feed(b"\x1b[200~\r\x03", &mut out);
            assert!(matches!(parser.state.mode, InputMode::DiscardPaste));
            assert!(parser.pending.is_empty());
        }
        for byte in PASTE_END_MARKER {
            parser.feed(&[*byte], &mut out);
            assert!(!parser.has_ambiguous_prefix());
        }
        assert_eq!(parser.state.rejected_pastes, 1);
        assert!(out.is_empty());
        parser.feed(b"k", &mut out);
        assert_eq!(out, vec![key_event(KeyCode::Char('k'), KeyModifiers::NONE)]);
    }

    #[test]
    fn repeat_crossing_utf8_limit_rejects_whole_paste() {
        let mut parser = VtInputParser::new();
        parser.state.mode = InputMode::Paste("x".repeat(MAX_PASTE_BYTES - 3));
        let mut out = Vec::new();
        parser.feed(b"\x1b[0;0;1072;1;0;2_\x1b[201~", &mut out);
        assert!(out.is_empty());
        assert_eq!(parser.state.rejected_pastes, 1);
        assert!(matches!(parser.state.mode, InputMode::Ground));
    }

    fn parse_bytes(bytes: &[u8]) -> Vec<Event> {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(bytes, &mut out);
        out
    }

    fn flush_parse(bytes: &[u8]) -> Vec<Event> {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(bytes, &mut out);
        parser.flush_ambiguous(&mut out);
        out
    }

    fn assert_chunks(bytes: &[u8], expected: &[Event]) {
        assert_eq!(parse_bytes(bytes), expected, "single chunk");
        for split in 1..bytes.len() {
            let mut parser = VtInputParser::new();
            let mut out = Vec::new();
            parser.feed(&bytes[..split], &mut out);
            parser.feed(&bytes[split..], &mut out);
            assert_eq!(out, expected, "split at {split}");
        }
        if bytes.len() <= 40 {
            let mut parser = VtInputParser::new();
            let mut out = Vec::new();
            for byte in bytes.chunks(1) {
                parser.feed(byte, &mut out);
            }
            assert_eq!(out, expected, "byte-by-byte feed");
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn ch(c: char, modifiers: KeyModifiers) -> Event {
        key(KeyCode::Char(c), modifiers)
    }

    fn win32(vk: u32, sc: u32, uc: u32, kd: u32, cs: u32, rc: u32) -> String {
        format!("\x1b[{vk};{sc};{uc};{kd};{cs};{rc}_")
    }

    fn win32_key(vk: u32, uc: u32, cs: u32) -> String {
        win32(vk, 0, uc, 1, cs, 1)
    }

    #[test]
    fn plain_ascii_and_unicode_text_stream() {
        assert_eq!(
            parse_bytes(b"ab"),
            vec![ch('a', KeyModifiers::NONE), ch('b', KeyModifiers::NONE)]
        );

        let cyrillic = "привет";
        let expected: Vec<Event> = cyrillic
            .chars()
            .map(|c| ch(c, KeyModifiers::NONE))
            .collect();
        assert_eq!(parse_bytes(cyrillic.as_bytes()), expected);

        let emoji = "😀";
        assert_eq!(
            parse_bytes(emoji.as_bytes()),
            vec![ch('😀', KeyModifiers::NONE)]
        );

        // UTF-8 bytes split across reads are buffered until the scalar is complete.
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        let bytes = cyrillic.as_bytes();
        for byte in bytes.chunks(1) {
            parser.feed(byte, &mut out);
        }
        assert_eq!(out, expected);
        assert!(!parser.has_ambiguous_prefix());
    }

    #[test]
    fn control_bytes_map_to_keys() {
        assert_eq!(
            parse_bytes(b"\r"),
            vec![key(KeyCode::Enter, KeyModifiers::NONE)]
        );
        assert_eq!(
            parse_bytes(b"\t"),
            vec![key(KeyCode::Tab, KeyModifiers::NONE)]
        );
        assert_eq!(
            parse_bytes(b"\x7f"),
            vec![key(KeyCode::Backspace, KeyModifiers::NONE)]
        );
        assert_eq!(
            parse_bytes(b"\x08"),
            vec![key(KeyCode::Backspace, KeyModifiers::CONTROL)]
        );
        assert_eq!(parse_bytes(b"\0"), vec![ch(' ', KeyModifiers::CONTROL)]);
        assert_eq!(parse_bytes(b"\x16"), vec![ch('v', KeyModifiers::CONTROL)]);
        assert_eq!(parse_bytes(b"\x01"), vec![ch('a', KeyModifiers::CONTROL)]);
        assert_eq!(parse_bytes(b"\x0a"), vec![ch('j', KeyModifiers::CONTROL)]);
        assert_eq!(parse_bytes(b"\x1a"), vec![ch('z', KeyModifiers::CONTROL)]);
        for (byte, expected) in [(0x1cu8, '4'), (0x1d, '5'), (0x1e, '6'), (0x1f, '7')] {
            assert_eq!(
                parse_bytes(&[byte]),
                vec![ch(expected, KeyModifiers::CONTROL)]
            );
        }
    }

    #[test]
    fn standalone_escape_flushes_after_ambiguity_timeout() {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\x1b", &mut out);
        assert!(out.is_empty());
        assert!(parser.has_ambiguous_prefix());
        parser.flush_ambiguous(&mut out);
        assert_eq!(out, vec![key(KeyCode::Esc, KeyModifiers::NONE)]);
        assert!(!parser.has_ambiguous_prefix());
        parser.flush_ambiguous(&mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn escape_followed_by_printable_or_control_is_alt() {
        assert_eq!(parse_bytes(b"\x1ba"), vec![ch('a', KeyModifiers::ALT)]);
        assert_eq!(
            parse_bytes("\x1bп".as_bytes()),
            vec![ch('п', KeyModifiers::ALT)]
        );
        assert_eq!(
            parse_bytes(b"\x1b\r"),
            vec![key(KeyCode::Enter, KeyModifiers::ALT)]
        );
        assert_eq!(
            parse_bytes(b"\x1b\x7f"),
            vec![key(KeyCode::Backspace, KeyModifiers::ALT)]
        );
        // Escape followed by an incomplete UTF-8 scalar waits for the rest.
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\x1b\xd0", &mut out);
        assert!(out.is_empty());
        parser.feed(b"\xbf", &mut out);
        assert_eq!(out, vec![ch('п', KeyModifiers::ALT)]);
    }

    #[test]
    fn consecutive_escapes_emit_escape_then_restart() {
        assert_eq!(
            parse_bytes(b"\x1b\x1ba"),
            vec![
                key(KeyCode::Esc, KeyModifiers::NONE),
                ch('a', KeyModifiers::ALT)
            ]
        );
        assert_eq!(
            flush_parse(b"\x1b\x1b"),
            vec![key(KeyCode::Esc, KeyModifiers::NONE); 2]
        );
    }

    #[test]
    fn incomplete_csi_and_utf8_timeout_flush_literal_input() {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\x1b[1;5", &mut out);
        assert!(out.is_empty());
        assert!(parser.has_ambiguous_prefix());
        parser.flush_ambiguous(&mut out);
        assert_eq!(
            out,
            vec![
                key(KeyCode::Esc, KeyModifiers::NONE),
                ch('[', KeyModifiers::NONE),
                ch('1', KeyModifiers::NONE),
                ch(';', KeyModifiers::NONE),
                ch('5', KeyModifiers::NONE),
            ]
        );

        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\xd0", &mut out);
        assert!(out.is_empty());
        assert!(parser.has_ambiguous_prefix());
        parser.flush_ambiguous(&mut out);
        assert_eq!(out, vec![ch('\u{fffd}', KeyModifiers::NONE)]);
    }

    #[test]
    fn legacy_arrows_home_end_and_ss3_keys() {
        let arrows = [
            (b"\x1b[A".as_slice(), KeyCode::Up),
            (b"\x1b[B", KeyCode::Down),
            (b"\x1b[C", KeyCode::Right),
            (b"\x1b[D", KeyCode::Left),
            (b"\x1bOA", KeyCode::Up),
            (b"\x1bOB", KeyCode::Down),
            (b"\x1bOC", KeyCode::Right),
            (b"\x1bOD", KeyCode::Left),
            (b"\x1b[H", KeyCode::Home),
            (b"\x1b[F", KeyCode::End),
            (b"\x1bOH", KeyCode::Home),
            (b"\x1bOF", KeyCode::End),
            (b"\x1b[1~", KeyCode::Home),
            (b"\x1b[7~", KeyCode::Home),
            (b"\x1b[4~", KeyCode::End),
            (b"\x1b[8~", KeyCode::End),
            (b"\x1b[2~", KeyCode::Insert),
            (b"\x1b[3~", KeyCode::Delete),
            (b"\x1b[5~", KeyCode::PageUp),
            (b"\x1b[6~", KeyCode::PageDown),
        ];
        for (bytes, code) in arrows {
            let expected = vec![key(code, KeyModifiers::NONE)];
            assert_eq!(parse_bytes(bytes), expected, "{bytes:?}");
            assert_chunks(bytes, &expected);
        }
    }

    #[test]
    fn legacy_function_keys_cover_ss3_csi_and_tilde_codes() {
        let ss3 = [
            (b"\x1bOP".as_slice(), 1u8),
            (b"\x1bOQ", 2),
            (b"\x1bOR", 3),
            (b"\x1bOS", 4),
        ];
        for (bytes, number) in ss3 {
            let expected = vec![key(KeyCode::F(number), KeyModifiers::NONE)];
            assert_eq!(parse_bytes(bytes), expected);
            assert_chunks(bytes, &expected);
        }
        let tilde = [
            (11u32, 1u8),
            (12, 2),
            (13, 3),
            (14, 4),
            (15, 5),
            (17, 6),
            (18, 7),
            (19, 8),
            (20, 9),
            (21, 10),
            (23, 11),
            (24, 12),
            (25, 13),
            (26, 14),
            (28, 15),
            (29, 16),
            (31, 17),
            (32, 18),
            (33, 19),
            (34, 20),
            (42, 21),
            (43, 22),
            (44, 23),
            (45, 24),
        ];
        for (code, number) in tilde {
            let bytes = format!("\x1b[{code}~");
            assert_eq!(
                parse_bytes(bytes.as_bytes()),
                vec![key(KeyCode::F(number), KeyModifiers::NONE)],
                "code {code}"
            );
        }
        // Unknown tilde codes are ignored without panic.
        assert!(parse_bytes(b"\x1b[99~").is_empty());
    }

    #[test]
    fn modified_csi_and_ss3_keys_map_modifiers() {
        let cases: [(&[u8], Event); 10] = [
            (b"\x1b[1;2A", key(KeyCode::Up, KeyModifiers::SHIFT)),
            (b"\x1b[1;3B", key(KeyCode::Down, KeyModifiers::ALT)),
            (b"\x1b[1;5C", key(KeyCode::Right, KeyModifiers::CONTROL)),
            (b"\x1b[1;9D", key(KeyCode::Left, KeyModifiers::SUPER)),
            (
                b"\x1b[1;6A",
                key(KeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            ),
            (b"\x1b[1;5P", key(KeyCode::F(1), KeyModifiers::CONTROL)),
            (b"\x1b[24;2~", key(KeyCode::F(12), KeyModifiers::SHIFT)),
            (b"\x1b[45;5~", key(KeyCode::F(24), KeyModifiers::CONTROL)),
            (b"\x1b[Z", key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            (
                b"\x1b[1;6Z",
                key(
                    KeyCode::BackTab,
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                ),
            ),
        ];
        for (bytes, expected) in cases {
            assert_eq!(parse_bytes(bytes), vec![expected.clone()], "{bytes:?}");
            assert_chunks(bytes, &[expected]);
        }
    }

    #[test]
    fn win32_mode_basic_letters_and_layout_characters() {
        let v = win32_key(86, 118, 0);
        assert_eq!(parse_bytes(v.as_bytes()), vec![ch('v', KeyModifiers::NONE)]);
        assert_chunks(v.as_bytes(), &[ch('v', KeyModifiers::NONE)]);

        // Shift+letter arrives as the shifted character with the Shift modifier.
        let shift_v = win32_key(86, 86, 0x10);
        assert_eq!(
            parse_bytes(shift_v.as_bytes()),
            vec![ch('V', KeyModifiers::SHIFT)]
        );

        // Cyrillic text arrives as its actual Unicode scalar; no layout table is involved.
        let cyrillic_m = win32_key(86, 'м' as u32, 0);
        assert_eq!(
            parse_bytes(cyrillic_m.as_bytes()),
            vec![ch('м', KeyModifiers::NONE)]
        );
    }

    #[test]
    fn win32_mode_named_keys_preserve_modifiers() {
        let cases: [(u32, u32, u32, Event); 16] = [
            (13, 13, 0, key(KeyCode::Enter, KeyModifiers::NONE)),
            (13, 13, 0x10, key(KeyCode::Enter, KeyModifiers::SHIFT)),
            (13, 13, 0x08, key(KeyCode::Enter, KeyModifiers::CONTROL)),
            (9, 9, 0, key(KeyCode::Tab, KeyModifiers::NONE)),
            (9, 9, 0x10, key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            (8, 8, 0, key(KeyCode::Backspace, KeyModifiers::NONE)),
            (8, 8, 0x08, key(KeyCode::Backspace, KeyModifiers::CONTROL)),
            (0x1b, 0x1b, 0, key(KeyCode::Esc, KeyModifiers::NONE)),
            (0x25, 0, 0, key(KeyCode::Left, KeyModifiers::NONE)),
            (0x26, 0, 0x10, key(KeyCode::Up, KeyModifiers::SHIFT)),
            (0x27, 0, 0x08, key(KeyCode::Right, KeyModifiers::CONTROL)),
            (0x28, 0, 0x02, key(KeyCode::Down, KeyModifiers::ALT)),
            (0x24, 0, 0, key(KeyCode::Home, KeyModifiers::NONE)),
            (0x22, 0, 0, key(KeyCode::PageDown, KeyModifiers::NONE)),
            (0x2e, 0, 0, key(KeyCode::Delete, KeyModifiers::NONE)),
            (0x2d, 0, 0, key(KeyCode::Insert, KeyModifiers::NONE)),
        ];
        for (vk, uc, cs, expected) in cases {
            let bytes = win32_key(vk, uc, cs);
            assert_eq!(parse_bytes(bytes.as_bytes()), vec![expected], "vk {vk}");
        }
        for (vk, number) in [(0x70u32, 1u8), (0x7b, 12), (0x87, 24)] {
            let bytes = win32_key(vk, 0, 0);
            assert_eq!(
                parse_bytes(bytes.as_bytes()),
                vec![key(KeyCode::F(number), KeyModifiers::NONE)]
            );
        }
    }

    #[test]
    fn win32_mode_ctrl_letter_uses_virtual_key_and_control_code() {
        // Ctrl+V: Vk 86, Uc 22, left Ctrl state bit.
        let ctrl_v = win32(86, 47, 22, 1, 0x08, 1);
        assert_eq!(
            parse_bytes(ctrl_v.as_bytes()),
            vec![ch('v', KeyModifiers::CONTROL)]
        );
        assert_chunks(ctrl_v.as_bytes(), &[ch('v', KeyModifiers::CONTROL)]);

        // Ctrl+Shift+V keeps Shift and produces the uppercase letter.
        let ctrl_shift_v = win32(86, 47, 22, 1, 0x18, 1);
        assert_eq!(
            parse_bytes(ctrl_shift_v.as_bytes()),
            vec![ch('V', KeyModifiers::CONTROL | KeyModifiers::SHIFT)]
        );

        // Ctrl+A and Ctrl+Z cover the ends of the 1..=26 control-code range.
        let ctrl_a = win32(65, 30, 1, 1, 0x04, 1);
        assert_eq!(
            parse_bytes(ctrl_a.as_bytes()),
            vec![ch('a', KeyModifiers::CONTROL)]
        );
        let ctrl_z = win32(90, 44, 26, 1, 0x08, 1);
        assert_eq!(
            parse_bytes(ctrl_z.as_bytes()),
            vec![ch('z', KeyModifiers::CONTROL)]
        );

        // Missing virtual key: the control code still maps to the letter.
        let fallback = win32(0, 0, 22, 1, 0x08, 1);
        assert_eq!(
            parse_bytes(fallback.as_bytes()),
            vec![ch('v', KeyModifiers::CONTROL)]
        );

        // Ctrl+Space has Uc 0 with the Space virtual key.
        let ctrl_space = win32(32, 57, 0, 1, 0x08, 1);
        assert_eq!(
            parse_bytes(ctrl_space.as_bytes()),
            vec![ch(' ', KeyModifiers::CONTROL)]
        );
    }

    #[test]
    fn win32_mode_modifier_state_bits_and_altgr() {
        // Right Alt and left Alt both map to Alt; right/left Ctrl both map to Control.
        for cs in [0x01u32, 0x02] {
            let bytes = win32_key(65, 'a' as u32, cs);
            assert_eq!(
                parse_bytes(bytes.as_bytes()),
                vec![ch('a', KeyModifiers::ALT)]
            );
        }
        for cs in [0x04u32, 0x08] {
            let bytes = win32_key(86, 22, cs);
            assert_eq!(
                parse_bytes(bytes.as_bytes()),
                vec![ch('v', KeyModifiers::CONTROL)]
            );
        }
        let combined = win32_key(65, 'a' as u32, 0x01 | 0x04 | 0x10);
        assert_eq!(
            parse_bytes(combined.as_bytes()),
            vec![ch(
                'a',
                KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )]
        );

        // AltGr arrives as right Alt plus left Ctrl with the composed character.
        let euro = win32_key(69, '€' as u32, 0x01 | 0x08);
        assert_eq!(
            parse_bytes(euro.as_bytes()),
            vec![ch('€', KeyModifiers::ALT | KeyModifiers::CONTROL)]
        );
    }

    #[test]
    fn win32_mode_releases_and_repeat_counts() {
        let release = win32(86, 47, 118, 0, 0, 1);
        assert!(parse_bytes(release.as_bytes()).is_empty());
        let release_enter = win32(13, 28, 13, 0, 0, 1);
        assert!(parse_bytes(release_enter.as_bytes()).is_empty());

        let repeat = win32(65, 30, 97, 1, 0, 3);
        assert_eq!(
            parse_bytes(repeat.as_bytes()),
            vec![ch('a', KeyModifiers::NONE); 3]
        );
        let huge = win32(65, 30, 97, 1, 0, 10_000);
        assert_eq!(
            parse_bytes(huge.as_bytes()),
            vec![ch('a', KeyModifiers::NONE); MAX_KEY_REPEAT as usize]
        );
        let zero_repeat = win32(65, 30, 97, 1, 0, 0);
        assert_eq!(
            parse_bytes(zero_repeat.as_bytes()),
            vec![ch('a', KeyModifiers::NONE)]
        );
    }

    #[test]
    fn win32_mode_surrogate_pairs_combine_across_records() {
        // U+1F600 (😀) is D83D DE00 in UTF-16.
        let high = win32_key(0, 0xd83d, 0);
        let low = win32_key(0, 0xde00, 0);
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(high.as_bytes(), &mut out);
        assert!(out.is_empty());
        parser.feed(low.as_bytes(), &mut out);
        assert_eq!(out, vec![ch('😀', KeyModifiers::NONE)]);

        // A high surrogate followed by a normal key is dropped without corrupting the key.
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(high.as_bytes(), &mut out);
        parser.feed(win32_key(65, 97, 0).as_bytes(), &mut out);
        parser.feed(low.as_bytes(), &mut out);
        assert_eq!(out, vec![ch('a', KeyModifiers::NONE)]);

        // An orphan low surrogate emits nothing.
        assert!(parse_bytes(low.as_bytes()).is_empty());
    }

    #[test]
    fn win32_mode_ignores_modifier_keys_and_malformed_records() {
        for vk in [0x10u32, 0x11, 0x12, 0x5b, 0x5c, 0x5d] {
            assert!(
                parse_bytes(win32_key(vk, 0, 0).as_bytes()).is_empty(),
                "vk {vk}"
            );
        }
        let malformed = [
            "\x1b[86;47;118;1;8_",
            "\x1b[86;47;118;1;8;1;2_",
            "\x1b[86:47;118;1;8;1_",
            "\x1b[86;47;118;1;8;_",
            "\x1b[_",
            "\x1b[86;47;118;1;8;4294967296_",
        ];
        for sequence in malformed {
            assert!(parse_bytes(sequence.as_bytes()).is_empty(), "{sequence:?}");
        }
        // Malformed records do not poison the stream for following valid input.
        let mut data = b"\x1b[86:47;118;1;8;1_".to_vec();
        data.push(b'a');
        assert_eq!(parse_bytes(&data), vec![ch('a', KeyModifiers::NONE)]);
    }

    #[test]
    fn win32_mode_sequence_chunk_boundaries() {
        let bytes = win32(86, 47, 22, 1, 0x08, 1);
        assert_chunks(bytes.as_bytes(), &[ch('v', KeyModifiers::CONTROL)]);
    }

    #[test]
    fn focus_events_are_distinct_from_ss3_keys() {
        assert_eq!(parse_bytes(b"\x1b[I"), vec![Event::FocusGained]);
        assert_eq!(parse_bytes(b"\x1b[O"), vec![Event::FocusLost]);
        assert_eq!(
            parse_bytes(b"\x1bOA"),
            vec![key(KeyCode::Up, KeyModifiers::NONE)]
        );
        assert_eq!(
            parse_bytes(b"\x1bOP"),
            vec![key(KeyCode::F(1), KeyModifiers::NONE)]
        );
        assert_chunks(b"\x1b[I", &[Event::FocusGained]);
        assert_chunks(b"\x1b[O", &[Event::FocusLost]);
    }

    #[test]
    fn sgr_mouse_buttons_and_coordinates() {
        let left = parse_sgr_mouse("0;10;20", false).expect("left press");
        assert_eq!(
            left,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 9,
                row: 19,
                modifiers: KeyModifiers::NONE,
            }
        );
        let release = parse_sgr_mouse("0;10;20", true).expect("left release");
        assert_eq!(release.kind, MouseEventKind::Up(MouseButton::Left));
        let middle = parse_sgr_mouse("1;3;4", false).expect("middle press");
        assert_eq!(middle.kind, MouseEventKind::Down(MouseButton::Middle));
        let right = parse_sgr_mouse("2;1;1", false).expect("right press");
        assert_eq!(right.kind, MouseEventKind::Down(MouseButton::Right));
        assert_eq!((right.column, right.row), (0, 0));

        assert_eq!(parse_bytes(b"\x1b[<0;10;20M"), vec![Event::Mouse(left)]);
        assert_chunks(b"\x1b[<0;10;20M", &[Event::Mouse(left)]);
    }

    #[test]
    fn sgr_mouse_motion_wheel_and_modifiers() {
        let drag = parse_sgr_mouse("32;5;6", false).expect("drag");
        assert_eq!(drag.kind, MouseEventKind::Drag(MouseButton::Left));
        let right_drag = parse_sgr_mouse("34;5;6", false).expect("right drag");
        assert_eq!(right_drag.kind, MouseEventKind::Drag(MouseButton::Right));
        let moved = parse_sgr_mouse("35;5;6", false).expect("moved");
        assert_eq!(moved.kind, MouseEventKind::Moved);

        let wheel = [
            ("64;1;1", MouseEventKind::ScrollUp),
            ("65;1;1", MouseEventKind::ScrollDown),
            ("66;1;1", MouseEventKind::ScrollLeft),
            ("67;1;1", MouseEventKind::ScrollRight),
        ];
        for (params, expected) in wheel {
            let event = parse_sgr_mouse(params, false).expect("wheel");
            assert_eq!(event.kind, expected);
            assert!(parse_sgr_mouse(params, true).is_none());
        }

        let modified = parse_sgr_mouse("0;2;3", false).expect("plain");
        assert_eq!(modified.modifiers, KeyModifiers::NONE);
        let shift = parse_sgr_mouse("4;2;3", false).expect("shift");
        assert_eq!(shift.modifiers, KeyModifiers::SHIFT);
        let alt = parse_sgr_mouse("8;2;3", false).expect("alt");
        assert_eq!(alt.modifiers, KeyModifiers::ALT);
        let ctrl = parse_sgr_mouse("16;2;3", false).expect("ctrl");
        assert_eq!(ctrl.modifiers, KeyModifiers::CONTROL);
        let all = parse_sgr_mouse("28;2;3", false).expect("all");
        assert_eq!(
            all.modifiers,
            KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL
        );

        let saturated = parse_sgr_mouse("0;0;0", false).expect("zero coords");
        assert_eq!((saturated.column, saturated.row), (0, 0));
        let huge = parse_sgr_mouse("0;999999;999999", false).expect("huge coords");
        assert_eq!((huge.column, huge.row), (u16::MAX, u16::MAX));

        assert!(parse_sgr_mouse("3;1;1", true).is_none());
        assert!(parse_sgr_mouse("0;1;1;2", false).is_none());
        assert!(parse_sgr_mouse("0;x;1", false).is_none());
        assert!(parse_sgr_mouse("128;1;1", false).is_none());
    }

    #[test]
    fn bracketed_paste_normalizes_newlines_and_keeps_unicode() {
        let data = b"\x1b[200~line1\r\nline2\rline3\nline4\x1b[201~";
        assert_eq!(
            parse_bytes(data),
            vec![Event::Paste("line1\nline2\nline3\nline4".to_string())]
        );
        let unicode = "\x1b[200~привет 😀\x1b[201~";
        assert_eq!(
            parse_bytes(unicode.as_bytes()),
            vec![Event::Paste("привет 😀".to_string())]
        );
    }

    #[test]
    fn empty_bracketed_paste_emits_empty_paste_event() {
        assert_eq!(
            parse_bytes(b"\x1b[200~\x1b[201~"),
            vec![Event::Paste(String::new())]
        );
        assert_chunks(b"\x1b[200~\x1b[201~", &[Event::Paste(String::new())]);
    }

    #[test]
    fn bracketed_paste_accepts_win32_input_records_in_body() {
        let mut body = Vec::new();
        body.extend_from_slice(b"line1");
        // Win32-mode pasted Enter: Vk 13, Uc 13, key down, then key up (ignored).
        body.extend_from_slice(win32(13, 28, 13, 1, 0, 1).as_bytes());
        body.extend_from_slice(win32(13, 28, 13, 0, 0, 1).as_bytes());
        body.extend_from_slice(b"line2");
        body.extend_from_slice(win32(9, 15, 9, 1, 0, 1).as_bytes());
        body.extend_from_slice(b"line3");
        let mut data = b"\x1b[200~".to_vec();
        data.extend_from_slice(&body);
        data.extend_from_slice(b"\x1b[201~");
        assert_eq!(
            parse_bytes(&data),
            vec![Event::Paste("line1\nline2\tline3".to_string())]
        );
        assert_chunks(&data, &[Event::Paste("line1\nline2\tline3".to_string())]);
    }

    #[test]
    fn bracketed_paste_preserves_literal_escape_and_partial_markers() {
        let data = b"\x1b[200~a\x1b[A b\x1b[209 c\x1b[20x\x1b[201~";
        assert_eq!(
            parse_bytes(data),
            vec![Event::Paste("a\x1b[A b\x1b[209 c\x1b[20x".to_string())]
        );

        // A lone literal Escape directly before the real end marker is preserved.
        let data = b"\x1b[200~x\x1b\x1b[201~";
        assert_eq!(parse_bytes(data), vec![Event::Paste("x\x1b".to_string())]);
    }

    #[test]
    fn bracketed_paste_waits_for_partial_end_marker_without_escape_timeout() {
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        parser.feed(b"\x1b[200~body\x1b[20", &mut out);
        assert!(out.is_empty());
        assert!(!parser.has_ambiguous_prefix());
        parser.flush_ambiguous(&mut out);
        assert!(out.is_empty());
        parser.feed(b"1~", &mut out);
        assert_eq!(out, vec![Event::Paste("body".to_string())]);
    }

    #[test]
    fn bracketed_paste_body_ends_cleanly_and_ground_parsing_resumes() {
        let data = b"\x1b[200~pasted\x1b[201~z";
        assert_eq!(
            parse_bytes(data),
            vec![
                Event::Paste("pasted".to_string()),
                ch('z', KeyModifiers::NONE)
            ]
        );
    }

    #[test]
    fn bracketed_paste_handles_very_long_bodies() {
        let body = "abcdefghij".repeat(10_000);
        let data = format!("\x1b[200~{body}\x1b[201~");
        assert_eq!(
            parse_bytes(data.as_bytes()),
            vec![Event::Paste(body.clone())]
        );

        // The same body fed in uneven chunks produces the same single paste event.
        let mut parser = VtInputParser::new();
        let mut out = Vec::new();
        for chunk in data.as_bytes().chunks(4096) {
            parser.feed(chunk, &mut out);
        }
        assert_eq!(out, vec![Event::Paste(body)]);
    }

    #[test]
    fn malformed_utf8_and_invalid_sequences_never_panic() {
        // Invalid bytes between valid characters are ignored; parsing continues.
        let data = [b'a', 0xff, b'b', 0xc0, b'c'];
        assert_eq!(
            parse_bytes(&data),
            vec![
                ch('a', KeyModifiers::NONE),
                ch('b', KeyModifiers::NONE),
                ch('c', KeyModifiers::NONE)
            ]
        );
        // A non-parameter byte inside CSI aborts the sequence: the leading Escape is literal
        // and the following bytes are decoded as ordinary input.
        let invalid_csi = b"\x1b[\x01a";
        assert_eq!(
            parse_bytes(invalid_csi),
            vec![
                key(KeyCode::Esc, KeyModifiers::NONE),
                ch('[', KeyModifiers::NONE),
                ch('a', KeyModifiers::CONTROL),
                ch('a', KeyModifiers::NONE),
            ]
        );
        // An overly long CSI sequence falls back to a literal Escape without losing later text.
        let mut long_csi = b"\x1b[".to_vec();
        long_csi.extend(std::iter::repeat_n(b'1', MAX_ESCAPE_SEQUENCE_BYTES + 10));
        long_csi.push(b'a');
        let events = parse_bytes(&long_csi);
        assert_eq!(events.first(), Some(&key(KeyCode::Esc, KeyModifiers::NONE)));
        assert_eq!(events.last(), Some(&ch('a', KeyModifiers::NONE)));
    }

    #[test]
    fn invalid_utf8_inside_paste_is_skipped_safely() {
        let mut data = b"\x1b[200~a".to_vec();
        data.push(0xff);
        data.extend_from_slice(b"b\x1b[201~");
        assert_eq!(parse_bytes(&data), vec![Event::Paste("ab".to_string())]);
    }
}
