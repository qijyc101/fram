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
use fram::model::{
    Axis, Dir, FloatingPane, PaneId, PersistedState, Pos, STATE_SCHEMA_VERSION, SplitNode,
    SplitPath,
};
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
#[derive(Clone, Default)]
struct Screen {
    cols: u16,
    rows: u16,
    lines: Vec<Vec<String>>,
    display_offset: u32,
    has_selection: bool,
    modes: PaneModes,
}

impl Screen {
    fn apply(&mut self, delta: &PaneDelta) {
        let cols = delta.cols as usize;
        self.display_offset = delta.display_offset;
        self.has_selection = delta.has_selection;
        self.modes = delta.modes.clone();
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

    /// True when `needle` appears in the screen cell stream, even if it wraps across rows.
    fn contains_wrapped(&self, needle: &str) -> bool {
        let mut stream = String::new();
        for row in &self.lines {
            for cell in row {
                stream.push_str(cell);
            }
        }
        stream.contains(needle)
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
    clipboards: Vec<String>,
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
            clipboards: Vec::new(),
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
        self.mouse_mods(kind, button, col, row, Mods::default());
    }

    fn mouse_mods(
        &self,
        kind: MouseKindDto,
        button: Option<MouseButtonDto>,
        col: u16,
        row: u16,
        mods: Mods,
    ) {
        self.input(InputEvent::Mouse(MouseInput {
            kind,
            button,
            col,
            row,
            mods,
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
            ServerMsg::ClipboardSet { text } => self.clipboards.push(text),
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
            let message = self.conn.recv(remaining).unwrap_or_else(|| {
                panic!(
                    "timed out waiting for {what}; screen:\n{}",
                    self.screens
                        .get(&pane)
                        .map(Screen::text)
                        .unwrap_or_default()
                )
            });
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

    fn wait_screen_text(&mut self, pane: PaneId, needle: &str) {
        let what = format!("text {needle:?} on pane {pane}");
        self.wait_screen(pane, FRAME_TIMEOUT, &what, |screen| {
            screen.contains_wrapped(needle)
        });
    }

    fn wait_clipboard(
        &mut self,
        timeout: Duration,
        what: &str,
        mut predicate: impl FnMut(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(text) = self.clipboards.iter().find(|text| predicate(text)).cloned() {
                return text;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {what}; clipboards: {:?}; toasts: {:?}",
                self.clipboards,
                self.toasts
            );
            let message = self
                .conn
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            self.process(message);
        }
    }

    fn wait_clipboard_count(&mut self, timeout: Duration, count: usize, what: &str) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.clipboards.len() >= count {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {what}; clipboards: {:?}; toasts: {:?}",
                self.clipboards,
                self.toasts
            );
            let message = self
                .conn
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            self.process(message);
        }
    }

    /// Processes all pending messages until the connection has been idle for `duration`.
    fn drain(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self.conn.recv(remaining) {
                Some(message) => self.process(message),
                None => break,
            }
        }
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

    // CopySelection without a selection answers with a localized warning.
    client.command(Command::CopySelection { pane: beta_pane });
    client.wait_toast(FRAME_TIMEOUT, "nothing selected toast", |toast| {
        toast.level == ToastLevel::Warn
            && toast.message == i18n::t(Lang::En, "toast.nothing_selected")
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

// ---------------------------------------------------------------------------------------------
// M3: floating panes
// ---------------------------------------------------------------------------------------------

fn read_status(paths: &Paths) -> StatusInfo {
    let conn = TestConn::open(paths);
    conn.send(&ClientMsg::Hello(hello(ClientKind::Status)));
    match conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Status(info)) => *info,
        other => panic!("expected Status, got {other:?}"),
    }
}

fn status_pane(paths: &Paths, pane: PaneId) -> PaneStatus {
    read_status(paths)
        .workspaces
        .into_iter()
        .flat_map(|ws| ws.panes)
        .find(|entry| entry.id == pane)
        .unwrap_or_else(|| panic!("pane {pane} missing from status"))
}

fn floating_entry(view: &SessionView, pane: PaneId) -> Option<FloatingPane> {
    view.state.active_tab().and_then(|tab| {
        tab.floating
            .iter()
            .find(|entry| entry.pane == pane)
            .cloned()
    })
}

fn floating_layouts(view: &SessionView) -> Vec<(PaneId, Rect, u32)> {
    view.layout
        .panes
        .iter()
        .filter(|pane| pane.floating)
        .map(|pane| (pane.pane, pane.outer, pane.z))
        .collect()
}

#[test]
fn m3_closing_the_only_floating_pane_replaces_the_tab() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::Empty)
    });
    let tab_id = client.view.state.active_tab().expect("tab").id;

    client.command(Command::ClosePane { pane: pane0 });
    client.wait_view(
        FRAME_TIMEOUT,
        "closing the only floating pane replaces the tab",
        |view| {
            view.state.active_tab().is_some_and(|tab| {
                tab.id != tab_id
                    && tab.floating.is_empty()
                    && tab.root != SplitNode::Empty
                    && tab.panes.len() == 1
                    && tab.active_pane.is_some()
            }) && view.layout.panes.len() == 1
                && !view.layout.panes[0].floating
                && view.focused.is_some_and(|pane| pane != pane0)
        },
    );
    let restored_tab = client.view.state.active_tab().expect("replacement tab");
    let replacement = restored_tab.active_pane.expect("replacement pane");
    assert_eq!(restored_tab.root, SplitNode::leaf(replacement));
    let status = read_status(&paths);
    assert!(
        status
            .workspaces
            .iter()
            .flat_map(|ws| ws.panes.iter())
            .all(|pane| pane.id != pane0),
        "closed floating pane disappears from status"
    );
    assert!(
        status
            .workspaces
            .iter()
            .flat_map(|ws| ws.panes.iter())
            .any(|pane| pane.id == replacement && pane.pid.is_some()),
        "replacement pane spawned a shell"
    );
}

