//! TUI client: connects to the server, renders panes with ratatui and forwards input.
//!
//! Threads:
//! * main thread — event loop, frame drawing, protocol writes;
//! * input thread — blocking `crossterm::event::read()`;
//! * network reader thread — blocking `read_frame_sync` on the connection.

pub mod app;
pub mod borders;
pub mod connect;
pub mod cursor;
pub mod dialogs;
pub mod events;
pub mod hints;
pub mod menu;
pub mod overlays;
pub mod render;
pub mod settings;
pub mod terminal_view;
pub mod tui;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::i18n;
use crate::paths::Paths;
use crate::terminal::{MIN_COLS, MIN_ROWS};

use app::{ClientApp, ExitReason};
use events::ClientEvent;
use tui::TerminalGuard;

/// Log file written next to the other fram files.
pub const CLIENT_LOG_FILE: &str = "fram-client.log";
/// Environment variable with the tracing filter for the client log.
pub const LOG_ENV_VAR: &str = "FRAM_LOG";
/// Default tracing filter.
pub const DEFAULT_LOG_FILTER: &str = "info";
const TICK: Duration = Duration::from_millis(100);
const FALLBACK_COLS: u16 = 80;
const FALLBACK_ROWS: u16 = 24;

/// Initializes client file logging into `<config>/logs/fram-client.log`.
pub fn init_logging(paths: &Paths) -> Result<WorkerGuard, String> {
    let appender = tracing_appender::rolling::never(paths.logs_dir(), CLIENT_LOG_FILE);
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter =
        EnvFilter::try_from_env(LOG_ENV_VAR).unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init()
        .map_err(|e| format!("failed to initialize client logging: {e}"))?;
    Ok(guard)
}

/// Connects (spawning the server if needed) and runs the interactive TUI until detach, quit or a
/// fatal error. Terminal state is always restored before returning.
pub fn run_attach(paths: Paths) -> Result<(), String> {
    if let Err(error) = paths.ensure_dirs() {
        return Err(format!(
            "failed to create {}: {error}",
            paths.config_dir().display()
        ));
    }
    let _log_guard = match init_logging(&paths) {
        Ok(guard) => Some(guard),
        Err(error) => {
            eprintln!("fram: warning: {error}");
            None
        }
    };

    let result = run_attach_inner(&paths);
    drop(_log_guard);
    result
}

fn run_attach_inner(paths: &Paths) -> Result<(), String> {
    let (cols, rows) = initial_size();
    tracing::info!(cols, rows, "connecting to fram server");

    let attached = connect::attach(paths, cols, rows)?;
    let connect::Attached {
        conn,
        reader,
        view,
        panes,
    } = attached;
    let lang = view.config.language;

    // From here on the terminal is in raw mode; `guard` restores it on every exit path.
    let mut guard = TerminalGuard::enter()?;

    let (tx, rx) = mpsc::channel::<ClientEvent>();
    let input_thread = events::spawn_input_thread(tx.clone());
    let net_thread = events::spawn_net_reader(reader, tx.clone());
    drop(tx);
    if input_thread.is_none() || net_thread.is_none() {
        guard.finish();
        return Err("failed to start client I/O threads".to_string());
    }

    let mut app = ClientApp::new(view, panes, Box::new(conn), (cols, rows));

    let mut first_frame = true;
    let exit_reason: Option<ExitReason> = loop {
        if app.dirty || first_frame {
            first_frame = false;
            app.dirty = false;
            draw_frame(&mut guard, &app)?;
        }

        match rx.recv_timeout(TICK) {
            Ok(event) => {
                apply_event(&mut app, event);
                while let Ok(event) = rx.try_recv() {
                    apply_event(&mut app, event);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if app.should_quit.is_none() {
                    app.should_quit =
                        Some(ExitReason::ConnLost("client event loop closed".to_string()));
                }
            }
        }

        let now = Instant::now();
        app.expire_toasts(now);
        app.tick(now);

        if let Some(reason) = app.should_quit.take() {
            break Some(reason);
        }
    };

    // Restore the terminal before anything is printed. The input thread is still blocked in
    // `crossterm::event::read()`; the process exits right after this function returns.
    guard.finish();
    drop(input_thread);
    drop(net_thread);

    match exit_reason {
        Some(ExitReason::Detached) | None => Ok(()),
        Some(ExitReason::ConnLost(detail)) => Err(format!(
            "{}: {detail} (see logs in {})",
            i18n::t(lang, "client.conn_lost"),
            paths.logs_dir().display()
        )),
        Some(other) => match other.message(lang) {
            Some(message) => Err(message),
            None => Ok(()),
        },
    }
}

fn draw_frame(guard: &mut TerminalGuard, app: &ClientApp) -> Result<(), String> {
    guard
        .terminal_mut()
        .draw(|frame| render::draw(frame, app))
        .map(|_| ())
        .map_err(|e| format!("failed to draw frame: {e}"))
}

fn apply_event(app: &mut ClientApp, event: ClientEvent) {
    match event {
        ClientEvent::Term(event) => app.handle_term(event),
        ClientEvent::Server(message) => app.handle_server(message),
        ClientEvent::ConnLost(detail) => {
            if app.should_quit.is_none() {
                app.should_quit = Some(ExitReason::ConnLost(detail));
            }
        }
        ClientEvent::InputFailed(detail) => {
            if app.should_quit.is_none() {
                app.should_quit = Some(ExitReason::InputFailed(detail));
            }
        }
    }
}

fn initial_size() -> (u16, u16) {
    match crossterm::terminal::size() {
        Ok((cols, rows)) => (cols.max(MIN_COLS), rows.max(MIN_ROWS)),
        Err(error) => {
            tracing::warn!(error = %error, "cannot determine terminal size; using fallback");
            (FALLBACK_COLS, FALLBACK_ROWS)
        }
    }
}
