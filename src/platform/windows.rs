//! Windows platform adapters.
//!
//! Interprocess uses named pipes (`\\.\pipe\fram-<user>`) for local sockets and `portable-pty`
//! uses ConPTY. The single-instance lock is a session-local named mutex.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use interprocess::local_socket::tokio::Listener as TokioListener;
use interprocess::local_socket::{
    GenericNamespaced, ListenerOptions, Name, Stream as LocalSocketStream, ToNsName,
};
use portable_pty::ChildKiller;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, ENABLE_VIRTUAL_TERMINAL_INPUT, FreeConsole, GetConsoleCP, GetConsoleMode,
    GetConsoleWindow, GetStdHandle, STD_INPUT_HANDLE, SetConsoleCP, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

use super::{BindError, SERVER_ARG, ShellSpec};
use crate::paths::Paths;

pub mod clipboard;

const PIPE_PREFIX: &str = r"\\.\pipe\fram-";
const PIPE_NAME_PREFIX: &str = "fram-";
const MUTEX_NAME_PREFIX: &str = r"Local\fram-server-";
const PWSH: &str = "pwsh.exe";
const POWERSHELL: &str = "powershell.exe";
const CMD: &str = "cmd.exe";
const NO_LOGO_ARG: &str = "-NoLogo";

// CreateProcess creation flags:
// DETACHED_PROCESS         0x0000_0008
// CREATE_NEW_PROCESS_GROUP 0x0000_0200
// CREATE_NO_WINDOW         0x0800_0000
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// UTF-8 console code page (`CP_UTF8`). Raw VT input text bytes use the console input code page,
/// so the client switches it to UTF-8 while raw console input is active.
const UTF8_CONSOLE_CODE_PAGE: u32 = 65001;

/// Holds the `Local\fram-server-<user>` mutex handle.
#[derive(Debug)]
pub struct InstanceLock {
    handle: HANDLE,
}

// SAFETY: a Win32 mutex handle is a kernel object usable from any thread; ownership of the handle
// is unique to this struct and it is closed exactly once in `Drop`.
unsafe impl Send for InstanceLock {}
unsafe impl Sync for InstanceLock {}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: the handle was returned by CreateMutexW and is closed only here.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

/// Holds the console input handle with `ENABLE_VIRTUAL_TERMINAL_INPUT` and the UTF-8 input code
/// page enabled.
///
/// Dropping the guard restores the console mode and input code page captured before enabling raw
/// VT input.
#[derive(Debug)]
pub struct VtInputGuard {
    handle: HANDLE,
    original_mode: u32,
    original_code_page: u32,
}

impl Drop for VtInputGuard {
    fn drop(&mut self) {
        // SAFETY: `handle` is the console input handle obtained from GetStdHandle and remains
        // valid for the guard's lifetime; `original_mode` is the mode returned by GetConsoleMode.
        let restored = unsafe { SetConsoleMode(self.handle, self.original_mode) };
        if restored == 0 {
            tracing::debug!(
                error = %io::Error::last_os_error(),
                "failed to restore console input mode"
            );
        }
        // SAFETY: `original_code_page` is the code page returned by GetConsoleCP.
        let restored_code_page = unsafe { SetConsoleCP(self.original_code_page) };
        if restored_code_page == 0 {
            tracing::debug!(
                error = %io::Error::last_os_error(),
                "failed to restore console input code page"
            );
        }
    }
}