#[test]
fn m3_floating_creation_make_tile_back_and_new_floating() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let alt_dir = server.dir().join("alt");
    std::fs::create_dir_all(&alt_dir).expect("create alt dir");

    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.wait_screen_geometry(pane0, 78, 27);
    client.paste(None, "echo before_float\n");
    client.wait_screen_row(pane0, "before_float");
    let pid_before = status_pane(&paths, pane0).pid.expect("initial pane pid");

    // ---- MakeFloating: removes from the tree, keeps pane id, process and content ----------
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0)
            && view.layout.panes.len() == 1
            && view.layout.panes[0].floating
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::Empty)
    });
    let floating_layout = client.view.layout.panes[0].clone();
    assert_eq!(floating_layout.pane, pane0);
    // Workspace is (20,1,80,29); default floating size is 70% -> 56x20.
    assert_eq!(floating_layout.outer, Rect::new(20, 1, 56, 20));
    assert_eq!(floating_layout.content, Rect::new(21, 2, 54, 18));
    assert_eq!(floating_layout.z, 1);
    let buttons = floating_layout.buttons.clone().expect("floating buttons");
    assert_eq!(buttons.close, Rect::new(72, 1, 3, 1));
    assert_eq!(buttons.tile, Rect::new(69, 1, 3, 1));
    let entry = floating_entry(&client.view, pane0).expect("floating entry");
    assert_eq!(
        (entry.x, entry.y, entry.w, entry.h, entry.z),
        (0, 0, 56, 20, 1)
    );
    let tab = client.view.state.active_tab().expect("tab");
    assert_eq!(tab.active_pane, Some(pane0));
    assert!(tab.panes.contains_key(&pane0));
    // Same shell process keeps running and its screen content is preserved.
    let status = status_pane(&paths, pane0);
    assert!(status.floating);
    assert_eq!(status.pid, Some(pid_before));
    client.wait_screen_geometry(pane0, 54, 18);
    client.wait_screen_text(pane0, "before_float");

    // ---- TileBack with an empty root turns the floating pane back into the only leaf -----
    client.command(Command::TileBack {
        pane: pane0,
        zone: None,
    });
    client.wait_view(FRAME_TIMEOUT, "tile pane0 back", |view| {
        view.focused == Some(pane0)
            && view.layout.panes.len() == 1
            && !view.layout.panes[0].floating
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty() && tab.root == SplitNode::leaf(pane0))
    });
    assert_eq!(client.view.layout.panes[0].outer, Rect::new(20, 1, 80, 29));
    assert_eq!(
        client.view.layout.panes[0].content,
        Rect::new(21, 2, 78, 27)
    );
    assert_eq!(status_pane(&paths, pane0).pid, Some(pid_before));
    assert!(!status_pane(&paths, pane0).floating);
    client.wait_screen_geometry(pane0, 78, 27);
    client.wait_screen_text(pane0, "before_float");

    // ---- Split one tiled pane, then create floating panes with NewFloating ----------------
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before floating", |view| {
        view.layout.panes.len() == 2
            && view.focused.is_some_and(|pane| pane != pane0)
            && view.layout.dividers.len() == 1
    });
    let pane1 = client.view.focused.expect("split pane");

    // NewFloating at a click position (workspace-relative (14,5)), with an explicit cwd.
    client.command(Command::NewFloating {
        workspace: None,
        at: Some(Pos { x: 34, y: 6 }),
        cwd: Some(alt_dir.display().to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "new floating at click", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.len() == 1)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 1
            && view.focused.is_some_and(|pane| {
                view.state
                    .active_tab()
                    .is_some_and(|tab| tab.is_floating(pane))
            })
    });
    let pane2 = client.view.focused.expect("new floating focused");
    let layout2 = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane2 && pane.floating)
        .expect("new floating layout")
        .clone();
    assert_eq!(layout2.outer, Rect::new(34, 6, 56, 20));
    assert_eq!(layout2.content, Rect::new(35, 7, 54, 18));
    let entry2 = floating_entry(&client.view, pane2).expect("floating entry");
    assert_eq!(
        (entry2.x, entry2.y, entry2.w, entry2.h, entry2.z),
        (14, 5, 56, 20, 1)
    );
    let tab = client.view.state.active_tab().expect("tab");
    assert_eq!(tab.active_pane, Some(pane2));
    assert_eq!(tab.panes.get(&pane2).expect("pane meta").cwd, alt_dir);
    let status2 = status_pane(&paths, pane2);
    assert!(status2.floating);
    assert!(status2.pid.is_some(), "new floating pane spawned a shell");
    assert_eq!(Path::new(&status2.cwd), alt_dir.as_path());
    client.wait_screen_geometry(pane2, 54, 18);
    client.paste(None, "echo floating_shell_ok\n");
    client.wait_screen_row(pane2, "floating_shell_ok");

    // NewFloating without a position cascades by the number of floating panes.
    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "new cascaded floating", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.len() == 2)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 2
            && view.focused.is_some_and(|pane| pane != pane2)
    });
    let pane3 = client.view.focused.expect("cascaded floating focused");
    let entry3 = floating_entry(&client.view, pane3).expect("floating entry");
    assert_eq!(
        (entry3.x, entry3.y, entry3.w, entry3.h, entry3.z),
        (2, 2, 56, 20, 2)
    );
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane2, Rect::new(34, 6, 56, 20), 1),
            (pane3, Rect::new(22, 3, 56, 20), 2),
        ],
        "floating panes come after tiled panes in ascending z order"
    );
    assert_eq!(client.view.layout.panes.len(), 4);
    client.wait_screen_geometry(pane3, 54, 18);

    // ---- MakeFloating a tiled pane next to existing floating panes goes on top -----------
    client.command(Command::MakeFloating {
        pane: pane1,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane1 floating", |view| {
        view.focused == Some(pane1)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 3)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 3
    });
    let entry1 = floating_entry(&client.view, pane1).expect("pane1 floating entry");
    assert_eq!(
        (entry1.x, entry1.y, entry1.w, entry1.h, entry1.z),
        (4, 4, 56, 20, 3)
    );
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane2, Rect::new(34, 6, 56, 20), 1),
            (pane3, Rect::new(22, 3, 56, 20), 2),
            (pane1, Rect::new(24, 5, 56, 20), 3),
        ]
    );
    // Only pane0 remains tiled; the collapsed split gives it the whole workspace.
    let tiled: Vec<&fram::layout::PaneLayout> = client
        .view
        .layout
        .panes
        .iter()
        .filter(|pane| !pane.floating)
        .collect();
    assert_eq!(tiled.len(), 1);
    assert_eq!(tiled[0].pane, pane0);
    assert_eq!(tiled[0].outer, Rect::new(20, 1, 80, 29));
}

