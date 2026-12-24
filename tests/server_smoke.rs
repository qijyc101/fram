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
use fram::layout::{
    ActiveDrag, DividerTarget, DockPreview, EdgeMask, PaneLayout, Rect, SignedRect, compute_layout,
};
use fram::model::{
    Axis, Dir, Edge, FloatingPane, Pane, PaneId, PersistedState, Pos, STATE_SCHEMA_VERSION,
    SplitNode, SplitPath,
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
    colors: Vec<Vec<(u32, u32)>>,
    attrs: Vec<Vec<u8>>,
    display_offset: u32,
    modes: PaneModes,
}

impl Screen {
    fn apply(&mut self, delta: &PaneDelta) {
        let cols = delta.cols as usize;
        self.display_offset = delta.display_offset;
        self.modes = delta.modes.clone();
        match &delta.body {
            DeltaBody::Full { lines } => {
                self.cols = delta.cols;
                self.rows = delta.rows;
                self.lines = (0..delta.rows as usize)
                    .map(|row| line_symbols(lines.get(row), cols))
                    .collect();
                self.colors = (0..delta.rows as usize)
                    .map(|row| line_colors(lines.get(row), cols))
                    .collect();
                self.attrs = (0..delta.rows as usize)
                    .map(|row| line_attrs(lines.get(row), cols))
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
                    if let Some(row) = self.colors.get_mut(update.row as usize) {
                        *row = line_colors(Some(&update.line), cols);
                    }
                    if let Some(row) = self.attrs.get_mut(update.row as usize) {
                        *row = line_attrs(Some(&update.line), cols);
                    }
                }
            }
        }
    }

    /// `(fg, bg)` of a content-local cell.
    fn cell_colors(&self, col: u16, row: u16) -> Option<(u32, u32)> {
        self.colors
            .get(row as usize)
            .and_then(|cells| cells.get(col as usize))
            .copied()
    }

    /// Attribute bits of a content-local cell.
    fn cell_attrs(&self, col: u16, row: u16) -> Option<u8> {
        self.attrs
            .get(row as usize)
            .and_then(|cells| cells.get(col as usize))
            .copied()
    }

    /// Whether the cell has the reverse attribute (used for selection and inverse video).
    fn cell_reversed(&self, col: u16, row: u16) -> bool {
        self.cell_attrs(col, row)
            .is_some_and(|attrs| attrs & ATTR_REVERSE != 0)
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

fn line_colors(line: Option<&LineView>, cols: usize) -> Vec<(u32, u32)> {
    let mut row: Vec<(u32, u32)> = line
        .map(|line| {
            line.cells
                .iter()
                .take(cols)
                .map(|cell| (cell.1, cell.2))
                .collect()
        })
        .unwrap_or_default();
    row.resize(cols, (DEFAULT_COLOR, DEFAULT_COLOR));
    row
}

fn line_attrs(line: Option<&LineView>, cols: usize) -> Vec<u8> {
    let mut row: Vec<u8> = line
        .map(|line| line.cells.iter().take(cols).map(|cell| cell.3).collect())
        .unwrap_or_default();
    row.resize(cols, 0);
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
    // 24-column sidebar, a 2-row tab bar and 1-cell borders on every side -> 54x19.
    assert_eq!(view.layout.sidebar, Rect::new(0, 0, 24, 23));
    assert_eq!(view.layout.tab_bar, Rect::new(24, 0, 56, 2));
    assert_eq!(view.layout.workspace, Rect::new(24, 2, 56, 21));
    let first_delta = &panes[0];
    let pane_id = first_delta.pane;
    assert_eq!(view.focused, Some(pane_id));
    assert_eq!(view.layout.panes.len(), 1);
    let layout_pane = &view.layout.panes[0];
    assert_eq!(layout_pane.pane, pane_id);
    assert_eq!(layout_pane.outer, Rect::new(24, 2, 56, 21));
    assert_eq!(layout_pane.content, Rect::new(25, 3, 54, 19));
    assert_eq!((first_delta.cols, first_delta.rows), (54, 19));
    match &first_delta.body {
        DeltaBody::Full { lines } => {
            assert_eq!(lines.len(), 19);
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

    // ---- 2) Input: key events reach the shell ------------------------------------------------
    type_conn(&conn, "echo fram_m0_ok\n");
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("fram_m0_ok"),
        "typed output 'fram_m0_ok'",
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
    // 50x12: sidebar stays 24, tab bar 26x2, workspace 26x9, content 24x7.
    assert_eq!(expected_resized, Rect::new(25, 3, 24, 7));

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
    assert_eq!(resized_view.layout.tab_bar, Rect::new(24, 0, 26, 2));
    assert_eq!(resized_view.layout.workspace, Rect::new(24, 2, 26, 9));
    assert_eq!(resized_view.layout.panes[0].content, expected_resized);

    type_conn(&conn, "stty size\n");
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("7 24"),
        "stty size output '7 24' (PTY resize to content area)",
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
    assert_eq!(content, Rect::new(25, 3, 24, 7));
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

    type_conn(&conn, "echo second_ok\n");
    wait_for_screen(
        &conn,
        &mut screen,
        FRAME_TIMEOUT,
        |screen| screen.has_exact_row("second_ok"),
        "typed output 'second_ok' after reattach",
    );

    // A synchronized update (DEC 2026) that is never terminated must still be flushed by the
    // server's timer (vte's sync timeout is 150 ms), so the command output becomes visible.
    type_conn(&conn, "printf '\\033[?2026h'; echo sync_ok\n");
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

    fn mouse_ctrl(&self, kind: MouseKindDto, button: Option<MouseButtonDto>, col: u16, row: u16) {
        self.mouse_mods(
            kind,
            button,
            col,
            row,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        );
    }

    /// Types `text` into the focused pane using key events (`\n` becomes Enter).
    fn type_text(&self, text: &str) {
        send_text_keys(|event| self.input(event), text);
    }

    fn process(&mut self, message: ServerMsg) {
        match message {
            ServerMsg::View(view) => self.view = *view,
            ServerMsg::Pane(delta) => {
                let screen = self.screens.entry(delta.pane).or_default();
                screen.apply(&delta);
            }
            ServerMsg::Toast(toast) => self.toasts.push(toast),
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

fn send_text_keys(mut send: impl FnMut(InputEvent), text: &str) {
    for ch in text.chars() {
        let code = if ch == '\n' {
            KeyCodeDto::Enter
        } else {
            KeyCodeDto::Char(ch)
        };
        send(InputEvent::Key(KeyChord {
            code,
            mods: Mods::default(),
        }));
    }
}

fn type_conn(conn: &TestConn, text: &str) {
    send_text_keys(|event| conn.send(&ClientMsg::Input(event)), text);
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
    assert_eq!(layout.sidebar, Rect::new(0, 0, 20, 29));
    assert_eq!(layout.tab_bar, Rect::new(20, 0, 80, 2));
    assert_eq!(layout.workspace, Rect::new(20, 2, 80, 27));
    assert_eq!(layout.sidebar_items.len(), 1);
    assert_eq!(layout.sidebar_items[0].rect, Rect::new(0, 0, 20, 2));
    assert!(layout.sidebar_items[0].show_path);
    assert_eq!(
        layout.sidebar_toggle,
        Some(Rect::new(20, 0, 3, 2)),
        "the collapse button sits at the left of the tab bar"
    );
    assert_eq!(layout.tab_items.len(), 1);
    assert_eq!(layout.tab_items[0].rect, Rect::new(23, 0, 13, 2));
    assert_eq!(layout.tab_items[0].close, Rect::new(31, 0, 3, 1));
    // The "+" button follows the tab immediately.
    assert_eq!(layout.add_tab_button, Some(Rect::new(36, 0, 3, 2)));
    assert_eq!(layout.panes.len(), 1);
    assert_eq!(layout.panes[0].outer, Rect::new(20, 2, 80, 27));
    assert_eq!(layout.panes[0].content, Rect::new(21, 3, 78, 25));
    assert!(layout.dividers.is_empty());

    let ws0 = client.view.state.workspaces[0].id;
    let tab0 = client.view.state.workspaces[0].tabs[0].id;
    let pane0 = layout.panes[0].pane;
    assert_eq!(client.view.focused, Some(pane0));
    let screen0 = client.screens.get(&pane0).expect("initial screen");
    assert_eq!((screen0.cols, screen0.rows), (78, 25));
    assert_eq!(screen0.lines.len(), 25);
    assert!(screen0.lines.iter().all(|row| row.len() == 78));

    client.type_text("echo m1_ready\n");
    client.wait_screen_row(pane0, "m1_ready");

    // ---- 2) Horizontal split, focus and divider drag ------------------------------------------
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
    assert_eq!(layout.panes[0].outer, Rect::new(20, 2, 40, 27));
    assert_eq!(layout.panes[0].content, Rect::new(21, 3, 38, 25));
    assert_eq!(layout.panes[1].outer, Rect::new(60, 2, 40, 27));
    assert_eq!(layout.panes[1].content, Rect::new(61, 3, 38, 25));
    assert_eq!(layout.dividers.len(), 1);
    assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
    assert_eq!(layout.dividers[0].axis, Axis::Horizontal);
    assert_eq!(layout.dividers[0].band, Rect::new(59, 2, 2, 27));

    client.wait_screen_geometry(new_pane, 38, 25);
    client.type_text("echo split_ok\n");
    client.wait_screen_row(new_pane, "split_ok");

    // Focus moves to the left pane, then input without an explicit pane follows focus.
    client.command(Command::FocusDir { dir: Dir::Left });
    client.wait_view(FRAME_TIMEOUT, "focus left", |view| {
        view.focused == Some(pane0)
    });
    client.type_text("echo left_ok\n");
    client.wait_screen_row(pane0, "left_ok");
    client.command(Command::FocusDir { dir: Dir::Right });
    client.wait_view(FRAME_TIMEOUT, "focus right", |view| {
        view.focused == Some(new_pane)
    });

    // Drag the divider to 700 per mille: 80 columns -> 56 + 24.
    let divider = client.view.layout.dividers[0].clone();
    let drag_row = divider.band.y + 4;
    // Grab the left cell of the band, one column before the right pane starts.
    let drag_col = 20 + 56 - 1;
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
            && view.focused == Some(pane0)
    });
    let layout = &client.view.layout;
    assert_eq!(layout.panes[0].outer, Rect::new(20, 2, 56, 27));
    assert_eq!(layout.panes[0].content, Rect::new(21, 3, 54, 25));
    assert_eq!(layout.panes[1].outer, Rect::new(76, 2, 24, 27));
    assert_eq!(layout.panes[1].content, Rect::new(77, 3, 22, 25));
    assert_eq!(layout.dividers[0].band, Rect::new(75, 2, 2, 27));
    client.wait_screen_geometry(pane0, 54, 25);
    client.wait_screen_geometry(new_pane, 22, 25);
    // Clicking the divider focused the pane under the pointer (the left pane); focus the
    // right pane again before typing into it.
    client.command(Command::FocusPane {
        pane: Some(new_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus right pane again", |view| {
        view.focused == Some(new_pane)
    });
    client.type_text("stty size\n");
    client.wait_screen_row(new_pane, "25 22");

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
        Rect::new(21, 3, 78, 25)
    );
    client.wait_screen_geometry(tab1_pane, 78, 25);
    client.type_text("echo tab_one_ok\n");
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
            && view.layout.tab_items[1].rect == Rect::new(36, 0, 14, 2)
    });
    assert_eq!(
        client.view.layout.tab_items[1].close,
        Rect::new(45, 0, 3, 1)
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
            && view.layout.tab_items[1].rect == Rect::new(36, 0, 13, 2)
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
    assert_eq!(client.view.layout.panes[0].outer, Rect::new(20, 2, 56, 27));
    assert_eq!(client.view.layout.panes[1].outer, Rect::new(76, 2, 24, 27));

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

    // Closing the last tab is rejected with a localized error toast; state and shell stay live.
    let ws_before = client.view.state.active_workspace().cloned();
    client.command(Command::CloseTab { tab: tab1 });
    let toast = client.wait_toast(FRAME_TIMEOUT, "close last tab rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_tab")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_tab"));
    assert_eq!(client.view.state.active_workspace(), ws_before.as_ref());
    assert_eq!(
        client.view.focused, None,
        "focus was cleared by the tab click"
    );
    let replacement_pane = tab1_pane;
    client.command(Command::FocusPane {
        pane: Some(replacement_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "refocus surviving pane", |view| {
        view.focused == Some(replacement_pane)
    });
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(
        client.view.layout.panes[0].content,
        Rect::new(21, 3, 78, 25)
    );
    client.wait_screen_geometry(replacement_pane, 78, 25);
    client.type_text("echo replacement_ok\n");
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
    assert_eq!(layout.panes[0].outer, Rect::new(20, 2, 80, 13));
    assert_eq!(layout.panes[0].content, Rect::new(21, 3, 78, 11));
    assert_eq!(layout.panes[1].outer, Rect::new(20, 15, 80, 14));
    assert_eq!(layout.panes[1].content, Rect::new(21, 16, 78, 12));
    assert_eq!(layout.dividers.len(), 1);
    assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
    assert_eq!(layout.dividers[0].axis, Axis::Vertical);
    assert_eq!(layout.dividers[0].band, Rect::new(20, 14, 80, 2));
    let top_layout = layout.panes[0].clone();
    let bottom_layout = layout.panes[1].clone();
    client.wait_screen_geometry(second_pane, 78, 12);

    // Clicking the lower pane's title row (covered by the vertical divider band) focuses the
    // lower pane while the divider drag path stays available.
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        top_layout.content.x + 1,
        top_layout.content.y + 1,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        top_layout.content.x + 1,
        top_layout.content.y + 1,
    );
    client.wait_view(FRAME_TIMEOUT, "click focuses upper pane", |view| {
        view.focused == Some(replacement_pane)
    });
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        bottom_layout.outer.x + 4,
        bottom_layout.outer.y,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        bottom_layout.outer.x + 4,
        bottom_layout.outer.y,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "click on lower pane title focuses lower pane",
        |view| view.focused == Some(second_pane),
    );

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

    // Closing the only pane of the last tab is rejected; the shell stays alive.
    client.command(Command::ClosePane {
        pane: replacement_pane,
    });
    let toast = client.wait_toast(FRAME_TIMEOUT, "close last pane rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_pane")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_pane"));
    assert_eq!(client.view.focused, Some(replacement_pane));
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(client.view.layout.panes[0].pane, replacement_pane);
    let live_pane = replacement_pane;
    // The shell was not killed: typing still produces output.
    client.type_text("echo still_alive_ok\n");
    client.wait_screen_row(live_pane, "still_alive_ok");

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
        Rect::new(21, 3, 78, 25)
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
    client.wait_screen_geometry(alpha_pane, 78, 25);
    client.type_text("echo alpha_ok\n");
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
    client.wait_screen_geometry(beta_pane, 78, 25);
    client.type_text("echo beta_ok\n");
    client.wait_screen_row(beta_pane, "beta_ok");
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

    // Sidebar mouse clicks switch workspaces and clear focus (items live inside the border).
    let ws0_item = client
        .view
        .layout
        .sidebar_items
        .iter()
        .find(|item| item.workspace == ws0)
        .expect("ws0 sidebar item")
        .rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        ws0_item.x + 1,
        ws0_item.y,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        ws0_item.x + 1,
        ws0_item.y,
    );
    client.wait_view(FRAME_TIMEOUT, "sidebar click selects ws0", |view| {
        view.state.active_workspace == Some(ws0) && view.focused.is_none()
    });
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(client.view.layout.panes[0].pane, live_pane);

    let alpha_item = client
        .view
        .layout
        .sidebar_items
        .iter()
        .find(|item| item.workspace == alpha_ws)
        .expect("alpha sidebar item")
        .rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        alpha_item.x + 1,
        alpha_item.y,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        alpha_item.x + 1,
        alpha_item.y,
    );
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

/// First rendered title glyph cell on a pane's top border (the label starts two cells after the
/// full signed outer top-left corner).
fn pane_title_cell(view: &SessionView, pane: PaneId) -> (u16, u16) {
    let frame = view
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)
        .map(|layout| layout.signed_outer())
        .unwrap_or_else(|| panic!("pane {pane} missing from layout"));
    (
        u16::try_from(frame.x + 2).expect("title col"),
        u16::try_from(frame.y).expect("title row"),
    )
}

/// Full signed outer frame of a pane in the current layout.
fn pane_frame(view: &SessionView, pane: PaneId) -> SignedRect {
    view.layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)
        .map(|layout| layout.signed_outer())
        .unwrap_or_else(|| panic!("pane {pane} missing from layout"))
}

fn wire_coord(value: i32) -> u16 {
    u16::try_from(value.rem_euclid(1 << 16)).expect("wire coordinate")
}

fn edge_mask(edges: &[Edge]) -> EdgeMask {
    let mut mask = EdgeMask::default();
    for edge in edges {
        mask.insert(*edge);
    }
    mask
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

fn tiled_layouts(view: &SessionView) -> Vec<PaneLayout> {
    view.layout
        .panes
        .iter()
        .filter(|pane| !pane.floating)
        .cloned()
        .collect()
}

fn assert_dock_preview_matches_actual(view: &SessionView, preview: &DockPreview, incoming: PaneId) {
    assert!(
        preview.panes.iter().all(|pane| pane.pane != incoming),
        "preview must not include the incoming pane"
    );
    for expected in &preview.panes {
        let actual = view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == expected.pane && !pane.floating)
            .unwrap_or_else(|| panic!("actual pane {} missing", expected.pane));
        assert_eq!(
            actual, expected,
            "post-dock geometry mismatch for pane {}",
            expected.pane
        );
    }
    let docked = view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == incoming && !pane.floating)
        .expect("docked incoming pane");
    assert_eq!(docked.outer, preview.rect);
    assert_eq!(docked.content, preview.rect.shrink(1));
    assert_eq!(
        tiled_layouts(view).len(),
        preview.panes.len() + 1,
        "post-dock tree has exactly the existing panes plus the incoming one"
    );
}

/// Expected post-dock tiled layout entry for an existing pane in a docking preview.
fn preview_pane(pane: PaneId, outer: Rect) -> PaneLayout {
    PaneLayout {
        pane,
        outer,
        content: outer.shrink(1),
        frame: None,
        floating: false,
        z: 0,
        buttons: None,
    }
}

