//! End-to-end smoke test against the real `fram` binary (Unix only: real PTY + real Unix socket).

#![cfg(unix)]

use std::io::BufReader;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use fram::config::Config;
use fram::paths::Paths;
use fram::protocol::*;
use interprocess::local_socket::Stream as LocalSocketStream;
use tempfile::TempDir;

const FRAM_BIN: &str = env!("CARGO_BIN_EXE_fram");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAY: Duration = Duration::from_millis(25);

fn hello(kind: ClientKind) -> Hello {
    Hello {
        protocol: PROTOCOL_VERSION,
        version: "0.1.0".to_string(),
        pid: std::process::id(),
        kind,
    }
}

/// A test client connection: frames are written from the test thread and read on a helper
/// thread (the blocking `interprocess` stream implements `Read`/`Write` for `&Stream`).
struct TestConn {
    stream: Arc<LocalSocketStream>,
    rx: Receiver<ServerMsg>,
}

impl TestConn {
    fn open(paths: &Paths) -> TestConn {
        let stream = fram::platform::connect_sync(paths).expect("connect to fram server");
        let stream = Arc::new(stream);
        let (tx, rx) = mpsc::channel();
        let reader_stream = Arc::clone(&stream);
        thread::spawn(move || {
            let mut reader = BufReader::new(&*reader_stream);
            while let Ok(message) = read_frame_sync::<_, ServerMsg>(&mut reader) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        TestConn { stream, rx }
    }

    fn send(&self, message: &ClientMsg) {
        let mut writer: &LocalSocketStream = &self.stream;
        write_frame_sync(&mut writer, message).expect("write frame to server");
    }

    fn recv(&self, timeout: Duration) -> Option<ServerMsg> {
        self.rx.recv_timeout(timeout).ok()
    }

    fn recv_until(
        &self,
        timeout: Duration,
        mut predicate: impl FnMut(&ServerMsg) -> bool,
    ) -> ServerMsg {
        let deadline = Instant::now() + timeout;
        let mut seen: Vec<String> = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for a message; seen: {seen:?}"
            );
            match self.recv(remaining) {
                Some(message) if predicate(&message) => return message,
                Some(message) => seen.push(short_name(&message)),
                None => {}
            }
        }
    }
}

fn short_name(message: &ServerMsg) -> String {
    match message {
        ServerMsg::Welcome { .. } => "welcome".to_string(),
        ServerMsg::Snapshot(_) => "snapshot".to_string(),
        ServerMsg::View(_) => "view".to_string(),
        ServerMsg::Pane(delta) => format!("pane({}x{} rev {})", delta.cols, delta.rows, delta.rev),
        ServerMsg::Toast(toast) => format!("toast({:?})", toast.level),
        ServerMsg::ClipboardSet { .. } => "clipboard".to_string(),
        ServerMsg::Status(_) => "status".to_string(),
        ServerMsg::Detached { reason } => format!("detached({reason:?})"),
        ServerMsg::Fatal { code, .. } => format!("fatal({code:?})"),
    }
}

/// Client-side mirror of the pane screen built from `Pane` deltas.
#[derive(Default)]
struct Screen {
    cols: u16,
    rows: u16,
    lines: Vec<Vec<String>>,
}

impl Screen {
    fn apply(&mut self, delta: &PaneDelta) {
        let cols = delta.cols as usize;
        match &delta.body {
            DeltaBody::Full { lines } => {
                self.cols = delta.cols;
                self.rows = delta.rows;
                self.lines = (0..delta.rows as usize)
                    .map(|row| line_symbols(lines.get(row), cols))
                    .collect();
            }
            DeltaBody::Partial { lines } => {
                if self.cols != delta.cols || self.rows != delta.rows {
                    return;
                }
                for update in lines {
                    if let Some(row) = self.lines.get_mut(update.row as usize) {
                        *row = line_symbols(Some(&update.line), cols);
                    }
                }
            }
        }
    }