#[test]
fn m3_floating_mouse_drag_resize_raise_and_buttons() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");

    // pane0 becomes floating at (0,0,56,20) -> outer (20,1,56,20), z=1.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0) && floating_layouts(view).len() == 1
    });
    // pane1 is created floating at cascade index 1 -> (2,2,56,20) -> outer (22,3,56,20), z=2.
    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "new floating pane1", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.len() == 2)
            && view.focused.is_some_and(|pane| pane != pane0)
    });
    let pane1 = client.view.focused.expect("pane1");
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane0, Rect::new(20, 1, 56, 20), 1),
            (pane1, Rect::new(22, 3, 56, 20), 2),
        ]
    );

    // ---- Clicking the header of the lower-z pane raises it above the other one ----------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 40, 1);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 40, 1);
    client.wait_view(FRAME_TIMEOUT, "header click raises pane0", |view| {
        view.focused == Some(pane0)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating
                    .iter()
                    .map(|entry| (entry.pane, entry.z))
                    .collect::<Vec<_>>()
                    == vec![(pane1, 1), (pane0, 2)]
            })
    });
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane1, Rect::new(22, 3, 56, 20), 1),
            (pane0, Rect::new(20, 1, 56, 20), 2),
        ]
    );
    // Geometry did not change from the click without movement.
    let entry0 = floating_entry(&client.view, pane0).expect("pane0 entry");
    assert_eq!((entry0.x, entry0.y, entry0.w, entry0.h), (0, 0, 56, 20));

    // Clicking content that is only covered by the now-lower pane1 raises pane1 again.
    // pane1 outer (22,3,56,20) is visible past pane0's right edge (x >= 76) at (76, 20).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 76, 20);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 76, 20);
    client.wait_view(FRAME_TIMEOUT, "content click raises pane1", |view| {
        view.focused == Some(pane1)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating
                    .iter()
                    .map(|entry| (entry.pane, entry.z))
                    .collect::<Vec<_>>()
                    == vec![(pane0, 1), (pane1, 2)]
            })
    });
    // Overlapping content now focuses the topmost (pane1) without changing z-order again.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 60, 10);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 60, 10);
    client.wait_view(FRAME_TIMEOUT, "overlap click focuses top pane1", |view| {
        view.focused == Some(pane1)
            && floating_layouts(view)
                .last()
                .is_some_and(|(pane, _, z)| *pane == pane1 && *z == 2)
    });

    // ---- Drag the header to move: (30,3) -> (34,8) shifts pane1 by (+4,+5) --------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 3);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 34, 8);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 34, 8);
    client.wait_view(FRAME_TIMEOUT, "drag header moves pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (6, 7, 56, 20))
            && floating_layouts(view).contains(&(pane1, Rect::new(26, 8, 56, 20), 2))
    });
    sleep_until(
        Instant::now() + Duration::from_secs(6),
        || {
            read_saved_state(&paths)
                .and_then(|state| {
                    state
                        .workspaces
                        .iter()
                        .flat_map(|ws| ws.tabs.iter())
                        .flat_map(|tab| tab.floating.iter())
                        .find(|entry| entry.pane == pane1)
                        .map(|entry| (entry.x, entry.y, entry.w, entry.h))
                })
                .is_some_and(|rect| rect == (6, 7, 56, 20))
        },
        "state.json records the moved floating pane",
    );

    // ---- Resize the right edge: outer (26,8,56,20), right border col 81 -> drag +5 ------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 81, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 86, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 86, 13);
    client.wait_view(FRAME_TIMEOUT, "resize right edge grows width", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (6, 7, 61, 20))
            && floating_layouts(view).contains(&(pane1, Rect::new(26, 8, 61, 20), 2))
    });
    let resized = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane1 && pane.floating)
        .expect("pane1 layout")
        .clone();
    assert_eq!(resized.content, Rect::new(27, 9, 59, 18));

    // ---- Resize the left edge: outer (26,8,61,20), left border col 26 -> drag -4 ---------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 26, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 22, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 22, 13);
    client.wait_view(
        FRAME_TIMEOUT,
        "resize left edge grows width leftwards",
        |view| {
            floating_entry(view, pane1)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (2, 7, 65, 20))
                && floating_layouts(view).contains(&(pane1, Rect::new(22, 8, 65, 20), 2))
        },
    );

    // ---- Resize the bottom edge: outer (22,8,65,20), bottom row 27 -> drag -2 ------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 50, 27);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 25);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 50, 25);
    client.wait_view(FRAME_TIMEOUT, "resize bottom edge shrinks height", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (2, 7, 65, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(22, 8, 65, 18), 2))
    });

    // ---- Resize via the top-left corner: outer (22,8,65,18), TOP|LEFT handles at (22,8) -
    // Dragging to (24,6) moves the left edge +2 and the top edge -2, growing height by 2.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 22, 8);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 24, 6);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 24, 6);
    client.wait_view(FRAME_TIMEOUT, "resize top-left corner", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (4, 5, 63, 20))
            && floating_layouts(view).contains(&(pane1, Rect::new(24, 6, 63, 20), 2))
    });
    // The resized pane's PTY followed the new content size (63-2 x 20-2).
    client.wait_screen_geometry(pane1, 61, 18);

    // ---- Tile back button: outer (24,6,63,20), tile button at cols 80..=82, row 6 -------
    let pane1_layout = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane1 && pane.floating)
        .expect("pane1 layout")
        .clone();
    let buttons = pane1_layout.buttons.clone().expect("buttons");
    assert_eq!(buttons.tile, Rect::new(80, 6, 3, 1));
    assert_eq!(buttons.close, Rect::new(83, 6, 3, 1));
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        buttons.tile.x + 1,
        buttons.tile.y,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        buttons.tile.x + 1,
        buttons.tile.y,
    );
    client.wait_view(FRAME_TIMEOUT, "tile back button", |view| {
        view.focused == Some(pane1)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.floating[0].pane == pane0
                    && tab.root == SplitNode::leaf(pane1)
            })
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().any(|pane| {
                pane.pane == pane1 && !pane.floating && pane.outer == Rect::new(20, 1, 80, 29)
            })
    });
    // pane0 keeps its persisted geometry (0,0,56,20) -> outer (20,1,56,20) and is now z=1.
    assert_eq!(
        floating_layouts(&client.view),
        vec![(pane0, Rect::new(20, 1, 56, 20), 1)]
    );
    client.wait_screen_geometry(pane1, 78, 27);

    // ---- Close button on the remaining floating pane0: close at cols 72..=74, row 1 ----
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 73, 1);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 73, 1);
    client.wait_view(FRAME_TIMEOUT, "close button removes pane0", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.is_empty() && !tab.panes.contains_key(&pane0))
            && view.focused.is_none()
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == pane1
            && !view.layout.panes[0].floating
    });
    let status = read_status(&paths);
    assert!(
        status
            .workspaces
            .iter()
            .flat_map(|ws| ws.panes.iter())
            .all(|pane| pane.id != pane0),
        "closed floating pane disappears from status"
    );
}

#[test]
fn m3_drag_floating_header_to_edge_tiles_at_that_edge() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before floating", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let pane1 = client.view.focused.expect("right pane");

    // pane0 becomes floating over the tiled pane1.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating over pane1", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(pane1))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 1, 56, 20), 1)]
    });

    // Drag the header (grab offset +10,0) and release near the left workspace edge (col 21).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 1);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 21, 10);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 21, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "drop at left edge tiles pane0 left",
        |view| {
            view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Horizontal,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(pane0)),
                                second: Box::new(SplitNode::leaf(pane1)),
                            }
                })
                && view.layout.panes.len() == 2
                && view.layout.panes.iter().all(|pane| !pane.floating)
                && view.layout.panes[0].pane == pane0
                && view.layout.panes[0].outer == Rect::new(20, 1, 40, 29)
                && view.layout.panes[1].outer == Rect::new(60, 1, 40, 29)
        },
    );
    client.wait_screen_geometry(pane0, 38, 27);

    // Now float pane1 and drop it at the bottom workspace edge.
    client.command(Command::MakeFloating {
        pane: pane1,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane1 floating over tiled pane0", |view| {
        view.focused == Some(pane1)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(pane0))
            && floating_layouts(view) == vec![(pane1, Rect::new(20, 1, 56, 20), 1)]
    });
    // Drag header down to the bottom edge band (workspace rows 1..=29, band rows 27..=29).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 1);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 28);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 50, 28);
    client.wait_view(FRAME_TIMEOUT, "drop at bottom edge tiles pane1", |view| {
        view.focused == Some(pane1)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.is_empty()
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Vertical,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(pane0)),
                            second: Box::new(SplitNode::leaf(pane1)),
                        }
            })
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.layout.panes[0].pane == pane0
            && view.layout.panes[1].pane == pane1
            && view.layout.panes[0].outer == Rect::new(20, 1, 80, 14)
            && view.layout.panes[1].outer == Rect::new(20, 15, 80, 15)
    });
    client.wait_screen_geometry(pane1, 78, 13);
}

#[test]
fn m3_floating_geometry_and_z_order_persist_across_crash_restart() {
    let dir = temp_config_dir("fram-m3-persist-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "sidebar_width = 20\n").expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");

    // Floating pane0 at cascade index 0 -> (0,0,56,20), then pane1 at index 1 -> (2,2,56,20).
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0) && floating_layouts(view).len() == 1
    });
    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "new floating pane1", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.len() == 2)
            && view.focused.is_some_and(|pane| pane != pane0)
    });
    let pane1 = client.view.focused.expect("pane1");

    // Move pane1 by (+6,+5): outer (22,3,56,20) -> (28,8,56,20), workspace-relative (8,7).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 3);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 36, 8);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 36, 8);
    client.wait_view(FRAME_TIMEOUT, "move pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (8, 7, 56, 20))
            && floating_layouts(view).contains(&(pane1, Rect::new(28, 8, 56, 20), 2))
    });

    // Resize pane1's right edge by +5: outer (28,8,56,20) -> (28,8,61,20).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 83, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 88, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 88, 13);
    client.wait_view(FRAME_TIMEOUT, "resize pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (8, 7, 61, 20))
            && floating_layouts(view).contains(&(pane1, Rect::new(28, 8, 61, 20), 2))
    });

    // Raise pane0 by clicking its header (row 1, above every floating pane).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 30, 1);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 30, 1);
    let expected = vec![
        FloatingPane {
            pane: pane1,
            x: 8,
            y: 7,
            w: 61,
            h: 20,
            z: 1,
        },
        FloatingPane {
            pane: pane0,
            x: 0,
            y: 0,
            w: 56,
            h: 20,
            z: 2,
        },
    ];
    client.wait_view(FRAME_TIMEOUT, "raise pane0 above pane1", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating == expected && tab.active_pane == Some(pane0))
            && floating_layouts(view)
                == vec![
                    (pane1, Rect::new(28, 8, 61, 20), 1),
                    (pane0, Rect::new(20, 1, 56, 20), 2),
                ]
    });

    // Wait for the debounced state.json write and verify the persisted geometry and z-order.
    sleep_until(
        Instant::now() + Duration::from_secs(6),
        || {
            read_saved_state(&paths).is_some_and(|state| {
                state
                    .active_tab()
                    .is_some_and(|tab| tab.floating == expected && tab.active_pane == Some(pane0))
            })
        },
        "state.json records floating geometry, z-order and active pane",
    );

    // Crash the server (SIGKILL, no graceful flush) and restart with the same config dir.
    server.kill_hard();
    drop(client);

    let server2 = ServerChild::spawn(&paths);
    server2.wait_ready();
    let mut client2 = TestClient::attach(&paths, 100, 30);

    let tab = client2.view.state.active_tab().expect("restored tab");
    assert_eq!(
        tab.floating, expected,
        "floating entries restored from state.json"
    );
    assert_eq!(tab.active_pane, Some(pane0));
    assert_eq!(client2.view.focused, Some(pane0));
    assert_eq!(
        floating_layouts(&client2.view),
        vec![
            (pane1, Rect::new(28, 8, 61, 20), 1),
            (pane0, Rect::new(20, 1, 56, 20), 2),
        ],
        "restored layout keeps floating geometry and z-order"
    );
    // Restored floating panes each got a fresh shell sized to their content rectangles.
    client2.wait_screen_geometry(pane0, 54, 18);
    client2.wait_screen_geometry(pane1, 59, 18);
    let status0 = status_pane(&paths, pane0);
    let status1 = status_pane(&paths, pane1);
    assert!(status0.floating && status0.pid.is_some() && !status0.exited);
    assert!(status1.floating && status1.pid.is_some() && !status1.exited);
    // The restored shells are interactive: type into the restored active floating pane.
    client2.paste(None, "echo restored_probe\n");
    client2.wait_screen_row(pane0, "restored_probe");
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