#[test]
fn m1_tab_and_workspace_reorder_commands_and_mouse_drag() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);

    // ---- Tabs: create three tabs in the initial workspace --------------------------------
    let ws0 = client
        .view
        .state
        .active_workspace()
        .expect("initial workspace")
        .id;
    let tab0 = client.view.state.active_tab().expect("initial tab").id;
    client.command(Command::NewTab {
        workspace: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "second tab", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 2 && ws.active_tab != Some(tab0))
    });
    let tab1 = client.view.state.active_tab().expect("tab1").id;
    client.command(Command::NewTab {
        workspace: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "third tab", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.len() == 3 && ws.active_tab != Some(tab0) && ws.active_tab != Some(tab1)
        })
    });
    let tab2 = client.view.state.active_tab().expect("tab2").id;
    let focused_before = client.view.focused.expect("new tab pane focused");
    assert_eq!(client.view.layout.tab_items.len(), 3);

    // Commands move tabs left/right while keeping the active tab and focus intact.
    client.command(Command::MoveTab {
        tab: tab0,
        dir: Dir::Right,
    });
    client.wait_view(FRAME_TIMEOUT, "move first tab right", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() == vec![tab1, tab0, tab2]
                && ws.active_tab == Some(tab2)
        }) && view.focused == Some(focused_before)
    });
    client.command(Command::MoveTab {
        tab: tab2,
        dir: Dir::Left,
    });
    client.wait_view(FRAME_TIMEOUT, "move last tab left", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() == vec![tab1, tab2, tab0]
                && ws.active_tab == Some(tab2)
        }) && view.focused == Some(focused_before)
    });

    // Boundary and wrong-axis moves are no-ops; the rename is a barrier confirming that the
    // no-op commands were processed with the order, active tab and focus unchanged.
    client.command(Command::MoveTab {
        tab: tab1,
        dir: Dir::Left,
    });
    client.command(Command::MoveTab {
        tab: tab0,
        dir: Dir::Right,
    });
    client.command(Command::MoveTab {
        tab: tab2,
        dir: Dir::Up,
    });
    client.command(Command::RenameTab {
        tab: tab0,
        title: Some("marker".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "tab move no-ops leave order", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() == vec![tab1, tab2, tab0]
                && ws.active_tab == Some(tab2)
                && ws
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab0 && tab.title.as_deref() == Some("marker"))
        }) && view.focused == Some(focused_before)
    });

    // ---- Workspaces: add two more workspaces and reorder them ----------------------------
    let dir_one = server.dir().join("ws-one");
    let dir_two = server.dir().join("ws-two");
    std::fs::create_dir_all(&dir_one).expect("create ws-one dir");
    std::fs::create_dir_all(&dir_two).expect("create ws-two dir");
    client.command(Command::AddWorkspace {
        name: Some("one".to_string()),
        path: dir_one.display().to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "add workspace one", |view| {
        view.state.workspaces.len() == 2
            && view
                .state
                .active_workspace()
                .is_some_and(|ws| ws.name == "one")
    });
    let ws1 = client.view.state.active_workspace().expect("ws1").id;
    client.command(Command::AddWorkspace {
        name: Some("two".to_string()),
        path: dir_two.display().to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "add workspace two", |view| {
        view.state.workspaces.len() == 3
            && view
                .state
                .active_workspace()
                .is_some_and(|ws| ws.name == "two")
    });
    let ws2 = client.view.state.active_workspace().expect("ws2").id;
    client.command(Command::SelectWorkspace { workspace: ws0 });
    client.wait_view(FRAME_TIMEOUT, "select initial workspace", |view| {
        view.state.active_workspace == Some(ws0) && view.focused.is_none()
    });
    assert_eq!(
        client
            .view
            .state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>(),
        vec![ws0, ws1, ws2]
    );
    assert_eq!(client.view.layout.sidebar_items.len(), 3);

    client.command(Command::MoveWorkspace {
        workspace: ws1,
        dir: Dir::Up,
    });
    client.wait_view(FRAME_TIMEOUT, "move workspace one up", |view| {
        view.state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
            == vec![ws1, ws0, ws2]
            && view.state.active_workspace == Some(ws0)
            && view.focused.is_none()
    });
    client.command(Command::MoveWorkspace {
        workspace: ws1,
        dir: Dir::Down,
    });
    client.wait_view(FRAME_TIMEOUT, "move workspace one down", |view| {
        view.state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
            == vec![ws0, ws1, ws2]
            && view.state.active_workspace == Some(ws0)
    });

    // Boundary and wrong-axis moves are no-ops; the rename acts as a processing barrier.
    client.command(Command::MoveWorkspace {
        workspace: ws0,
        dir: Dir::Up,
    });
    client.command(Command::MoveWorkspace {
        workspace: ws2,
        dir: Dir::Down,
    });
    client.command(Command::MoveWorkspace {
        workspace: ws1,
        dir: Dir::Left,
    });
    client.command(Command::RenameWorkspace {
        workspace: ws1,
        name: "uno".to_string(),
    });
    client.wait_view(FRAME_TIMEOUT, "workspace move no-ops leave order", |view| {
        view.state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
            == vec![ws0, ws1, ws2]
            && view
                .state
                .workspaces
                .iter()
                .any(|ws| ws.id == ws1 && ws.name == "uno")
            && view.state.active_workspace == Some(ws0)
    });

    let sidebar_rect = |view: &SessionView, workspace: u64| {
        view.layout
            .sidebar_items
            .iter()
            .find(|item| item.workspace == workspace)
            .expect("sidebar item")
            .rect
    };

    // Dragging an inactive workspace onto the next one reorders it and selects it.
    let ws1_rect = sidebar_rect(&client.view, ws1);
    let ws2_rect = sidebar_rect(&client.view, ws2);
    let sidebar_col = ws1_rect.x + 1;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws1_rect.y,
    );
    client.drain(Duration::from_millis(100));
    assert_eq!(
        client.view.state.active_workspace,
        Some(ws0),
        "sidebar press must not select before release or reorder"
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws2_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "drag workspace down", |view| {
        view.state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
            == vec![ws0, ws2, ws1]
            && view.state.active_workspace == Some(ws1)
            && view.focused.is_none()
    });
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws2_rect.y,
    );

    // Dragging the now active workspace up keeps it active.
    let ws1_rect = sidebar_rect(&client.view, ws1);
    let ws2_rect = sidebar_rect(&client.view, ws2);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws1_rect.y,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws2_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "drag active workspace up", |view| {
        view.state
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>()
            == vec![ws0, ws1, ws2]
            && view.state.active_workspace == Some(ws1)
    });
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        sidebar_col,
        ws2_rect.y,
    );

    // A plain sidebar click selects on release and clears focus.
    let ws0_rect = sidebar_rect(&client.view, ws0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        ws0_rect.x + 1,
        ws0_rect.y,
    );
    client.drain(Duration::from_millis(100));
    assert_eq!(
        client.view.state.active_workspace,
        Some(ws1),
        "sidebar press must not select before release"
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        ws0_rect.x + 1,
        ws0_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "sidebar click selects ws0", |view| {
        view.state.active_workspace == Some(ws0)
            && view.focused.is_none()
            && view.layout.tab_items.len() == 3
    });

    let tab_rect = |view: &SessionView, tab: u64| {
        view.layout
            .tab_items
            .iter()
            .find(|item| item.tab == tab)
            .expect("tab item")
            .rect
    };

    // Dragging an inactive tab right onto its neighbor reorders and activates it.
    let tab1_rect = tab_rect(&client.view, tab1);
    let tab2_rect = tab_rect(&client.view, tab2);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        tab1_rect.x + 1,
        tab1_rect.y,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        tab2_rect.x + 1,
        tab2_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "drag tab right", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() == vec![tab2, tab1, tab0]
                && ws.active_tab == Some(tab1)
        }) && view.focused.is_none()
    });
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        tab2_rect.x + 1,
        tab2_rect.y,
    );

    // Dragging the active tab left onto its neighbor reorders it without changing selection.
    let tab1_rect = tab_rect(&client.view, tab1);
    let tab2_rect = tab_rect(&client.view, tab2);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        tab1_rect.x + 1,
        tab1_rect.y,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        tab2_rect.x + 1,
        tab2_rect.y,
    );
    client.wait_view(FRAME_TIMEOUT, "drag active tab left", |view| {
        view.state.active_workspace().is_some_and(|ws| {
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() == vec![tab1, tab2, tab0]
                && ws.active_tab == Some(tab1)
        }) && view.focused.is_none()
    });
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        tab2_rect.x + 1,
        tab2_rect.y,
    );
    client.drain(Duration::from_millis(100));
    assert_eq!(client.view.state.active_workspace, Some(ws0));
    assert_eq!(client.view.state.active_tab().map(|tab| tab.id), Some(tab1));
    assert!(client.view.focused.is_none());
}

#[test]
fn m3_last_tab_and_last_tiled_pane_guards() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    let tab_id = client.view.state.active_tab().expect("tab").id;
    let pid0 = status_pane(&paths, pane0).pid.expect("pane pid");

    // 1) The last tiled pane cannot be made floating.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    let toast = client.wait_toast(FRAME_TIMEOUT, "make last pane floating rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_pane")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_pane"));
    assert_eq!(client.view.layout.panes.len(), 1);
    assert!(!client.view.layout.panes[0].floating);
    assert_eq!(client.view.layout.panes[0].pane, pane0);
    {
        let tab = client.view.state.active_tab().expect("tab");
        assert_eq!(tab.root, SplitNode::leaf(pane0));
        assert!(tab.floating.is_empty());
    }
    assert_eq!(client.view.focused, Some(pane0));
    assert_eq!(status_pane(&paths, pane0).pid, Some(pid0));

    // 2) Dragging the title of the last tiled pane does not detach it.
    let outer = client.view.layout.panes[0].outer;
    let title_col = outer.x + 5;
    let title_row = outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        title_col + 6,
        title_row + 4,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 6,
        title_row + 4,
    );
    client.drain(Duration::from_millis(100));
    {
        let tab = client.view.state.active_tab().expect("tab");
        assert!(tab.floating.is_empty(), "last tiled pane must not detach");
        assert_eq!(tab.root, SplitNode::leaf(pane0));
    }
    assert!(client.view.layout.panes.iter().all(|pane| !pane.floating));

    // 3) The last tiled pane cannot be closed; the process and state stay intact.
    client.command(Command::ClosePane { pane: pane0 });
    let toast = client.wait_toast(FRAME_TIMEOUT, "close last pane rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_pane")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_pane"));
    assert_eq!(client.view.state.active_tab().expect("tab").id, tab_id);
    let status = status_pane(&paths, pane0);
    assert_eq!(status.pid, Some(pid0));
    assert!(!status.exited);
    client.type_text("echo guard_alive\n");
    client.wait_screen_row(pane0, "guard_alive");

    // 4) The last tab cannot be closed.
    client.command(Command::CloseTab { tab: tab_id });
    let toast = client.wait_toast(FRAME_TIMEOUT, "close last tab rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_tab")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_tab"));
    assert_eq!(
        client.view.state.active_workspace().expect("ws").tabs.len(),
        1
    );
    assert_eq!(client.view.state.active_tab().expect("tab").id, tab_id);

    // 5) With a second tiled pane, closing it works; then floating the first pane leaves the
    //    second as the only tiled pane, which cannot be closed or floated, while the floating
    //    pane can be closed.
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split for guard release", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let second = client.view.focused.expect("second tiled pane");
    client.command(Command::ClosePane { pane: second });
    client.wait_view(FRAME_TIMEOUT, "close non-last pane works", |view| {
        view.layout.panes.len() == 1 && view.layout.panes[0].pane == pane0
    });

    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split again", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let tiled = client.view.focused.expect("remaining tiled pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "float pane0 with second tiled", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(tiled))
    });
    client.command(Command::ClosePane { pane: tiled });
    let toast = client.wait_toast(
        FRAME_TIMEOUT,
        "last tiled with floating rejected",
        |toast| {
            toast.level == ToastLevel::Error
                && toast.message == i18n::t(Lang::En, "error.last_pane")
        },
    );
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_pane"));
    assert_eq!(
        client.view.state.active_tab().expect("tab").root,
        SplitNode::leaf(tiled)
    );
    client.command(Command::ClosePane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "close floating pane allowed", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.is_empty() && tab.root == SplitNode::leaf(tiled))
            && view.layout.panes.len() == 1
            && !view.layout.panes[0].floating
    });

    // Closing a non-last tab works.
    client.command(Command::NewTab {
        workspace: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "second tab for close", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 2)
    });
    let open_tab = client.view.state.active_tab().expect("new tab").id;
    client.command(Command::CloseTab { tab: open_tab });
    client.wait_view(FRAME_TIMEOUT, "close non-last tab works", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 1)
    });
}

#[test]
fn m3_floating_creation_make_tile_back_and_new_floating() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let alt_dir = server.dir().join("alt");
    std::fs::create_dir_all(&alt_dir).expect("create alt dir");

    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.wait_screen_geometry(pane0, 78, 25);
    client.type_text("echo before_float\n");
    client.wait_screen_row(pane0, "before_float");
    let pid_before = status_pane(&paths, pane0).pid.expect("initial pane pid");

    // A second tiled pane is required before pane0 can be floated.
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before floating", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("second tiled pane");

    // ---- MakeFloating: removes from the tree, keeps pane id, process and content ----------
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0)
            && view.layout.panes.len() == 2
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
    });
    let floating_layout = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane0 && pane.floating)
        .expect("floating layout")
        .clone();
    assert_eq!(floating_layout.pane, pane0);
    // Workspace is (20,2,80,27); default floating size is 70% -> 56x18.
    assert_eq!(floating_layout.outer, Rect::new(20, 2, 56, 18));
    assert_eq!(floating_layout.content, Rect::new(21, 3, 54, 16));
    assert_eq!(floating_layout.z, 1);
    assert!(floating_layout.buttons.is_none());
    let entry = floating_entry(&client.view, pane0).expect("floating entry");
    assert_eq!(
        (entry.x, entry.y, entry.w, entry.h, entry.z),
        (0, 0, 56, 18, 1)
    );
    let tab = client.view.state.active_tab().expect("tab");
    assert_eq!(tab.active_pane, Some(pane0));
    assert!(tab.panes.contains_key(&pane0));
    // Same shell process keeps running and its screen content is preserved.
    let status = status_pane(&paths, pane0);
    assert!(status.floating);
    assert_eq!(status.pid, Some(pid_before));
    client.wait_screen_geometry(pane0, 54, 16);
    client.wait_screen_text(pane0, "before_float");

    // ---- TileBack beside the remaining tiled pane splits the tree again -------------------
    client.command(Command::TileBack {
        pane: pane0,
        zone: None,
    });
    client.wait_view(FRAME_TIMEOUT, "tile pane0 back", |view| {
        view.focused == Some(pane0)
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.is_empty()
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Horizontal,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(anchor)),
                            second: Box::new(SplitNode::leaf(pane0)),
                        }
            })
    });
    let right = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane0)
        .expect("tiled pane0")
        .clone();
    assert_eq!(right.outer, Rect::new(60, 2, 40, 27));
    assert_eq!(right.content, Rect::new(61, 3, 38, 25));
    assert_eq!(status_pane(&paths, pane0).pid, Some(pid_before));
    assert!(!status_pane(&paths, pane0).floating);
    client.wait_screen_geometry(pane0, 38, 25);
    client.wait_screen_text(pane0, "before_float");

    // ---- NewFloating at a click position (workspace-relative (14,4)), with an explicit cwd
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
    assert_eq!(layout2.outer, Rect::new(34, 6, 56, 18));
    assert_eq!(layout2.content, Rect::new(35, 7, 54, 16));
    let entry2 = floating_entry(&client.view, pane2).expect("floating entry");
    assert_eq!(
        (entry2.x, entry2.y, entry2.w, entry2.h, entry2.z),
        (14, 4, 56, 18, 1)
    );
    let tab = client.view.state.active_tab().expect("tab");
    assert_eq!(tab.active_pane, Some(pane2));
    assert_eq!(tab.panes.get(&pane2).expect("pane meta").cwd, alt_dir);
    let status2 = status_pane(&paths, pane2);
    assert!(status2.floating);
    assert!(status2.pid.is_some(), "new floating pane spawned a shell");
    assert_eq!(Path::new(&status2.cwd), alt_dir.as_path());
    client.wait_screen_geometry(pane2, 54, 16);
    client.type_text("echo floating_shell_ok\n");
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
        (2, 2, 56, 18, 2)
    );
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane2, Rect::new(34, 6, 56, 18), 1),
            (pane3, Rect::new(22, 4, 56, 18), 2),
        ],
        "floating panes come after tiled panes in ascending z order"
    );
    assert_eq!(client.view.layout.panes.len(), 4);
    client.wait_screen_geometry(pane3, 54, 16);

    // ---- MakeFloating a tiled pane next to existing floating panes goes on top -----------
    // Two tiled panes remain (anchor and pane0) before floating one, so pane0 can be floated.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating again", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 3 && tab.root == SplitNode::leaf(anchor))
    });
    let entry0 = floating_entry(&client.view, pane0).expect("pane0 floating entry");
    assert_eq!(
        (entry0.x, entry0.y, entry0.w, entry0.h, entry0.z),
        (4, 4, 56, 18, 3)
    );
    assert_eq!(
        floating_layouts(&client.view),
        vec![
            (pane2, Rect::new(34, 6, 56, 18), 1),
            (pane3, Rect::new(22, 4, 56, 18), 2),
            (pane0, Rect::new(24, 6, 56, 18), 3),
        ]
    );
    // Only the anchor remains tiled; it fills the whole workspace.
    let tiled: Vec<&fram::layout::PaneLayout> = client
        .view
        .layout
        .panes
        .iter()
        .filter(|pane| !pane.floating)
        .collect();
    assert_eq!(tiled.len(), 1);
    assert_eq!(tiled[0].pane, anchor);
    assert_eq!(tiled[0].outer, Rect::new(20, 2, 80, 27));

    // The last tiled pane cannot be floated.
    client.command(Command::MakeFloating {
        pane: anchor,
        at: None,
    });
    let toast = client.wait_toast(FRAME_TIMEOUT, "last tiled pane float rejected", |toast| {
        toast.level == ToastLevel::Error && toast.message == i18n::t(Lang::En, "error.last_pane")
    });
    assert_eq!(toast.message, i18n::t(Lang::En, "error.last_pane"));
    assert_eq!(
        client.view.state.active_tab().expect("tab").root,
        SplitNode::leaf(anchor)
    );
}