    fn text(&self) -> String {
        self.lines
            .iter()
            .map(|row| row.concat())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn has_exact_row(&self, needle: &str) -> bool {
        self.lines.iter().any(|row| row.concat().trim() == needle)
    }
}

fn line_symbols(line: Option<&LineView>, cols: usize) -> Vec<String> {
    let mut row: Vec<String> = line
        .map(|line| {
            line.cells
                .iter()
                .take(cols)
                .map(|cell| cell.0.clone())
                .collect()
        })
        .unwrap_or_default();
    row.resize(cols, " ".to_string());
    row
}

fn wait_for_screen(
    conn: &TestConn,
    screen: &mut Screen,
    timeout: Duration,
    mut predicate: impl FnMut(&Screen) -> bool,
    what: &str,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate(screen) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for {what}; screen:\n{}", screen.text());
        }
        if let Some(ServerMsg::Pane(delta)) = conn.recv(remaining) {
            screen.apply(&delta);
        }
    }
}

fn attach(paths: &Paths, cols: u16, rows: u16) -> (TestConn, SessionView, Vec<PaneDelta>) {
    let conn = TestConn::open(paths);
    conn.send(&ClientMsg::Hello(hello(ClientKind::Attach { cols, rows })));
    match conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Welcome { protocol, .. }) => assert_eq!(protocol, PROTOCOL_VERSION),
        other => panic!("expected Welcome, got {other:?}"),
    }
    match conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Snapshot(snapshot)) => {
            let snapshot = *snapshot;
            (conn, snapshot.view, snapshot.panes)
        }
        other => panic!("expected Snapshot, got {other:?}"),
    }
}

/// A running `fram __server` child with an isolated config directory under `/tmp`.
struct TestServer {
    _dir: TempDir,
    paths: Paths,
    child: Child,
}

impl TestServer {
    fn start() -> TestServer {
        let dir = tempfile::Builder::new()
            .prefix("framt-")
            .tempdir_in("/tmp")
            .expect("create temp dir in /tmp");
        let paths = Paths::from_config_dir(dir.path().to_path_buf());
        paths.ensure_dirs().expect("create config dirs");

        let child = Command::new(FRAM_BIN)
            .arg("__server")
            .env("FRAM_CONFIG_DIR", paths.config_dir())
            .env("SHELL", "/bin/sh")
            .env("FRAM_LOG", "info")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fram __server");

        let server = TestServer {
            _dir: dir,
            paths,
            child,
        };
        server.wait_ready();
        server
    }