// ---------------------------------------------------------------------------------------------
// M2: persistence, settings/config and recovery
// ---------------------------------------------------------------------------------------------

fn temp_config_dir(prefix: &str) -> TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("create temp config dir in /tmp")
}

fn read_server_log(paths: &Paths) -> String {
    let path = paths.logs_dir().join("fram-server.log");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| format!("<cannot read {}: {e}>", path.display()))
}

fn read_saved_state(paths: &Paths) -> Option<PersistedState> {
    let text = std::fs::read_to_string(paths.state_file()).ok()?;
    serde_json::from_str(&text).ok()
}

fn pane_cwd(state: &PersistedState, pane: PaneId) -> Option<std::path::PathBuf> {
    state
        .workspaces
        .iter()
        .flat_map(|ws| ws.tabs.iter())
        .find_map(|tab| tab.panes.get(&pane))
        .map(|meta| meta.cwd.clone())
}

fn sleep_until(deadline: Instant, mut condition: impl FnMut() -> bool, what: &str) {
    loop {
        if condition() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

/// A directly spawned `fram __server` child that is always killed on drop.
struct ServerChild {
    paths: Paths,
    child: Child,
}

impl ServerChild {
    fn spawn(paths: &Paths) -> ServerChild {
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
        ServerChild {
            paths: paths.clone(),
            child,
        }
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
        read_server_log(&self.paths)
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

    /// Kills the server without giving it a chance to flush state (simulates a crash/power loss).
    fn kill_hard(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ServerChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Receives the next frame that is not a pane delta (shell prompts may arrive at any time).
fn recv_non_pane(conn: &TestConn, timeout: Duration) -> ServerMsg {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for a non-pane frame"
        );
        match conn.recv(remaining) {
            Some(ServerMsg::Pane(_)) => continue,
            Some(other) => return other,
            None => {}
        }
    }
}

#[test]
fn m2_state_persists_osc7_cwd_and_restores_after_server_kill() {
    let dir = temp_config_dir("fram-m2-persist-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let dir_a = dir.path().join("proj-alpha");
    std::fs::create_dir_all(&dir_a).expect("create project dir");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.state.workspaces.len(), 1);
    let ws0 = client.view.state.workspaces[0].id;

    // Extra workspace with a split, renamed tab.
    client.command(Command::AddWorkspace {
        name: Some("alpha".to_string()),
        path: dir_a.display().to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "add alpha workspace", |view| {
        view.state.workspaces.len() == 2
            && view
                .state
                .active_workspace()
                .is_some_and(|ws| ws.name == "alpha")
            && view.focused.is_some()
    });
    let alpha_ws = client
        .view
        .state
        .active_workspace()
        .expect("alpha workspace")
        .id;
    let alpha_tab = client.view.state.active_tab().expect("alpha tab").id;
    let alpha_pane = client.view.focused.expect("alpha pane");

    client.command(Command::SplitPane {
        pane: Some(alpha_pane),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split alpha pane", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.pane_ids().len() == 2)
            && view.focused.is_some_and(|pane| pane != alpha_pane)
    });
    let split_pane = client.view.focused.expect("split pane");

    client.command(Command::RenameTab {
        tab: alpha_tab,
        title: Some("logs".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "rename alpha tab", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.title.as_deref() == Some("logs"))
    });

    // OSC 7: report /tmp as the cwd of the original alpha pane.
    client.command(Command::FocusPane {
        pane: Some(alpha_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus alpha pane", |view| {
        view.focused == Some(alpha_pane)
    });
    client.paste(None, "printf '\\033]7;file://host/tmp\\007'\n");

    let deadline = Instant::now() + Duration::from_secs(6);
    let saved = loop {
        if let Some(state) = read_saved_state(&paths)
            && pane_cwd(&state, alpha_pane).as_deref() == Some(Path::new("/tmp"))
        {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "state.json did not record the OSC 7 cwd; log:\n{}",
            read_server_log(&paths)
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert!(
        !paths.state_tmp_file().exists(),
        "temp state file left behind"
    );
    assert_eq!(saved.schema_version, STATE_SCHEMA_VERSION);
    assert_eq!(saved.workspaces.len(), 2);
    assert_eq!(saved.active_workspace, Some(alpha_ws));
    let alpha_saved = saved
        .workspaces
        .iter()
        .find(|ws| ws.id == alpha_ws)
        .expect("alpha in state.json");
    assert_eq!(alpha_saved.path, dir_a);
    assert_eq!(alpha_saved.active_tab, Some(alpha_tab));
    let tab_saved = alpha_saved
        .tabs
        .iter()
        .find(|tab| tab.id == alpha_tab)
        .expect("alpha tab in state.json");
    assert_eq!(tab_saved.title.as_deref(), Some("logs"));
    assert_eq!(
        tab_saved.root,
        SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: fram::model::RATIO_EVEN,
            first: Box::new(SplitNode::leaf(alpha_pane)),
            second: Box::new(SplitNode::leaf(split_pane)),
        }
    );
    assert_eq!(tab_saved.pane_ids(), vec![alpha_pane, split_pane]);
    assert_eq!(tab_saved.active_pane, Some(alpha_pane));
    assert_eq!(
        pane_cwd(&saved, alpha_pane).as_deref(),
        Some(Path::new("/tmp"))
    );
    assert_eq!(
        pane_cwd(&saved, split_pane).as_deref(),
        Some(dir_a.as_path())
    );
    assert!(saved.workspaces.iter().any(|ws| ws.id == ws0));

    // Detach, kill the server hard (SIGKILL) and start a fresh server on the same config dir.
    client.send(ClientMsg::Detach);
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    server.kill_hard();

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut restored = TestClient::attach(&paths, 100, 30);
    assert_eq!(
        restored.view.state, saved,
        "restored state must match the persisted state (workspaces, tabs, splits, ids, active elements)"
    );
    assert_eq!(restored.view.config, Config::default());
    assert!(matches!(restored.view.state.active_workspace, Some(id) if id == alpha_ws));
    assert!(matches!(restored.view.state.active_tab().map(|t| t.id), Some(id) if id == alpha_tab));
    let layout_tab = restored
        .view
        .state
        .active_tab()
        .expect("restored active tab");
    assert_eq!(layout_tab.active_pane, Some(alpha_pane));

    // The pane whose cwd was reported through OSC 7 was relaunched in /tmp.
    restored.command(Command::FocusPane {
        pane: Some(alpha_pane),
    });
    restored.wait_view(FRAME_TIMEOUT, "focus restored alpha pane", |view| {
        view.focused == Some(alpha_pane)
    });
    restored.paste(None, "pwd\n");
    let canonical_tmp = std::fs::canonicalize("/tmp").expect("canonical /tmp");
    restored.wait_screen_text(alpha_pane, &canonical_tmp.display().to_string());

    // The split pane was relaunched in the workspace directory.
    restored.command(Command::FocusPane {
        pane: Some(split_pane),
    });
    restored.wait_view(FRAME_TIMEOUT, "focus restored split pane", |view| {
        view.focused == Some(split_pane)
    });
    restored.paste(None, "pwd\n");
    let dir_a_text = std::fs::canonicalize(&dir_a)
        .expect("canonical workspace dir")
        .display()
        .to_string();
    restored.wait_screen_text(split_pane, &dir_a_text);

    drop(restored);
    server.kill_hard();
}

#[test]
fn m2_set_config_preserves_comments_and_applies_immediately() {
    let dir = temp_config_dir("fram-m2-config-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let config_path = paths.config_file();
    let original = format!(
        "# my custom header\n{}\n# custom trailing comment\nunknown_key = \"keep-me\" # inline unknown\n",
        fram::config::CONFIG_TEMPLATE
    );
    std::fs::write(&config_path, &original).expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.config, Config::default());
    assert_eq!(client.view.layout.sidebar, Rect::new(0, 0, 24, 30));

    let new_config = Config {
        language: Lang::Ru,
        default_shell: "/bin/sh".to_string(),
        prefix: "C-a".to_string(),
        min_pane_width: 24,
        min_pane_height: 6,
        sidebar_width: 30,
        show_paths: false,
        active_border: "#ff8800".to_string(),
        inactive_border: "blue".to_string(),
        on_close: fram::config::OnClose::Detach,
    };
    client.send(ClientMsg::SetConfig(Box::new(new_config.clone())));

    // The View carrying the new config arrives first, immediately followed by the localized toast.
    let view = match recv_non_pane(&client.conn, FRAME_TIMEOUT) {
        ServerMsg::View(view) => *view,
        other => panic!("expected View after SetConfig, got {other:?}"),
    };
    assert_eq!(view.config, new_config);
    assert_eq!(view.config_warning, None);
    assert_eq!(view.layout.sidebar, Rect::new(0, 0, 30, 30));
    assert_eq!(view.layout.tab_bar, Rect::new(30, 0, 70, 1));
    client.view = view;
    let toast = match recv_non_pane(&client.conn, FRAME_TIMEOUT) {
        ServerMsg::Toast(toast) => toast,
        other => panic!("expected Toast right after View, got {other:?}"),
    };
    assert_eq!(toast.level, ToastLevel::Info);
    assert_eq!(toast.message, i18n::t(Lang::Ru, "toast.config_saved"));

    let saved = std::fs::read_to_string(&config_path).expect("read saved config");
    for needle in [
        "# my custom header",
        "# fram configuration",
        "# Interface language: \"en\" or \"ru\"",
        "# custom trailing comment",
        "unknown_key = \"keep-me\" # inline unknown",
        "language = \"ru\"",
        "default_shell = \"/bin/sh\"",
        "prefix = \"C-a\"",
        "min_pane_width = 24",
        "min_pane_height = 6",
        "sidebar_width = 30",
        "show_paths = false",
        "active_border = \"#ff8800\"",
        "inactive_border = \"blue\"",
        "on_close = \"detach\"",
    ] {
        assert!(
            saved.contains(needle),
            "saved config is missing {needle:?}:\n{saved}"
        );
    }
    assert!(
        saved.find("# my custom header").expect("header")
            < saved.find("language =").expect("language key"),
        "header comments moved below the keys:\n{saved}"
    );
    assert!(!config_path.with_file_name("config.toml.tmp").exists());
    let (reloaded, warning) = Config::load(&config_path);
    assert_eq!(warning, None);
    assert_eq!(reloaded, new_config);

    // Invalid values are sanitized by the server, warned about and never crash it.
    let bad_config = Config {
        language: Lang::Ru,
        default_shell: String::new(),
        prefix: "not-a-chord-".to_string(),
        min_pane_width: 0,
        min_pane_height: 1000,
        sidebar_width: 1,
        show_paths: true,
        active_border: "neon".to_string(),
        inactive_border: String::new(),
        on_close: fram::config::OnClose::Detach,
    };
    client.send(ClientMsg::SetConfig(Box::new(bad_config)));
    client.wait_view(FRAME_TIMEOUT, "sanitized config view", |view| {
        view.config.prefix == "C-b" && view.config.min_pane_width == 4
    });
    let sanitized = client.view.config.clone();
    assert_eq!(sanitized.language, Lang::Ru);
    assert_eq!(sanitized.min_pane_height, 100);
    assert_eq!(sanitized.sidebar_width, 8);
    assert_eq!(sanitized.active_border, "cyan");
    assert_eq!(sanitized.inactive_border, "darkgray");
    assert!(sanitized.show_paths);
    let warning = client
        .view
        .config_warning
        .clone()
        .expect("sanitize warning is reported");
    for key in [
        "prefix",
        "min_pane_width",
        "min_pane_height",
        "sidebar_width",
        "active_border",
        "inactive_border",
    ] {
        assert!(warning.contains(key), "warning missing {key}: {warning}");
    }
    assert_eq!(
        client.view.layout.sidebar.w,
        fram::layout::SIDEBAR_MIN_WIDTH,
        "layout clamps the sidebar to its minimum visible width"
    );
    match recv_non_pane(&client.conn, FRAME_TIMEOUT) {
        ServerMsg::Toast(toast) => {
            assert_eq!(toast.message, i18n::t(Lang::Ru, "toast.config_saved"))
        }
        other => panic!("expected config-saved toast, got {other:?}"),
    }
    let saved = std::fs::read_to_string(&config_path).expect("read saved config");
    for needle in [
        "# my custom header",
        "unknown_key = \"keep-me\" # inline unknown",
        "prefix = \"C-b\"",
        "min_pane_width = 4",
        "min_pane_height = 100",
        "sidebar_width = 8",
        "active_border = \"cyan\"",
        "inactive_border = \"darkgray\"",
        "on_close = \"detach\"",
    ] {
        assert!(
            saved.contains(needle),
            "sanitized config is missing {needle:?}:\n{saved}"
        );
    }
    let (reloaded, warning) = Config::load(&config_path);
    assert_eq!(warning, None, "sanitized config saves into a clean file");
    assert_eq!(reloaded, sanitized);

    drop(client);
    server.kill_hard();
}

#[test]
fn m2_on_close_detach_keeps_server_and_quit_stops_it() {
    // on_close = "detach": server survives, state is flushed on detach, reattach works.
    let dir = temp_config_dir("fram-m2-detach-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "on_close = \"detach\"\n").expect("write config");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();

    let client = TestClient::attach(&paths, 80, 24);
    assert_eq!(client.view.config.on_close, fram::config::OnClose::Detach);
    let ws_id = client.view.state.workspaces[0].id;
    // Remove state.json, then mutate and detach back-to-back so the pending debounce is skipped
    // and the detach flush has to write the renamed workspace itself.
    let _ = std::fs::remove_file(paths.state_file());
    client.command(Command::RenameWorkspace {
        workspace: ws_id,
        name: "renamed".to_string(),
    });
    client.send(ClientMsg::Detach);
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(3);
    let saved = loop {
        if let Some(state) = read_saved_state(&paths) {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "state.json was not flushed when the client detached; log:\n{}",
            server.log()
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        saved.active_workspace().map(|ws| ws.name.as_str()),
        Some("renamed")
    );
    thread::sleep(Duration::from_millis(150));
    assert!(
        server.child.try_wait().expect("try_wait").is_none(),
        "server exited after detach with on_close=detach; log:\n{}",
        server.log()
    );
    let again = TestClient::attach(&paths, 80, 24);
    assert_eq!(
        again
            .view
            .state
            .active_workspace()
            .map(|ws| ws.name.as_str()),
        Some("renamed")
    );
    drop(again);
    server.kill_hard();

    // on_close = "quit": detaching saves state and stops the server.
    let dir = temp_config_dir("fram-m2-quit-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "on_close = \"quit\"\n").expect("write config");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let client = TestClient::attach(&paths, 80, 24);
    assert_eq!(client.view.config.on_close, fram::config::OnClose::Quit);
    client.send(ClientMsg::Detach);
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    let status = server.wait_exit(EXIT_TIMEOUT);
    assert!(
        status.success(),
        "quit-on-detach server failed: {status:?}; log:\n{}",
        server.log()
    );
    let log = server.log();
    assert!(log.contains("state saved on shutdown"), "log:\n{log}");
    assert!(
        !paths.socket_file().exists(),
        "socket file remains after quit"
    );
    assert!(
        read_saved_state(&paths).is_some(),
        "state.json must exist after quit-on-detach"
    );

    // Abrupt disconnect (connection dropped without Detach) also quits when on_close = "quit".
    let dir = temp_config_dir("fram-m2-quit-drop-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "on_close = \"quit\"\n").expect("write config");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let stream = fram::platform::connect_sync(&paths).expect("connect raw client");
    {
        let mut writer: &LocalSocketStream = &stream;
        write_frame_sync(
            &mut writer,
            &ClientMsg::Hello(hello(ClientKind::Attach { cols: 80, rows: 24 })),
        )
        .expect("write hello");
    }
    let mut reader = BufReader::new(&stream);
    match read_frame_sync::<_, ServerMsg>(&mut reader).expect("read welcome") {
        ServerMsg::Welcome { .. } => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    match read_frame_sync::<_, ServerMsg>(&mut reader).expect("read snapshot") {
        ServerMsg::Snapshot(_) => {}
        other => panic!("expected Snapshot, got {other:?}"),
    }
    // Drop the connection without sending Detach: the server sees EOF on the socket.
    drop(reader);
    drop(stream);
    let status = server.wait_exit(EXIT_TIMEOUT);
    assert!(
        status.success(),
        "server did not quit after the client connection dropped: {status:?}; log:\n{}",
        server.log()
    );
}

#[test]
fn m2_corrupt_old_and_repaired_state_start_safely() {
    // ---- 1) Corrupt JSON: moved aside to state.json.bak, clean default state, warning toast.
    let dir = temp_config_dir("fram-m2-corrupt-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let garbage = "{ this is not valid state json";
    std::fs::write(paths.state_file(), garbage).expect("write corrupt state");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 80, 24);
    assert_eq!(client.view.state.schema_version, STATE_SCHEMA_VERSION);
    assert_eq!(client.view.state.workspaces.len(), 1);
    assert_eq!(client.view.state.workspaces[0].tabs.len(), 1);
    assert_eq!(client.view.state.workspaces[0].tabs[0].panes.len(), 1);
    let toast = client.wait_toast(FRAME_TIMEOUT, "state reset toast", |toast| {
        toast.level == ToastLevel::Warn && toast.message == i18n::t(Lang::En, "toast.state_reset")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "toast.state_reset"));
    assert_eq!(
        std::fs::read_to_string(paths.state_file().with_file_name("state.json.bak"))
            .expect("state.json.bak exists"),
        garbage
    );
    // The fresh server is fully functional and rewrites a valid state.json.
    let pane = client.view.focused.expect("default pane");
    client.paste(None, "echo fresh_ok\n");
    client.wait_screen_row(pane, "fresh_ok");
    let deadline = Instant::now() + Duration::from_secs(4);
    sleep_until(
        deadline,
        || read_saved_state(&paths).is_some(),
        "state.json rewritten after a clean start",
    );
    drop(client);
    server.kill_hard();
    let log = read_server_log(&paths);
    assert!(
        log.contains("state reset:"),
        "server log lacks the corrupt-state warning:\n{log}"
    );

    // ---- 2) Unsupported schema version: backed up and replaced by a clean default state.
    let dir = temp_config_dir("fram-m2-oldschema-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let (mut old, _) = PersistedState::single_pane("oldws", Path::new("/tmp"), Path::new("/tmp"));
    old.schema_version = 0;
    let old_json = serde_json::to_string(&old).expect("serialize old state");
    std::fs::write(paths.state_file(), &old_json).expect("write old state");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 80, 24);
    assert_ne!(client.view.state.workspaces[0].name, "oldws");
    assert_eq!(client.view.state.schema_version, STATE_SCHEMA_VERSION);
    let toast = client.wait_toast(FRAME_TIMEOUT, "schema reset toast", |toast| {
        toast.level == ToastLevel::Warn && toast.message == i18n::t(Lang::En, "toast.state_reset")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "toast.state_reset"));
    assert_eq!(
        std::fs::read_to_string(paths.state_file().with_file_name("state.json.bak"))
            .expect("state.json.bak exists for old schema"),
        old_json
    );
    drop(client);
    server.kill_hard();

    // ---- 3) Valid state with invariant violations: repaired in memory, no backup, info toast.
    let dir = temp_config_dir("fram-m2-repair-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let cwd = std::env::current_dir().expect("current dir");
    let (mut broken, _) = PersistedState::single_pane("proj", &cwd, &cwd);
    broken.next_id = 1;
    broken.active_workspace = Some(999);
    let broken_json = serde_json::to_string(&broken).expect("serialize broken state");
    std::fs::write(paths.state_file(), &broken_json).expect("write broken state");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 80, 24);
    assert_eq!(client.view.state.active_workspace, Some(1));
    assert!(client.view.state.next_id >= 4);
    let toast = client.wait_toast(FRAME_TIMEOUT, "state repaired toast", |toast| {
        toast.level == ToastLevel::Warn
            && toast.message == i18n::t(Lang::En, "toast.state_repaired")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "toast.state_repaired"));
    assert!(
        !paths.state_file().with_file_name("state.json.bak").exists(),
        "a repairable state must not be moved aside"
    );
    // The repaired state is persisted after the debounce.
    let deadline = Instant::now() + Duration::from_secs(4);
    sleep_until(
        deadline,
        || {
            read_saved_state(&paths)
                .is_some_and(|state| state.next_id >= 4 && state.active_workspace == Some(1))
        },
        "repaired state.json to be written",
    );
    drop(client);
    server.kill_hard();
}

/// Finds the first viewport cell of `needle` (ASCII) in the client's mirror of `pane`.
fn find_text_cell(screen: &Screen, needle: &str) -> Option<(u16, u16)> {
    for (row_index, row) in screen.lines.iter().enumerate() {
        let mut text = String::new();
        let mut starts = Vec::with_capacity(row.len());
        for cell in row {
            starts.push(text.len());
            text.push_str(cell);
        }
        if let Some(byte_index) = text.find(needle) {
            let col = starts.iter().position(|start| *start == byte_index)?;
            return Some((u16::try_from(row_index).ok()?, u16::try_from(col).ok()?));
        }
    }
    None
}

fn content_center(client: &TestClient, pane: PaneId) -> (u16, u16) {
    let content = client
        .view
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)
        .expect("pane layout")
        .content;
    (content.x + content.w / 2, content.y + content.h / 2)
}

fn ctrl_c(client: &TestClient) {
    client.input(InputEvent::Key(KeyChord {
        code: KeyCodeDto::Char('c'),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    }));
}

fn type_keys(client: &TestClient, text: &str) {
    for ch in text.chars() {
        let code = if ch == '\n' {
            KeyCodeDto::Enter
        } else {
            KeyCodeDto::Char(ch)
        };
        client.input(InputEvent::Key(KeyChord {
            code,
            mods: Mods::default(),
        }));
    }
}

#[test]
fn m4_wheel_scrolls_primary_screen_scrollback() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let (col, row) = content_center(&client, pane);

    client.paste(Some(pane), "seq 1 100; echo scroll_done\n");
    client.wait_screen_row(pane, "scroll_done");
    // Wait for the shell prompt so no further output arrives while scrolling.
    client.wait_screen(pane, FRAME_TIMEOUT, "shell prompt", |screen| {
        screen
            .lines
            .iter()
            .rev()
            .map(|row| row.concat().trim_end().to_string())
            .find(|line| !line.is_empty())
            .is_some_and(|line| line.ends_with('$'))
    });
    let screen_before = client.screens[&pane].clone();
    assert_eq!(screen_before.display_offset, 0);
    let top_before = screen_before
        .lines
        .iter()
        .map(|row| row.concat().trim().to_string())
        .find(|line| !line.is_empty())
        .expect("non-empty top line");
    let top_number: u32 = top_before.parse().expect("numeric line at the top");

    client.mouse(MouseKindDto::WheelUp, None, col, row);
    client.wait_screen(pane, FRAME_TIMEOUT, "scrollback offset 3", |screen| {
        screen.display_offset == 3
    });
    let screen_up = client.screens[&pane].clone();
    let top_up = screen_up
        .lines
        .iter()
        .map(|row| row.concat().trim().to_string())
        .find(|line| !line.is_empty())
        .expect("non-empty top line after scrolling");
    let top_up_number: u32 = top_up
        .parse()
        .expect("numeric line at the top after scroll");
    assert!(
        top_up_number < top_number,
        "scrolling up must reveal earlier lines (before {top_before}, after {top_up})"
    );
    // Wheel up must produce full deltas (the whole viewport changes).
    assert_ne!(screen_before.text(), screen_up.text());

    client.mouse(MouseKindDto::WheelDown, None, col, row);
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "scrollback back to the bottom",
        |screen| screen.display_offset == 0,
    );
    let trimmed = |screen: &Screen| -> Vec<String> {
        screen
            .lines
            .iter()
            .map(|row| row.concat().trim_end().to_string())
            .collect()
    };
    assert_eq!(
        trimmed(&client.screens[&pane]),
        trimmed(&screen_before),
        "scrolling back to offset 0 restores the same viewport"
    );
}

#[test]
fn m4_selection_auto_copy_replaces_and_clears_on_typing() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let content = client.view.layout.panes[0].content;

    client.paste(Some(pane), "echo select_me_123; echo sel_done\n");
    client.wait_screen_row(pane, "sel_done");
    // Wait until the selection flag cache sees the final viewport without a selection.
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "initial has_selection false",
        |screen| !screen.has_selection,
    );

    // Drag over "select_me_123".
    let (row, col) = find_text_cell(&client.screens[&pane], "select_me_123").expect("token");
    let start_col = content.x + col;
    let start_row = content.y + row;
    let end_col = start_col + u16::try_from("select_me_123".len() - 1).expect("len");
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        start_col,
        start_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        end_col,
        start_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        end_col,
        start_row,
    );
    let copied = client.wait_clipboard(FRAME_TIMEOUT, "auto-copied selection", |text| {
        text.contains("select_me_123")
    });
    assert_eq!(copied, "select_me_123");
    client.wait_screen(pane, FRAME_TIMEOUT, "has_selection true", |screen| {
        screen.has_selection
    });
    // The selected cells are highlighted by swapped colors (cell colors are verified in
    // unit tests; the flag above confirms the server-side selection).

    // A second drag replaces the selection; dragging right-to-left selects in reading order.
    let (row2, col2) = find_text_cell(&client.screens[&pane], "sel_done").expect("second token");
    let first_col = content.x + col2;
    let last_col = first_col + u16::try_from("sel_done".len() - 1).expect("len");
    let row2 = content.y + row2;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        last_col,
        row2,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        first_col,
        row2,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        first_col,
        row2,
    );
    client.wait_clipboard_count(FRAME_TIMEOUT, 2, "second auto copy");
    assert_eq!(client.clipboards[1], "sel_done");
    client.wait_screen(pane, FRAME_TIMEOUT, "selection still active", |screen| {
        screen.has_selection
    });

    // CopySelection copies the active selection again.
    client.command(Command::CopySelection { pane });
    client.wait_clipboard_count(FRAME_TIMEOUT, 3, "CopySelection copy");
    assert_eq!(client.clipboards[2], "sel_done");
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);

    // A plain click (press and release without dragging) clears the selection but copies nothing.
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        content.x + 5,
        content.y + 10,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        content.x + 5,
        content.y + 10,
    );
    client.wait_screen(pane, FRAME_TIMEOUT, "click clears selection", |screen| {
        !screen.has_selection
    });
    client.drain(Duration::from_millis(150));
    assert_eq!(
        client.clipboards.len(),
        3,
        "a plain click must not copy anything"
    );

    // Typing works and keeps the selection cleared.
    type_keys(&client, "echo typed_ok\n");
    client.wait_screen_row(pane, "typed_ok");
    client.wait_screen(pane, FRAME_TIMEOUT, "typing clears selection", |screen| {
        !screen.has_selection
    });
    // CopySelection without a selection answers with a localized warning toast.
    client.command(Command::CopySelection { pane });
    client.wait_toast(FRAME_TIMEOUT, "nothing selected toast", |toast| {
        toast.level == ToastLevel::Warn
            && toast.message == i18n::t(Lang::En, "toast.nothing_selected")
    });
    assert_eq!(
        client.clipboards.len(),
        3,
        "no clipboard update without selection"
    );
}