#[test]
fn m3_floating_mouse_drag_resize_raise_and_close_command() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");

    // Keep a tiled anchor pane so pane0 can be floated.
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before floating", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");

    // pane0 becomes floating at (0,0,56,18) -> outer (20,2,56,18), z=1.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });
    // pane1 is created floating at cascade index 1 -> (2,2,56,18) -> outer (22,4,56,18), z=2.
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
            (pane0, Rect::new(20, 2, 56, 18), 1),
            (pane1, Rect::new(22, 4, 56, 18), 2),
        ]
    );

    // ---- Clicking the lower-z pane's title raises it above the other one --------------------
    let (pane0_title_col, pane0_title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        pane0_title_col,
        pane0_title_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        pane0_title_col,
        pane0_title_row,
    );
    client.wait_view(FRAME_TIMEOUT, "title click raises pane0", |view| {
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
            (pane1, Rect::new(22, 4, 56, 18), 1),
            (pane0, Rect::new(20, 2, 56, 18), 2),
        ]
    );
    // Geometry did not change from the click without movement.
    let entry0 = floating_entry(&client.view, pane0).expect("pane0 entry");
    assert_eq!((entry0.x, entry0.y, entry0.w, entry0.h), (0, 0, 56, 18));

    // Clicking content that is only covered by the now-lower pane1 raises pane1 again.
    // pane1 outer (22,4,56,18) is visible past pane0's right edge (x >= 76) at (76, 19).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 76, 19);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 76, 19);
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

    // ---- Drag the pane's title glyphs to move: (30,4) -> (30,9) -> (34,9) shifts pane1 -----
    // A plain title drag without Ctrl never previews docking, so the release keeps the pane
    // floating at its new position.
    let (pane1_title_col, pane1_title_row) = pane_title_cell(&client.view, pane1);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        pane1_title_col,
        pane1_title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        pane1_title_col,
        pane1_title_row + 5,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        pane1_title_col + 4,
        pane1_title_row + 5,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        pane1_title_col + 4,
        pane1_title_row + 5,
    );
    client.wait_view(FRAME_TIMEOUT, "drag title moves pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (6, 7, 56, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(26, 9, 56, 18), 2))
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
                .is_some_and(|rect| rect == (6, 7, 56, 18))
        },
        "state.json records the moved floating pane",
    );

    // ---- Resize the right edge: outer (26,9,56,18), right border col 81 -> drag +5 ------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 81, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 86, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 86, 13);
    client.wait_view(FRAME_TIMEOUT, "resize right edge grows width", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (6, 7, 61, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(26, 9, 61, 18), 2))
    });
    let resized = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane1 && pane.floating)
        .expect("pane1 layout")
        .clone();
    assert_eq!(resized.content, Rect::new(27, 10, 59, 16));

    // ---- Resize the left edge: outer (26,9,61,18), left border col 26 -> drag -4 ---------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 26, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 22, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 22, 13);
    client.wait_view(
        FRAME_TIMEOUT,
        "resize left edge grows width leftwards",
        |view| {
            floating_entry(view, pane1)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (2, 7, 65, 18))
                && floating_layouts(view).contains(&(pane1, Rect::new(22, 9, 65, 18), 2))
        },
    );

    // ---- Resize the bottom edge: outer (22,9,65,18), bottom row 26 -> drag -2 ------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 50, 26);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 24);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 50, 24);
    client.wait_view(FRAME_TIMEOUT, "resize bottom edge shrinks height", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (2, 7, 65, 16))
            && floating_layouts(view).contains(&(pane1, Rect::new(22, 9, 65, 16), 2))
    });

    // ---- Resize via the top-left corner: outer (22,9,65,16), TOP|LEFT handles at (22,9) -
    // Dragging to (24,7) moves the left edge +2 and the top edge -2, growing height by 2.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 22, 9);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 24, 7);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 24, 7);
    client.wait_view(FRAME_TIMEOUT, "resize top-left corner", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (4, 5, 63, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(24, 7, 63, 18), 2))
    });
    // The resized pane's PTY followed the new content size (63-2 x 18-2).
    client.wait_screen_geometry(pane1, 61, 16);

    // ---- Tile back: outer (24,7,63,18), then release the remaining floating pane ----------
    let pane1_layout = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == pane1 && pane.floating)
        .expect("pane1 layout")
        .clone();
    assert!(pane1_layout.buttons.is_none());
    // Floating pane chrome has no tile-back button; tiling back happens through the menu/prefix.
    client.command(Command::TileBack {
        pane: pane1,
        zone: None,
    });
    client.wait_view(FRAME_TIMEOUT, "tile back command", |view| {
        view.focused == Some(pane1)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.floating[0].pane == pane0
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Horizontal,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(anchor)),
                            second: Box::new(SplitNode::leaf(pane1)),
                        }
            })
            && view.layout.panes.len() == 3
            && view.layout.panes.iter().any(|pane| {
                pane.pane == pane1 && !pane.floating && pane.outer == Rect::new(60, 2, 40, 27)
            })
    });
    // pane0 keeps its persisted geometry (0,0,56,18) -> outer (20,2,56,18) and is now z=1.
    assert_eq!(
        floating_layouts(&client.view),
        vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    );
    client.wait_screen_geometry(pane1, 38, 25);

    // ---- Close the remaining floating pane0 with the context-menu ClosePane command ------
    client.command(Command::ClosePane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "ClosePane removes pane0", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.is_empty() && !tab.panes.contains_key(&pane0))
            && view.focused == Some(pane1)
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.layout.panes.iter().any(|pane| pane.pane == pane1)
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
fn m3_drag_floating_title_to_edge_tiles_at_that_edge() {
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
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    // Grab the title glyphs. A plain drag into the workspace interior shows no preview, then
    // holding Ctrl and moving the pointer into the left band previews Left.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col + 5,
        grab_row + 8,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "plain interior drag has no preview",
        |view| {
            view.layout.dock_preview.is_none()
                && floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (5, 8))
        },
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 5, 10);
    client.wait_view(FRAME_TIMEOUT, "left edge docking preview", |view| {
        floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (-17, 8))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Left,
                    rect: Rect::new(20, 2, 40, 27),
                    panes: vec![preview_pane(pane1, Rect::new(60, 2, 40, 27))],
                })
    });
    // Releasing with Ctrl held far from the left edge still tiles at the stored preview target
    // (WYSIWYG).
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 60, 20);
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
                && view.layout.dock_preview.is_none()
                && view.layout.panes.len() == 2
                && view.layout.panes.iter().all(|pane| !pane.floating)
                && view.layout.panes[0].pane == pane0
                && view.layout.panes[0].outer == Rect::new(20, 2, 40, 27)
                && view.layout.panes[1].outer == Rect::new(60, 2, 40, 27)
        },
    );
    client.wait_screen_geometry(pane0, 38, 25);

    // Now float pane1 and drop it at the bottom workspace edge with the pointer in the bottom
    // band; the signed frame position follows the pointer without clamping.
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
            && floating_layouts(view) == vec![(pane1, Rect::new(20, 2, 56, 18), 1)]
    });
    // With Ctrl held and the pointer in the hint bar below the workspace, the bottom band
    // selects Bottom and previews its post-dock rect. The frame follows the pointer below the
    // workspace; the Ctrl-held release docks instead of auto-minimizing.
    let bottom_preview = Rect::new(20, 15, 80, 14);
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane1);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), grab_col, 29);
    client.wait_view(FRAME_TIMEOUT, "bottom edge docking preview", |view| {
        floating_entry(view, pane1).is_some_and(|entry| (entry.x, entry.y) == (0, 27))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Bottom,
                    rect: bottom_preview,
                    panes: vec![preview_pane(pane0, Rect::new(20, 2, 80, 13))],
                })
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), grab_col, 29);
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
            && view.layout.dock_preview.is_none()
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.layout.panes[0].pane == pane0
            && view.layout.panes[1].pane == pane1
            && view.layout.panes[0].outer == Rect::new(20, 2, 80, 13)
            && view.layout.panes[1].outer == Rect::new(20, 15, 80, 14)
    });
    assert_eq!(
        client
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == pane1)
            .map(|pane| pane.outer),
        Some(bottom_preview),
        "docked pane matches the preview rect"
    );
    client.wait_screen_geometry(pane1, 78, 12);
}

#[test]
fn m3_smart_docking_bug_scenario_and_docking_preview() {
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
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating at top", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    // 1) Free floating over the tiled pane: a plain title drag without Ctrl shows no preview
    // even over the tiled pane, and the release leaves the pane floating in place.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col + 15,
        grab_row + 7,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "free floating over pane previews nothing",
        |view| {
            view.layout.dock_preview.is_none()
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (15, 7, 56, 18))
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col + 15,
        grab_row + 7,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "free floating release stays floating",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(35, 9, 56, 18), 1)]
        },
    );

    // 2) Holding Ctrl and moving the pointer into the right workspace band moves the frame
    // past the boundary without clamping and previews Right live, then tiles there on release.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 99, 10);
    let right_preview = Rect::new(60, 2, 40, 27);
    client.wait_view(FRAME_TIMEOUT, "right edge docking preview", |view| {
        floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (77, 8))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Right,
                    rect: right_preview,
                    panes: vec![preview_pane(anchor, Rect::new(20, 2, 40, 27))],
                })
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 99, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "release at right boundary tiles pane0 right",
        |view| {
            view.focused == Some(pane0)
                && view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Horizontal,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(anchor)),
                                second: Box::new(SplitNode::leaf(pane0)),
                            }
                })
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && !pane.floating && pane.outer == right_preview)
        },
    );

    // 3) Float pane0 off-edge again and verify the Left preview appears when Ctrl is held with
    // the pointer over the tiled pane, clears live when Ctrl is released, and restores on Ctrl.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 40, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating off-edge", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(40, 10, 56, 18), 1)]
    });
    let left_preview = Rect::new(20, 2, 40, 27);
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col - 20,
        grab_row,
    );
    client.wait_view(FRAME_TIMEOUT, "left edge docking preview", |view| {
        floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (0, 8))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Left,
                    rect: left_preview,
                    panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
                })
    });
    // Releasing Ctrl clears the preview live while the drag continues, and the frame still
    // follows the pointer.
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col - 10,
        grab_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "releasing Ctrl clears the preview live",
        |view| {
            floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (10, 8))
                && view.layout.dock_preview.is_none()
                && view
                    .state
                    .active_tab()
                    .is_some_and(|tab| tab.is_floating(pane0))
        },
    );
    // Holding Ctrl again restores the preview; releasing with Ctrl still held docks Left even at
    // different release coordinates (stored preview, WYSIWYG).
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col - 20,
        grab_row,
    );
    client.wait_view(FRAME_TIMEOUT, "left preview reappears", |view| {
        floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (0, 8))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Left,
                    rect: left_preview,
                    panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
                })
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 90, 25);
    client.wait_view(
        FRAME_TIMEOUT,
        "release docks pane0 left at preview rect",
        |view| {
            view.focused == Some(pane0)
                && view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Horizontal,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(pane0)),
                                second: Box::new(SplitNode::leaf(anchor)),
                            }
                })
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && !pane.floating && pane.outer == left_preview)
        },
    );

    // 4) Ctrl held and cursor over the tiled pane in the top band, frame clamped to the top,
    // docks Top.
    client.command(Command::MakeFloating {
        pane: anchor,
        at: Some(Pos { x: 40, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "anchor floating off-edge", |view| {
        view.focused == Some(anchor)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(pane0))
            && floating_layouts(view) == vec![(anchor, Rect::new(40, 10, 56, 18), 1)]
    });
    let (grab_col, grab_row) = pane_title_cell(&client.view, anchor);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row - 8,
    );
    let top_preview = Rect::new(20, 2, 80, 13);
    client.wait_view(FRAME_TIMEOUT, "top edge docking preview", |view| {
        floating_entry(view, anchor).is_some_and(|entry| (entry.x, entry.y) == (20, 0))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Top,
                    rect: top_preview,
                    panes: vec![preview_pane(pane0, Rect::new(20, 15, 80, 14))],
                })
    });
    client.mouse_ctrl(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row - 8,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "release docks anchor top at preview rect",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Vertical,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(anchor)),
                                second: Box::new(SplitNode::leaf(pane0)),
                            }
                })
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == anchor && !pane.floating && pane.outer == top_preview)
        },
    );

    // 5) Ctrl held and cursor over the tiled pane in the bottom band; the signed frame follows
    // the pointer below the workspace and docks Bottom.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 40, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating off-edge again", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(40, 10, 56, 18), 1)]
    });
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row + 18,
    );
    let bottom_preview = Rect::new(20, 15, 80, 14);
    client.wait_view(FRAME_TIMEOUT, "bottom edge docking preview", |view| {
        floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (20, 26))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Bottom,
                    rect: bottom_preview,
                    panes: vec![preview_pane(anchor, Rect::new(20, 2, 80, 13))],
                })
    });
    client.mouse_ctrl(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row + 18,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "release docks pane0 bottom at preview rect",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Vertical,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(anchor)),
                                second: Box::new(SplitNode::leaf(pane0)),
                            }
                })
                && view.layout.panes.iter().any(|pane| {
                    pane.pane == pane0 && !pane.floating && pane.outer == bottom_preview
                })
        },
    );

    // 6) Resize drags never preview docking and never dock, even with Ctrl held and the resized
    // edge reaching the workspace boundary.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 20, y: 2 }),
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for resize", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });
    client.mouse_ctrl(MouseKindDto::Down, Some(MouseButtonDto::Left), 75, 10);
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 99, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "resize to right boundary has no preview",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1
                        && tab.is_floating(pane0)
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 80, 18))
        },
    );
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 99, 10);
    client.wait_view(FRAME_TIMEOUT, "resize release stays floating", |view| {
        view.layout.dock_preview.is_none()
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.is_floating(pane0)
                    && tab.root == SplitNode::leaf(anchor)
            })
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 80, 18))
    });

    // 7) Leaving the drag via a command clears the live Ctrl preview and keeps the pane floating.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row + 26,
    );
    client.wait_view(FRAME_TIMEOUT, "bottom preview before cancel", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 26, 80, 18))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Bottom,
                    rect: bottom_preview,
                    panes: vec![preview_pane(anchor, Rect::new(20, 2, 80, 13))],
                })
    });
    let workspace_id = client
        .view
        .state
        .active_workspace
        .expect("active workspace");
    client.command(Command::SelectWorkspace {
        workspace: workspace_id,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "cancel clears preview and leaves pane floating",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1
                        && tab.is_floating(pane0)
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 26, 80, 18))
        },
    );
}

#[test]
fn m3_dock_requires_ctrl_and_pane_target_ignores_frame_proximity() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before docking", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating over anchor", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    // A plain title drag over the tiled pane moves the frame but never previews or docks.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col + 1,
        grab_row + 8,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "plain drag over pane has no preview",
        |view| {
            view.layout.dock_preview.is_none()
                && view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: pane0 })
                && floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (1, 8))
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col + 1,
        grab_row + 8,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "plain release over pane keeps floating",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(21, 10, 56, 18), 1)]
        },
    );

    // Holding Ctrl while dragging over the tiled pane far from every pane border previews the
    // pane split selected by the pointer (workspace-relative (10,4) -> outer (30,6,56,18)).
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 32, 6);
    client.wait_view(FRAME_TIMEOUT, "ctrl drag over pane previews left", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (10, 4, 56, 18))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Left,
                    rect: Rect::new(20, 2, 40, 27),
                    panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
                })
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 32, 6);
    client.wait_view(FRAME_TIMEOUT, "ctrl release docks pane split", |view| {
        view.focused == Some(pane0)
            && view.layout.active_drag.is_none()
            && view.layout.dock_preview.is_none()
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.is_empty()
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Horizontal,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(pane0)),
                            second: Box::new(SplitNode::leaf(anchor)),
                        }
            })
            && floating_layouts(view).is_empty()
            && view.layout.panes.len() == 2
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == pane0 && pane.outer == Rect::new(20, 2, 40, 27))
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == anchor && pane.outer == Rect::new(60, 2, 40, 27))
    });
}

#[test]
fn m3_dock_cursor_restores_two_by_two_pane_and_matches_preview() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let p0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(p0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "first split", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != p0)
    });
    let p1 = client.view.focused.expect("right pane");
    client.command(Command::SplitPane {
        pane: Some(p1),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "second split", |view| {
        view.layout.panes.len() == 3 && view.focused.is_some_and(|pane| pane != p0 && pane != p1)
    });
    let p2 = client.view.focused.expect("bottom-right pane");
    client.command(Command::SplitPane {
        pane: Some(p0),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "third split builds 2x2", |view| {
        view.layout.panes.len() == 4
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view
                .focused
                .is_some_and(|pane| pane != p0 && pane != p1 && pane != p2)
    });
    let p3 = client.view.focused.expect("bottom-left pane");
    let outer_of = |client: &TestClient, pane: PaneId| {
        client
            .view
            .layout
            .panes
            .iter()
            .find(|layout| layout.pane == pane)
            .map(|layout| layout.outer)
    };
    assert_eq!(outer_of(&client, p0), Some(Rect::new(20, 2, 40, 13)));
    assert_eq!(outer_of(&client, p3), Some(Rect::new(20, 15, 40, 14)));
    assert_eq!(outer_of(&client, p1), Some(Rect::new(60, 2, 40, 13)));
    assert_eq!(outer_of(&client, p2), Some(Rect::new(60, 15, 40, 14)));

    client.command(Command::MakeFloating { pane: p0, at: None });
    client.wait_view(FRAME_TIMEOUT, "extract top-left pane", |view| {
        view.focused == Some(p0)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.floating[0].pane == p0
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Horizontal,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(p3)),
                            second: Box::new(SplitNode::Split {
                                axis: Axis::Vertical,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(p1)),
                                second: Box::new(SplitNode::leaf(p2)),
                            }),
                        }
            })
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == p3 && pane.outer == Rect::new(20, 2, 40, 27))
    });

    // Keep Ctrl held and move the cursor into the upper interior of the remaining full-height
    // column: the live preview splits only p3 and restores the missing 2x2 slot.
    let (grab_col, grab_row) = pane_title_cell(&client.view, p0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 40, 4);
    let expected_preview = DockPreview {
        edge: Edge::Top,
        rect: Rect::new(20, 2, 40, 13),
        panes: vec![
            preview_pane(p3, Rect::new(20, 15, 40, 14)),
            preview_pane(p1, Rect::new(60, 2, 40, 13)),
            preview_pane(p2, Rect::new(60, 15, 40, 14)),
        ],
    };
    client.wait_view(FRAME_TIMEOUT, "pane-relative top preview", |view| {
        floating_entry(view, p0).is_some_and(|entry| (entry.x, entry.y) == (18, 2))
            && view.layout.dock_preview.as_ref() == Some(&expected_preview)
    });
    let preview = client
        .view
        .layout
        .dock_preview
        .clone()
        .expect("pane-relative preview");
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 40, 4);
    let expected_root = SplitNode::Split {
        axis: Axis::Horizontal,
        ratio: 500,
        first: Box::new(SplitNode::Split {
            axis: Axis::Vertical,
            ratio: 500,
            first: Box::new(SplitNode::leaf(p0)),
            second: Box::new(SplitNode::leaf(p3)),
        }),
        second: Box::new(SplitNode::Split {
            axis: Axis::Vertical,
            ratio: 500,
            first: Box::new(SplitNode::leaf(p1)),
            second: Box::new(SplitNode::leaf(p2)),
        }),
    };
    client.wait_view(FRAME_TIMEOUT, "release restores 2x2", |view| {
        view.focused == Some(p0)
            && view.layout.dock_preview.is_none()
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty() && tab.root == expected_root)
            && view.layout.panes.len() == 4
            && view.layout.panes.iter().all(|pane| !pane.floating)
    });
    assert_dock_preview_matches_actual(&client.view, &preview, p0);
    assert_eq!(outer_of(&client, p0), Some(Rect::new(20, 2, 40, 13)));
    assert_eq!(outer_of(&client, p3), Some(Rect::new(20, 15, 40, 14)));
    assert_eq!(outer_of(&client, p1), Some(Rect::new(60, 2, 40, 13)));
    assert_eq!(outer_of(&client, p2), Some(Rect::new(60, 15, 40, 14)));
}

#[test]
fn m3_dock_drag_pointer_updates_preview_and_clears_live() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before clamped drag", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for clamped drag", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    // With Ctrl held, the signed frame follows the pointer outside the workspace while the
    // pointer position picks workspace edges or pane targets live.
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 90, 25);
    client.wait_view(FRAME_TIMEOUT, "offscreen frame right preview", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (68, 23, 56, 18))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Right,
                    rect: Rect::new(60, 2, 40, 27),
                    panes: vec![preview_pane(anchor, Rect::new(20, 2, 40, 27))],
                })
    });
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 25);
    client.wait_view(FRAME_TIMEOUT, "offscreen frame bottom preview", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (28, 23, 56, 18))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Bottom,
                    rect: Rect::new(20, 15, 80, 14),
                    panes: vec![preview_pane(anchor, Rect::new(20, 2, 80, 13))],
                })
    });
    // An interior pointer while Ctrl is held now previews the tiled pane's left split.
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 12);
    client.wait_view(FRAME_TIMEOUT, "interior ctrl previews pane left", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (28, 10, 56, 18))
            && view.layout.dock_preview
                == Some(DockPreview {
                    edge: Edge::Left,
                    rect: Rect::new(20, 2, 40, 27),
                    panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
                })
    });
    // Releasing Ctrl clears the preview live while the frame follows the pointer.
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 12);
    client.wait_view(FRAME_TIMEOUT, "releasing Ctrl clears the preview", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (28, 10, 56, 18))
            && view.layout.dock_preview.is_none()
    });
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 50, 12);
    client.wait_view(
        FRAME_TIMEOUT,
        "partial offscreen release without preview stays floating",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.root == SplitNode::leaf(anchor)
                })
                && pane_frame(view, pane0) == SignedRect::new(48, 12, 56, 18)
                && floating_layouts(view) == vec![(pane0, Rect::new(48, 12, 52, 17), 1)]
        },
    );
}

#[test]
fn m3_zoomed_floating_drag_suppresses_preview_and_preserves_geometry() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before zoom drag", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating before zoom", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });
    client.command(Command::ZoomPane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "floating pane zoomed", |view| {
        view.layout.zoomed_pane == Some(pane0)
            && view.focused == Some(pane0)
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == pane0
            && view.layout.panes[0].floating
            && view.layout.panes[0].outer == view.layout.workspace
    });

    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 99, 28);
    // Rename as a processing barrier to confirm the Ctrl drag produced no preview or geometry
    // move.
    let tab = client.view.state.active_tab().expect("active tab").id;
    client.command(Command::RenameTab {
        tab,
        title: Some("zoom barrier".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "zoomed drag leaves no preview", |view| {
        view.state.active_tab().and_then(|tab| tab.title.as_deref()) == Some("zoom barrier")
            && view.layout.dock_preview.is_none()
            && view.layout.zoomed_pane == Some(pane0)
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18))
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 99, 28);
    client.wait_view(FRAME_TIMEOUT, "zoomed release clears drag", |view| {
        view.layout.active_drag.is_none()
            && view.layout.dock_preview.is_none()
            && view.layout.zoomed_pane == Some(pane0)
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18))
    });
    client.command(Command::ZoomPane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "unzoom keeps pane floating", |view| {
        view.layout.zoomed_pane.is_none()
            && view.layout.dock_preview.is_none()
            && view.state.active_tab().is_some_and(|tab| {
                tab.is_floating(pane0)
                    && tab.floating.len() == 1
                    && tab.root == SplitNode::leaf(anchor)
            })
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });
}

