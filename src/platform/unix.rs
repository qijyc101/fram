//! Unix (macOS) platform adapters.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use interprocess::ConnectWaitMode;
use interprocess::local_socket::tokio::Listener as TokioListener;
use interprocess::local_socket::{
    ConnectOptions, GenericFilePath, ListenerOptions, Name, Stream as LocalSocketStream, ToFsName,
};
use portable_pty::ChildKiller;

use super::{BindError, SERVER_ARG, ShellSpec};
use crate::paths::Paths;

/// Permission bits of the config directory created by fram.
const CONFIG_DIR_MODE: u32 = 0o700;
/// Permission bits of the instance lock file.
const LOCK_FILE_MODE: u32 = 0o600;
/// Permission bits of the local socket.
const SOCKET_FILE_MODE: u32 = 0o600;
/// Connect timeout used when probing whether an existing socket is alive.
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// Fallback shell when `$SHELL` is unset or empty.
const FALLBACK_SHELL: &str = "/bin/zsh";

/// Holds the open instance lock file; dropping it closes the descriptor and releases the flock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: fs::File,
}

pub fn default_shell() -> ShellSpec {
    match std::env::var("SHELL") {
        Ok(shell) if !shell.trim().is_empty() => ShellSpec {
            program: shell,
            args: Vec::new(),
        },
        _ => ShellSpec {
            program: FALLBACK_SHELL.to_string(),
            args: Vec::new(),
        },
    }
}

pub fn socket_display(paths: &Paths) -> String {
    paths.socket_file().display().to_string()
}

pub fn socket_address(paths: &Paths) -> Result<Name<'static>, String> {
    let file = paths.socket_file();
    let display = file.display().to_string();
    file.to_fs_name::<GenericFilePath>()
        .map_err(|e| format!("invalid socket path {display}: {e}"))
}

pub fn connect_sync(paths: &Paths) -> io::Result<LocalSocketStream> {
    let name = socket_address(paths).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    ConnectOptions::new()
        .name(name)
        .wait_mode(ConnectWaitMode::Timeout(PROBE_TIMEOUT))
        .connect_sync()
}

pub fn bind_server_listener(paths: &Paths) -> Result<(InstanceLock, TokioListener), BindError> {
    paths.ensure_dirs().map_err(BindError::Io)?;
    let lock = acquire_instance_lock(paths)?;

    let socket_path = paths.socket_file();
    let name = socket_address(paths).map_err(BindError::Message)?;
    let listener = bind_socket_under_lock(paths, &socket_path, name)?;

    if let Err(e) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(SOCKET_FILE_MODE))
    {
        return Err(BindError::Message(format!(
            "failed to restrict permissions of {}: {e}",
            socket_path.display()
        )));
    }

    Ok((lock, listener))
}

/// Creates the listening socket while the instance lock is held.
///
/// If binding fails because a path exists, only a stale Unix socket owned by the current user may
/// be removed; non-socket paths (regular files, symlinks, directories) are never deleted.
fn bind_socket_under_lock(
    paths: &Paths,
    socket_path: &Path,
    name: Name<'static>,
) -> Result<TokioListener, BindError> {
    match ListenerOptions::new().name(name.clone()).create_tokio() {
        Ok(listener) => Ok(listener),
        Err(_first_error) => {
            let metadata = match fs::symlink_metadata(socket_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // The path vanished between the failed bind and this inspection; retry the
                    // bind once instead of failing on the transient race.
                    return match ListenerOptions::new().name(name).create_tokio() {
                        Ok(listener) => Ok(listener),
                        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                            Err(BindError::AlreadyRunning)
                        }
                        Err(e) => Err(BindError::Io(e)),
                    };
                }
                Err(error) => return Err(BindError::Io(error)),
            };
            if !metadata.file_type().is_socket() {
                return Err(BindError::Message(format!(
                    "refusing to remove non-socket {}",
                    socket_path.display()
                )));
            }
            // SAFETY: `geteuid` is a plain syscall wrapper with no preconditions.
            let euid = unsafe { libc::geteuid() };
            if metadata.uid() != euid {
                return Err(BindError::Message(format!(
                    "refusing to remove socket {} not owned by the current user",
                    socket_path.display()
                )));
            }
            if probe_existing(paths) {
                return Err(BindError::AlreadyRunning);
            }
            match fs::remove_file(socket_path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(BindError::Io(e)),
            }
            match ListenerOptions::new().name(name).create_tokio() {
                Ok(listener) => Ok(listener),
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => Err(BindError::AlreadyRunning),
                Err(e) => Err(BindError::Io(e)),
            }
        }
    }
}