#[test]
fn m4_mouse_reporting_passthrough_and_alt_override() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let content = client.view.layout.panes[0].content;

    client.paste(Some(pane), "echo alt_sel_token\n");
    client.wait_screen_row(pane, "alt_sel_token");

    // Enable mouse reporting (1000 + SGR 1006) and echo every input byte with `cat -v`.
    client.paste(Some(pane), "printf '\\033[?1000h\\033[?1006h'; cat -v\n");
    client.wait_screen(pane, FRAME_TIMEOUT, "mouse reporting enabled", |screen| {
        screen.modes.mouse_reporting == MouseReporting::Click && screen.modes.mouse_sgr
    });

    // Left click at content-local (3, 5): press is `ESC [ < 0 ; 4 ; 6 M`, release ends with 'm'.
    let click_col = content.x + 3;
    let click_row = content.y + 5;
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
    client.wait_screen_text(pane, "^[[<0;4;6M");
    client.wait_screen_text(pane, "^[[<0;4;6m");

    // Right click is forwarded to the application (button code 2) while reporting is on.
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Right),
        content.x + 2,
        content.y + 8,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Right),
        content.x + 2,
        content.y + 8,
    );
    client.wait_screen_text(pane, "^[[<2;3;9M");
    client.wait_screen_text(pane, "^[[<2;3;9m");

    // Wheel events are forwarded as buttons 64 (up) and 65 (down).
    client.mouse(MouseKindDto::WheelUp, None, content.x + 1, content.y + 1);
    client.mouse(MouseKindDto::WheelDown, None, content.x + 1, content.y + 1);
    client.wait_screen_text(pane, "^[[<64;2;2M");
    client.wait_screen_text(pane, "^[[<65;2;2M");

    // Alt override: Alt + left drag selects in fram and never reaches the application.
    client.drain(Duration::from_millis(150));
    let screen_before_alt = client.screens[&pane].text();
    let (row, col) = find_text_cell(&client.screens[&pane], "alt_sel_token").expect("token");
    let start_col = content.x + col;
    let start_row = content.y + row;
    let end_col = start_col + u16::try_from("alt_sel_token".len() - 1).expect("len");
    let alt_mods = Mods {
        alt: true,
        ..Mods::default()
    };
    client.mouse_mods(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        start_col,
        start_row,
        alt_mods,
    );
    client.mouse_mods(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        end_col,
        start_row,
        alt_mods,
    );
    client.mouse_mods(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        end_col,
        start_row,
        alt_mods,
    );
    let copied = client.wait_clipboard(FRAME_TIMEOUT, "alt selection copy", |text| {
        text == "alt_sel_token"
    });
    assert_eq!(copied, "alt_sel_token");
    client.wait_screen(pane, FRAME_TIMEOUT, "alt selection active", |screen| {
        screen.has_selection
    });
    client.drain(Duration::from_millis(150));
    let screen_after_alt = client.screens[&pane].text();
    assert_eq!(
        screen_after_alt, screen_before_alt,
        "Alt-held drag must not be forwarded to the inner application"
    );
    assert!(
        !screen_after_alt.contains("^[[<32;") && !screen_after_alt.contains("^[[<8;"),
        "no drag/motion or Alt-modified mouse sequence should reach the application"
    );

    // Alt-held right click is also local: it opens no server change and sends nothing.
    let clipboard_before = client.clipboards.len();
    client.mouse_mods(
        MouseKindDto::Down,
        Some(MouseButtonDto::Right),
        content.x + 1,
        content.y + 1,
        alt_mods,
    );
    client.mouse_mods(
        MouseKindDto::Up,
        Some(MouseButtonDto::Right),
        content.x + 1,
        content.y + 1,
        alt_mods,
    );
    client.drain(Duration::from_millis(150));
    assert_eq!(client.clipboards.len(), clipboard_before);
    assert_eq!(
        client.screens[&pane].text(),
        screen_before_alt,
        "Alt-held right click must not reach the application"
    );
}