#[test]
fn m3_dock_plain_title_drag_keeps_partial_floating_and_auto_minimizes_outside() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before plain drag", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for plain drag", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    // Plain title drag without Ctrl never previews docking. Moving into the left band leaves
    // the signed frame partially outside the workspace.
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 20, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "plain left band drag has no preview",
        |view| {
            view.layout.dock_preview.is_none()
                && view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: pane0 })
                && floating_entry(view, pane0).is_some_and(|entry| (entry.x, entry.y) == (-2, 8))
                && pane_frame(view, pane0) == SignedRect::new(18, 10, 56, 18)
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 10, 54, 18), 1)]
        },
    );
    // Releasing while the frame still intersects the workspace keeps the pane floating.
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 20, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "partial offscreen release stays floating",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_entry(view, pane0).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h, entry.minimized) == (-2, 8, 56, 18, false)
                })
                && pane_frame(view, pane0) == SignedRect::new(18, 10, 56, 18)
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 10, 54, 18), 1)]
        },
    );

    // The visible title glyph at the left edge of the partially offscreen frame starts a move.
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    assert_eq!((grab_col, grab_row), (20, 10));
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    // Dragging to the hint bar below the workspace leaves the frame with zero intersection.
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 50, 29);
    client.wait_view(
        FRAME_TIMEOUT,
        "plain drag outside workspace has no preview",
        |view| {
            view.layout.dock_preview.is_none()
                && view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: pane0 })
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (28, 27, 56, 18))
                && pane_frame(view, pane0) == SignedRect::new(48, 29, 56, 18)
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && pane.outer.is_empty())
        },
    );
    // Releasing fully outside without Ctrl auto-minimizes the pane and preserves its geometry.
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 50, 29);
    client.wait_view(
        FRAME_TIMEOUT,
        "plain offscreen release auto-minimizes",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(anchor)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.floating[0].minimized
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_entry(view, pane0).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h, entry.minimized) == (28, 27, 56, 18, true)
                })
                && floating_layouts(view).is_empty()
                && view
                    .layout
                    .minimized_panes
                    .iter()
                    .any(|item| item.pane == pane0)
                && view.layout.panes.iter().all(|pane| pane.pane != pane0)
        },
    );
}

#[test]
fn m3_dock_release_requires_ctrl_held() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before ctrl release", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for ctrl release", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    // Ctrl drag over the tiled pane creates a live pane-split preview.
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 32, 6);
    client.wait_view(
        FRAME_TIMEOUT,
        "ctrl drag previews before plain release",
        |view| {
            floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (10, 4, 56, 18))
                && view.layout.dock_preview
                    == Some(DockPreview {
                        edge: Edge::Left,
                        rect: Rect::new(20, 2, 40, 27),
                        panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
                    })
        },
    );
    // Releasing the button without Ctrl must not dock even though a candidate is stored.
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 32, 6);
    client.wait_view(
        FRAME_TIMEOUT,
        "plain release clears preview and keeps floating",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.len() == 1
                        && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(30, 6, 56, 18), 1)]
        },
    );
}

#[test]
fn m3_dock_preview_reflows_multipane_tree_and_matches_post_dock_layout() {
    // Even after reflow, three columns of 26 content cells plus borders cannot fit in 80.
    let server = TestServer::start_with_config("sidebar_width = 20\nmin_pane_width = 26\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "first split for reflow", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let right = client.view.focused.expect("right pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "second split for reflow", |view| {
        view.layout.panes.len() == 3 && view.layout.panes.iter().all(|pane| !pane.floating)
    });
    let floated = client.view.focused.expect("third tiled pane");
    assert_ne!(floated, pane0);

    // Float one tiled pane, leaving a multi-pane tiled tree behind.
    client.command(Command::MakeFloating {
        pane: floated,
        at: Some(Pos { x: 30, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "float third pane", |view| {
        view.focused == Some(floated)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 1
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| !pane.floating)
                .count()
                == 2
    });
    let before_tiled = tiled_layouts(&client.view);
    assert_eq!(before_tiled.len(), 2);
    let (grab_col, grab_row) = pane_title_cell(&client.view, floated);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    // Primary Right cannot fit, so the secondary Top splits only the right pane.
    let right_preview = DockPreview {
        edge: Edge::Top,
        rect: Rect::new(60, 2, 40, 13),
        panes: vec![
            preview_pane(pane0, Rect::new(20, 2, 40, 27)),
            preview_pane(right, Rect::new(60, 15, 40, 14)),
        ],
    };
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 93, grab_row);
    client.wait_view(FRAME_TIMEOUT, "right-pane top preview reflow", |view| {
        view.layout.dock_preview.is_some()
    });
    assert_eq!(
        client.view.layout.dock_preview.as_ref(),
        Some(&right_preview)
    );
    // The server's own layout keeps the pre-dock tiled geometry while previewing.
    assert_eq!(tiled_layouts(&client.view), before_tiled);
    assert!(
        right_preview.panes.iter().any(|preview_pane| {
            before_tiled.iter().any(|actual| {
                actual.pane == preview_pane.pane
                    && (actual.outer != preview_pane.outer
                        || actual.content != preview_pane.content)
            })
        }),
        "preview panes must reflect the post-dock reflow"
    );
    let expected_right_root = SplitNode::Split {
        axis: Axis::Horizontal,
        ratio: 500,
        first: Box::new(SplitNode::leaf(pane0)),
        second: Box::new(SplitNode::Split {
            axis: Axis::Vertical,
            ratio: 500,
            first: Box::new(SplitNode::leaf(floated)),
            second: Box::new(SplitNode::leaf(right)),
        }),
    };
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 93, grab_row);
    client.wait_view(FRAME_TIMEOUT, "right-pane split dock applied", |view| {
        view.layout.dock_preview.is_none()
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.layout.panes.len() == 3
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty() && tab.root == expected_right_root)
    });
    assert_dock_preview_matches_actual(&client.view, &right_preview, floated);

    // Float the freshly docked pane again; the remaining tree is still multi-pane.
    client.command(Command::MakeFloating {
        pane: floated,
        at: Some(Pos { x: 30, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "refloat docked pane", |view| {
        view.focused == Some(floated)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 1
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| !pane.floating)
                .count()
                == 2
    });
    let before_top = tiled_layouts(&client.view);
    let (top_grab, top_row) = pane_title_cell(&client.view, floated);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        top_grab,
        top_row,
    );
    let top_preview = DockPreview {
        edge: Edge::Top,
        rect: Rect::new(20, 2, 40, 13),
        panes: vec![
            preview_pane(pane0, Rect::new(20, 15, 40, 14)),
            preview_pane(right, Rect::new(60, 2, 40, 27)),
        ],
    };
    // Keep the pointer strictly inside the top band so the preview splits the left pane above
    // rather than wrapping the whole workspace.
    let top_row = 4;
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        top_grab,
        top_row,
    );
    client.wait_view(FRAME_TIMEOUT, "top preview reflow", |view| {
        view.layout.dock_preview.as_ref() == Some(&top_preview)
    });
    assert_eq!(tiled_layouts(&client.view), before_top);
    assert!(
        top_preview.panes.iter().any(|preview_pane| {
            before_top.iter().any(|actual| {
                actual.pane == preview_pane.pane
                    && (actual.outer != preview_pane.outer
                        || actual.content != preview_pane.content)
            })
        }),
        "top preview panes must reflect the post-dock reflow"
    );
    let expected_top_root = SplitNode::Split {
        axis: Axis::Horizontal,
        ratio: 500,
        first: Box::new(SplitNode::Split {
            axis: Axis::Vertical,
            ratio: 500,
            first: Box::new(SplitNode::leaf(floated)),
            second: Box::new(SplitNode::leaf(pane0)),
        }),
        second: Box::new(SplitNode::leaf(right)),
    };
    client.mouse_ctrl(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        top_grab,
        top_row,
    );
    client.wait_view(FRAME_TIMEOUT, "top dock applied", |view| {
        view.layout.dock_preview.is_none()
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view.layout.panes.len() == 3
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty() && tab.root == expected_top_root)
    });
    assert_dock_preview_matches_actual(&client.view, &top_preview, floated);
}

#[test]
fn m3_configured_floating_dimensions_apply_to_new_and_made_floating() {
    let server = TestServer::start_with_config(
        "sidebar_width = 20\nfloating_width = 40\nfloating_height = 8\n",
    );
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.config.floating_width, Some(40));
    assert_eq!(client.view.config.floating_height, Some(8));
    let pane0 = client.view.focused.expect("initial pane");

    client.command(Command::NewFloating {
        workspace: None,
        at: Some(Pos { x: 35, y: 10 }),
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "configured new floating at click", |view| {
        view.focused.is_some_and(|pane| pane != pane0)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 1
    });
    let first = client.view.focused.expect("first floating");
    assert_eq!(
        floating_entry(&client.view, first).map(|entry| (entry.x, entry.y, entry.w, entry.h)),
        Some((15, 8, 40, 8))
    );
    assert_eq!(
        client
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == first && pane.floating)
            .map(|pane| (pane.outer, pane.content)),
        Some((Rect::new(35, 10, 40, 8), Rect::new(36, 11, 38, 6)))
    );

    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "configured cascaded floating", |view| {
        view.focused
            .is_some_and(|pane| pane != pane0 && pane != first)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 2
    });
    let second = client.view.focused.expect("second floating");
    assert_eq!(
        floating_entry(&client.view, second).map(|entry| (entry.x, entry.y, entry.w, entry.h)),
        Some((2, 2, 40, 8))
    );

    // Split so another tiled pane exists, then MakeFloating pane0 (cascade index 2 -> offset 4).
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "split for configured make floating",
        |view| {
            view.layout
                .panes
                .iter()
                .filter(|pane| !pane.floating)
                .count()
                == 2
        },
    );
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "configured make floating", |view| {
        view.focused == Some(pane0)
            && view
                .layout
                .panes
                .iter()
                .filter(|pane| pane.floating)
                .count()
                == 3
    });
    assert_eq!(
        floating_entry(&client.view, pane0).map(|entry| (entry.x, entry.y, entry.w, entry.h)),
        Some((4, 4, 40, 8))
    );
    assert_eq!(
        client
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == pane0 && pane.floating)
            .map(|pane| pane.outer),
        Some(Rect::new(24, 6, 40, 8))
    );
}

#[test]
fn m5_zoom_pane_and_compact_minimized_commands_roundtrip() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let left = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(left),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split for zoom", |view| {
        view.layout
            .panes
            .iter()
            .filter(|pane| !pane.floating)
            .count()
            == 2
            && view.focused.is_some_and(|pane| pane != left)
    });
    let right = client.view.focused.expect("right pane");

    // Zoom fills the workspace and hides the other tiled pane and all dividers.
    client.command(Command::ZoomPane { pane: left });
    client.wait_view(FRAME_TIMEOUT, "zoom left pane", |view| {
        view.layout.zoomed_pane == Some(left)
            && view.focused == Some(left)
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == left
            && view.layout.panes[0].outer == view.layout.workspace
            && view.layout.dividers.is_empty()
            && view.layout.minimized_panes.is_empty()
    });
    let workspace = client.view.layout.workspace;
    client.wait_screen_geometry(left, workspace.w - 2, workspace.h - 2);

    // The command toggles the same pane's zoom off and restores both tiled panes.
    client.command(Command::ZoomPane { pane: left });
    client.wait_view(FRAME_TIMEOUT, "unzoom left pane", |view| {
        view.layout.zoomed_pane.is_none()
            && view.layout.panes.len() == 2
            && view
                .layout
                .panes
                .iter()
                .map(|pane| pane.pane)
                .eq([left, right])
    });

    // A floating pane can be minimized and restored by command with a compact title chip.
    client.command(Command::NewFloating {
        workspace: None,
        at: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "new floating for minimize", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.floating.len() == 1)
            && view
                .focused
                .is_some_and(|pane| pane != left && pane != right)
    });
    let floating = client.view.focused.expect("floating pane");
    let pid_before = status_pane(&paths, floating).pid;
    client.command(Command::SetFloatingMinimized {
        pane: floating,
        minimized: true,
    });
    client.wait_view(FRAME_TIMEOUT, "minimize floating pane by command", |view| {
        view.layout
            .panes
            .iter()
            .all(|pane| !pane.floating && pane.pane != floating)
            && view.layout.minimized_panes.len() == 1
            && view.layout.minimized_panes[0].pane == floating
            && view.layout.minimized_panes[0].rect.w == "[Shell]".len() as u16
    });
    let item = client.view.layout.minimized_panes[0].clone();
    assert_eq!(item.rect.right(), client.view.layout.hint_bar.right());
    assert_eq!(status_pane(&paths, floating).pid, pid_before);

    client.command(Command::SetFloatingMinimized {
        pane: floating,
        minimized: false,
    });
    client.wait_view(FRAME_TIMEOUT, "restore floating pane by command", |view| {
        view.focused == Some(floating)
            && view.layout.minimized_panes.is_empty()
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == floating && pane.floating)
            && floating_entry(view, floating).is_some_and(|entry| !entry.minimized)
    });
    assert_eq!(status_pane(&paths, floating).pid, pid_before);

    // Zooming a floating pane fills the workspace with the floating frame and controls,
    // preserves its shell, and leaves its persisted geometry untouched.
    let restored_floating = floating_entry(&client.view, floating).expect("floating entry");
    let restored_geometry = (
        restored_floating.x,
        restored_floating.y,
        restored_floating.w,
        restored_floating.h,
    );
    client.command(Command::ZoomPane { pane: floating });
    client.wait_view(FRAME_TIMEOUT, "zoom floating pane", |view| {
        view.layout.zoomed_pane == Some(floating)
            && view.focused == Some(floating)
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == floating
            && view.layout.panes[0].floating
            && view.layout.panes[0].outer == view.layout.workspace
            && view.layout.panes[0].buttons.is_none()
            && view.layout.dividers.is_empty()
            && view.layout.minimized_panes.is_empty()
    });
    let workspace = client.view.layout.workspace;
    client.wait_screen_geometry(floating, workspace.w - 2, workspace.h - 2);
    assert_eq!(status_pane(&paths, floating).pid, pid_before);
    assert_eq!(
        floating_entry(&client.view, floating).map(|entry| (entry.x, entry.y, entry.w, entry.h)),
        Some(restored_geometry)
    );

    // Double-clicking the zoomed floating title restores the tiled and floating layout.
    for _ in 0..2 {
        client.mouse(
            MouseKindDto::Down,
            Some(MouseButtonDto::Left),
            workspace.x + 2,
            workspace.y,
        );
        client.mouse(
            MouseKindDto::Up,
            Some(MouseButtonDto::Left),
            workspace.x + 2,
            workspace.y,
        );
    }
    client.wait_view(FRAME_TIMEOUT, "double-click unzoom floating pane", |view| {
        view.layout.zoomed_pane.is_none()
            && view.focused == Some(floating)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == left && !pane.floating)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == right && !pane.floating)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == floating && pane.floating)
    });
    assert_eq!(status_pane(&paths, floating).pid, pid_before);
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
    // Keep a tiled anchor so pane0 can be floated.
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before floating", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");

    // Floating pane0 at cascade index 0 -> (0,0,56,18), then pane1 at index 1 -> (2,2,56,18).
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "make pane0 floating", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view).len() == 1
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

    // Move pane1 by (+6,+5): outer (22,4,56,18) -> (28,9,56,18), workspace-relative (8,7).
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane1);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col + 6,
        grab_row + 5,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col + 6,
        grab_row + 5,
    );
    client.wait_view(FRAME_TIMEOUT, "move pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (8, 7, 56, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(28, 9, 56, 18), 2))
    });

    // Resize pane1's right edge by +5: outer (28,9,56,18) -> (28,9,61,18).
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 83, 13);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 88, 13);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 88, 13);
    client.wait_view(FRAME_TIMEOUT, "resize pane1", |view| {
        floating_entry(view, pane1)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (8, 7, 61, 18))
            && floating_layouts(view).contains(&(pane1, Rect::new(28, 9, 61, 18), 2))
    });

    // Raise pane0 by clicking its title glyphs (row 2, above every floating pane).
    let (pane0_title_col, pane0_title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        pane0_title_col,
        pane0_title_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        pane0_title_col,
        pane0_title_row,
    );
    let expected = vec![
        FloatingPane {
            pane: pane1,
            x: 8,
            y: 7,
            w: 61,
            h: 18,
            z: 1,
            minimized: false,
        },
        FloatingPane {
            pane: pane0,
            x: 0,
            y: 0,
            w: 56,
            h: 18,
            z: 2,
            minimized: false,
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
                    (pane1, Rect::new(28, 9, 61, 18), 1),
                    (pane0, Rect::new(20, 2, 56, 18), 2),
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
            (pane1, Rect::new(28, 9, 61, 18), 1),
            (pane0, Rect::new(20, 2, 56, 18), 2),
        ],
        "restored layout keeps floating geometry and z-order"
    );
    // Restored floating panes each got a fresh shell sized to their content rectangles.
    client2.wait_screen_geometry(pane0, 54, 16);
    client2.wait_screen_geometry(pane1, 59, 16);
    let status0 = status_pane(&paths, pane0);
    let status1 = status_pane(&paths, pane1);
    assert!(status0.floating && status0.pid.is_some() && !status0.exited);
    assert!(status1.floating && status1.pid.is_some() && !status1.exited);
    // The restored shells are interactive: type into the restored active floating pane.
    client2.type_text("echo restored_probe\n");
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
    client.type_text("printf '\\033]7;file://host/tmp\\007'\n");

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
    restored.type_text("pwd\n");
    let canonical_tmp = std::fs::canonicalize("/tmp").expect("canonical /tmp");
    restored.wait_screen_text(alpha_pane, &canonical_tmp.display().to_string());

    // The split pane was relaunched in the workspace directory.
    restored.command(Command::FocusPane {
        pane: Some(split_pane),
    });
    restored.wait_view(FRAME_TIMEOUT, "focus restored split pane", |view| {
        view.focused == Some(split_pane)
    });
    restored.type_text("pwd\n");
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
    assert_eq!(client.view.layout.sidebar, Rect::new(0, 0, 24, 29));

    let new_config = Config {
        language: Lang::Ru,
        default_shell: "/bin/sh".to_string(),
        prefix: "C-a".to_string(),
        min_pane_width: 24,
        min_pane_height: 6,
        sidebar_width: 30,
        floating_width: Some(48),
        floating_height: Some(16),
        show_paths: false,
        auto_focus: true,
        translate_hotkeys: true,
        text_color: "#ff8800".to_string(),
        border_color: "blue".to_string(),
        accent_color: "magenta".to_string(),
        on_close: fram::config::OnClose::Detach,
        cursor_style: fram::config::CursorStyle::Beam,
        border_style: fram::config::BorderStyle::Rounded,
    };
    client.send(ClientMsg::SetConfig(Box::new(new_config.clone())));

    // The View carrying the new config arrives first, immediately followed by the localized toast.
    let view = match recv_non_pane(&client.conn, FRAME_TIMEOUT) {
        ServerMsg::View(view) => *view,
        other => panic!("expected View after SetConfig, got {other:?}"),
    };
    assert_eq!(view.config, new_config);
    assert_eq!(view.config_warning, None);
    assert_eq!(view.layout.sidebar, Rect::new(0, 0, 30, 29));
    assert_eq!(view.layout.tab_bar, Rect::new(30, 0, 70, 2));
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
        "floating_width = 48",
        "floating_height = 16",
        "show_paths = false",
        "auto_focus = true",
        "translate_hotkeys = true",
        "text_color = \"#ff8800\"",
        "border_color = \"blue\"",
        "accent_color = \"magenta\"",
        "on_close = \"detach\"",
        "cursor_style = \"beam\"",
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
        floating_width: Some(0),
        floating_height: Some(0),
        show_paths: true,
        auto_focus: false,
        translate_hotkeys: false,
        text_color: "neon".to_string(),
        border_color: String::new(),
        accent_color: "bogus".to_string(),
        on_close: fram::config::OnClose::Detach,
        cursor_style: Default::default(),
        border_style: Default::default(),
    };
    client.send(ClientMsg::SetConfig(Box::new(bad_config)));
    client.wait_view(FRAME_TIMEOUT, "sanitized config view", |view| {
        view.config.prefix == "C-b" && view.config.min_pane_width == 4
    });
    let sanitized = client.view.config.clone();
    assert_eq!(sanitized.language, Lang::Ru);
    assert_eq!(sanitized.min_pane_height, 100);
    assert_eq!(sanitized.sidebar_width, 8);
    assert_eq!(sanitized.text_color, "white");
    assert_eq!(sanitized.border_color, "gray");
    assert_eq!(sanitized.accent_color, "cyan");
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
        "text_color",
        "border_color",
        "accent_color",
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
        "text_color = \"white\"",
        "border_color = \"gray\"",
        "accent_color = \"cyan\"",
        "on_close = \"detach\"",
        "cursor_style = \"block\"",
        "translate_hotkeys = false",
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
fn menu_detach_command_keeps_server_even_with_on_close_quit_and_quit_stops_it() {
    // The context menu's plain Exit sends `Command::Detach`, which always detaches only the
    // client even when `on_close = "quit"`; its Control variant sends `Command::Quit`.
    let dir = temp_config_dir("fram-menu-exit-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "on_close = \"quit\"\n").expect("write config");
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();

    let mut client = TestClient::attach(&paths, 80, 24);
    assert_eq!(client.view.config.on_close, fram::config::OnClose::Quit);
    let pane = client.view.focused.expect("focused pane");
    let pid_before = status_pane(&paths, pane).pid.expect("pane pid");
    client.type_text("echo menu_exit_alive\n");
    client.wait_screen_row(pane, "menu_exit_alive");

    client.send(ClientMsg::Command(Command::Detach));
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    thread::sleep(Duration::from_millis(150));
    assert!(
        server.child.try_wait().expect("try_wait").is_none(),
        "Command::Detach exited the server despite on_close=quit; log:\n{}",
        server.log()
    );

    // The shell and server survived the menu Exit; reattaching sees the same pane process.
    let mut client = TestClient::attach(&paths, 80, 24);
    assert_eq!(status_pane(&paths, pane).pid, Some(pid_before));
    client.type_text("echo menu_exit_reattached\n");
    client.wait_screen_row(pane, "menu_exit_reattached");

    // The Control variant sends Command::Quit, which flushes state and stops the server.
    client.send(ClientMsg::Command(Command::Quit));
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::Shutdown),
        other => panic!("expected Detached(Shutdown), got {other:?}"),
    }
    drop(client);
    let status = server.wait_exit(EXIT_TIMEOUT);
    assert!(
        status.success(),
        "Command::Quit server failed: {status:?}; log:\n{}",
        server.log()
    );
    let log = server.log();
    assert!(log.contains("state saved on shutdown"), "log:\n{log}");
    assert!(
        !paths.socket_file().exists(),
        "socket file remains after Command::Quit"
    );
    assert!(
        read_saved_state(&paths).is_some(),
        "state.json must exist after Command::Quit"
    );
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
fn protected_state_survives_real_server_detach_and_quit() {
    for (original, block_backup) in [
        (r#"{"schema_version":2,"future":true}"#, false),
        ("{", true),
    ] {
        let dir = temp_config_dir("fram-protected-");
        let paths = Paths::from_config_dir(dir.path().to_path_buf());
        paths.ensure_dirs().expect("create config dirs");
        let file = paths.state_file();
        let backup = file.with_file_name("state.json.bak");
        std::fs::write(&file, original).unwrap();
        if block_backup {
            std::fs::create_dir(&backup).unwrap();
        }

        let mut server = ServerChild::spawn(&paths);
        server.wait_ready();
        let mut client = TestClient::attach(&paths, 80, 24);
        client.wait_toast(FRAME_TIMEOUT, "protected state warning", |toast| {
            toast.level == ToastLevel::Warn
                && toast.message == i18n::t(Lang::En, "toast.state_read_only")
        });
        client.command(Command::RenameWorkspace {
            workspace: client.view.state.workspaces[0].id,
            name: "temporary".into(),
        });
        client.wait_view(FRAME_TIMEOUT, "in-memory rename", |view| {
            view.state.workspaces[0].name == "temporary"
        });
        client.command(Command::Detach);
        client.conn.recv_until(FRAME_TIMEOUT, |msg| {
            matches!(msg, ServerMsg::Detached { .. })
        });
        drop(client);
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());

        let client = TestClient::attach(&paths, 80, 24);
        assert_eq!(client.view.state.workspaces[0].name, "temporary");
        client.command(Command::Quit);
        assert!(server.wait_exit(EXIT_TIMEOUT).success());
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());
        assert_eq!(backup.exists(), block_backup);
        assert!(!server.log().contains("state saved on shutdown"));
    }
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
    client.type_text("echo fresh_ok\n");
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
    client.type_text(text);
}

