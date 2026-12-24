//! Terminal setup and teardown for the TUI client.

use std::io;

use crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture,
};
#[cfg(unix)]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use ratatui::DefaultTerminal;

use crate::platform::{VtInputGuard, enter_vt_input};

/// Owns the raw-mode terminal and restores it on drop (and explicitly via [`finish`]).
///
/// Entering enables raw mode, the alternate screen, a panic hook that restores the terminal
/// (installed by `ratatui::try_init`), mouse capture, focus events and (on Unix) kitty keyboard
/// protocol disambiguation, event types, alternate keys and all-key reporting so modified keys
/// such as `Shift+Enter`, shifted characters and lone `Control` presses/releases reach the client
/// distinctly. On Windows it also enables Win32 input mode on the outer terminal, switches the
/// console input handle to raw VT input (`ENABLE_VIRTUAL_TERMINAL_INPUT`) and selects the UTF-8
/// input code page so the outer terminal delivers real VT sequences and non-ASCII text as UTF-8
/// bytes, including bracketed paste markers and SGR mouse reports.
///
/// [`finish`]: TerminalGuard::finish
pub struct TerminalGuard {
    terminal: DefaultTerminal,
    vt_input: Option<VtInputGuard>,
    active: bool,
}

impl TerminalGuard {
    pub fn enter() -> Result<TerminalGuard, String> {
        let terminal =
            ratatui::try_init().map_err(|e| format!("failed to initialize terminal: {e}"))?;
        let mut guard = TerminalGuard {
            terminal,
            vt_input: None,
            active: true,
        };
        if let Err(error) = enable_capture_modes() {
            guard.finish();
            return Err(format!("failed to enable terminal capture modes: {error}"));
        }
        match enter_vt_input() {
            Ok(vt_input) => guard.vt_input = Some(vt_input),
            Err(error) => {
                guard.finish();
                return Err(format!("failed to enable console VT input: {error}"));
            }
        }
        Ok(guard)
    }

    pub fn terminal_mut(&mut self) -> &mut DefaultTerminal {
        &mut self.terminal
    }

    /// Restores the terminal state. Safe to call multiple times.
    pub fn finish(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        // Restore the console input mode before the remaining teardown writes escape sequences.
        self.vt_input = None;
        if let Err(error) = disable_capture_modes() {
            tracing::warn!(error = %error, "failed to disable terminal capture modes");
        }
        if let Err(error) = ratatui::try_restore() {
            tracing::warn!(error = %error, "failed to restore the terminal");
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

fn enable_capture_modes() -> io::Result<()> {
    execute!(io::stdout(), EnableMouseCapture, EnableFocusChange)?;
    write_bracketed_paste(true)?;
    #[cfg(windows)]
    write_win32_input_mode(true)?;
    #[cfg(unix)]
    execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(keyboard_enhancement_flags())
    )?;
    Ok(())
}

#[cfg(unix)]
fn keyboard_enhancement_flags() -> KeyboardEnhancementFlags {
    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
        | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
}

fn disable_capture_modes() -> io::Result<()> {
    #[cfg(unix)]
    execute!(io::stdout(), PopKeyboardEnhancementFlags)?;
    #[cfg(windows)]
    write_win32_input_mode(false)?;
    write_bracketed_paste(false)?;
    execute!(io::stdout(), DisableFocusChange, DisableMouseCapture)
}

/// Turns bracketed paste mode on or off on the outer terminal.
///
/// crossterm's Windows console backend cannot emit this mode itself, so the escape sequence is
/// written directly. On Unix it lets crossterm deliver [`crossterm::event::Event::Paste`]. On
/// Windows the outer terminal then wraps pasted text in `ESC [ 200 ~` ... `ESC [ 201 ~` markers
/// (including an empty packet for an image-only clipboard), which the raw VT input parser turns
/// into [`crossterm::event::Event::Paste`].
fn write_bracketed_paste(enabled: bool) -> io::Result<()> {
    use std::io::Write;

    let mut out = io::stdout();
    out.write_all(if enabled {
        b"\x1b[?2004h"
    } else {
        b"\x1b[?2004l"
    })?;
    out.flush()
}

/// Turns Win32 input mode on or off on the outer terminal.
///
/// With Win32 input mode the outer terminal reports keys as `ESC [ Vk;Sc;Uc;Kd;Cs;Rc _` records,
/// which the raw VT input parser converts to crossterm key events while preserving modifiers and
/// Unicode characters from the active keyboard layout.
#[cfg(windows)]
fn write_win32_input_mode(enabled: bool) -> io::Result<()> {
    use std::io::Write;

    let mut out = io::stdout();
    out.write_all(if enabled {
        b"\x1b[?9001h"
    } else {
        b"\x1b[?9001l"
    })?;
    out.flush()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn keyboard_enhancement_reports_alternate_and_all_keys() {
        let flags = keyboard_enhancement_flags();
        assert!(flags.contains(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
        assert!(flags.contains(KeyboardEnhancementFlags::REPORT_EVENT_TYPES));
        // Alternate keys preserve shifted characters such as `+` when all keys are CSI-u reports.
        assert!(flags.contains(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS));
        assert!(flags.contains(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES));
    }
}
