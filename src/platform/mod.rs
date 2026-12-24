//! Thin platform adapter layer.
//!
//! Everything OS specific lives in `platform::unix` (macOS) or `platform::windows`; this module
//! exposes one common facade with identical signatures on both platforms.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use interprocess::local_socket::tokio::Listener as TokioListener;
use interprocess::local_socket::{Name, Stream as LocalSocketStream};
use portable_pty::ChildKiller;

use crate::paths::Paths;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

/// Argument that makes the `fram` binary run as a server.
pub const SERVER_ARG: &str = "__server";

/// Default interactive shell of the platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Errors returned when binding the server socket.
#[derive(Debug)]
pub enum BindError {
    /// Another fram server already owns the socket / instance lock.
    AlreadyRunning,
    Io(io::Error),
    Message(String),
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindError::AlreadyRunning => write!(f, "another fram server is already running"),
            BindError::Io(e) => write!(f, "i/o error: {e}"),
            BindError::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for BindError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BindError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for BindError {
    fn from(error: io::Error) -> Self {
        BindError::Io(error)
    }
}

/// Keeps the per-user server instance lock alive. Dropping it releases the lock.
pub struct InstanceLock {
    /// Platform handle; dropping it releases the OS lock.
    _inner: imp::InstanceLock,
}

impl InstanceLock {
    fn new(inner: imp::InstanceLock) -> InstanceLock {
        InstanceLock { _inner: inner }
    }
}

/// Keeps the console input handle in raw VT input mode with the UTF-8 input code page until
/// dropped.
///
/// Dropping the guard restores the original console input mode and input code page. On Unix the
/// terminal is already configured for raw UTF-8 input through termios, so the guard is a no-op.
pub struct VtInputGuard {
    /// Platform handle; dropping it restores the console input mode and code page.
    _inner: imp::VtInputGuard,
}

impl VtInputGuard {
    fn new(inner: imp::VtInputGuard) -> VtInputGuard {
        VtInputGuard { _inner: inner }
    }
}

impl fmt::Debug for InstanceLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstanceLock").finish_non_exhaustive()
    }
}

/// Home directory of the current user (`$HOME` on Unix, `%USERPROFILE%` on Windows).
pub fn home_dir() -> Result<PathBuf, String> {
    if let Some(base) = directories::BaseDirs::new() {
        return Ok(base.home_dir().to_path_buf());
    }
    for key in ["HOME", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(key)
            && !value.is_empty()
        {
            return Ok(PathBuf::from(value));
        }
    }
    Err("cannot determine the home directory".to_string())
}

/// Username sanitized to `[A-Za-z0-9._-]`, used for socket/pipe names. Falls back to `user`.
pub fn username() -> String {
    for key in ["USER", "USERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let sanitized: String = value
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .collect();
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
    }
    "user".to_string()
}

/// Default shell for the platform.
pub fn default_shell() -> ShellSpec {
    imp::default_shell()
}

/// Human readable socket address.
pub fn socket_display(paths: &Paths) -> String {
    imp::socket_display(paths)
}

/// Local socket address used by clients and the server.
pub fn socket_address(paths: &Paths) -> Result<Name<'static>, String> {
    imp::socket_address(paths)
}

/// Blocking connect to a running server.
pub fn connect_sync(paths: &Paths) -> io::Result<LocalSocketStream> {
    imp::connect_sync(paths)
}

/// Binds the server socket (and acquires the per-user instance lock).
///
/// Must be called from within a Tokio runtime context.
pub fn bind_server_listener(paths: &Paths) -> Result<(InstanceLock, TokioListener), BindError> {
    imp::bind_server_listener(paths).map(|(lock, listener)| (InstanceLock::new(lock), listener))
}

/// Starts a detached background server process that survives the client.
pub fn spawn_detached_server(exe: &Path) -> io::Result<()> {
    imp::spawn_detached_server(exe)
}

/// Whether the pane runs under ConPTY with `ENABLE_VIRTUAL_TERMINAL_INPUT` enabled. Windows
/// reports a raw Escape byte to such a pane as a bare ASCII record that some VT input parsers
/// (notably tcell) fail to flush as the Escape key, so Escape needs an explicit CSI-u encoding.
pub fn pane_uses_vt_input(pid: Option<u32>) -> bool {
    imp::pane_uses_vt_input(pid)
}

/// Terminates the process tree of a pane (SIGHUP to its process group on Unix, `kill` wrapper).
pub fn terminate_pane(killer: &mut dyn ChildKiller, pid: Option<u32>) {
    imp::terminate_pane(killer, pid);
}

/// Switches the process console input handle to raw VT input mode
/// (`ENABLE_VIRTUAL_TERMINAL_INPUT` and the UTF-8 input code page on Windows) until the returned
/// guard is dropped.
///
/// On Unix the terminal is already in raw UTF-8 mode, so this is a no-op.
pub fn enter_vt_input() -> io::Result<VtInputGuard> {
    imp::enter_vt_input().map(VtInputGuard::new)
}

/// Returns whether Control is currently held when the platform cannot deliver lone modifier
/// press/release events (Windows console input); Unix clients receive them through the kitty
/// keyboard protocol instead and return `None`.
pub fn polled_control_key() -> Option<bool> {
    imp::polled_control_key()
}

/// Restricts the permissions of a private directory (mode `0700` on Unix, no-op on Windows).
pub fn secure_dir(path: &Path) -> io::Result<()> {
    imp::secure_dir(path)
}

/// Reads non-empty Unicode text from the system clipboard. Returns `None` on non-Windows
/// platforms, when the clipboard cannot be opened, or when it holds no text.
///
/// The text is never logged.
pub fn clipboard_get_text() -> Option<String> {
    imp::clipboard_get_text()
}

/// Writes Unicode text to the system clipboard. Returns `false` on non-Windows platforms or when
/// the clipboard cannot be updated.
///
/// The text is never logged.
pub fn clipboard_set_text(text: &str) -> bool {
    imp::clipboard_set_text(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_is_sanitized() {
        let name = username();

        assert!(!name.is_empty());
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
            "unexpected username characters: {name:?}"
        );
    }

    #[test]
    fn default_shell_is_not_empty() {
        let shell = default_shell();

        assert!(!shell.program.is_empty());
    }

    #[test]
    fn home_dir_resolves() {
        assert!(home_dir().is_ok());
    }
}