#[test]
fn m4_wheel_scrolls_primary_screen_scrollback() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let (col, row) = content_center(&client, pane);

    client.type_text("seq 1 100; echo scroll_done\n");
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
fn m4_selection_highlight_replaces_and_clears_on_typing() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let content = client.view.layout.panes[0].content;

    client.type_text("echo select_me_123; echo sel_done\n");
    client.wait_screen_row(pane, "sel_done");
    client.drain(Duration::from_millis(100));

    // Locate both tokens and remember their normal (unselected) colors. Default terminal
    // colors are the transparent DEFAULT_COLOR sentinel.
    let (row1, col1) =
        find_text_cell(&client.screens[&pane], "select_me_123").expect("first token");
    let baseline1 = client.screens[&pane]
        .cell_colors(col1, row1)
        .expect("cell colors");
    let (row2, col2) = find_text_cell(&client.screens[&pane], "sel_done").expect("second token");
    let baseline2 = client.screens[&pane]
        .cell_colors(col2, row2)
        .expect("cell colors");
    assert_eq!(
        baseline1,
        (DEFAULT_COLOR, DEFAULT_COLOR),
        "default terminal colors are transparent"
    );
    assert!(!client.screens[&pane].cell_reversed(col1, row1));

    // Drag over "select_me_123": its cells get the reverse attribute (selection highlight is
    // visual only) while colors stay untouched.
    let start_col = content.x + col1;
    let start_row = content.y + row1;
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
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "selection highlight on first token",
        |screen| screen.cell_reversed(col1, row1),
    );
    assert_eq!(
        client.screens[&pane].cell_colors(col1, row1),
        Some(baseline1),
        "selection does not swap or paint colors"
    );
    assert_eq!(
        client.screens[&pane].cell_colors(col2, row2),
        Some(baseline2),
        "cells outside the selection stay untouched"
    );
    assert!(!client.screens[&pane].cell_reversed(col2, row2));
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);

    // A second drag replaces the selection; dragging right-to-left selects in reading order.
    let first_col = content.x + col2;
    let last_col = first_col + u16::try_from("sel_done".len() - 1).expect("len");
    let row2_abs = content.y + row2;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        last_col,
        row2_abs,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        first_col,
        row2_abs,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        first_col,
        row2_abs,
    );
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "selection replaced with second token",
        |screen| {
            screen.cell_reversed(col2, row2)
                && !screen.cell_reversed(col1, row1)
                && screen.cell_colors(col1, row1) == Some(baseline1)
        },
    );

    // A plain click (press and release without dragging) clears the selection.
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
        !screen.cell_reversed(col2, row2) && screen.cell_colors(col2, row2) == Some(baseline2)
    });

    // Selecting again and then typing clears the highlight.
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
    client.wait_screen(
        pane,
        FRAME_TIMEOUT,
        "selection active before typing",
        |screen| screen.cell_reversed(col1, row1),
    );
    type_keys(&client, "echo typed_ok\n");
    client.wait_screen_row(pane, "typed_ok");
    client.wait_screen(pane, FRAME_TIMEOUT, "typing clears selection", |screen| {
        !screen.cell_reversed(col1, row1) && screen.cell_colors(col1, row1) == Some(baseline1)
    });
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);
}

#[test]
fn m4_mouse_reporting_passthrough_and_alt_override() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");
    let content = client.view.layout.panes[0].content;

    client.type_text("echo alt_sel_token\n");
    client.wait_screen_row(pane, "alt_sel_token");

    // Enable mouse reporting (1000 + SGR 1006) and echo every input byte with `cat -v`.
    client.type_text("printf '\\033[?1000h\\033[?1006h'; cat -v\n");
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

    // Alt override: Alt + left drag highlights a selection in fram and never reaches the
    // application.
    client.drain(Duration::from_millis(150));
    let screen_before_alt = client.screens[&pane].text();
    let (row, col) = find_text_cell(&client.screens[&pane], "alt_sel_token").expect("token");
    let baseline = client.screens[&pane]
        .cell_colors(col, row)
        .expect("cell colors");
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
    client.wait_screen(pane, FRAME_TIMEOUT, "alt selection highlighted", |screen| {
        screen.cell_reversed(col, row) && screen.cell_colors(col, row) == Some(baseline)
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

    // Alt-held right click is also local: it must not reach the application.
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

    client.type_text("printf '\\033[?1049h\\033[?1007h'; cat -v\n");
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
    client.type_text("printf '\\033[?1049l'; echo back_primary\n");
    client.wait_screen_row(pane, "back_primary");
    client.wait_screen(pane, FRAME_TIMEOUT, "alt screen left", |screen| {
        !screen.modes.alt_screen
    });
}

#[test]
fn m4_bracketed_paste_mode_is_still_reported() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");

    client.type_text("printf '\\033[?2004h'; echo bp_on\n");
    client.wait_screen(pane, FRAME_TIMEOUT, "bracketed paste enabled", |screen| {
        screen.modes.bracketed_paste
    });
    client.wait_screen_row(pane, "bp_on");

    client.type_text("printf '\\033[?2004l'; echo bp_off\n");
    client.wait_screen(pane, FRAME_TIMEOUT, "bracketed paste disabled", |screen| {
        !screen.modes.bracketed_paste
    });
    client.wait_screen_row(pane, "bp_off");
}

#[test]
fn shift_enter_forwards_kitty_keyboard_sequence_when_enabled_by_inner_app() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane = client.view.focused.expect("focused pane");
    let shift_enter = KeyChord {
        code: KeyCodeDto::Enter,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    };

    // Enable non-canonical input so `cat -v` receives and echoes the input bytes immediately;
    // the inner application pushes kitty disambiguation (`CSI > 1 u`), so Shift+Enter is
    // forwarded as `CSI 13;2 u` (shown by `cat -v` as `^[[13;2u`).
    client.type_text("stty -icanon -echo; printf '\\033[>1u'; cat -v\n");
    client.drain(Duration::from_millis(250));
    client.input(InputEvent::Key(shift_enter));
    client.wait_screen_text(pane, "^[[13;2u");
}

#[test]
fn m4_osc52_store_is_ignored() {
    let server = TestServer::start();
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 80, 24);
    let pane = client.view.focused.expect("focused pane");

    client.type_text("printf '\\033]52;c;b3NjNTJfb2s=\\a'; echo osc52_ignored\n");
    client.wait_screen_row(pane, "osc52_ignored");
    client.drain(Duration::from_millis(150));
    assert!(client.toasts.is_empty(), "toasts: {:?}", client.toasts);
}

#[test]
fn m1_sidebar_resize_collapse_toggle_and_persist() {
    let dir = temp_config_dir("fram-m1-sidebar-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(
        paths.config_file(),
        "# header comment\nsidebar_width = 20 # keep sidebar comment\n",
    )
    .expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.config.sidebar_width, 20);
    assert_eq!(client.view.layout.sidebar, Rect::new(0, 0, 20, 29));
    assert_eq!(
        client.view.layout.sidebar_toggle,
        Some(Rect::new(20, 0, 3, 2))
    );
    let tab_rect = client.view.layout.tab_items[0].rect;
    assert_eq!(tab_rect.x, 23);
    // "+" follows the tab immediately.
    let add = client.view.layout.add_tab_button.expect("add button");
    assert_eq!(add.x, tab_rect.right());

    // ---- Drag the right sidebar border to the right: live width change ---------------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 19, 5);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 29, 5);
    client.wait_view(FRAME_TIMEOUT, "sidebar width grows live", |view| {
        view.layout.sidebar.w == 30
            && view.config.sidebar_width == 30
            && view.layout.sidebar_toggle == Some(Rect::new(30, 0, 3, 2))
            && view.layout.tab_items[0].rect.x == 33
            && view.layout.panes[0].content.x == 31
    });
    // config.toml is saved on release, preserving comments.
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 29, 5);
    let deadline = Instant::now() + Duration::from_secs(3);
    sleep_until(
        deadline,
        || {
            std::fs::read_to_string(paths.config_file())
                .is_ok_and(|text| text.contains("sidebar_width = 30"))
        },
        "config.toml updated after sidebar resize release",
    );
    let config_text = std::fs::read_to_string(paths.config_file()).expect("read config");
    assert!(config_text.contains("# header comment"));
    assert!(
        config_text.contains("sidebar_width = 30 # keep sidebar comment"),
        "config comments were not preserved:\n{config_text}"
    );

    // ---- Drag far left: collapse the sidebar, keep the expanded width ------------------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 29, 5);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 0, 5);
    client.wait_view(
        FRAME_TIMEOUT,
        "sidebar collapses when dragged left",
        |view| {
            view.layout.sidebar.w == 0
                && view.state.sidebar_collapsed
                && view.config.sidebar_width == 30
                && view.layout.sidebar_toggle == Some(Rect::new(0, 0, 3, 2))
                && view
                    .layout
                    .tab_items
                    .first()
                    .is_some_and(|item| item.rect.x == 3)
        },
    );
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 0, 5);
    let deadline = Instant::now() + Duration::from_secs(3);
    sleep_until(
        deadline,
        || read_saved_state(&paths).is_some_and(|state| state.sidebar_collapsed),
        "collapsed flag persisted to state.json",
    );

    // ---- Click the expand arrow: sidebar returns to the standard width (24), not 30 --------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 1, 0);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 1, 0);
    client.wait_view(
        FRAME_TIMEOUT,
        "expand arrow restores standard width",
        |view| {
            view.layout.sidebar.w == fram::config::DEFAULT_SIDEBAR_WIDTH
                && view.config.sidebar_width == fram::config::DEFAULT_SIDEBAR_WIDTH
                && !view.state.sidebar_collapsed
                && view.layout.sidebar_toggle == Some(Rect::new(24, 0, 3, 2))
                && view.layout.tab_items[0].rect.x == 27
        },
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    sleep_until(
        deadline,
        || {
            std::fs::read_to_string(paths.config_file())
                .is_ok_and(|text| text.contains("sidebar_width = 24"))
        },
        "config.toml updated to the standard width after expand",
    );
    let config_text = std::fs::read_to_string(paths.config_file()).expect("read config");
    assert!(config_text.contains("# header comment"));
    assert!(
        config_text.contains("sidebar_width = 24 # keep sidebar comment"),
        "config comments were not preserved after expand:\n{config_text}"
    );

    // ---- Click the collapse button: hides the sidebar via the tab-bar toggle ----------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 25, 0);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 25, 0);
    client.wait_view(FRAME_TIMEOUT, "collapse button hides sidebar", |view| {
        view.layout.sidebar.w == 0
            && view.state.sidebar_collapsed
            && view.layout.sidebar_toggle == Some(Rect::new(0, 0, 3, 2))
            && view.layout.tab_items[0].rect.x == 3
    });
    // Expand again with the right-pointing button.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 1, 0);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 1, 0);
    client.wait_view(FRAME_TIMEOUT, "expand button shows sidebar again", |view| {
        view.layout.sidebar.w == 24
            && !view.state.sidebar_collapsed
            && view.layout.sidebar_toggle == Some(Rect::new(24, 0, 3, 2))
            && view.layout.tab_items[0].rect.x == 27
    });

    // ---- Collapse again, detach, restart: collapsed state and width 24 persist ---------------
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 23, 5);
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 0, 5);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 0, 5);
    client.wait_view(FRAME_TIMEOUT, "collapse before restart", |view| {
        view.layout.sidebar.w == 0 && view.state.sidebar_collapsed
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    sleep_until(
        deadline,
        || read_saved_state(&paths).is_some_and(|state| state.sidebar_collapsed),
        "collapsed flag persisted before restart",
    );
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
    assert_eq!(restored.view.config.sidebar_width, 24);
    assert!(restored.view.state.sidebar_collapsed);
    assert_eq!(restored.view.layout.sidebar.w, 0);
    assert_eq!(
        restored.view.layout.sidebar_toggle,
        Some(Rect::new(0, 0, 3, 2))
    );
    assert_eq!(restored.view.layout.tab_items[0].rect.x, 3);
    // Clicking the restored expand arrow brings the sidebar back to the standard width.
    restored.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), 1, 0);
    restored.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 1, 0);
    restored.wait_view(
        FRAME_TIMEOUT,
        "restored sidebar expands on arrow click",
        |view| {
            view.layout.sidebar.w == 24
                && view.config.sidebar_width == 24
                && !view.state.sidebar_collapsed
                && view.layout.sidebar_toggle == Some(Rect::new(24, 0, 3, 2))
                && view.layout.tab_items[0].rect.x == 27
        },
    );
    drop(restored);
    server.kill_hard();
}

#[test]
fn m5_focus_gated_mouse_title_drag_detach_and_hint_bar_layout() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);

    // The bottom row is reserved for the contextual hint bar.
    assert_eq!(client.view.layout.sidebar, Rect::new(0, 0, 20, 29));
    assert_eq!(client.view.layout.workspace, Rect::new(20, 2, 80, 27));
    assert_eq!(
        client.view.layout.hint_bar,
        Rect::new(0, 29, 100, 1),
        "hint bar takes the bottom row"
    );

    let top_pane = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(top_pane),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "vertical split for title drag", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some() && view.focused != Some(top_pane)
    });
    let bottom_pane = client.view.focused.expect("new bottom pane");
    let layout = &client.view.layout;
    let top = layout
        .panes
        .iter()
        .find(|pane| pane.pane == top_pane)
        .expect("top pane")
        .clone();
    let bottom = layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane)
        .expect("bottom pane")
        .clone();
    assert_eq!(top.outer, Rect::new(20, 2, 80, 13));
    assert_eq!(bottom.outer, Rect::new(20, 15, 80, 14));
    let divider = layout.dividers.first().expect("divider").clone();
    assert_eq!(divider.axis, Axis::Vertical);
    assert_eq!(divider.band, Rect::new(20, 14, 80, 2));

    // Enable mouse reporting in the top pane and echo raw input so forwarded reports are visible.
    client.command(Command::FocusPane {
        pane: Some(top_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus top pane", |view| {
        view.focused == Some(top_pane)
    });
    client.type_text("printf '\\033[?1000h\\033[?1006h'; cat -v\n");
    client.wait_screen(top_pane, FRAME_TIMEOUT, "top mouse reporting", |screen| {
        screen.modes.mouse_reporting == MouseReporting::Click && screen.modes.mouse_sgr
    });

    // ---- Inactive pane left click only focuses and consumes the whole gesture ----------------
    client.command(Command::FocusPane {
        pane: Some(bottom_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus bottom pane", |view| {
        view.focused == Some(bottom_pane)
    });
    let col = top.content.x + 2;
    let row = top.content.y + 2;
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), col, row);
    client.wait_view(FRAME_TIMEOUT, "inactive click focuses top pane", |view| {
        view.focused == Some(top_pane)
    });
    // Drag, move and release of the consumed gesture must not reach the inner application.
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), col + 1, row);
    client.mouse(MouseKindDto::Move, None, col + 2, row);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), col + 2, row);
    client.drain(Duration::from_millis(200));
    assert!(
        !client
            .screens
            .get(&top_pane)
            .is_some_and(|screen| screen.contains_wrapped("^[[<0;")),
        "consumed focus click must not forward mouse reports:\n{}",
        client
            .screens
            .get(&top_pane)
            .map(Screen::text)
            .unwrap_or_default()
    );

    // A click on the now-focused pane reaches the application.
    client.mouse(MouseKindDto::Down, Some(MouseButtonDto::Left), col, row);
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), col, row);
    client.wait_screen_text(top_pane, "^[[<0;");

    // ---- Clicking an inactive title focuses without detaching --------------------------------
    client.command(Command::FocusPane {
        pane: Some(bottom_pane),
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "focus bottom before inactive title click",
        |view| view.focused == Some(bottom_pane),
    );
    let title_col = top.outer.x + 3;
    let title_row = top.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        title_col + 4,
        title_row + 3,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 4,
        title_row + 3,
    );
    client.wait_view(FRAME_TIMEOUT, "inactive title click only focuses", |view| {
        view.focused == Some(top_pane)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty())
            && view.layout.panes.iter().all(|pane| !pane.floating)
    });

    // A plain click on the focused pane's title (below the drag threshold) does not detach.
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 1,
        title_row,
    );
    client.drain(Duration::from_millis(100));
    assert!(
        client
            .view
            .state
            .active_tab()
            .is_some_and(|tab| tab.floating.is_empty()),
        "plain title click must not detach"
    );

    // ---- Dragging the lower pane's title row detaches it into a floating pane ----------------
    // The lower band row (bottom.outer.y) is the lower pane's title, not a divider drag.
    client.command(Command::FocusPane {
        pane: Some(bottom_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus bottom for title drag", |view| {
        view.focused == Some(bottom_pane)
    });
    let pid_before = status_pane(&paths, bottom_pane).pid;
    let drag_col = bottom.outer.x + 6;
    let drag_row = bottom.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        drag_col,
        drag_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        drag_col + 3,
        drag_row - 2,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        drag_col + 3,
        drag_row - 2,
    );
    client.wait_view(FRAME_TIMEOUT, "lower title drag detaches pane", |view| {
        view.focused == Some(bottom_pane)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(top_pane))
            && floating_entry(view, bottom_pane)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (3, 11, 80, 14))
    });
    assert_eq!(status_pane(&paths, bottom_pane).pid, pid_before);
    let floating_layout = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane)
        .expect("floating layout")
        .clone();
    assert!(floating_layout.floating);
    assert_eq!(floating_layout.outer, Rect::new(23, 13, 77, 14));
    // The tiled pane fills the workspace again after the detach.
    let tiled = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == top_pane)
        .expect("tiled pane");
    assert_eq!(tiled.outer, Rect::new(20, 2, 80, 27));

    // The detached pane keeps its shell/runtime: typing still reaches it and the title remains.
    client.type_text("echo float_alive_ok\n");
    client.wait_screen_row(bottom_pane, "float_alive_ok");
}