    fn wait_ready(&self) {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            if let Ok(stream) = fram::platform::connect_sync(&self.paths) {
                drop(stream);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "server did not start listening; log:\n{}",
                self.log()
            );
            thread::sleep(RETRY_DELAY);
        }
    }

    fn log(&self) -> String {
        let path = self.paths.logs_dir().join("fram-server.log");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| format!("<cannot read {}: {e}>", path.display()))
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().expect("try_wait on server child") {
                Some(status) => return status,
                None => {
                    assert!(
                        Instant::now() < deadline,
                        "server did not exit in time; log:\n{}",
                        self.log()
                    );
                    thread::sleep(RETRY_DELAY);
                }
            }
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn m0_attach_io_resize_detach_reattach_status_kill() {
    let mut server = TestServer::start();
    let paths = server.paths.clone();

    // ---- 1) First attach at 80x24 -----------------------------------------------------------
    let (conn, view, panes) = attach(&paths, 80, 24);
    assert_eq!(view.config, Config::default());
    assert_eq!(view.state.workspaces.len(), 1);
    assert_eq!(view.state.workspaces[0].tabs.len(), 1);
    assert_eq!(view.state.workspaces[0].tabs[0].panes.len(), 1);
    assert_eq!(panes.len(), 1);

    let first_delta = &panes[0];
    let pane_id = first_delta.pane;
    assert_eq!(view.focused, Some(pane_id));
    assert_eq!((first_delta.cols, first_delta.rows), (80, 24));
    match &first_delta.body {
        DeltaBody::Full { lines } => {
            assert_eq!(lines.len(), 24);
            assert!(lines.iter().all(|line| line.cells.len() == 80));
        }
        other => panic!("expected a full snapshot delta, got {other:?}"),
    }
    let mut screen = Screen::default();
    screen.apply(first_delta);

    // A second attach while the first client is attached is rejected.
    let second = TestConn::open(&paths);
    second.send(&ClientMsg::Hello(hello(ClientKind::Attach {
        cols: 80,
        rows: 24,
    })));
    match second.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Fatal {
            code: ErrorCode::AlreadyAttached,
            ..
        }) => {}
        other => panic!("expected Fatal(AlreadyAttached), got {other:?}"),
    }
    drop(second);

    // ---- 2) Input: paste and key events reach the shell --------------------------------------
    conn.send(&ClientMsg::Input(InputEvent::Paste {
        pane: None,
        text: "echo fram_m0_ok\n".to_string(),
    }));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("fram_m0_ok"),
        "paste output 'fram_m0_ok'",
    );

    for ch in "echo keys_ok".chars() {
        conn.send(&ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::Char(ch),
            mods: Mods::default(),
        })));
    }
    conn.send(&ClientMsg::Input(InputEvent::Key(KeyChord {
        code: KeyCodeDto::Enter,
        mods: Mods::default(),
    })));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("keys_ok"),
        "typed output 'keys_ok'",
    );

    // ---- 3) Resize updates the grid, the PTY and the viewport --------------------------------
    conn.send(&ClientMsg::Resize { cols: 50, rows: 12 });
    let resize_deadline = Instant::now() + FRAME_TIMEOUT;
    loop {
        let remaining = resize_deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for the resized full delta; screen:\n{}",
            screen.text()
        );
        match conn.recv(remaining) {
            Some(ServerMsg::Pane(delta)) => {
                screen.apply(&delta);
                if delta.cols == 50
                    && delta.rows == 12
                    && let DeltaBody::Full { lines } = &delta.body
                {
                    assert_eq!(lines.len(), 12);
                    assert!(lines.iter().all(|line| line.cells.len() == 50));
                    break;
                }
            }
            Some(_) => {}
            None => {}
        }
    }
    conn.send(&ClientMsg::Input(InputEvent::Paste {
        pane: None,
        text: "stty size\n".to_string(),
    }));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("12 50"),
        "stty size output '12 50' (PTY resize)",
    );

    // ---- 4) Detach and reattach: shell and history survive -----------------------------------
    conn.send(&ClientMsg::Detach);
    conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    });
    drop(conn);

    let (conn, view, panes) = attach(&paths, 50, 12);
    assert_eq!(view.focused, Some(pane_id));
    assert_eq!(panes.len(), 1);
    let snapshot_delta = &panes[0];
    assert_eq!(snapshot_delta.pane, pane_id);
    assert_eq!((snapshot_delta.cols, snapshot_delta.rows), (50, 12));
    match &snapshot_delta.body {
        DeltaBody::Full { lines } => {
            assert_eq!(lines.len(), 12);
            assert!(lines.iter().all(|line| line.cells.len() == 50));
        }
        other => panic!("expected a full snapshot delta after reattach, got {other:?}"),
    }
    let mut screen = Screen::default();
    screen.apply(snapshot_delta);
    assert!(
        screen.text().contains("fram_m0_ok"),
        "output from before detach is missing:\n{}",
        screen.text()
    );
    assert!(
        screen.text().contains("keys_ok"),
        "output from before detach is missing:\n{}",
        screen.text()
    );

    conn.send(&ClientMsg::Input(InputEvent::Paste {
        pane: None,
        text: "echo second_ok\n".to_string(),
    }));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("second_ok"),
        "paste output 'second_ok' after reattach",
    );

    // A synchronized update (DEC 2026) that is never terminated must still be flushed by the
    // server's timer (vte's sync timeout is 150 ms), so the command output becomes visible.
    conn.send(&ClientMsg::Input(InputEvent::Paste {
        pane: None,
        text: "printf '\\033[?2026h'; echo sync_ok\n".to_string(),
    }));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("sync_ok"),
        "output 'sync_ok' flushed by the synchronized-update timer",
    );

    // ---- 5) Status via control connection and via `fram ls` -----------------------------------
    let status_conn = TestConn::open(&paths);
    status_conn.send(&ClientMsg::Hello(hello(ClientKind::Status)));
    let info = match status_conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Status(info)) => info,
        other => panic!("expected Status, got {other:?}"),
    };
    assert_eq!(info.protocol, PROTOCOL_VERSION);
    assert_eq!(info.pid, server.child.id());
    assert_eq!(info.workspaces.len(), 1);
    let attached = info.attached.expect("attached client info");
    assert_eq!((attached.cols, attached.rows), (50, 12));
    assert_eq!(attached.pid, std::process::id());
    let workspace = &info.workspaces[0];
    assert_eq!(workspace.tabs, 1);
    assert!(workspace.active);
    assert_eq!(workspace.panes.len(), 1);
    assert_eq!(workspace.panes[0].id, pane_id);
    assert!(!workspace.panes[0].exited);
    assert!(workspace.panes[0].pid.is_some());
    assert_eq!(
        std::path::PathBuf::from(&workspace.panes[0].cwd),
        std::env::current_dir().expect("current dir"),
        "the initial pane runs in the server's working directory"
    );
    drop(status_conn);

    let output = Command::new(FRAM_BIN)
        .arg("ls")
        .env("FRAM_CONFIG_DIR", paths.config_dir())
        .output()
        .expect("run fram ls");
    assert!(output.status.success(), "fram ls failed: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("attached: pid"),
        "unexpected ls output:\n{stdout}"
    );
    assert!(stdout.contains("50x12"), "unexpected ls output:\n{stdout}");
    assert!(
        stdout.contains(&format!("pane {pane_id}")),
        "unexpected ls output:\n{stdout}"
    );

    // ---- 6) Kill: controller and attached client are notified, server exits -------------------
    let kill_conn = TestConn::open(&paths);
    kill_conn.send(&ClientMsg::Hello(hello(ClientKind::Kill)));
    match kill_conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Detached {
            reason: DetachReason::Killed,
        }) => {}
        other => panic!("expected Detached(Killed) for the kill request, got {other:?}"),
    }
    match conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached {
            reason: DetachReason::Killed,
        } => {}
        other => panic!("expected Detached(Killed) for the attached client, got {other:?}"),
    }
    drop(conn);
    drop(kill_conn);

    let status = server.wait_exit(EXIT_TIMEOUT);
    assert!(
        status.success(),
        "server exited with {status:?}; log:\n{}",
        server.log()
    );
    assert!(
        fram::platform::connect_sync(&paths).is_err(),
        "socket still accepts connections after kill"
    );
    assert!(
        !paths.socket_file().exists(),
        "socket file still exists after kill"
    );

    let log = server.log();
    assert!(
        log.contains("fram server starting"),
        "log missing startup line:\n{log}"
    );
    assert!(
        log.contains("client attached"),
        "log missing attach line:\n{log}"
    );
    assert!(
        log.contains("fram server stopped"),
        "log missing shutdown line:\n{log}"
    );
}

#[test]
fn cli_without_server_reports_not_running() {
    let dir = tempfile::Builder::new()
        .prefix("framt-")
        .tempdir_in("/tmp")
        .expect("create temp dir in /tmp");
    let config_dir = dir.path().join("cfg");
    let config_dir_str = config_dir.to_string_lossy().to_string();

    for args in [["ls"], ["kill"]] {
        let output = Command::new(FRAM_BIN)
            .args(args)
            .env("FRAM_CONFIG_DIR", &config_dir_str)
            .output()
            .expect("run fram");
        assert_eq!(output.status.code(), Some(1), "args {args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("no server running"),
            "args {args:?}: stderr {stderr:?}"
        );
    }

    let output = Command::new(FRAM_BIN)
        .arg("--version")
        .output()
        .expect("run fram --version");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("fram"), "version output: {stdout:?}");

    let help = Command::new(FRAM_BIN)
        .arg("--help")
        .output()
        .expect("run fram --help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("attach"));
    assert!(help_text.contains("ls"));
    assert!(help_text.contains("kill"));
    assert!(
        !help_text.contains("__server"),
        "hidden subcommand must not be listed:\n{help_text}"
    );
}
