//! The fram server daemon.
//!
//! The server owns PTYs, shell processes, terminal emulators and the layout state. It is started
//! either in the background by the client (`fram __server`) or explicitly for debugging. The
//! [`core`] actor processes all events; [`session`] handles client connections; [`status`] builds
//! replies for `fram ls`.

pub mod core;
pub mod session;
pub mod status;

use std::collections::BTreeMap;
use std::path::PathBuf;

use tokio::sync::mpsc;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::i18n;
use crate::model::PersistedState;
use crate::paths::Paths;
use crate::platform::{self, BindError};
use crate::terminal::{self, PaneEvent, SpawnSpec};

pub use crate::terminal::{DEFAULT_COLS, DEFAULT_ROWS};

/// Log file written next to the other fram files.
pub const SERVER_LOG_FILE: &str = "fram-server.log";
/// Environment variable with the tracing filter for the server log.
pub const LOG_ENV_VAR: &str = "FRAM_LOG";
/// Default tracing filter.
pub const DEFAULT_LOG_FILTER: &str = "info";
/// Capacity of the core event queue.
pub const EVENT_QUEUE_CAPACITY: usize = 4096;
/// Generation number of the initial pane runtime.
pub const FIRST_GENERATION: u64 = 1;

/// Initializes file logging into `<config>/logs/fram-server.log`.
///
/// The returned guard must be kept alive for as long as the process runs so buffered log lines
/// are flushed.
pub fn init_logging(paths: &Paths) -> Result<WorkerGuard, String> {
    let appender = tracing_appender::rolling::never(paths.logs_dir(), SERVER_LOG_FILE);
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter =
        EnvFilter::try_from_env(LOG_ENV_VAR).unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init()
        .map_err(|e| format!("failed to initialize server logging: {e}"))?;
    Ok(guard)
}

/// Runs the server until it is shut down (`fram kill`, `Command::Quit`, a signal, or `on_close =
/// "quit"` when the last client detaches).
///
/// Returns `Ok(())` if another server is already running.
pub async fn run_server(paths: Paths) -> Result<(), String> {
    paths
        .ensure_dirs()
        .map_err(|e| format!("failed to create {}: {e}", paths.config_dir().display()))?;
    let _log_guard = init_logging(&paths)?;

    let (config, config_warning) = Config::load(&paths.config_file());
    if let Some(warning) = &config_warning {
        tracing::warn!(warning = %warning, "configuration problem; using defaults where needed");
    }

    let (_instance_lock, listener) = match platform::bind_server_listener(&paths) {
        Ok(bound) => bound,
        Err(BindError::AlreadyRunning) => {
            tracing::info!("another fram server is already running; exiting");
            return Ok(());
        }
        Err(BindError::Io(error)) => {
            tracing::error!(error = %error, "failed to bind server socket");
            return Err(format!(
                "failed to bind server socket {}: {error}",
                paths.socket_display()
            ));
        }
        Err(BindError::Message(message)) => {
            tracing::error!(error = %message, "failed to bind server socket");
            return Err(message);
        }
    };

    tracing::info!(
        version = crate::VERSION,
        pid = std::process::id(),
        socket = %paths.socket_display(),
        "fram server starting"
    );

    let (workspace_name, workspace_path, cwd) = initial_location(config.language);
    let (state, active_pane) = PersistedState::single_pane(&workspace_name, &workspace_path, &cwd);

    let shell = platform::default_shell();
    let configured = config.default_shell.trim();
    let program = if configured.is_empty() {
        shell.program
    } else {
        configured.to_string()
    };
    let spec = SpawnSpec {
        pane: active_pane,
        program: program.clone(),
        args: shell.args,
        cwd,
    };

    let (core_tx, core_rx) = mpsc::channel::<core::ServerEvent>(EVENT_QUEUE_CAPACITY);
    // Pane threads use an unbounded channel (they must never block on a full queue); a
    // forwarder task moves those events into the bounded core queue, preserving their order.
    // New panes spawned later reuse the same sender stored in `ServerState`.
    let (pane_tx, mut pane_rx) = mpsc::unbounded_channel::<PaneEvent>();
    let runtime = match terminal::spawn_pane(
        spec,
        (DEFAULT_COLS, DEFAULT_ROWS),
        FIRST_GENERATION,
        pane_tx.clone(),
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(pane = active_pane, error = %error, program = %program, "failed to start initial shell");
            return Err(error.to_string());
        }
    };
    tracing::info!(pane = active_pane, pid = ?runtime.pid, program = %program, "initial shell started");

    let mut runtime_map = BTreeMap::new();
    runtime_map.insert(active_pane, runtime);
    let server_state = core::ServerState::new(
        paths.clone(),
        config,
        config_warning,
        state,
        runtime_map,
        FIRST_GENERATION.saturating_add(1),
        core_tx.clone(),
        pane_tx,
    );

    let pane_forwarder = tokio::spawn({
        let tx = core_tx.clone();
        async move {
            while let Some(event) = pane_rx.recv().await {
                if tx.send(core::ServerEvent::Pane(event)).await.is_err() {
                    break;
                }
            }
        }
    });
    let core_task = tokio::spawn(core::run(server_state, core_rx));
    let accept_task = tokio::spawn(session::accept_loop(listener, core_tx.clone()));
    let signal_task = tokio::spawn({
        let tx = core_tx.clone();
        async move {
            if shutdown_signal().await {
                let _ = tx.send(core::ServerEvent::Shutdown).await;
            }
        }
    });
    drop(core_tx);

    let result = core_task.await;
    pane_forwarder.abort();
    accept_task.abort();
    signal_task.abort();
    let _ = pane_forwarder.await;
    let _ = accept_task.await;
    let _ = signal_task.await;

    match result {
        Ok(inner) => inner,
        Err(join_error) => {
            tracing::error!(error = %join_error, "server core task failed");
            Err(format!("server core task failed: {join_error}"))
        }
    }
}

/// Workspace name, workspace path and cwd of the initial pane: the current directory, or the
/// home directory if the current directory cannot be determined.
fn initial_location(lang: crate::config::Lang) -> (String, PathBuf, PathBuf) {
    let dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!(error = %error, "cannot determine current directory; using home");
            platform::home_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
    };
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| i18n::t(lang, "workspace.default_name").to_string());
    (name, dir.clone(), dir)
}

#[cfg(unix)]
async fn shutdown_signal() -> bool {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = match signal(SignalKind::interrupt()) {
        Ok(stream) => stream,
        Err(error) => {
            tracing::warn!(error = %error, "failed to install SIGINT handler");
            return false;
        }
    };
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(stream) => stream,
        Err(error) => {
            tracing::warn!(error = %error, "failed to install SIGTERM handler");
            return false;
        }
    };
    let mut hangup = match signal(SignalKind::hangup()) {
        Ok(stream) => stream,
        Err(error) => {
            tracing::warn!(error = %error, "failed to install SIGHUP handler");
            return false;
        }
    };

    tokio::select! {
        _ = interrupt.recv() => tracing::info!("received SIGINT"),
        _ = terminate.recv() => tracing::info!("received SIGTERM"),
        _ = hangup.recv() => tracing::info!("received SIGHUP"),
    }
    true
}

#[cfg(windows)]
async fn shutdown_signal() -> bool {
    match tokio::signal::ctrl_c().await {
        Ok(()) => {
            tracing::info!("received Ctrl+C");
            true
        }
        Err(error) => {
            tracing::warn!(error = %error, "failed to listen for Ctrl+C");
            false
        }
    }
}
