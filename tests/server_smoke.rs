//! End-to-end smoke test against the real `fram` binary (Unix only: real PTY + real Unix socket).

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::BufReader;
use std::path::Path;
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use fram::config::{Config, Lang};
use fram::i18n;
use fram::layout::{Rect, compute_layout};
use fram::model::{Axis, Dir, PaneId, SplitNode, SplitPath};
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
        TestServer::start_with_config("")
    }

    fn start_with_config(config_toml: &str) -> TestServer {
        let dir = tempfile::Builder::new()
            .prefix("framt-")
            .tempdir_in("/tmp")
            .expect("create temp dir in /tmp");
        let paths = Paths::from_config_dir(dir.path().to_path_buf());
        paths.ensure_dirs().expect("create config dirs");
        if !config_toml.is_empty() {
            std::fs::write(paths.config_file(), config_toml).expect("write config.toml");
        }

        let child = ProcessCommand::new(FRAM_BIN)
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

    fn dir(&self) -> &Path {
        self._dir.path()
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

    // The pane inside the 1-cell application frame owns the terminal: 80x24 screen minus a
    // 24-column sidebar, a 1-row tab bar and 1-cell borders on every side -> 54x21.
    assert_eq!(view.layout.sidebar, Rect::new(0, 0, 24, 24));
    assert_eq!(view.layout.tab_bar, Rect::new(24, 0, 56, 1));
    assert_eq!(view.layout.workspace, Rect::new(24, 1, 56, 23));
    let first_delta = &panes[0];
    let pane_id = first_delta.pane;
    assert_eq!(view.focused, Some(pane_id));
    assert_eq!(view.layout.panes.len(), 1);
    let layout_pane = &view.layout.panes[0];
    assert_eq!(layout_pane.pane, pane_id);
    assert_eq!(layout_pane.outer, Rect::new(24, 1, 56, 23));
    assert_eq!(layout_pane.content, Rect::new(25, 2, 54, 21));
    assert_eq!((first_delta.cols, first_delta.rows), (54, 21));
    match &first_delta.body {
        DeltaBody::Full { lines } => {
            assert_eq!(lines.len(), 21);
            assert!(lines.iter().all(|line| line.cells.len() == 54));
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
    let resized_layout = compute_layout(&view.state, &view.config, 50, 12);
    let expected_resized = resized_layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane_id)
        .expect("pane in resized layout")
        .content;
    // 50x12: sidebar stays 24, tab bar 26x1, workspace 26x11, content 24x9.
    assert_eq!(expected_resized, Rect::new(25, 2, 24, 9));

    let resize_deadline = Instant::now() + FRAME_TIMEOUT;
    let mut resized_view: Option<SessionView> = None;
    loop {
        let remaining = resize_deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for the resized full delta; screen:\n{}",
            screen.text()
        );
        match conn.recv(remaining) {
            Some(ServerMsg::View(view)) => resized_view = Some(*view),
            Some(ServerMsg::Pane(delta)) => {
                screen.apply(&delta);
                if delta.cols == expected_resized.w
                    && delta.rows == expected_resized.h
                    && let DeltaBody::Full { lines } = &delta.body
                {
                    assert_eq!(lines.len(), expected_resized.h as usize);
                    assert!(
                        lines
                            .iter()
                            .all(|line| line.cells.len() == expected_resized.w as usize)
                    );
                    break;
                }
            }
            Some(_) => {}
            None => {}
        }
    }
    let resized_view = resized_view.expect("server sent a view after resize");
    assert_eq!(resized_view.layout.cols, 50);
    assert_eq!(resized_view.layout.rows, 12);
    assert_eq!(resized_view.layout.tab_bar, Rect::new(24, 0, 26, 1));
    assert_eq!(resized_view.layout.workspace, Rect::new(24, 1, 26, 11));
    assert_eq!(resized_view.layout.panes[0].content, expected_resized);

    conn.send(&ClientMsg::Input(InputEvent::Paste {
        pane: None,
        text: "stty size\n".to_string(),
    }));
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("9 24"),
        "stty size output '9 24' (PTY resize to content area)",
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
    assert_eq!(view.layout.panes.len(), 1);
    let content = view.layout.panes[0].content;
    assert_eq!(content, Rect::new(25, 2, 24, 9));
    assert_eq!(
        (snapshot_delta.cols, snapshot_delta.rows),
        (content.w, content.h)
    );
    match &snapshot_delta.body {
        DeltaBody::Full { lines } => {
            assert_eq!(lines.len(), content.h as usize);
            assert!(
                lines
                    .iter()
                    .all(|line| line.cells.len() == content.w as usize)
            );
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

    let output = ProcessCommand::new(FRAM_BIN)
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

/// Attached test client that keeps the latest `View`, per-pane screens and toasts up to date
/// while waiting for specific conditions.
struct TestClient {
    conn: TestConn,
    view: SessionView,
    screens: BTreeMap<PaneId, Screen>,
    toasts: Vec<Toast>,
}

impl TestClient {
    fn attach(paths: &Paths, cols: u16, rows: u16) -> TestClient {
        let (conn, view, panes) = attach(paths, cols, rows);
        let mut screens = BTreeMap::new();
        for delta in &panes {
            screens
                .entry(delta.pane)
                .or_insert_with(Screen::default)
                .apply(delta);
        }
        TestClient {
            conn,
            view,
            screens,
            toasts: Vec::new(),
        }
    }

    fn send(&self, message: ClientMsg) {
        self.conn.send(&message);
    }

    fn command(&self, command: Command) {
        self.send(ClientMsg::Command(command));
    }

    fn input(&self, event: InputEvent) {
        self.send(ClientMsg::Input(event));
    }

    fn mouse(&self, kind: MouseKindDto, button: Option<MouseButtonDto>, col: u16, row: u16) {
        self.input(InputEvent::Mouse(MouseInput {
            kind,
            button,
            col,
            row,
            mods: Mods::default(),
        }));
    }

    fn paste(&self, pane: Option<PaneId>, text: &str) {
        self.input(InputEvent::Paste {
            pane,
            text: text.to_string(),
        });
    }

    fn process(&mut self, message: ServerMsg) {
        match message {
            ServerMsg::View(view) => self.view = *view,
            ServerMsg::Pane(delta) => {
                let screen = self.screens.entry(delta.pane).or_default();
                screen.apply(&delta);
            }
            ServerMsg::Toast(toast) => self.toasts.push(toast),
            ServerMsg::ClipboardSet { .. } => {}
            ServerMsg::Welcome { .. } | ServerMsg::Snapshot(_) | ServerMsg::Status(_) => {
                panic!("unexpected post-attach message: {message:?}");
            }
            ServerMsg::Detached { reason } => panic!("detached unexpectedly: {reason:?}"),
            ServerMsg::Fatal { code, message } => panic!("fatal {code:?}: {message}"),
        }
    }

    fn wait_view(
        &mut self,
        timeout: Duration,
        what: &str,
        mut predicate: impl FnMut(&SessionView) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            if predicate(&self.view) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {what}; state {:?}",
                self.view.state
            );
            let message = self
                .conn
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            self.process(message);
        }
    }

    fn wait_screen(
        &mut self,
        pane: PaneId,
        timeout: Duration,
        what: &str,
        mut predicate: impl FnMut(&Screen) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.screens.get(&pane).is_some_and(&mut predicate) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {what}; screen:\n{}",
                self.screens
                    .get(&pane)
                    .map(Screen::text)
                    .unwrap_or_default()
            );
            let message = self
                .conn
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            self.process(message);
        }
    }

    fn wait_screen_geometry(&mut self, pane: PaneId, cols: u16, rows: u16) {
        let what = format!("pane {pane} screen {cols}x{rows}");
        self.wait_screen(pane, FRAME_TIMEOUT, &what, |screen| {
            screen.cols == cols && screen.rows == rows
        });
    }

    fn wait_screen_row(&mut self, pane: PaneId, needle: &str) {
        let what = format!("row {needle:?} on pane {pane}");
        self.wait_screen(pane, FRAME_TIMEOUT, &what, |screen| {
            screen.has_exact_row(needle)
        });
    }

    fn wait_toast(
        &mut self,
        timeout: Duration,
        what: &str,
        mut predicate: impl FnMut(&Toast) -> bool,
    ) -> Toast {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(toast) = self.toasts.iter().find(|toast| predicate(toast)).cloned() {
                return toast;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {what}; toasts: {:?}",
                self.toasts
            );
            let message = self
                .conn
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            self.process(message);
        }
    }
}

