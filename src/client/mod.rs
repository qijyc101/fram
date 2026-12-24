//! TUI client: connects to the server, renders panes with ratatui and forwards input.
//!
//! Threads:
//! * main thread — event loop, frame drawing, protocol writes;
//! * input thread — raw console VT input parsing on Windows ([`win_input`]), blocking
//!   `crossterm::event::read()` on Unix;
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
pub mod paste;
pub mod render;
pub mod scrollbar;
pub mod settings;
pub mod terminal_view;
pub mod tui;
#[cfg(windows)]
pub mod win_input;

use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use crossterm::event::Event;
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
/// Maximum event-loop wait while a context menu tracks a polled modifier or an active pane title
/// drag updates its docking preview on Windows.
const MODIFIER_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Capacity of the bounded client event queue shared by the input and network threads.
pub const CLIENT_EVENT_QUEUE_CAPACITY: usize = 1024;
/// Maximum number of queued events drained per event-loop iteration so that continuous input
/// or output traffic cannot starve redraws and timers.
pub const CLIENT_EVENTS_PER_ITERATION: usize = 128;
const FALLBACK_COLS: u16 = 80;
const FALLBACK_ROWS: u16 = 24;
/// Maximum number of characters written into the outer terminal title.
const MAX_TERMINAL_TITLE_CHARS: usize = 120;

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

    let (tx, rx) = mpsc::sync_channel::<ClientEvent>(CLIENT_EVENT_QUEUE_CAPACITY);
    let input_thread = events::spawn_input_thread(tx.clone());
    let net_thread = events::spawn_net_reader(reader, tx.clone());
    drop(tx);
    if input_thread.is_none() || net_thread.is_none() {
        guard.finish();
        return Err("failed to start client I/O threads".to_string());
    }

    let mut app = ClientApp::new(view, panes, Box::new(conn), (cols, rows));

    let mut first_frame = true;
    let mut last_title: Option<String> = None;
    let exit_reason: Option<ExitReason> = loop {
        // Raw VT input on Windows does not deliver console resize records, so poll the terminal
        // size each iteration and route changes through the normal resize handler.
        #[cfg(windows)]
        poll_terminal_resize(&mut app);

        let polled_control = crate::platform::polled_control_key();
        if let Some(held) = polled_control {
            app.sync_polled_control(held);
        }

        let title = app.terminal_title();
        if last_title.as_deref() != Some(title.as_str()) {
            if let Err(error) = write_terminal_title(&title) {
                tracing::warn!(%error, "failed to set terminal title");
            }
            last_title = Some(title);
        }

        if app.dirty || first_frame {
            first_frame = false;
            app.dirty = false;
            draw_frame(&mut guard, &app)?;
        }

        let mut timeout = TICK;
        if let Some(deadline) = app.tooltip_deadline() {
            timeout = timeout.min(deadline.saturating_duration_since(Instant::now()));
        }
        if polled_control.is_some() && app.wants_fast_control_poll() {
            timeout = timeout.min(MODIFIER_POLL_INTERVAL);
        }
        match rx.recv_timeout(timeout) {
            Ok(event) => {
                apply_event(&mut app, event);
                drain_pending_events(&rx, |event| apply_event(&mut app, event));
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

    // Restore the terminal before anything is printed. The input thread is still blocked reading
    // terminal input; the process exits right after this function returns.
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

/// Builds an OSC 2 title sequence for the outer terminal.
///
/// Control characters are stripped and the title is capped to a reasonable length so a
/// workspace name can never inject terminal commands into the outer terminal.
fn terminal_title_sequence(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TERMINAL_TITLE_CHARS)
        .collect();
    let cleaned = if cleaned.trim().is_empty() {
        "fram"
    } else {
        cleaned.as_str()
    };
    format!("\x1b]2;{cleaned}\x07")
}

/// Writes the OSC 2 title sequence to the outer terminal so its window/tab shows `title`.
fn write_terminal_title(title: &str) -> Result<(), String> {
    use std::io::Write;

    let mut out = std::io::stdout();
    out.write_all(terminal_title_sequence(title).as_bytes())
        .and_then(|_| out.flush())
        .map_err(|error| error.to_string())
}

fn draw_frame(guard: &mut TerminalGuard, app: &ClientApp) -> Result<(), String> {
    guard
        .terminal_mut()
        .draw(|frame| render::draw(frame, app))
        .map(|_| ())
        .map_err(|e| format!("failed to draw frame: {e}"))
}

/// Applies up to [`CLIENT_EVENTS_PER_ITERATION`] queued events without blocking.
///
/// Returns the number of events applied.
fn drain_pending_events(
    rx: &mpsc::Receiver<ClientEvent>,
    mut apply: impl FnMut(ClientEvent),
) -> usize {
    let mut applied = 0;
    for _ in 0..CLIENT_EVENTS_PER_ITERATION {
        match rx.try_recv() {
            Ok(event) => {
                apply(event);
                applied += 1;
            }
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
        }
    }
    applied
}

/// Polls the console terminal size on Windows and routes changes through the resize handler.
#[cfg(windows)]
fn poll_terminal_resize(app: &mut ClientApp) {
    let Ok((cols, rows)) = crossterm::terminal::size() else {
        return;
    };
    let size = (cols.max(MIN_COLS), rows.max(MIN_ROWS));
    if size != app.size {
        app.handle_term(Event::Resize(size.0, size.1));
    }
}

fn apply_event(app: &mut ClientApp, event: ClientEvent) {
    match event {
        ClientEvent::Term(event) => app.handle_term(event),
        #[cfg(windows)]
        ClientEvent::PasteTooLarge => app.input_too_large(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_drain_is_bounded_per_iteration() {
        let (tx, rx) = mpsc::sync_channel::<ClientEvent>(CLIENT_EVENT_QUEUE_CAPACITY);
        let queued = CLIENT_EVENTS_PER_ITERATION + 5;
        for _ in 0..queued {
            tx.send(ClientEvent::ConnLost("queued".to_string()))
                .expect("send to bounded queue");
        }

        let mut seen = 0;
        assert_eq!(
            drain_pending_events(&rx, |_| seen += 1),
            CLIENT_EVENTS_PER_ITERATION
        );
        assert_eq!(seen, CLIENT_EVENTS_PER_ITERATION);
        assert_eq!(drain_pending_events(&rx, |_| seen += 1), 5);
        assert_eq!(seen, queued);
        assert_eq!(drain_pending_events(&rx, |_| seen += 1), 0);
    }

    #[test]
    fn terminal_title_sequence_sanitizes_control_characters() {
        assert_eq!(terminal_title_sequence("Проект"), "\x1b]2;Проект\x07");
        assert_eq!(terminal_title_sequence("  "), "\x1b]2;fram\x07");
        assert_eq!(
            terminal_title_sequence("evil\x1b]0;x\x07name"),
            "\x1b]2;evil]0;xname\x07"
        );
        let long = "a".repeat(MAX_TERMINAL_TITLE_CHARS + 20);
        let sequence = terminal_title_sequence(&long);
        assert!(sequence.ends_with("\x07"));
        assert_eq!(
            sequence.chars().filter(|c| *c == 'a').count(),
            MAX_TERMINAL_TITLE_CHARS
        );
    }
}