/// Opens/creates the `fram.lock` file with private permissions and acquires an exclusive,
/// non-blocking `flock` on it.
fn acquire_instance_lock(paths: &Paths) -> Result<InstanceLock, BindError> {
    let lock_path = paths.lock_file();
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    options.mode(LOCK_FILE_MODE);
    options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = options.open(&lock_path).map_err(BindError::Io)?;
    if let Err(error) = file.set_permissions(fs::Permissions::from_mode(LOCK_FILE_MODE)) {
        return Err(BindError::Message(format!(
            "failed to restrict permissions of {}: {error}",
            lock_path.display()
        )));
    }

    // SAFETY: `flock` operates on the valid open descriptor `file`.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == -1 {
        let error = io::Error::last_os_error();
        let code = error.raw_os_error();
        if code == Some(libc::EWOULDBLOCK) || code == Some(libc::EAGAIN) {
            return Err(BindError::AlreadyRunning);
        }
        return Err(BindError::Io(error));
    }

    Ok(InstanceLock { _file: file })
}

fn probe_existing(paths: &Paths) -> bool {
    match connect_sync(paths) {
        Ok(stream) => {
            drop(stream);
            true
        }
        Err(_) => false,
    }
}

pub fn spawn_detached_server(exe: &Path) -> io::Result<()> {
    let mut command = Command::new(exe);
    command
        .arg(SERVER_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: `setsid` is async-signal-safe and only touches the forked child before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = command.spawn()?;
    // Reap the child if it exits while the client is still running; never block the caller.
    let _ = std::thread::Builder::new()
        .name("fram-server-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

pub fn pane_uses_vt_input(_pid: Option<u32>) -> bool {
    false
}

pub fn terminate_pane(killer: &mut dyn ChildKiller, pid: Option<u32>) {
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        // The pane shell is a session leader, so its pid is also its process group id.
        // SAFETY: plain syscall with a validated pid.
        let result = unsafe { libc::kill(-pid, libc::SIGHUP) };
        if result == -1 {
            let error = io::Error::last_os_error();
            tracing::debug!(pid, error = %error, "failed to send SIGHUP to pane process group");
        }
    }
    if let Err(e) = killer.kill() {
        tracing::debug!(error = %e, "failed to kill pane process");
    }
}

/// No-op guard: Unix terminals already deliver raw VT input through termios raw mode.
#[derive(Debug)]
pub struct VtInputGuard;

pub fn enter_vt_input() -> io::Result<VtInputGuard> {
    Ok(VtInputGuard)
}

pub fn polled_control_key() -> Option<bool> {
    None
}

pub fn secure_dir(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(CONFIG_DIR_MODE))
}

/// Reads non-empty text from the macOS clipboard via `pbpaste`.
#[cfg(target_os = "macos")]
pub fn clipboard_get_text() -> Option<String> {
    let output = Command::new("pbpaste").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    if text.is_empty() { None } else { Some(text) }
}

/// Writes text to the macOS clipboard via `pbcopy`.
#[cfg(target_os = "macos")]
pub fn clipboard_set_text(text: &str) -> bool {
    use std::io::Write;
    let Ok(mut child) = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    if !wrote {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|status| status.success())
}

/// Clipboard access is unavailable on non-macOS Unix targets.
#[cfg(not(target_os = "macos"))]
pub fn clipboard_get_text() -> Option<String> {
    None
}

/// Clipboard writes are unavailable on non-macOS Unix targets.
#[cfg(not(target_os = "macos"))]
pub fn clipboard_set_text(_text: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::from_config_dir(dir.path().to_path_buf());
        paths.ensure_dirs().expect("ensure dirs");

        let first = acquire_instance_lock(&paths).expect("first lock");
        assert!(matches!(
            acquire_instance_lock(&paths),
            Err(BindError::AlreadyRunning)
        ));
        let mode = fs::metadata(paths.lock_file())
            .expect("lock meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, LOCK_FILE_MODE);

        drop(first);
        assert!(acquire_instance_lock(&paths).is_ok());
    }
}