#[test]
fn m1_layout_input_tabs_workspaces_and_mouse() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let base = server.dir().to_path_buf();
    let dir_a = base.join("proj-a");
    let dir_b = base.join("proj-b");
    std::fs::create_dir_all(&dir_a).expect("create dir a");
    std::fs::create_dir_all(&dir_b).expect("create dir b");
    let not_a_dir = base.join("not-a-dir.txt");
    std::fs::write(&not_a_dir, "x").expect("write plain file");

    // ---- 1) Attach geometry and routing to the initial pane ---------------------------------
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.config.sidebar_width, 20);
    let layout = &client.view.layout;
    assert_eq!(layout.sidebar, Rect::new(0, 0, 20, 30));
    assert_eq!(layout.tab_bar, Rect::new(20, 0, 80, 1));
    assert_eq!(layout.workspace, Rect::new(20, 1, 80, 29));
    assert_eq!(layout.sidebar_items.len(), 1);
    assert_eq!(layout.sidebar_items[0].rect, Rect::new(0, 0, 20, 2));
    assert!(layout.sidebar_items[0].show_path);
    assert_eq!(layout.tab_items.len(), 1);
    assert_eq!(layout.tab_items[0].rect, Rect::new(20, 0, 4, 1));
    assert_eq!(layout.tab_items[0].close, Rect::new(22, 0, 2, 1));
    assert_eq!(layout.add_tab_button, Some(Rect::new(97, 0, 3, 1)));
    assert_eq!(layout.panes.len(), 1);
    assert_eq!(layout.panes[0].outer, Rect::new(20, 1, 80, 29));
    assert_eq!(layout.panes[0].content, Rect::new(21, 2, 78, 27));
    assert!(layout.dividers.is_empty());

    let ws0 = client.view.state.workspaces[0].id;
    let tab0 = client.view.state.workspaces[0].tabs[0].id;
    let pane0 = layout.panes[0].pane;
    assert_eq!(client.view.focused, Some(pane0));
    let screen0 = client.screens.get(&pane0).expect("initial screen");
    assert_eq!((screen0.cols, screen0.rows), (78, 27));
    assert_eq!(screen0.lines.len(), 27);
    assert!(screen0.lines.iter().all(|row| row.len() == 78));

    client.paste(None, "echo m1_ready\n");
    client.wait_screen_row(pane0, "m1_ready");

    // ---- 2) Horizontal split, focus, paste targeting and divider drag ------------------------
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "horizontal split", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some() && view.focused != Some(pane0)
    });
    let new_pane = client.view.focused.expect("new pane focused");
    {
        let tab = client.view.state.active_tab().expect("active tab");
        assert_eq!(tab.pane_ids(), vec![pane0, new_pane]);
        match &tab.root {
            SplitNode::Split { axis, ratio, .. } => {
                assert_eq!(*axis, Axis::Horizontal);
                assert_eq!(*ratio, 500);
            }
            other => panic!("expected split root, got {other:?}"),
        }
    }
    let layout = &client.view.layout;
    assert_eq!(layout.panes[0].outer, Rect::new(20, 1, 40, 29));
    assert_eq!(layout.panes[0].content, Rect::new(21, 2, 38, 27));
    assert_eq!(layout.panes[1].outer, Rect::new(60, 1, 40, 29));
    assert_eq!(layout.panes[1].content, Rect::new(61, 2, 38, 27));
    assert_eq!(layout.dividers.len(), 1);
    assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
    assert_eq!(layout.dividers[0].axis, Axis::Horizontal);
    assert_eq!(layout.dividers[0].band, Rect::new(59, 1, 2, 29));

    client.wait_screen_geometry(new_pane, 38, 27);
    client.paste(Some(new_pane), "echo split_ok\n");
    client.wait_screen_row(new_pane, "split_ok");

    // Focus moves to the left pane, then input without an explicit pane follows focus.
    client.command(Command::FocusDir { dir: Dir::Left });
    client.wait_view(FRAME_TIMEOUT, "focus left", |view| {
        view.focused == Some(pane0)
    });
    client.paste(None, "echo left_ok\n");
    client.wait_screen_row(pane0, "left_ok");
    client.command(Command::FocusDir { dir: Dir::Right });
    client.wait_view(FRAME_TIMEOUT, "focus right", |view| {
        view.focused == Some(new_pane)
    });

    // Drag the divider to 700 per mille: 80 columns -> 56 + 24.
    let divider = client.view.layout.dividers[0].clone();
    let drag_row = divider.band.y + 4;
    let drag_col = 20 + 56;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        divider.band.x,
        drag_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        drag_col,
        drag_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        drag_col,
        drag_row,
    );
    client.wait_view(FRAME_TIMEOUT, "divider drag to ratio 700", |view| {
        matches!(
            view.state.active_tab().map(|tab| &tab.root),
            Some(SplitNode::Split { ratio: 700, .. })
        ) && view
            .layout
            .panes
            .first()
            .is_some_and(|pane| pane.outer.w == 56)
    });
    let layout = &client.view.layout;
    assert_eq!(layout.panes[0].outer, Rect::new(20, 1, 56, 29));
    assert_eq!(layout.panes[0].content, Rect::new(21, 2, 54, 27));
    assert_eq!(layout.panes[1].outer, Rect::new(76, 1, 24, 29));
    assert_eq!(layout.panes[1].content, Rect::new(77, 2, 22, 27));
    assert_eq!(layout.dividers[0].band, Rect::new(75, 1, 2, 29));
    client.wait_screen_geometry(pane0, 54, 27);
    client.wait_screen_geometry(new_pane, 22, 27);
    client.paste(Some(new_pane), "stty size\n");
    client.wait_screen_row(new_pane, "27 22");

    // ---- 3) Tabs: new tab, rename, selection, focus, close -----------------------------------
    client.command(Command::NewTab {
        workspace: None,
        cwd: Some(dir_a.display().to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "new tab", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 2)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.panes.len() == 1)
    });
    let ws = client
        .view
        .state
        .active_workspace()
        .expect("active workspace");
    let tab1 = ws.active_tab.expect("active tab id");
    assert_ne!(tab1, tab0);
    let tab1_ref = ws.tabs.iter().find(|tab| tab.id == tab1).expect("new tab");
    assert_eq!(tab1_ref.title, None);
    let tab1_pane = tab1_ref.active_pane.expect("new tab pane");
    assert_eq!(tab1_ref.panes[&tab1_pane].cwd, dir_a);
    assert_eq!(client.view.focused, Some(tab1_pane));
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(
        client.view.layout.panes[0].content,
        Rect::new(21, 2, 78, 27)
    );
    client.wait_screen_geometry(tab1_pane, 78, 27);
    client.paste(None, "echo tab_one_ok\n");
    client.wait_screen_row(tab1_pane, "tab_one_ok");

    client.command(Command::RenameTab {
        tab: tab1,
        title: Some("  logs  ".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "rename tab to logs", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.title.as_deref() == Some("logs"))
            && view.layout.tab_items.len() == 2
            && view.layout.tab_items[1].rect == Rect::new(24, 0, 7, 1)
    });
    assert_eq!(
        client.view.layout.tab_items[1].close,
        Rect::new(29, 0, 2, 1)
    );
    // Clearing the title with whitespace restores the untitled width.
    client.command(Command::RenameTab {
        tab: tab1,
        title: Some("   ".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "clear tab title", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.title.is_none())
            && view.layout.tab_items[1].rect == Rect::new(24, 0, 4, 1)
    });

    // Clicking the active tab clears the focus from its pane.
    let tab1_rect = client
        .view
        .layout
        .tab_items
        .iter()
        .find(|item| item.tab == tab1)
        .expect("new tab item")
        .rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        tab1_rect.x,
        tab1_rect.y,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        tab1_rect.x,
        tab1_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "click active tab clears focus", |view| {
        view.state.active_tab().is_some_and(|tab| tab.id == tab1) && view.focused.is_none()
    });

    client.command(Command::SelectTab { tab: tab0 });
    client.wait_view(FRAME_TIMEOUT, "select original tab", |view| {
        view.state.active_tab().is_some_and(|tab| tab.id == tab0) && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes.len(), 2);
    assert_eq!(client.view.layout.panes[0].outer, Rect::new(20, 1, 56, 29));
    assert_eq!(client.view.layout.panes[1].outer, Rect::new(76, 1, 24, 29));

    // Keys without focus are dropped without error; selecting another tab keeps focus clear.
    client.input(InputEvent::Key(KeyChord {
        code: KeyCodeDto::Char('x'),
        mods: Mods::default(),
    }));
    client.command(Command::SelectTab { tab: tab1 });
    client.wait_view(FRAME_TIMEOUT, "select new tab without focus", |view| {
        view.state.active_tab().is_some_and(|tab| tab.id == tab1) && view.focused.is_none()
    });

    // Clicking pane content restores focus; clicking an empty tab-bar cell clears it again.
    let content = client.view.layout.panes[0].content;
    let click_col = content.x + 1;
    let click_row = content.y + 1;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        click_col,
        click_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        click_col,
        click_row,
    );
    client.wait_view(FRAME_TIMEOUT, "click focuses pane", |view| {
        view.focused == Some(tab1_pane)
    });
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 80, 0);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 80, 0);
    client.wait_view(FRAME_TIMEOUT, "empty tab bar clears focus", |view| {
        view.focused.is_none()
    });

    // Middle click on the inactive tab closes it (with both of its panes).
    let inactive_tab_rect = client
        .view
        .layout
        .tab_items
        .iter()
        .find(|item| item.tab == tab0)
        .expect("original tab item")
        .rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Middle),
        inactive_tab_rect.x,
        inactive_tab_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "middle click closes tab", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 1 && ws.tabs[0].id == tab1)
            && view.layout.panes.len() == 1
    });
    assert_eq!(client.view.layout.tab_items.len(), 1);

    // Closing the last tab creates a fresh replacement tab.
    client.command(Command::CloseTab { tab: tab1 });
    client.wait_view(
        FRAME_TIMEOUT,
        "close last tab creates replacement",
        |view| {
            view.state.active_workspace().is_some_and(|ws| {
                ws.tabs.len() == 1 && ws.tabs[0].id != tab1 && ws.tabs[0].panes.len() == 1
            }) && view.focused.is_some()
        },
    );
    let replacement_pane = client.view.focused.expect("replacement pane");
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(
        client.view.layout.panes[0].content,
        Rect::new(21, 2, 78, 27)
    );
    client.wait_screen_geometry(replacement_pane, 78, 27);
    client.paste(None, "echo replacement_ok\n");
    client.wait_screen_row(replacement_pane, "replacement_ok");

    // ---- 4) Vertical split, pane rename, pane close and replacement --------------------------
    client.command(Command::SplitPane {
        pane: Some(replacement_pane),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "vertical split", |view| {
        view.layout.panes.len() == 2
            && view.focused.is_some()
            && view.focused != Some(replacement_pane)
    });
    let second_pane = client.view.focused.expect("second pane");
    {
        let tab = client.view.state.active_tab().expect("active tab");
        assert_eq!(tab.pane_ids(), vec![replacement_pane, second_pane]);
        match &tab.root {
            SplitNode::Split { axis, ratio, .. } => {
                assert_eq!(*axis, Axis::Vertical);
                assert_eq!(*ratio, 500);
            }
            other => panic!("expected vertical split, got {other:?}"),
        }
    }
    let layout = &client.view.layout;
    assert_eq!(layout.panes[0].outer, Rect::new(20, 1, 80, 14));
    assert_eq!(layout.panes[0].content, Rect::new(21, 2, 78, 12));
    assert_eq!(layout.panes[1].outer, Rect::new(20, 15, 80, 15));
    assert_eq!(layout.panes[1].content, Rect::new(21, 16, 78, 13));
    assert_eq!(layout.dividers.len(), 1);
    assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
    assert_eq!(layout.dividers[0].axis, Axis::Vertical);
    assert_eq!(layout.dividers[0].band, Rect::new(20, 14, 80, 2));
    client.wait_screen_geometry(second_pane, 78, 13);

    client.command(Command::RenamePane {
        pane: second_pane,
        title: Some("  editor  ".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "rename pane", |view| {
        view.state
            .active_tab()
            .and_then(|tab| tab.panes.get(&second_pane))
            .and_then(|pane| pane.title.as_deref())
            == Some("editor")
    });

    client.command(Command::ClosePane { pane: second_pane });
    client.wait_view(FRAME_TIMEOUT, "close pane collapses split", |view| {
        view.layout.panes.len() == 1
            && view.layout.panes[0].pane == replacement_pane
            && view.focused.is_none()
    });
    assert_eq!(
        &client.view.state.active_tab().expect("active tab").root,
        &SplitNode::leaf(replacement_pane)
    );

    // FocusDir with no focus selects the first pane.
    client.command(Command::FocusDir { dir: Dir::Down });
    client.wait_view(FRAME_TIMEOUT, "focus first pane", |view| {
        view.focused == Some(replacement_pane)
    });

    // Closing the only pane of the last tab creates a replacement tab and pane.
    client.command(Command::ClosePane {
        pane: replacement_pane,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "close last pane creates replacement tab",
        |view| {
            view.state.active_workspace().is_some_and(|ws| {
                ws.tabs.len() == 1
                    && ws.tabs[0].panes.len() == 1
                    && !ws.tabs[0].panes.contains_key(&replacement_pane)
            }) && view.focused.is_some()
        },
    );
    let live_pane = client.view.focused.expect("live pane in workspace 0");
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(client.view.layout.panes[0].pane, live_pane);

    // ---- 5) Workspaces: validation, add, rename, sidebar mouse, remove ----------------------
    let missing = base.join("missing-dir");
    client.command(Command::AddWorkspace {
        name: Some("Ghost".to_string()),
        path: missing.display().to_string(),
    });
    let toast = client.wait_toast(FRAME_TIMEOUT, "missing path toast", |toast| {
        toast.level == ToastLevel::Error
            && toast
                .message
                .contains(i18n::t(Lang::En, "error.path_not_found"))
            && toast.message.contains(&missing.display().to_string())
    });
    assert!(toast.message.contains(&missing.display().to_string()));
    assert_eq!(client.view.state.workspaces.len(), 1);

    client.command(Command::AddWorkspace {
        name: None,
        path: not_a_dir.display().to_string(),
    });
    client.wait_toast(FRAME_TIMEOUT, "not a directory toast", |toast| {
        toast.level == ToastLevel::Error
            && toast
                .message
                .contains(i18n::t(Lang::En, "error.path_not_dir"))
            && toast.message.contains(&not_a_dir.display().to_string())
    });
    assert_eq!(client.view.state.workspaces.len(), 1);

    client.command(Command::AddWorkspace {
        name: Some("alpha".to_string()),
        path: dir_a.display().to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "add alpha workspace", |view| {
        view.state.workspaces.len() == 2
            && view
                .state
                .active_workspace()
                .is_some_and(|ws| ws.name == "alpha" && ws.path == dir_a)
            && view.layout.sidebar_items.len() == 2
            && view.focused.is_some()
    });
    let alpha_ws = client
        .view
        .state
        .active_workspace()
        .expect("alpha workspace")
        .id;
    let alpha_pane = client.view.focused.expect("alpha pane");
    assert_eq!(
        client.view.layout.sidebar_items[0].rect,
        Rect::new(0, 0, 20, 2)
    );
    assert_eq!(
        client.view.layout.sidebar_items[1].rect,
        Rect::new(0, 2, 20, 2)
    );
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(
        client.view.layout.panes[0].content,
        Rect::new(21, 2, 78, 27)
    );
    assert_eq!(
        client
            .view
            .state
            .active_tab()
            .and_then(|tab| tab.panes.get(&alpha_pane))
            .map(|pane| pane.cwd.clone()),
        Some(dir_a.clone())
    );
    client.wait_screen_geometry(alpha_pane, 78, 27);
    client.paste(None, "echo alpha_ok\n");
    client.wait_screen_row(alpha_pane, "alpha_ok");

    client.command(Command::RenameWorkspace {
        workspace: alpha_ws,
        name: "  Beta  ".to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "rename alpha to Beta", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.name == "Beta")
    });
    client.command(Command::RenameWorkspace {
        workspace: alpha_ws,
        name: "   ".to_string(),
    });
    client.wait_toast(FRAME_TIMEOUT, "empty workspace name toast", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.name_empty")
    });
    assert_eq!(
        client
            .view
            .state
            .active_workspace()
            .expect("active workspace")
            .name,
        "Beta"
    );

    // Whitespace name falls back to the directory basename.
    client.command(Command::AddWorkspace {
        name: Some("   ".to_string()),
        path: dir_b.display().to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "add proj-b workspace", |view| {
        view.state.workspaces.len() == 3
            && view
                .state
                .active_workspace()
                .is_some_and(|ws| ws.name == "proj-b" && ws.path == dir_b)
            && view.layout.sidebar_items.len() == 3
    });
    let beta_ws = client
        .view
        .state
        .active_workspace()
        .expect("proj-b workspace")
        .id;
    let beta_pane = client.view.focused.expect("proj-b pane");
    assert_eq!(
        client.view.layout.sidebar_items[2].rect,
        Rect::new(0, 4, 20, 2)
    );
    client.wait_screen_geometry(beta_pane, 78, 27);
    client.paste(None, "echo beta_ok\n");
    client.wait_screen_row(beta_pane, "beta_ok");

    // Floating commands are accepted but answered with a localized warning in M1.
    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_toast(FRAME_TIMEOUT, "floating not supported toast", |toast| {
        toast.level == ToastLevel::Warn && toast.message == i18n::t(Lang::En, "error.not_supported")
    });
    assert_eq!(client.view.state.workspaces.len(), 3);

    // Status reports all workspaces, their tabs and panes.
    let status_conn = TestConn::open(&paths);
    status_conn.send(&ClientMsg::Hello(hello(ClientKind::Status)));
    let info = match status_conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Status(info)) => info,
        other => panic!("expected Status, got {other:?}"),
    };
    assert_eq!(info.workspaces.len(), 3);
    let beta_status = info
        .workspaces
        .iter()
        .find(|ws| ws.name == "Beta")
        .expect("Beta workspace status");
    assert_eq!(Path::new(&beta_status.path), dir_a.as_path());
    assert_eq!(beta_status.tabs, 1);
    assert!(!beta_status.active);
    let proj_b_status = info
        .workspaces
        .iter()
        .find(|ws| ws.name == "proj-b")
        .expect("proj-b workspace status");
    assert!(proj_b_status.active);
    assert_eq!(Path::new(&proj_b_status.path), dir_b.as_path());
    assert_eq!(proj_b_status.tabs, 1);
    assert_eq!(proj_b_status.panes.len(), 1);
    assert_eq!(proj_b_status.panes[0].id, beta_pane);
    assert_eq!(Path::new(&proj_b_status.panes[0].cwd), dir_b.as_path());
    assert!(!proj_b_status.panes[0].floating);
    assert!(!proj_b_status.panes[0].exited);
    assert!(proj_b_status.panes[0].pid.is_some());
    drop(status_conn);

    // Sidebar mouse clicks switch workspaces and clear focus.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 1, 0);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 1, 0);
    client.wait_view(FRAME_TIMEOUT, "sidebar click selects ws0", |view| {
        view.state.active_workspace == Some(ws0) && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(client.view.layout.panes[0].pane, live_pane);

    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 1, 2);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 1, 2);
    client.wait_view(FRAME_TIMEOUT, "sidebar click selects alpha", |view| {
        view.state.active_workspace == Some(alpha_ws) && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes[0].pane, alpha_pane);

    // Clicking the workspace's pane restores focus.
    let content = client.view.layout.panes[0].content;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        content.x + 1,
        content.y + 1,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        content.x + 1,
        content.y + 1,
    );
    client.wait_view(FRAME_TIMEOUT, "click focuses alpha pane", |view| {
        view.focused == Some(alpha_pane)
    });

    // Removing the active workspace selects its neighbor; removing the active last workspace
    // creates a fresh default workspace in the home directory.
    client.command(Command::RemoveWorkspace {
        workspace: alpha_ws,
    });
    client.wait_view(FRAME_TIMEOUT, "remove alpha workspace", |view| {
        view.state.workspaces.len() == 2
            && view.state.active_workspace == Some(beta_ws)
            && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes[0].pane, beta_pane);

    client.command(Command::RemoveWorkspace { workspace: ws0 });
    client.wait_view(FRAME_TIMEOUT, "remove inactive ws0", |view| {
        view.state.workspaces.len() == 1
            && view.state.active_workspace == Some(beta_ws)
            && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes[0].pane, beta_pane);

    let home = fram::platform::home_dir().expect("home directory");
    client.command(Command::RemoveWorkspace { workspace: beta_ws });
    client.wait_view(
        FRAME_TIMEOUT,
        "remove last workspace creates default",
        |view| {
            view.state.workspaces.len() == 1
                && view.state.active_workspace.is_some_and(|id| id != beta_ws)
                && view
                    .state
                    .active_workspace()
                    .is_some_and(|ws| ws.path == home && ws.tabs.len() == 1)
                && view.focused.is_some()
                && view.layout.panes.len() == 1
        },
    );
    assert_ne!(client.view.focused, Some(beta_pane));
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
        let output = ProcessCommand::new(FRAM_BIN)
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

    let output = ProcessCommand::new(FRAM_BIN)
        .arg("--version")
        .output()
        .expect("run fram --version");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("fram"), "version output: {stdout:?}");

    let help = ProcessCommand::new(FRAM_BIN)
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
