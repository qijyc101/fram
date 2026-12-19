//! Unix (macOS) platform adapters.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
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
/// Permission bits of the local socket.
const SOCKET_FILE_MODE: u32 = 0o600;
/// Connect timeout used when probing whether an existing socket is alive.
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// Fallback shell when `$SHELL` is unset or empty.
const FALLBACK_SHELL: &str = "/bin/zsh";

/// On Unix the socket file itself is the single-instance lock; there is no extra OS handle.
#[derive(Debug)]
pub struct InstanceLock;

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

    let socket_path = paths.socket_file();
    let name = socket_address(paths).map_err(BindError::Message)?;

    let listener = match ListenerOptions::new().name(name.clone()).create_tokio() {
        Ok(listener) => listener,
        Err(first_error) => {
            // A socket file already exists. If somebody answers on it, another server is alive;
            // otherwise it is a leftover from a crashed server and can be removed.
            if !socket_path.exists() {
                return Err(BindError::Io(first_error));
            }
            if probe_existing(paths) {
                return Err(BindError::AlreadyRunning);
            }
            match fs::remove_file(&socket_path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(BindError::Io(e)),
            }
            match ListenerOptions::new().name(name).create_tokio() {
                Ok(listener) => listener,
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                    return Err(BindError::AlreadyRunning);
                }
                Err(e) => return Err(BindError::Io(e)),
            }
        }
    };

    if let Err(e) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(SOCKET_FILE_MODE))
    {
        return Err(BindError::Message(format!(
            "failed to restrict permissions of {}: {e}",
            socket_path.display()
        )));
    }

    Ok((InstanceLock, listener))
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

pub fn secure_dir(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(CONFIG_DIR_MODE))
}