#[test]
fn m5_title_text_drag_detaches_and_non_title_lower_border_resizes_split() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);

    let top_pane = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(top_pane),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "vertical split", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some() && view.focused != Some(top_pane)
    });
    let bottom_pane = client.view.focused.expect("bottom pane");
    client.command(Command::FocusPane {
        pane: Some(bottom_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus bottom pane", |view| {
        view.focused == Some(bottom_pane)
    });
    let bottom = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane)
        .expect("bottom layout")
        .clone();
    assert_eq!(bottom.outer, Rect::new(20, 15, 80, 14));

    // Dragging the non-title part of the lower pane's top border resizes the vertical split.
    let border_col = bottom.outer.x + 20;
    let border_row = bottom.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        border_col,
        border_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        border_col,
        10,
    );
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), border_col, 10);
    client.wait_view(FRAME_TIMEOUT, "lower top border resizes split", |view| {
        view.state.active_tab().is_some_and(|tab| {
            tab.floating.is_empty()
                && matches!(
                    &tab.root,
                    SplitNode::Split { axis: Axis::Vertical, ratio, .. } if *ratio != 500
                )
        })
    });
    assert!(
        client.view.layout.panes.iter().all(|pane| !pane.floating),
        "non-title border drag must not detach the pane"
    );

    // The grabbed top border of the lower pane stays on the release row.
    let layout = &client.view.layout;
    let top = layout
        .panes
        .iter()
        .find(|pane| pane.pane == top_pane)
        .expect("top layout")
        .clone();
    let bottom = layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane)
        .expect("bottom layout")
        .clone();
    assert_eq!(top.outer, Rect::new(20, 2, 80, 8));
    assert_eq!(bottom.outer, Rect::new(20, 10, 80, 19));

    // Plain click on the title text focuses the inactive lower pane without detaching.
    client.command(Command::FocusPane {
        pane: Some(top_pane),
    });
    client.wait_view(FRAME_TIMEOUT, "focus top pane", |view| {
        view.focused == Some(top_pane)
    });
    let title_col = bottom.outer.x + 3; // inside the rendered "Shell" label (x+2..=x+6)
    let title_row = bottom.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.wait_view(FRAME_TIMEOUT, "title text click focuses", |view| {
        view.focused == Some(bottom_pane)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.is_empty())
    });

    // Dragging specifically on the title text glyphs detaches the pane to floating.
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row - 4,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row - 4,
    );
    client.wait_view(FRAME_TIMEOUT, "title text drag detaches", |view| {
        view.focused == Some(bottom_pane)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.floating[0].pane == bottom_pane
                    && tab.root == SplitNode::leaf(top_pane)
            })
    });
}

#[test]
fn m5_title_drag_detach_uses_configured_floating_size_and_moves_freely() {
    let server = TestServer::start_with_config(
        "sidebar_width = 20\nfloating_width = 40\nfloating_height = 8\n",
    );
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let top_pane = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(top_pane),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "vertical split for configured detach",
        |view| view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != top_pane),
    );
    let bottom_pane = client.view.focused.expect("bottom pane");
    let bottom = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane)
        .expect("bottom layout")
        .clone();
    // A full-width pane: the configured width/height shrink both axes so it can move freely.
    assert_eq!(bottom.outer, Rect::new(20, 15, 80, 14));
    let pid_before = status_pane(&paths, bottom_pane).pid;
    let title_col = bottom.outer.x + 3;
    let title_row = bottom.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row - 2,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row - 2,
    );
    client.wait_view(FRAME_TIMEOUT, "configured detach applied", |view| {
        view.focused == Some(bottom_pane)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(top_pane))
            && floating_entry(view, bottom_pane)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (3, 11, 40, 8))
    });
    let outer = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == bottom_pane && pane.floating)
        .map(|pane| pane.outer)
        .expect("detached outer");
    assert_eq!(outer, Rect::new(23, 13, 40, 8));
    assert_eq!(status_pane(&paths, bottom_pane).pid, pid_before);

    // The detached pane keeps its shell/content and can be dragged on both axes.
    client.type_text("echo detach_configured_ok\n");
    client.wait_screen_row(bottom_pane, "detach_configured_ok");
    let (grab_col, grab_row) = pane_title_cell(&client.view, bottom_pane);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col + 5,
        grab_row + 4,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col + 5,
        grab_row + 4,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "configured floating moves both axes",
        |view| {
            view.layout.dock_preview.is_none()
                && view
                    .state
                    .active_tab()
                    .is_some_and(|tab| tab.floating.len() == 1 && tab.is_floating(bottom_pane))
                && floating_entry(view, bottom_pane)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (8, 15, 40, 8))
        },
    );
}

#[test]
fn m5_title_drag_detach_partial_config_keeps_full_height_pane_width() {
    let server = TestServer::start_with_config("sidebar_width = 20\nfloating_height = 8\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let left_pane = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(left_pane),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "horizontal split for partial detach",
        |view| view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != left_pane),
    );
    let right_pane = client.view.focused.expect("right pane");
    let right = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == right_pane)
        .expect("right layout")
        .clone();
    // A full-height pane: width is unconfigured (kept), height shrinks to the configured 8.
    assert_eq!(right.outer, Rect::new(60, 2, 40, 27));
    let title_col = right.outer.x + 3;
    let title_row = right.outer.y;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row + 2,
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col + 3,
        title_row + 2,
    );
    client.wait_view(FRAME_TIMEOUT, "partial configured detach", |view| {
        view.focused == Some(right_pane)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1 && tab.root == SplitNode::leaf(left_pane)
            })
            && floating_entry(view, right_pane)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (43, 2, 40, 8))
    });
    let outer = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == right_pane && pane.floating)
        .map(|pane| pane.outer)
        .expect("partial detached outer");
    assert_eq!(outer, Rect::new(63, 4, 37, 8));
}

#[test]
fn attach_clamps_extreme_screen_dimensions_and_stays_responsive() {
    let server = TestServer::start();
    let paths = server.paths.clone();

    // Wide but tiny: width is clamped to MAX_COLS while the snapshot stays small.
    let (conn, view, panes) = attach(&paths, u16::MAX, 4);
    assert_eq!(view.layout.cols, fram::terminal::MAX_COLS);
    assert_eq!(view.layout.rows, 4);
    let delta = &panes[0];
    assert!(delta.cols <= fram::terminal::MAX_COLS);
    assert!(delta.rows <= fram::terminal::MAX_ROWS);
    if let DeltaBody::Full { lines } = &delta.body {
        assert_eq!(lines.len(), delta.rows as usize);
        assert!(
            lines
                .iter()
                .all(|line| line.cells.len() == delta.cols as usize)
        );
    }

    // Client resize clamps both axes as well.
    conn.send(&ClientMsg::Resize {
        cols: fram::terminal::MIN_COLS,
        rows: u16::MAX,
    });
    let view = match conn.recv_until(FRAME_TIMEOUT, |msg| matches!(msg, ServerMsg::View(_))) {
        ServerMsg::View(view) => *view,
        other => panic!("expected View, got {other:?}"),
    };
    assert_eq!(view.layout.cols, fram::terminal::MIN_COLS);
    assert_eq!(view.layout.rows, fram::terminal::MAX_ROWS);

    // A status roundtrip proves the core actor is still responsive.
    let status_conn = TestConn::open(&paths);
    status_conn.send(&ClientMsg::Hello(hello(ClientKind::Status)));
    let info = match status_conn.recv(FRAME_TIMEOUT) {
        Some(ServerMsg::Status(info)) => info,
        other => panic!("expected Status, got {other:?}"),
    };
    let attached = info.attached.expect("attached client info");
    assert_eq!(
        (attached.cols, attached.rows),
        (fram::terminal::MIN_COLS, fram::terminal::MAX_ROWS)
    );
    drop(status_conn);

    conn.send(&ClientMsg::Detach);
    conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    });
    drop(conn);

    // Narrow but huge: height is clamped to MAX_ROWS on a fresh attach.
    let (conn, view, panes) = attach(&paths, fram::terminal::MIN_COLS, u16::MAX);
    assert_eq!(view.layout.cols, fram::terminal::MIN_COLS);
    assert_eq!(view.layout.rows, fram::terminal::MAX_ROWS);
    assert!(panes[0].cols <= fram::terminal::MAX_COLS);
    assert!(panes[0].rows <= fram::terminal::MAX_ROWS);
    if let DeltaBody::Full { lines } = &panes[0].body {
        assert_eq!(lines.len(), panes[0].rows as usize);
    }
    drop(conn);
}