#[test]
fn m4_alt_screen_wheel_sends_arrow_keys_and_returns_to_primary() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let (col, row) = content_center(&client, pane);

    client.paste(Some(pane), "printf '\\033[?1049h\\033[?1007h'; cat -v\n");
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "alt screen + alternate scroll",
        |screen| {
            screen.modes.alt_screen
                && screen.modes.alternate_scroll
                && screen.modes.mouse_reporting == MouseReporting::Off
        },
    );
    client.drain(Duration::from_millis(100));

    // With reporting off, Alt-screen wheel scroll becomes application arrow keys (3 per notch).
    client.mouse(MouseKindDto::WheelUp, None, col, row);
    client.wait_screen_text(pane, "^[[A^[[A^[[A");
    client.mouse(MouseKindDto::WheelDown, None, col, row);
    client.wait_screen_text(pane, "^[[A^[[A^[[A^[[B^[[B^[[B");

    // Leave the alternate screen and continue on the primary screen.
    ctrl_c(&client);
    client.drain(Duration::from_millis(100));
    client.paste(Some(pane), "printf '\\033[?1049l'; echo back_primary\n");
    client.wait_screen_row(pane, "back_primary");
    client.wait_screen(pane, FRAME_TIMEOUT, "alt screen left", |screen| {
        !screen.modes.alt_screen
    });
}