/// Enables `ENABLE_VIRTUAL_TERMINAL_INPUT` and the UTF-8 console input code page.
///
/// The outer terminal then delivers raw UTF-8 VT input bytes (key sequences, SGR mouse reports,
/// focus events and bracketed paste markers, including non-ASCII clipboard text) through `ReadFile`
/// instead of synthetic console input records. The returned guard restores the previous console
/// mode and input code page on drop.
pub fn enter_vt_input() -> io::Result<VtInputGuard> {
    // SAFETY: GetStdHandle has no pointer preconditions and returns the process stdin handle.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::other(
            "standard input is not a console input handle",
        ));
    }
    let mut original_mode = 0u32;
    // SAFETY: `handle` is a valid console input handle and `original_mode` is writable.
    if unsafe { GetConsoleMode(handle, &mut original_mode) } == 0 {
        return Err(io::Error::other(format!(
            "failed to read console input mode: {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: GetConsoleCP has no pointer preconditions and returns the input code page.
    let original_code_page = unsafe { GetConsoleCP() };
    if original_code_page == 0 {
        return Err(io::Error::other(format!(
            "failed to read console input code page: {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: UTF8_CONSOLE_CODE_PAGE is a valid code page identifier.
    if unsafe { SetConsoleCP(UTF8_CONSOLE_CODE_PAGE) } == 0 {
        return Err(io::Error::other(format!(
            "failed to enable UTF-8 console input code page: {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: `handle` is a valid console input handle.
    if unsafe { SetConsoleMode(handle, original_mode | ENABLE_VIRTUAL_TERMINAL_INPUT) } == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: `original_code_page` is the code page returned by GetConsoleCP.
        if unsafe { SetConsoleCP(original_code_page) } == 0 {
            tracing::debug!(
                error = %io::Error::last_os_error(),
                "failed to restore console input code page"
            );
        }
        return Err(io::Error::other(format!(
            "failed to enable virtual terminal input: {error}"
        )));
    }
    Ok(VtInputGuard {
        handle,
        original_mode,
        original_code_page,
    })
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn find_in_path(file_name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(file_name).is_file())
}

pub fn default_shell() -> ShellSpec {
    if find_in_path(PWSH) {
        return ShellSpec {
            program: PWSH.to_string(),
            args: vec![NO_LOGO_ARG.to_string()],
        };
    }
    if find_in_path(POWERSHELL) {
        return ShellSpec {
            program: POWERSHELL.to_string(),
            args: vec![NO_LOGO_ARG.to_string()],
        };
    }
    ShellSpec {
        program: CMD.to_string(),
        args: Vec::new(),
    }
}

pub fn socket_display(_paths: &Paths) -> String {
    format!("{PIPE_PREFIX}{}", crate::platform::username())
}

pub fn socket_address(_paths: &Paths) -> Result<Name<'static>, String> {
    let name = format!("{PIPE_NAME_PREFIX}{}", crate::platform::username());
    let display = name.clone();
    name.to_ns_name::<GenericNamespaced>()
        .map_err(|e| format!("invalid pipe name {display:?}: {e}"))
}

pub fn connect_sync(paths: &Paths) -> io::Result<LocalSocketStream> {
    let name = socket_address(paths).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    interprocess::local_socket::traits::Stream::connect(name)
}

pub fn bind_server_listener(paths: &Paths) -> Result<(InstanceLock, TokioListener), BindError> {
    paths.ensure_dirs().map_err(BindError::Io)?;

    let mutex_name = format!("{MUTEX_NAME_PREFIX}{}", crate::platform::username());
    let mutex_wide = wide(&mutex_name);
    // SAFETY: `mutex_wide` is a NUL-terminated UTF-16 string that outlives the call.
    let handle = unsafe {
        SetLastError(0);
        CreateMutexW(std::ptr::null(), 0, mutex_wide.as_ptr())
    };
    if handle.is_null() {
        return Err(BindError::Io(io::Error::last_os_error()));
    }
    // SAFETY: GetLastError reads the calling thread's last error code set by CreateMutexW.
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        // SAFETY: the mutex handle is valid and not owned by anybody else.
        unsafe {
            CloseHandle(handle);
        }
        return Err(BindError::AlreadyRunning);
    }

    let lock = InstanceLock { handle };
    let name = socket_address(paths).map_err(BindError::Message)?;
    match ListenerOptions::new().name(name).create_tokio() {
        Ok(listener) => Ok((lock, listener)),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(BindError::AlreadyRunning),
        Err(e) => Err(BindError::Io(e)),
    }
}

pub fn spawn_detached_server(exe: &Path) -> io::Result<()> {
    Command::new(exe)
        .arg(SERVER_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn()
        .map(|_child| ())
}

pub fn terminate_pane(killer: &mut dyn ChildKiller, _pid: Option<u32>) {
    if let Err(e) = killer.kill() {
        tracing::debug!(error = %e, "failed to kill pane process");
    }
}

pub fn polled_control_key() -> Option<bool> {
    // SAFETY: GetAsyncKeyState has no pointer preconditions; it reads the current global key
    // state. The high bit is set while the key is down.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) };
    Some((state as u16 & 0x8000) != 0)
}

/// Whether the pane's child console currently has `ENABLE_VIRTUAL_TERMINAL_INPUT` set by an
/// attached application (for example tcell/lazygit).
///
/// The detached server temporarily attaches to the pane's console to read the shared input mode.
/// It only does so when the server itself has no console, so a foreground server is never
/// detached from the user's terminal. If the console cannot be opened, the caller keeps the
/// legacy raw input encoding.
pub fn pane_uses_vt_input(pid: Option<u32>) -> bool {
    let Some(pid) = pid else {
        return false;
    };
    // SAFETY: console handles are only opened after a successful AttachConsole below and closed
    // before FreeConsole; no pointers leave this function.
    unsafe {
        if !GetConsoleWindow().is_null() {
            return false;
        }
        if AttachConsole(pid) == 0 {
            return false;
        }
    }

    let console_name = wide("CONIN$");
    // SAFETY: `console_name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            console_name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let vt_input = if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        false
    } else {
        let mut mode = 0u32;
        // SAFETY: `handle` is a valid console handle opened just above.
        let ok = unsafe { GetConsoleMode(handle, &mut mode) } != 0;
        // SAFETY: `handle` was opened by CreateFileW and is closed once here.
        unsafe {
            CloseHandle(handle);
        }
        ok && mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0
    };
    // SAFETY: the matching AttachConsole above succeeded for this process.
    unsafe {
        FreeConsole();
    }
    vt_input
}

pub fn secure_dir(_path: &Path) -> io::Result<()> {
    // Windows named pipes and per-user profile directories are already user-scoped.
    Ok(())
}

pub fn clipboard_get_text() -> Option<String> {
    clipboard::get_text()
}

pub fn clipboard_set_text(text: &str) -> bool {
    clipboard::set_text(text)
}