#[test]
fn attach_recovers_after_a_client_drops_immediately_after_hello() {
    let server = TestServer::start();
    let paths = server.paths.clone();

    // Simulate a client that announces attach and disconnects before reading any reply.
    let raw = fram::platform::connect_sync(&paths).expect("connect raw client");
    {
        let mut writer: &LocalSocketStream = &raw;
        write_frame_sync(
            &mut writer,
            &ClientMsg::Hello(hello(ClientKind::Attach { cols: 80, rows: 24 })),
        )
        .expect("write raw hello");
    }
    drop(raw);

    // The dropped client must not permanently occupy the single attach slot. Retry briefly in
    // case the real attach races with the server processing the disconnect.
    let deadline = Instant::now() + FRAME_TIMEOUT;
    loop {
        let conn = TestConn::open(&paths);
        conn.send(&ClientMsg::Hello(hello(ClientKind::Attach {
            cols: 80,
            rows: 24,
        })));
        match conn.recv(FRAME_TIMEOUT) {
            Some(ServerMsg::Welcome { .. }) => match conn.recv(FRAME_TIMEOUT) {
                Some(ServerMsg::Snapshot(_)) => break,
                other => panic!("expected Snapshot, got {other:?}"),
            },
            Some(ServerMsg::Fatal {
                code: ErrorCode::AlreadyAttached,
                ..
            }) => {
                drop(conn);
                assert!(
                    Instant::now() < deadline,
                    "server kept the dropped client attached"
                );
                thread::sleep(RETRY_DELAY);
            }
            other => panic!("unexpected attach reply: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pane startup commands and shell restart
// ---------------------------------------------------------------------------------------------

fn saved_pane(state: &PersistedState, pane: PaneId) -> Option<&Pane> {
    state
        .workspaces
        .iter()
        .flat_map(|ws| ws.tabs.iter())
        .find_map(|tab| tab.panes.get(&pane))
}

fn wait_saved_state(
    paths: &Paths,
    what: &str,
    predicate: impl Fn(&PersistedState) -> bool,
) -> PersistedState {
    let deadline = Instant::now() + FRAME_TIMEOUT;
    loop {
        if let Some(state) = read_saved_state(paths)
            && predicate(&state)
        {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; state.json: {:?}",
            read_saved_state(paths)
        );
        thread::sleep(RETRY_DELAY);
    }
}

/// Finds a pane's raw JSON object inside the persisted `panes` pair list.
fn pane_json_value(state: &serde_json::Value, pane: PaneId) -> Option<&serde_json::Value> {
    let workspaces = state.get("workspaces")?.as_array()?;
    for workspace in workspaces {
        let tabs = workspace.get("tabs")?.as_array()?;
        for tab in tabs {
            let panes = tab.get("panes")?.as_array()?;
            for entry in panes {
                if entry.get(0).and_then(serde_json::Value::as_u64) == Some(pane) {
                    return entry.get(1);
                }
            }
        }
    }
    None
}

#[test]
fn startup_command_runs_on_restore_not_when_set_and_can_be_cleared() {
    let dir = temp_config_dir("fram-startup-restore-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "sidebar_width = 20\n").expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane_a = client.view.focused.expect("initial pane");
    let startup_a = "printf 'startup_a_ok\\n'";
    let startup_b = "printf 'startup_b_ok\\n'";
    let startup_c = "printf 'startup_c_ok\\n'";

    // Setting a startup command persists it but must not execute anything on the live pane.
    client.command(Command::SetStartupCommand {
        pane: pane_a,
        command: Some(startup_a.to_string()),
        delay_ms: 0,
    });
    wait_saved_state(&paths, "pane A startup_command saved", |state| {
        saved_pane(state, pane_a).is_some_and(|pane| {
            pane.startup_command.as_deref() == Some(startup_a) && pane.argv.is_empty()
        })
    });
    client.type_text("echo live_probe_ok\n");
    client.wait_screen_row(pane_a, "live_probe_ok");
    assert!(
        !client.screens[&pane_a].text().contains("startup_a_ok"),
        "setting startup_command must not run it live:\n{}",
        client.screens[&pane_a].text()
    );

    // Split pane A to create pane B in the same tab and give B its own startup command.
    client.command(Command::SplitPane {
        pane: Some(pane_a),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split pane for startup B", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane_a)
    });
    let pane_b = client.view.focused.expect("split pane");
    client.command(Command::SetStartupCommand {
        pane: pane_b,
        command: Some(startup_b.to_string()),
        delay_ms: 0,
    });
    client.wait_view(FRAME_TIMEOUT, "pane B startup_command in view", |view| {
        saved_pane(&view.state, pane_b)
            .is_some_and(|pane| pane.startup_command.as_deref() == Some(startup_b))
    });

    // Create a new active tab with pane C so A and B live in an inactive tab at restore time.
    let original_tab = client.view.state.active_tab().expect("original tab").id;
    client.command(Command::NewTab {
        workspace: None,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "new tab with startup C pane", |view| {
        view.state
            .active_workspace()
            .is_some_and(|ws| ws.tabs.len() == 2)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.id != original_tab && tab.pane_ids().len() == 1)
            && view
                .focused
                .is_some_and(|pane| pane != pane_a && pane != pane_b)
    });
    let new_tab = client.view.state.active_tab().expect("new tab").id;
    let pane_c = client.view.focused.expect("new tab pane");
    assert_ne!(pane_c, pane_a);
    assert_ne!(pane_c, pane_b);
    client.command(Command::SetStartupCommand {
        pane: pane_c,
        command: Some(startup_c.to_string()),
        delay_ms: 0,
    });
    client.wait_view(FRAME_TIMEOUT, "pane C startup_command in view", |view| {
        saved_pane(&view.state, pane_c)
            .is_some_and(|pane| pane.startup_command.as_deref() == Some(startup_c))
    });

    // Poll the debounced state.json until all three panes, argv emptiness and active tab persist.
    wait_saved_state(&paths, "all pane startup commands saved", |state| {
        state.schema_version == STATE_SCHEMA_VERSION
            && state.active_tab().is_some_and(|tab| tab.id == new_tab)
            && saved_pane(state, pane_a).is_some_and(|pane| {
                pane.startup_command.as_deref() == Some(startup_a) && pane.argv.is_empty()
            })
            && saved_pane(state, pane_b).is_some_and(|pane| {
                pane.startup_command.as_deref() == Some(startup_b) && pane.argv.is_empty()
            })
            && saved_pane(state, pane_c).is_some_and(|pane| {
                pane.startup_command.as_deref() == Some(startup_c) && pane.argv.is_empty()
            })
    });

    // Crash the server hard (no flush) and restart on the same config dir.
    server.kill_hard();
    drop(client);

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut restored = TestClient::attach(&paths, 100, 30);
    assert_eq!(
        saved_pane(&restored.view.state, pane_a).and_then(|pane| pane.startup_command.as_deref()),
        Some(startup_a)
    );
    assert_eq!(
        saved_pane(&restored.view.state, pane_b).and_then(|pane| pane.startup_command.as_deref()),
        Some(startup_b)
    );
    assert_eq!(
        saved_pane(&restored.view.state, pane_c).and_then(|pane| pane.startup_command.as_deref()),
        Some(startup_c)
    );
    assert_eq!(
        restored.view.state.active_tab().map(|tab| tab.id),
        Some(new_tab)
    );
    assert_eq!(restored.view.focused, Some(pane_c));

    // The restored active tab (C) runs its command without any key input.
    restored.wait_screen_row(pane_c, "startup_c_ok");

    // The inactive tab has metadata only. Both shells start on its first selection.
    assert_eq!(status_pane(&paths, pane_a).pid, None);
    assert_eq!(status_pane(&paths, pane_b).pid, None);
    let pid_c = status_pane(&paths, pane_c).pid.expect("active shell");
    restored.command(Command::SelectTab { tab: original_tab });
    restored.wait_view(FRAME_TIMEOUT, "select original tab after restore", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.id == original_tab)
    });
    restored.wait_screen_row(pane_a, "startup_a_ok");
    restored.wait_screen_row(pane_b, "startup_b_ok");

    let pid_a = status_pane(&paths, pane_a).pid.expect("pane A shell");
    let pid_b = status_pane(&paths, pane_b).pid.expect("pane B shell");
    restored.command(Command::SelectTab { tab: new_tab });
    restored.wait_view(FRAME_TIMEOUT, "return to tab C", |view| {
        view.state.active_tab().is_some_and(|tab| tab.id == new_tab)
    });
    assert_eq!(status_pane(&paths, pane_c).pid, Some(pid_c));
    restored.command(Command::SelectTab { tab: original_tab });
    restored.wait_view(FRAME_TIMEOUT, "return to tab A/B", |view| {
        view.state
            .active_tab()
            .is_some_and(|tab| tab.id == original_tab)
    });
    assert_eq!(status_pane(&paths, pane_a).pid, Some(pid_a));
    assert_eq!(status_pane(&paths, pane_b).pid, Some(pid_b));

    // After the startup command exits its shell remains interactive at the prompt.
    restored.command(Command::FocusPane { pane: Some(pane_a) });
    restored.wait_view(FRAME_TIMEOUT, "focus pane A after restore", |view| {
        view.focused == Some(pane_a)
    });
    restored.type_text("echo after_restore_ok\n");
    restored.wait_screen_row(pane_a, "after_restore_ok");

    // Clear pane A's command; it is omitted from state.json and B stays untouched.
    restored.command(Command::SetStartupCommand {
        pane: pane_a,
        command: None,
        delay_ms: 0,
    });
    let saved = wait_saved_state(&paths, "pane A startup_command cleared", |state| {
        saved_pane(state, pane_a).is_some_and(|pane| pane.startup_command.is_none())
    });
    assert_eq!(
        saved_pane(&saved, pane_a).and_then(|pane| pane.startup_command.as_deref()),
        None
    );
    assert!(
        saved_pane(&saved, pane_b)
            .is_some_and(|pane| { pane.startup_command.as_deref() == Some(startup_b) }),
        "clearing pane A must not affect pane B"
    );
    let saved_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(paths.state_file()).expect("read state.json"),
    )
    .expect("state.json JSON");
    let pane_json = pane_json_value(&saved_json, pane_a).expect("pane A in state.json");
    assert!(
        pane_json.get("startup_command").is_none(),
        "cleared startup_command must be omitted from state.json: {pane_json}"
    );

    // Crash/restart again: the cleared pane must not replay its old command.
    server.kill_hard();
    drop(restored);

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut after_clear = TestClient::attach(&paths, 100, 30);
    assert!(
        saved_pane(&after_clear.view.state, pane_a)
            .is_some_and(|pane| pane.startup_command.is_none()),
        "cleared startup_command stays cleared after restart"
    );
    after_clear.command(Command::SelectTab { tab: original_tab });
    after_clear.wait_view(
        FRAME_TIMEOUT,
        "select original tab after clearing",
        |view| {
            view.state
                .active_tab()
                .is_some_and(|tab| tab.id == original_tab)
        },
    );
    after_clear.command(Command::FocusPane { pane: Some(pane_a) });
    after_clear.wait_view(FRAME_TIMEOUT, "focus pane A after clearing", |view| {
        view.focused == Some(pane_a)
    });
    after_clear.wait_screen_geometry(pane_a, 38, 25);
    assert!(
        !after_clear.screens[&pane_a].text().contains("startup_a_ok"),
        "cleared startup_command must not run on restore:\n{}",
        after_clear.screens[&pane_a].text()
    );
    after_clear.type_text("echo cleared_probe_ok\n");
    after_clear.wait_screen_row(pane_a, "cleared_probe_ok");
    assert!(
        !after_clear.screens[&pane_a].text().contains("startup_a_ok"),
        "pane A screen must stay free of the cleared startup command:\n{}",
        after_clear.screens[&pane_a].text()
    );

    drop(after_clear);
    server.kill_hard();
}

#[test]
fn restart_shell_preserves_pane_and_can_skip_startup_command_once() {
    let dir = temp_config_dir("fram-restart-shell-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "sidebar_width = 20\n").expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane = client.view.focused.expect("initial pane");
    let pid_before = status_pane(&paths, pane).pid.expect("initial pane pid");
    let startup_marker = "printf 'startup_replay_ok\\n'";

    // Rename the pane and store a startup command that must survive the manual restart unused.
    client.command(Command::RenamePane {
        pane,
        title: Some("keep-pane".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "rename pane before restart", |view| {
        saved_pane(&view.state, pane).is_some_and(|meta| meta.title.as_deref() == Some("keep-pane"))
    });
    client.command(Command::SetStartupCommand {
        pane,
        command: Some(startup_marker.to_string()),
        delay_ms: 0,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "startup command stored before restart",
        |view| {
            saved_pane(&view.state, pane)
                .is_some_and(|meta| meta.startup_command.as_deref() == Some(startup_marker))
        },
    );

    // Track a cwd change through OSC 7 and persist it before the shell is restarted.
    client.type_text("printf '\\033]7;file://host/tmp\\007'\n");
    client.wait_view(FRAME_TIMEOUT, "OSC 7 cwd tracked in view", |view| {
        pane_cwd(&view.state, pane).as_deref() == Some(Path::new("/tmp"))
    });
    wait_saved_state(&paths, "OSC 7 cwd and startup command persisted", |state| {
        pane_cwd(state, pane).as_deref() == Some(Path::new("/tmp"))
            && saved_pane(state, pane).is_some_and(|meta| {
                meta.startup_command.as_deref() == Some(startup_marker)
                    && meta.title.as_deref() == Some("keep-pane")
                    && meta.argv.is_empty()
            })
    });

    // Leave dirty screen output and replace the shell with a long-lived foreground process.
    client.type_text("echo dirty_before_restart\n");
    client.wait_screen_row(pane, "dirty_before_restart");
    client.type_text("echo sleep_started; exec sleep 30\n");
    client.wait_screen_row(pane, "sleep_started");
    assert_eq!(
        status_pane(&paths, pane).pid,
        Some(pid_before),
        "exec replaces the shell in place; runtime pid stays until restart"
    );

    // Restart the shell: a fresh prompt must appear quickly despite the old sleep 30.
    client.command(Command::RestartPane {
        pane,
        skip_startup: true,
    });
    client.type_text("echo restarted_ok\n");
    client.wait_screen_row(pane, "restarted_ok");
    let pid_after = status_pane(&paths, pane).pid.expect("restarted pane pid");
    assert_ne!(
        pid_after, pid_before,
        "RestartPane must replace the pane's shell process"
    );
    assert!(
        !status_pane(&paths, pane).exited,
        "the restarted shell must be alive"
    );

    // The terminal grid is fresh and the stored startup command was not replayed.
    {
        let screen = client.screens.get(&pane).expect("restarted pane screen");
        assert!(
            !screen.text().contains("dirty_before_restart"),
            "RestartPane must start a fresh terminal grid:\n{}",
            screen.text()
        );
        assert!(
            !screen.text().contains("startup_replay_ok"),
            "RestartPane with skip_startup must not replay the stored startup command:\n{}",
            screen.text()
        );
    }

    // Pane identity, focus, metadata and layout are preserved; the fresh shell uses saved cwd.
    assert_eq!(client.view.focused, Some(pane));
    assert_eq!(client.view.layout.panes.len(), 1);
    assert_eq!(client.view.layout.panes[0].pane, pane);
    assert_eq!(
        client
            .view
            .state
            .active_tab()
            .and_then(|tab| tab.active_pane),
        Some(pane)
    );
    {
        let meta = saved_pane(&client.view.state, pane).expect("restarted pane metadata");
        assert_eq!(meta.title.as_deref(), Some("keep-pane"));
        assert_eq!(meta.startup_command.as_deref(), Some(startup_marker));
        assert!(meta.argv.is_empty());
        assert_eq!(meta.cwd.as_path(), Path::new("/tmp"));
    }
    client.type_text("pwd\n");
    let canonical_tmp = std::fs::canonicalize("/tmp")
        .expect("canonical /tmp")
        .display()
        .to_string();
    client.wait_screen_text(pane, &canonical_tmp);

    // A normal restart still runs the saved command after a one-off skip.
    client.command(Command::RestartPane {
        pane,
        skip_startup: false,
    });
    client.wait_screen_row(pane, "startup_replay_ok");
    assert_ne!(status_pane(&paths, pane).pid, Some(pid_after));

    // Detach gracefully (flushes pending state) and assert the persisted metadata is unchanged.
    client.send(ClientMsg::Detach);
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    let saved = wait_saved_state(&paths, "restart metadata persisted unchanged", |state| {
        saved_pane(state, pane).is_some_and(|meta| {
            meta.title.as_deref() == Some("keep-pane")
                && meta.startup_command.as_deref() == Some(startup_marker)
                && meta.argv.is_empty()
                && meta.cwd.as_path() == Path::new("/tmp")
        }) && state
            .active_tab()
            .is_some_and(|tab| tab.active_pane == Some(pane))
    });
    assert_eq!(saved.schema_version, STATE_SCHEMA_VERSION);

    // Hard-kill and restart: the kept startup command now runs in the restored pane.
    server.kill_hard();
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut restored = TestClient::attach(&paths, 100, 30);
    assert_eq!(restored.view.focused, Some(pane));
    {
        let meta = saved_pane(&restored.view.state, pane).expect("restored pane metadata");
        assert_eq!(meta.title.as_deref(), Some("keep-pane"));
        assert_eq!(meta.startup_command.as_deref(), Some(startup_marker));
        assert!(meta.argv.is_empty());
        assert_eq!(meta.cwd.as_path(), Path::new("/tmp"));
    }
    restored.wait_screen_row(pane, "startup_replay_ok");
    let restored_text = restored.screens[&pane].text();
    assert!(
        !restored_text.contains("dirty_before_restart"),
        "restored pane must start with a fresh grid:\n{restored_text}"
    );
    assert!(
        !restored_text.contains("restarted_ok"),
        "restored pane must start with a fresh grid:\n{restored_text}"
    );

    drop(restored);
    server.kill_hard();
}

#[test]
fn explicit_argv_wins_over_startup_command_on_restore() {
    let dir = temp_config_dir("fram-argv-precedence-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    let workdir = dir.path().join("work");
    std::fs::create_dir_all(&workdir).expect("create work directory");

    let (mut state, pane) = PersistedState::single_pane("proj", &workdir, &workdir);
    let argv = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "printf 'argv_precedence_ok\\n'; exec /bin/cat".to_string(),
    ];
    let hidden_startup = "printf 'startup_should_not_run\\n'";
    {
        let meta = state.workspaces[0].tabs[0]
            .panes
            .get_mut(&pane)
            .expect("fixture pane");
        meta.argv = argv.clone();
        meta.startup_command = Some(hidden_startup.to_string());
        meta.startup_command_delay_ms = 600;
    }
    assert_eq!(state.schema_version, STATE_SCHEMA_VERSION);
    std::fs::write(
        paths.state_file(),
        serde_json::to_string(&state).expect("serialize state fixture"),
    )
    .expect("write state fixture");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    assert_eq!(client.view.focused, Some(pane));
    client.wait_screen_row(pane, "argv_precedence_ok");

    // Buggy injection would be echoed by /bin/cat immediately; wait a short drain and check.
    client.drain(Duration::from_millis(500));
    let text = client.screens[&pane].text();
    assert!(
        !text.contains("startup_should_not_run"),
        "explicit argv that starts successfully must suppress the startup command:\n{text}"
    );

    // Flush state on detach and verify the persisted argv/startup_command stayed intact.
    client.send(ClientMsg::Detach);
    match client.conn.recv_until(FRAME_TIMEOUT, |msg| {
        matches!(msg, ServerMsg::Detached { .. })
    }) {
        ServerMsg::Detached { reason } => assert_eq!(reason, DetachReason::ClientRequest),
        other => panic!("expected Detached, got {other:?}"),
    }
    drop(client);
    let saved = wait_saved_state(&paths, "argv precedence state persisted", |state| {
        saved_pane(state, pane).is_some_and(|meta| {
            meta.argv.as_slice() == argv.as_slice()
                && meta.startup_command.as_deref() == Some(hidden_startup)
                && meta.startup_command_delay_ms == 600
        })
    });
    assert_eq!(saved.schema_version, STATE_SCHEMA_VERSION);
    let meta = saved_pane(&saved, pane).expect("persisted pane");
    assert_eq!(meta.argv.as_slice(), argv.as_slice());
    assert_eq!(meta.startup_command.as_deref(), Some(hidden_startup));
    assert_eq!(meta.startup_command_delay_ms, 600);
    server.kill_hard();
}

#[test]
fn startup_command_delay_is_per_pane_and_defaults_to_zero() {
    let dir = temp_config_dir("fram-startup-per-pane-delay-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "sidebar_width = 20\n").expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane_a = client.view.focused.expect("initial pane");
    let startup_a = "printf 'delayed_a_ok\\n'";
    let startup_b = "printf 'delayed_b_ok\\n'";
    let pane_b_delay_ms: u32 = 2_000;

    client.command(Command::SetStartupCommand {
        pane: pane_a,
        command: Some(startup_a.to_string()),
        delay_ms: 0,
    });
    client.wait_view(FRAME_TIMEOUT, "pane A startup command saved", |view| {
        saved_pane(&view.state, pane_a).is_some_and(|pane| {
            pane.startup_command.as_deref() == Some(startup_a) && pane.startup_command_delay_ms == 0
        })
    });

    client.command(Command::SplitPane {
        pane: Some(pane_a),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split pane for delayed B", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane_a)
    });
    let pane_b = client.view.focused.expect("split pane");
    client.command(Command::SetStartupCommand {
        pane: pane_b,
        command: Some(startup_b.to_string()),
        delay_ms: pane_b_delay_ms,
    });
    let saved = wait_saved_state(&paths, "different per-pane delays saved", |state| {
        saved_pane(state, pane_a).is_some_and(|pane| {
            pane.startup_command.as_deref() == Some(startup_a) && pane.startup_command_delay_ms == 0
        }) && saved_pane(state, pane_b).is_some_and(|pane| {
            pane.startup_command.as_deref() == Some(startup_b)
                && pane.startup_command_delay_ms == pane_b_delay_ms
        })
    });
    assert_eq!(
        saved_pane(&saved, pane_a)
            .expect("pane A")
            .startup_command_delay_ms,
        0
    );
    let saved_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(paths.state_file()).expect("read state.json"),
    )
    .expect("state.json JSON");
    let pane_a_json = pane_json_value(&saved_json, pane_a).expect("pane A in state.json");
    let pane_b_json = pane_json_value(&saved_json, pane_b).expect("pane B in state.json");
    assert!(
        pane_a_json.get("startup_command_delay_ms").is_none(),
        "zero delay is omitted from state.json: {pane_a_json}"
    );
    assert_eq!(
        pane_b_json
            .get("startup_command_delay_ms")
            .and_then(serde_json::Value::as_u64),
        Some(u64::from(pane_b_delay_ms))
    );

    // Hard-kill and restore: A's default-zero command runs promptly while B waits its delay.
    server.kill_hard();
    drop(client);
    let started = Instant::now();
    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut restored = TestClient::attach(&paths, 100, 30);
    assert_eq!(
        saved_pane(&restored.view.state, pane_a).map(|pane| pane.startup_command_delay_ms),
        Some(0)
    );
    assert_eq!(
        saved_pane(&restored.view.state, pane_b).map(|pane| pane.startup_command_delay_ms),
        Some(pane_b_delay_ms)
    );

    restored.wait_screen_row(pane_a, "delayed_a_ok");
    assert!(
        !restored.screens[&pane_b].text().contains("delayed_b_ok"),
        "pane B must wait for its own delay:\n{}",
        restored.screens[&pane_b].text()
    );
    restored.wait_screen_row(pane_b, "delayed_b_ok");
    assert!(
        started.elapsed() >= Duration::from_millis(u64::from(pane_b_delay_ms)),
        "pane B startup command ran before its per-pane delay elapsed: {:?}",
        started.elapsed()
    );

    drop(restored);
    server.kill_hard();
}

#[test]
fn m5_floating_top_border_and_title_publish_active_drag_views() {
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
    let anchor = client.view.focused.expect("anchor pane");

    client.command(Command::NewFloating {
        workspace: None,
        at: Some(Pos { x: 40, y: 10 }),
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "floating pane at click", |view| {
        view.focused.is_some_and(|pane| pane != anchor)
            && floating_entry(view, view.focused.expect("focused"))
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (20, 8, 56, 18))
            && view.layout.active_drag.is_none()
    });
    let floating = client.view.focused.expect("floating pane");
    let outer = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == floating)
        .expect("floating layout")
        .outer;
    assert_eq!(outer, Rect::new(40, 10, 56, 18));
    let title_span =
        fram::layout::pane_title_span(outer, i18n::t(Lang::En, "pane.default_title"), None)
            .expect("floating title span");
    let non_title_col = outer.x + 10;
    assert!(!title_span.contains(non_title_col, outer.y));

    // Non-title top border publishes the top-edge resize drag before any geometry change.
    let top_edges = edge_mask(&[Edge::Top]);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        non_title_col,
        outer.y,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "floating top border publishes resize drag",
        |view| {
            view.layout.active_drag
                == Some(ActiveDrag::FloatingResize {
                    pane: floating,
                    edges: top_edges,
                })
                && floating_entry(view, floating)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (20, 8, 56, 18))
        },
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        non_title_col,
        outer.y - 2,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "floating top border resizes upward",
        |view| {
            view.layout.active_drag
                == Some(ActiveDrag::FloatingResize {
                    pane: floating,
                    edges: top_edges,
                })
                && floating_entry(view, floating)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (20, 6, 56, 20))
                && view.layout.panes.iter().any(|pane| {
                    pane.pane == floating
                        && pane.floating
                        && pane.outer == Rect::new(40, 8, 56, 20)
                        && pane.outer.bottom() == outer.bottom()
                })
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        non_title_col,
        outer.y - 2,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "floating resize release clears drag",
        |view| {
            view.layout.active_drag.is_none()
                && floating_entry(view, floating)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (20, 6, 56, 20))
        },
    );

    // A title press with no geometry change still publishes and clears the active drag.
    let outer = client
        .view
        .layout
        .panes
        .iter()
        .find(|pane| pane.pane == floating)
        .expect("resized floating layout")
        .outer;
    let (title_col, title_row) = (outer.x + 2, outer.y);
    let before = floating_entry(&client.view, floating).expect("floating entry");
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "floating title press publishes pane title drag",
        |view| {
            view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: floating })
                && floating_entry(view, floating).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h) == (before.x, before.y, before.w, before.h)
                })
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "floating title release clears drag",
        |view| {
            view.layout.active_drag.is_none()
                && floating_entry(view, floating).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h) == (before.x, before.y, before.w, before.h)
                })
        },
    );
}

#[test]
fn m5_diagonal_divider_junction_publishes_all_active_drag_targets() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "first split for junction", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let right = client.view.focused.expect("right pane");
    client.command(Command::SplitPane {
        pane: Some(right),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "nested split for junction", |view| {
        view.layout.panes.len() == 3 && view.layout.dividers.len() == 2
    });

    let layout = &client.view.layout;
    let column = layout
        .dividers
        .iter()
        .find(|divider| divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![]))
        .cloned()
        .expect("root column divider");
    let row = layout
        .dividers
        .iter()
        .find(|divider| divider.axis == Axis::Vertical)
        .cloned()
        .expect("nested row divider");
    let intersection_col = (column.band.x..column.band.right())
        .find(|col| row.band.contains(*col, row.band.y))
        .expect("column band overlapping nested row band");
    let intersection_row = row.band.y;
    let column_target = DividerTarget {
        path: column.path.clone(),
        axis: column.axis,
    };
    let row_target = DividerTarget {
        path: row.path.clone(),
        axis: row.axis,
    };
    let expected = ActiveDrag::DividerJunction {
        dividers: vec![column_target, row_target],
    };

    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        intersection_col,
        intersection_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "junction press publishes all incident divider targets",
        |view| view.layout.active_drag == Some(expected.clone()),
    );
    let workspace = client.view.layout.workspace;
    let target_col = workspace.x + 20;
    let target_row = workspace.y + 10;
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        target_col,
        target_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "junction drag updates all ratios and keeps active drag",
        |view| {
            view.layout.active_drag == Some(expected.clone())
                && view.state.active_tab().is_some_and(|tab| match &tab.root {
                    SplitNode::Split { ratio, second, .. } => {
                        *ratio != fram::model::RATIO_EVEN
                            && matches!(
                                &**second,
                                SplitNode::Split { ratio, .. } if *ratio != fram::model::RATIO_EVEN
                            )
                    }
                    _ => false,
                })
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        target_col,
        target_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "junction release clears active drag",
        |view| view.layout.active_drag.is_none(),
    );
}

#[test]
fn m5_four_pane_junction_publishes_all_three_active_drag_targets() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "first split for 2x2 junction", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let right = client.view.focused.expect("right pane");
    client.command(Command::SplitPane {
        pane: Some(right),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Vertical,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "aligned 2x2 layout", |view| {
        view.layout.panes.len() == 4 && view.layout.dividers.len() == 3
    });

    let layout = &client.view.layout;
    let column = layout
        .dividers
        .iter()
        .find(|divider| divider.axis == Axis::Horizontal && divider.path == SplitPath(vec![]))
        .cloned()
        .expect("root horizontal divider");
    let left_row = layout
        .dividers
        .iter()
        .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![false]))
        .cloned()
        .expect("left vertical divider");
    let right_row = layout
        .dividers
        .iter()
        .find(|divider| divider.axis == Axis::Vertical && divider.path == SplitPath(vec![true]))
        .cloned()
        .expect("right vertical divider");
    let center_col = (column.band.x..column.band.right())
        .find(|col| left_row.band.contains(*col, left_row.band.y))
        .expect("column band overlapping left vertical band");
    let center_row = left_row.band.y;
    let expected = ActiveDrag::DividerJunction {
        dividers: vec![
            DividerTarget {
                path: column.path.clone(),
                axis: column.axis,
            },
            DividerTarget {
                path: left_row.path.clone(),
                axis: left_row.axis,
            },
            DividerTarget {
                path: right_row.path.clone(),
                axis: right_row.axis,
            },
        ],
    };
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        center_col,
        center_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "2x2 center press publishes all three divider targets",
        |view| view.layout.active_drag == Some(expected.clone()),
    );
    let workspace = client.view.layout.workspace;
    let target_col = workspace.x + 20;
    let target_row = workspace.y + 10;
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        target_col,
        target_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "2x2 junction drag updates all three ratios",
        |view| {
            view.layout.active_drag == Some(expected.clone())
                && view.state.active_tab().is_some_and(|tab| match &tab.root {
                    SplitNode::Split {
                        ratio,
                        first,
                        second,
                        ..
                    } => {
                        *ratio != fram::model::RATIO_EVEN
                            && matches!(
                                &**first,
                                SplitNode::Split { ratio, .. } if *ratio != fram::model::RATIO_EVEN
                            )
                            && matches!(
                                &**second,
                                SplitNode::Split { ratio, .. } if *ratio != fram::model::RATIO_EVEN
                            )
                    }
                    _ => false,
                })
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        target_col,
        target_row,
    );
    client.wait_view(FRAME_TIMEOUT, "2x2 junction release clears drag", |view| {
        view.layout.active_drag.is_none()
    });
}