#[test]
fn m4_bracketed_paste_wraps_and_unwraps() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");

    // Paste a command that enables bracketed paste (2004) in the emulator, switches the tty to
    // raw-ish input without echo so a fixed number of bytes can be captured verbatim, prints them
    // with `cat -v`, restores the tty and disables 2004 again.
    let bracketed_text = "bracket_test\n";
    let bracketed_bytes = 6 + bracketed_text.len() + 6;
    client.paste(
        Some(pane),
        &format!(
            "printf '\\033[?2004h'; stty -icanon min 1 time 0 -echo; head -c {bracketed_bytes} | cat -v; stty icanon echo; printf '\\033[?2004l'; echo first_done\n"
        ),
    );
    client.wait_screen(pane, FRAME_TIMEOUT, "bracketed paste enabled", |screen| {
        screen.modes.bracketed_paste
    });
    client.drain(Duration::from_millis(200));

    // The server wraps the paste in ESC[200~ ... ESC[201~ when 2004 is active.
    client.paste(Some(pane), "bracket_test\n");
    client.wait_screen_text(pane, "^[[200~bracket_test");
    client.wait_screen_text(pane, "^[[201~");
    client.wait_screen_text(pane, "first_done");
    client.wait_screen(pane, FRAME_TIMEOUT, "bracketed paste disabled", |screen| {
        !screen.modes.bracketed_paste
    });

    // With 2004 off the same capture receives the plain text without any wrappers.
    let plain_text = "plain_paste_ok\n";
    let plain_bytes = plain_text.len();
    let markers_before = client.screens[&pane].text().matches("200~").count();
    client.paste(
        Some(pane),
        &format!(
            "stty -icanon min 1 time 0 -echo; head -c {plain_bytes} | cat -v; stty icanon echo; echo second_done\n"
        ),
    );
    client.drain(Duration::from_millis(200));
    client.paste(Some(pane), plain_text);
    client.wait_screen_row(pane, "second_done");
    let screen_after = client.screens[&pane].text();
    assert_eq!(
        screen_after.matches("200~").count(),
        markers_before,
        "plain paste must not add bracketed-paste markers"
    );
    assert!(
        screen_after.contains("plain_paste_ok"),
        "plain paste text was not delivered: {screen_after}"
    );
}

