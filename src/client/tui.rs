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

/// Owns the raw-mode terminal and restores it on drop (and explicitly via [`finish`]).
///
/// Entering enables raw mode, the alternate screen, a panic hook that restores the terminal
/// (installed by `ratatui::try_init`), mouse capture, focus events and (on Unix) kitty keyboard
/// protocol disambiguation so modified keys such as `Shift+Enter` are reported distinctly.
///
/// [`finish`]: TerminalGuard::finish
pub struct TerminalGuard {
    terminal: DefaultTerminal,
    active: bool,
}

impl TerminalGuard {
    pub fn enter() -> Result<TerminalGuard, String> {
        let terminal =
            ratatui::try_init().map_err(|e| format!("failed to initialize terminal: {e}"))?;
        let mut guard = TerminalGuard {
            terminal,
            active: true,
        };
        if let Err(error) = enable_capture_modes() {
            guard.finish();
            return Err(format!("failed to enable terminal capture modes: {error}"));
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
    #[cfg(unix)]
    execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )?;
    Ok(())
}

fn disable_capture_modes() -> io::Result<()> {
    #[cfg(unix)]
    execute!(io::stdout(), PopKeyboardEnhancementFlags)?;
    write_bracketed_paste(false)?;
    execute!(io::stdout(), DisableFocusChange, DisableMouseCapture)
}

/// Turns bracketed paste mode on or off on the outer terminal.
///
/// crossterm's Windows console backend cannot emit this mode itself, so the escape sequence is
/// written directly. On Unix it lets crossterm deliver [`crossterm::event::Event::Paste`]; on
/// Windows it lets Windows Terminal deliver empty bracketed pastes for image-only clipboards
/// (which the client detects through the matching `v` key release).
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