#[test]
fn m6_floating_dock_reaches_outside_right_and_wraps_negative_coordinates() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before signed docking", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for signed docking", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    // A pointer beyond the screen's right edge still selects and docks Right.
    let right_preview = DockPreview {
        edge: Edge::Right,
        rect: Rect::new(60, 2, 40, 27),
        panes: vec![preview_pane(anchor, Rect::new(20, 2, 40, 27))],
    };
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 105, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "outside-right pointer previews workspace right",
        |view| {
            floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (83, 8, 56, 18))
                && pane_frame(view, pane0) == SignedRect::new(103, 10, 56, 18)
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && pane.outer.is_empty())
                && view.layout.dock_preview.as_ref() == Some(&right_preview)
        },
    );
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 105, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "ctrl release outside right docks right",
        |view| {
            view.layout.dock_preview.is_none()
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.is_empty()
                        && tab.root
                            == SplitNode::Split {
                                axis: Axis::Horizontal,
                                ratio: 500,
                                first: Box::new(SplitNode::leaf(anchor)),
                                second: Box::new(SplitNode::leaf(pane0)),
                            }
                })
                && view.layout.panes.iter().all(|pane| !pane.floating)
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && pane.outer == right_preview.rect)
        },
    );

    // Wrapped negative wire coordinates select Left and Top and stay unreachable by clamping.
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 40, y: 10 }),
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "pane0 floating for wrapped docking",
        |view| {
            view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(40, 10, 56, 18), 1)]
        },
    );
    let left_preview = DockPreview {
        edge: Edge::Left,
        rect: Rect::new(20, 2, 40, 27),
        panes: vec![preview_pane(anchor, Rect::new(60, 2, 40, 27))],
    };
    let (grab_col, grab_row) = pane_title_cell(&client.view, pane0);
    let wrapped = wire_coord(-1);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        grab_col,
        grab_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), wrapped, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "wrapped negative col previews left",
        |view| {
            floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (-23, 8, 56, 18))
                && view.layout.dock_preview.as_ref() == Some(&left_preview)
        },
    );
    let top_preview = DockPreview {
        edge: Edge::Top,
        rect: Rect::new(20, 2, 80, 13),
        panes: vec![preview_pane(anchor, Rect::new(20, 15, 80, 14))],
    };
    client.mouse_ctrl(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        grab_col,
        wrapped,
    );
    client.wait_view(FRAME_TIMEOUT, "wrapped negative row previews top", |view| {
        floating_entry(view, pane0)
            .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (20, -3, 56, 18))
            && view.layout.dock_preview.as_ref() == Some(&top_preview)
    });
    client.mouse_ctrl(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        grab_col,
        wrapped,
    );
    client.wait_view(FRAME_TIMEOUT, "wrapped ctrl release docks top", |view| {
        view.layout.dock_preview.is_none()
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.is_empty()
                    && tab.root
                        == SplitNode::Split {
                            axis: Axis::Vertical,
                            ratio: 500,
                            first: Box::new(SplitNode::leaf(pane0)),
                            second: Box::new(SplitNode::leaf(anchor)),
                        }
            })
            && view.layout.panes.iter().all(|pane| !pane.floating)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == pane0 && pane.outer == top_preview.rect)
            && view
                .layout
                .panes
                .iter()
                .any(|pane| pane.pane == anchor && pane.outer == Rect::new(20, 15, 80, 14))
    });
}

#[test]
fn m6_floating_partial_drag_persists_and_ctrl_resize_snaps_inside() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before partial drag", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating for partial drag", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });

    let (title_col, title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(MouseKindDto::Drag, Some(MouseButtonDto::Left), 10, 10);
    client.wait_view(
        FRAME_TIMEOUT,
        "partial outside drag keeps signed frame",
        |view| {
            view.layout.dock_preview.is_none()
                && view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: pane0 })
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (-12, 8, 56, 18))
                && pane_frame(view, pane0) == SignedRect::new(8, 10, 56, 18)
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 10, 44, 18), 1)]
        },
    );
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), 10, 10);
    client.wait_view(FRAME_TIMEOUT, "partial release stays floating", |view| {
        view.layout.active_drag.is_none()
            && view.layout.dock_preview.is_none()
            && view.focused == Some(pane0)
            && view.state.active_tab().is_some_and(|tab| {
                tab.is_floating(pane0)
                    && tab.floating.len() == 1
                    && tab.root == SplitNode::leaf(anchor)
                    && !tab.floating[0].minimized
            })
            && floating_entry(view, pane0).is_some_and(|entry| {
                (entry.x, entry.y, entry.w, entry.h, entry.minimized) == (-12, 8, 56, 18, false)
            })
            && pane_frame(view, pane0) == SignedRect::new(8, 10, 56, 18)
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 10, 44, 18), 1)]
            && view.layout.minimized_panes.is_empty()
    });

    sleep_until(
        Instant::now() + Duration::from_secs(6),
        || {
            read_saved_state(&paths)
                .and_then(|state| {
                    state.active_tab().and_then(|tab| {
                        tab.floating
                            .iter()
                            .find(|entry| entry.pane == pane0)
                            .map(|entry| (entry.x, entry.y, entry.w, entry.h, entry.minimized))
                    })
                })
                .is_some_and(|geometry| geometry == (-12, 8, 56, 18, false))
        },
        "state.json records the partially offscreen floating geometry",
    );

    // Holding Ctrl while resizing the visible top border snaps the pane inside and never
    // previews or docks.
    let top_edges = edge_mask(&[Edge::Top]);
    client.mouse_ctrl(MouseKindDto::Down, Some(MouseButtonDto::Left), 25, 10);
    client.wait_view(FRAME_TIMEOUT, "ctrl border press starts resize", |view| {
        view.layout.dock_preview.is_none()
            && view.layout.active_drag
                == Some(ActiveDrag::FloatingResize {
                    pane: pane0,
                    edges: top_edges,
                })
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (-12, 8, 56, 18))
    });
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 25, 8);
    client.wait_view(FRAME_TIMEOUT, "ctrl resize snaps pane inside", |view| {
        view.layout.dock_preview.is_none()
            && view.layout.active_drag
                == Some(ActiveDrag::FloatingResize {
                    pane: pane0,
                    edges: top_edges,
                })
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 6, 56, 20))
            && view.layout.panes.iter().any(|pane| {
                pane.pane == pane0
                    && pane.floating
                    && pane.frame.is_none()
                    && pane.outer == Rect::new(20, 8, 56, 20)
            })
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 25, 8);
    client.wait_view(
        FRAME_TIMEOUT,
        "ctrl resize release keeps floating",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.iter().any(|entry| {
                            !entry.minimized
                                && (entry.x, entry.y, entry.w, entry.h) == (0, 6, 56, 20)
                        })
                })
                && pane_frame(view, pane0) == SignedRect::new(20, 8, 56, 20)
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 8, 56, 20), 1)]
                && view.layout.minimized_panes.is_empty()
        },
    );
}

#[test]
fn m6_floating_outside_release_minimizes_and_chip_restore_clamps_inside() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before offscreen release", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "pane0 floating for offscreen release",
        |view| {
            view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
        },
    );

    // Moving the frame so its right edge only touches the workspace's left boundary counts as
    // fully outside; releasing without Ctrl auto-minimizes and preserves the geometry.
    let outside_col = wire_coord(-34);
    let (title_col, title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        outside_col,
        title_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "fully outside drag keeps frame while held",
        |view| {
            view.layout.active_drag == Some(ActiveDrag::PaneTitle { pane: pane0 })
                && floating_entry(view, pane0).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h, entry.minimized) == (-56, 0, 56, 18, false)
                })
                && pane_frame(view, pane0) == SignedRect::new(-36, 2, 56, 18)
                && view
                    .layout
                    .panes
                    .iter()
                    .any(|pane| pane.pane == pane0 && pane.outer.is_empty())
                && view.layout.minimized_panes.is_empty()
        },
    );
    client.mouse(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        outside_col,
        title_row,
    );
    client.wait_view(FRAME_TIMEOUT, "outside release auto-minimizes", |view| {
        view.layout.active_drag.is_none()
            && view.focused == Some(anchor)
            && view.state.active_tab().is_some_and(|tab| {
                tab.floating.len() == 1
                    && tab.floating[0].pane == pane0
                    && tab.floating[0].minimized
                    && (
                        tab.floating[0].x,
                        tab.floating[0].y,
                        tab.floating[0].w,
                        tab.floating[0].h,
                    ) == (-56, 0, 56, 18)
                    && tab.root == SplitNode::leaf(anchor)
            })
            && view.layout.panes.iter().all(|pane| pane.pane != pane0)
            && view.layout.minimized_panes.len() == 1
            && view.layout.minimized_panes[0].pane == pane0
            && floating_layouts(view).is_empty()
    });

    // Clicking the chip restores the pane clamped back inside the workspace.
    let chip = client.view.layout.minimized_panes[0].rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        chip.x,
        chip.y,
    );
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), chip.x, chip.y);
    client.wait_view(
        FRAME_TIMEOUT,
        "chip restore clamps inside workspace",
        |view| {
            view.layout.active_drag.is_none()
                && view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.iter().all(|entry| !entry.minimized)
                        && tab
                            .floating
                            .iter()
                            .find(|entry| entry.pane == pane0)
                            .is_some_and(|entry| {
                                (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18)
                            })
                })
                && view.layout.minimized_panes.is_empty()
                && view.layout.panes.iter().any(|pane| {
                    pane.pane == pane0
                        && pane.floating
                        && pane.frame.is_none()
                        && pane.outer == Rect::new(20, 2, 56, 18)
                })
        },
    );

    // Releasing with Ctrl still held but no stored candidate also auto-minimizes.
    let (title_col, title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse(
        MouseKindDto::Drag,
        Some(MouseButtonDto::Left),
        outside_col,
        title_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "plain outside drag has no candidate",
        |view| {
            view.layout.dock_preview.is_none()
                && floating_entry(view, pane0).is_some_and(|entry| {
                    (entry.x, entry.y, entry.w, entry.h, entry.minimized) == (-56, 0, 56, 18, false)
                })
        },
    );
    client.mouse_ctrl(
        MouseKindDto::Up,
        Some(MouseButtonDto::Left),
        outside_col,
        title_row,
    );
    client.wait_view(
        FRAME_TIMEOUT,
        "ctrl release without candidate minimizes",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.focused == Some(anchor)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1
                        && tab.floating[0].pane == pane0
                        && tab.floating[0].minimized
                        && (
                            tab.floating[0].x,
                            tab.floating[0].y,
                            tab.floating[0].w,
                            tab.floating[0].h,
                        ) == (-56, 0, 56, 18)
                })
                && view.layout.panes.iter().all(|pane| pane.pane != pane0)
                && view
                    .layout
                    .minimized_panes
                    .iter()
                    .any(|item| item.pane == pane0)
        },
    );
}

#[test]
fn m6_floating_terminal_resize_auto_minimizes_and_chip_restores_clamped() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before resize auto-minimize", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 90, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 floating near right edge", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(44, 10, 56, 18), 1)]
    });

    client.send(ClientMsg::Resize { cols: 40, rows: 30 });
    client.wait_view(
        FRAME_TIMEOUT,
        "terminal resize auto-minimizes newly offscreen floating pane",
        |view| {
            view.layout.workspace == Rect::new(20, 2, 20, 27)
                && view.focused == Some(anchor)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1
                        && tab.floating[0].pane == pane0
                        && tab.floating[0].minimized
                        && (
                            tab.floating[0].x,
                            tab.floating[0].y,
                            tab.floating[0].w,
                            tab.floating[0].h,
                        ) == (24, 8, 56, 18)
                        && tab.root == SplitNode::leaf(anchor)
                })
                && view.layout.panes.len() == 1
                && view.layout.panes[0].pane == anchor
                && !view.layout.panes[0].floating
                && view.layout.minimized_panes.len() == 1
                && view.layout.minimized_panes[0].pane == pane0
        },
    );

    let chip = client.view.layout.minimized_panes[0].rect;
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        chip.x,
        chip.y,
    );
    client.mouse(MouseKindDto::Up, Some(MouseButtonDto::Left), chip.x, chip.y);
    client.wait_view(
        FRAME_TIMEOUT,
        "chip restore clamps into resized workspace",
        |view| {
            view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.is_floating(pane0)
                        && tab.floating.iter().all(|entry| !entry.minimized)
                        && tab
                            .floating
                            .iter()
                            .find(|entry| entry.pane == pane0)
                            .is_some_and(|entry| {
                                (entry.x, entry.y, entry.w, entry.h) == (0, 8, 56, 18)
                            })
                })
                && view.layout.minimized_panes.is_empty()
                && view.layout.panes.iter().any(|pane| {
                    pane.pane == pane0
                        && pane.floating
                        && pane.frame.is_none()
                        && pane.outer == Rect::new(20, 10, 20, 18)
                })
        },
    );
}

#[test]
fn m6_saved_offscreen_floating_pane_auto_minimizes_on_attach() {
    let dir = temp_config_dir("fram-m6-attach-minimize-");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    paths.ensure_dirs().expect("create config dirs");
    std::fs::write(paths.config_file(), "sidebar_width = 20\n").expect("write config");

    let mut server = ServerChild::spawn(&paths);
    server.wait_ready();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before saved offscreen pane", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: Some(Pos { x: 90, y: 10 }),
    });
    client.wait_view(FRAME_TIMEOUT, "pane0 saved near right edge", |view| {
        view.focused == Some(pane0)
            && view
                .state
                .active_tab()
                .is_some_and(|tab| tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor))
            && floating_layouts(view) == vec![(pane0, Rect::new(44, 10, 56, 18), 1)]
    });
    sleep_until(
        Instant::now() + Duration::from_secs(6),
        || {
            read_saved_state(&paths)
                .and_then(|state| {
                    state.active_tab().and_then(|tab| {
                        tab.floating
                            .iter()
                            .find(|entry| entry.pane == pane0)
                            .map(|entry| (entry.x, entry.y, entry.w, entry.h))
                    })
                })
                .is_some_and(|geometry| geometry == (24, 8, 56, 18))
        },
        "state.json records inside floating geometry at the wide screen",
    );
    server.kill_hard();
    drop(client);

    // Reattaching at a much narrower screen puts the saved frame fully outside the visible
    // workspace, so the attach layout sync auto-minimizes it while keeping its geometry.
    let server2 = ServerChild::spawn(&paths);
    server2.wait_ready();
    let mut client2 = TestClient::attach(&paths, 40, 30);
    client2.wait_view(
        FRAME_TIMEOUT,
        "reattach auto-minimizes saved offscreen floating pane",
        |view| {
            view.layout.workspace == Rect::new(20, 2, 20, 27)
                && view.focused == Some(anchor)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1
                        && tab.floating[0].pane == pane0
                        && tab.floating[0].minimized
                        && (
                            tab.floating[0].x,
                            tab.floating[0].y,
                            tab.floating[0].w,
                            tab.floating[0].h,
                        ) == (24, 8, 56, 18)
                        && tab.root == SplitNode::leaf(anchor)
                })
                && view.layout.panes.iter().all(|pane| pane.pane != pane0)
                && view.layout.minimized_panes.len() == 1
                && view.layout.minimized_panes[0].pane == pane0
        },
    );
}

#[test]
fn m6_zoomed_floating_drag_and_border_resize_are_suppressed() {
    let server = TestServer::start_with_config("sidebar_width = 20\n");
    let paths = server.paths.clone();
    let mut client = TestClient::attach(&paths, 100, 30);
    let pane0 = client.view.focused.expect("initial pane");
    client.command(Command::SplitPane {
        pane: Some(pane0),
        axis: Axis::Horizontal,
        cwd: None,
    });
    client.wait_view(FRAME_TIMEOUT, "split before zoomed suppression", |view| {
        view.layout.panes.len() == 2 && view.focused.is_some_and(|pane| pane != pane0)
    });
    let anchor = client.view.focused.expect("anchor pane");
    client.command(Command::MakeFloating {
        pane: pane0,
        at: None,
    });
    client.wait_view(
        FRAME_TIMEOUT,
        "pane0 floating before zoom suppression",
        |view| {
            view.focused == Some(pane0)
                && view.state.active_tab().is_some_and(|tab| {
                    tab.floating.len() == 1 && tab.root == SplitNode::leaf(anchor)
                })
                && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
        },
    );
    client.command(Command::ZoomPane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "floating pane zoomed", |view| {
        view.layout.zoomed_pane == Some(pane0)
            && view.focused == Some(pane0)
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == pane0
            && view.layout.panes[0].floating
            && view.layout.panes[0].outer == view.layout.workspace
    });

    let tab = client.view.state.active_tab().expect("active tab").id;
    let (title_col, title_row) = pane_title_cell(&client.view, pane0);
    client.mouse(
        MouseKindDto::Down,
        Some(MouseButtonDto::Left),
        title_col,
        title_row,
    );
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 105, 26);
    client.command(Command::RenameTab {
        tab,
        title: Some("zoom drag barrier".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "zoomed ctrl drag moves nothing", |view| {
        view.state.active_tab().and_then(|tab| tab.title.as_deref()) == Some("zoom drag barrier")
            && view.layout.dock_preview.is_none()
            && view.layout.zoomed_pane == Some(pane0)
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18))
    });
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 105, 26);
    client.wait_view(
        FRAME_TIMEOUT,
        "zoomed ctrl drag release clears drag",
        |view| {
            view.layout.active_drag.is_none()
                && view.layout.dock_preview.is_none()
                && view.layout.zoomed_pane == Some(pane0)
                && floating_entry(view, pane0)
                    .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18))
        },
    );

    // Pressing and dragging the zoomed right border never starts a resize or changes geometry.
    client.mouse_ctrl(MouseKindDto::Down, Some(MouseButtonDto::Left), 99, 10);
    client.mouse_ctrl(MouseKindDto::Drag, Some(MouseButtonDto::Left), 80, 10);
    client.mouse_ctrl(MouseKindDto::Up, Some(MouseButtonDto::Left), 80, 10);
    client.command(Command::RenameTab {
        tab,
        title: Some("zoom resize barrier".to_string()),
    });
    client.wait_view(FRAME_TIMEOUT, "zoomed border drag is a no-op", |view| {
        view.state.active_tab().and_then(|tab| tab.title.as_deref()) == Some("zoom resize barrier")
            && view.layout.active_drag.is_none()
            && view.layout.dock_preview.is_none()
            && view.layout.zoomed_pane == Some(pane0)
            && floating_entry(view, pane0)
                .is_some_and(|entry| (entry.x, entry.y, entry.w, entry.h) == (0, 0, 56, 18))
            && view.layout.panes.len() == 1
            && view.layout.panes[0].pane == pane0
    });
    client.command(Command::ZoomPane { pane: pane0 });
    client.wait_view(FRAME_TIMEOUT, "unzoom after suppressed gestures", |view| {
        view.layout.zoomed_pane.is_none()
            && view.layout.dock_preview.is_none()
            && view.state.active_tab().is_some_and(|tab| {
                tab.is_floating(pane0) && tab.floating.iter().all(|entry| !entry.minimized)
            })
            && floating_layouts(view) == vec![(pane0, Rect::new(20, 2, 56, 18), 1)]
    });
}