#[test]
fn m4_osc52_clipboard_store_reaches_the_client_even_from_an_unfocused_pane() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");

    client.paste(
        Some(pane),
        "printf '\\033]52;c;b3NjNTJfb2s=\\a'; echo osc52_sent\n",
    );
    let copied = client.wait_clipboard(FRAME_TIMEOUT, "OSC 52 clipboard store", |text| {
        text == "osc52_ok"
    });
    assert_eq!(copied, "osc52_ok");
    client.wait_screen_row(pane, "osc52_sent");
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);

    // Split the pane so the original pane is no longer focused; OSC 52 from it still arrives.
    client.command(Command::SplitPane {
        pane: Some(pane),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "split creates a focused second pane",
        |view| view.focused.is_some_and(|focused| focused != pane) && view.layout.panes.len() == 2,
    );
    paste_osc52_to_unfocused(&mut client, pane);
    let copied = client.wait_clipboard(FRAME_TIMEOUT, "OSC 52 from unfocused pane", |text| {
        text == "osc52_again"
    });
    assert_eq!(copied, "osc52_again");
}

fn paste_osc52_to_unfocused(client: &mut TestClient, pane: PaneId) {
    // Wait until the unfocused pane has a runtime and processes pasted input at its prompt.
    client.paste(
        Some(pane),
        "printf '\\033]52;c;b3NjNTJfYWdhaW4=\\a'; echo osc52_again_sent\n",
    );
    client.wait_screen_text(pane, "osc52_again_sent");
}

#[test]
fn m4_paste_targets_floating_and_focused_panes() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let tiled = client.view.focused.expect("focused pane");

    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "floating pane created", |view| {
        view.focused.is_some_and(|focused| focused != tiled)
            && view.layout.panes.iter().any(|pane| pane.floating)
    });
    let floating = client.view.focused.expect("floating pane focused");
    client.wait_screen(floating, FRAME_TIMEOUT, "floating pane screen", |screen| {
        screen.cols > 0 && screen.rows > 0
    });

    // Focus the tiled pane; an explicit paste for the floating pane still reaches it.
    client.command(Command::FocusPane { pane: Some(tiled) });
    client.wait_view(FRAME_TIMEOUT, "tiled pane focused", |view| {
        view.focused == Some(tiled)
    });
    client.paste(Some(floating), "echo floating_paste_ok\n");
    client.wait_screen_row(floating, "floating_paste_ok");

    // A paste without an explicit pane follows the focus (the tiled pane).
    client.paste(None, "echo tiled_paste_ok\n");
    client.wait_screen_row(tiled, "tiled_paste_ok");
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);
}
