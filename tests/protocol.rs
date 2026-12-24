//! Protocol framing and wire-format tests (sync + async).

use std::io::BufReader;
use std::path::Path;

use fram::config::{Config, Lang, OnClose};
use fram::model::{
    Axis, Dir, Edge, FloatingPane, Pane, PersistedState, Pos, SplitNode, Tab, Workspace,
};
use fram::protocol::*;

fn hello(kind: ClientKind) -> Hello {
    Hello {
        protocol: PROTOCOL_VERSION,
        version: "0.1.0".to_string(),
        pid: 4242,
        kind,
    }
}

fn sample_snapshot() -> Snapshot {
    let (state, pane_id) =
        PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
    let config = Config {
        language: Lang::Ru,
        default_shell: "/bin/zsh".to_string(),
        prefix: "C-a".to_string(),
        min_pane_width: 24,
        min_pane_height: 6,
        sidebar_width: 30,
        floating_width: None,
        floating_height: None,
        show_paths: true,
        auto_focus: false,
        translate_hotkeys: false,
        text_color: "#00ffcc".to_string(),
        border_color: "darkgray".to_string(),
        accent_color: "#ff8800".to_string(),
        on_close: OnClose::Quit,
        cursor_style: Default::default(),
        border_style: Default::default(),
    };
    let layout = fram::layout::compute_layout(&state, &config, 100, 30);
    let view = SessionView {
        config,
        config_warning: Some("example warning".to_string()),
        state,
        runtime: vec![PaneRuntimeView {
            pane: pane_id,
            osc_title: Some("vim".to_string()),
            exited: Some(ExitInfo {
                code: Some(0),
                signal: None,
            }),
        }],
        running_workspaces: Vec::new(),
        focused: Some(pane_id),
        layout,
    };
    let cells: Vec<CellWire> = vec![
        CellWire("a".to_string(), 0x00D4D4D4, 0x001C1C1C, ATTR_BOLD),
        CellWire(String::new(), 0x00D4D4D4, 0x001C1C1C, 0),
        CellWire(
            "中".to_string(),
            0x00FF0000,
            0x00000000,
            ATTR_UNDERLINE | ATTR_ITALIC,
        ),
    ];
    let delta = PaneDelta {
        pane: pane_id,
        rev: 1,
        cols: 3,
        rows: 1,
        body: DeltaBody::Full {
            lines: vec![LineView { cells }],
        },
        cursor: CursorView {
            row: 0,
            col: 2,
            visible: true,
            shape: CursorShapeView::Beam,
        },
        modes: PaneModes {
            mouse_reporting: MouseReporting::Drag,
            mouse_sgr: true,
            mouse_utf8: false,
            alt_screen: true,
            bracketed_paste: true,
            app_cursor: true,
            alternate_scroll: false,
            focus_events: true,
        },
        display_offset: 0,
    };
    Snapshot {
        view,
        panes: vec![delta],
    }
}

fn sample_status() -> StatusInfo {
    StatusInfo {
        pid: 77,
        version: "0.1.0".to_string(),
        protocol: PROTOCOL_VERSION,
        uptime_secs: 12,
        attached: Some(AttachedInfo {
            pid: 88,
            cols: 100,
            rows: 30,
            version: "0.1.0".to_string(),
        }),
        workspaces: vec![WorkspaceStatus {
            name: "proj".to_string(),
            path: "/work/proj".to_string(),
            active: true,
            active_tab: Some("main".to_string()),
            tabs: 2,
            panes: vec![PaneStatus {
                id: 3,
                title: "Shell".to_string(),
                cwd: "/work/proj".to_string(),
                floating: false,
                exited: false,
                pid: Some(1234),
            }],
        }],
        state_path: "/home/u/.config/fram/state.json".to_string(),
        log_dir: "/home/u/.config/fram/logs".to_string(),
    }
}

fn sample_client_messages() -> Vec<ClientMsg> {
    let mods = Mods {
        shift: true,
        super_key: true,
        ..Mods::default()
    };

    vec![
        ClientMsg::Hello(hello(ClientKind::Attach { cols: 80, rows: 24 })),
        ClientMsg::Hello(hello(ClientKind::Status)),
        ClientMsg::Hello(hello(ClientKind::Kill)),
        ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::Char('a'),
            mods,
        })),
        ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::F(12),
            mods: Mods::default(),
        })),
        ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::PageDown,
            mods: Mods {
                ctrl: true,
                alt: true,
                ..Mods::default()
            },
        })),
        ClientMsg::Input(InputEvent::Key(KeyChord {
            code: KeyCodeDto::Unknown,
            mods: Mods::default(),
        })),
        ClientMsg::Input(InputEvent::Mouse(MouseInput {
            kind: MouseKindDto::WheelUp,
            button: Some(MouseButtonDto::Left),
            col: 10,
            row: 5,
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        })),
        ClientMsg::Input(InputEvent::Focus { focused: false }),
        ClientMsg::Resize {
            cols: 132,
            rows: 43,
        },
        ClientMsg::Command(Command::AddWorkspace {
            name: Some("proj".to_string()),
            path: "/work/proj".to_string(),
        }),
        ClientMsg::Command(Command::RemoveWorkspace { workspace: 1 }),
        ClientMsg::Command(Command::RenameWorkspace {
            workspace: 1,
            name: "renamed".to_string(),
        }),
        ClientMsg::Command(Command::SelectWorkspace { workspace: 1 }),
        ClientMsg::Command(Command::MoveWorkspace {
            workspace: 1,
            dir: Dir::Up,
        }),
        ClientMsg::Command(Command::StopWorkspaceSessions { workspace: 1 }),
        ClientMsg::Command(Command::NewTab {
            workspace: None,
            cwd: Some("/tmp".to_string()),
        }),
        ClientMsg::Command(Command::CloseTab { tab: 2 }),
        ClientMsg::Command(Command::SelectTab { tab: 2 }),
        ClientMsg::Command(Command::RenameTab {
            tab: 2,
            title: Some("logs".to_string()),
        }),
        ClientMsg::Command(Command::MoveTab {
            tab: 2,
            dir: Dir::Left,
        }),
        ClientMsg::Command(Command::SplitPane {
            pane: Some(3),
            axis: Axis::Vertical,
            cwd: None,
        }),
        ClientMsg::Command(Command::ClosePane { pane: 3 }),
        ClientMsg::Command(Command::FocusPane { pane: None }),
        ClientMsg::Command(Command::FocusDir { dir: Dir::Left }),
        ClientMsg::Command(Command::RenamePane {
            pane: 3,
            title: Some("editor".to_string()),
        }),
        ClientMsg::Command(Command::SetStartupCommand {
            pane: 3,
            command: Some("npm run dev".to_string()),
            delay_ms: 0,
        }),
        ClientMsg::Command(Command::SetStartupCommand {
            pane: 3,
            command: Some("npm run dev".to_string()),
            delay_ms: 1200,
        }),
        ClientMsg::Command(Command::SetStartupCommand {
            pane: 3,
            command: None,
            delay_ms: 0,
        }),
        ClientMsg::Command(Command::RestartPane {
            pane: 3,
            skip_startup: false,
        }),
        ClientMsg::Command(Command::NewFloating {
            workspace: Some(1),
            at: Some(Pos { x: 4, y: 6 }),
            cwd: None,
        }),
        ClientMsg::Command(Command::MakeFloating {
            pane: 3,
            at: Some(Pos { x: 1, y: 2 }),
        }),
        ClientMsg::Command(Command::TileBack {
            pane: 3,
            zone: Some(Edge::Left),
        }),
        ClientMsg::Command(Command::ZoomPane { pane: 3 }),
        ClientMsg::Command(Command::SetFloatingMinimized {
            pane: 3,
            minimized: true,
        }),
        ClientMsg::Command(Command::SetFloatingMinimized {
            pane: 3,
            minimized: false,
        }),
        ClientMsg::Command(Command::Detach),
        ClientMsg::Command(Command::Quit),
        ClientMsg::SetConfig(Box::default()),
        ClientMsg::ResyncPane { pane: 3 },
        ClientMsg::Detach,
    ]
}

fn sample_server_messages() -> Vec<ServerMsg> {
    vec![
        ServerMsg::Welcome {
            protocol: PROTOCOL_VERSION,
            version: "0.1.0".to_string(),
            session: 9,
        },
        ServerMsg::Snapshot(Box::new(sample_snapshot())),
        ServerMsg::View(Box::new(sample_snapshot().view)),
        ServerMsg::Pane(Box::new(sample_snapshot().panes.remove(0))),
        ServerMsg::Pane(Box::new(PaneDelta {
            pane: 3,
            rev: 2,
            cols: 3,
            rows: 1,
            body: DeltaBody::Partial {
                lines: vec![LineUpdate {
                    row: 0,
                    line: LineView {
                        cells: vec![CellWire(
                            "x".to_string(),
                            0x112233,
                            0x445566,
                            ATTR_DIM | ATTR_STRIKE,
                        )],
                    },
                }],
            },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        })),
        ServerMsg::Toast(Toast {
            level: ToastLevel::Warn,
            message: "careful".to_string(),
        }),
        ServerMsg::Status(Box::new(sample_status())),
        ServerMsg::Detached {
            reason: DetachReason::ClientRequest,
        },
        ServerMsg::Detached {
            reason: DetachReason::Shutdown,
        },
        ServerMsg::Detached {
            reason: DetachReason::Killed,
        },
        ServerMsg::Detached {
            reason: DetachReason::Replaced,
        },
        ServerMsg::Fatal {
            code: ErrorCode::ProtocolMismatch,
            message: "mismatch".to_string(),
        },
        ServerMsg::Fatal {
            code: ErrorCode::AlreadyAttached,
            message: "busy".to_string(),
        },
        ServerMsg::Fatal {
            code: ErrorCode::BadRequest,
            message: "bad".to_string(),
        },
        ServerMsg::Fatal {
            code: ErrorCode::Internal,
            message: "oops".to_string(),
        },
    ]
}

#[test]
fn sync_framing_roundtrip_for_all_client_messages() {
    let messages = sample_client_messages();
    let mut wire = Vec::new();
    for message in &messages {
        write_frame_sync(&mut wire, message).expect("write frame");
    }

    let mut reader = BufReader::new(&wire[..]);
    for expected in &messages {
        let decoded: ClientMsg = read_frame_sync(&mut reader).expect("read frame");
        assert_eq!(&decoded, expected);
        let roundtrip: ClientMsg =
            decode_frame(&encode_frame(expected).expect("encode")).expect("decode");
        assert_eq!(&roundtrip, expected);
    }
    assert!(matches!(
        read_frame_sync::<_, ClientMsg>(&mut reader),
        Err(FrameError::Eof)
    ));
}

#[test]
fn sync_framing_roundtrip_for_all_server_messages() {
    let messages = sample_server_messages();
    let mut wire = Vec::new();
    for message in &messages {
        write_frame_sync(&mut wire, message).expect("write frame");
    }

    let mut reader = BufReader::new(&wire[..]);
    for expected in &messages {
        let decoded: ServerMsg = read_frame_sync(&mut reader).expect("read frame");
        assert_eq!(&decoded, expected);
        let roundtrip: ServerMsg =
            decode_frame(&encode_frame(expected).expect("encode")).expect("decode");
        assert_eq!(&roundtrip, expected);
    }
    assert!(matches!(
        read_frame_sync::<_, ServerMsg>(&mut reader),
        Err(FrameError::Eof)
    ));
}

#[tokio::test]
async fn async_framing_roundtrip_for_all_messages() {
    let mut wire: Vec<u8> = Vec::new();
    let client_messages = sample_client_messages();
    for message in &client_messages {
        write_frame_async(&mut wire, message)
            .await
            .expect("write client frame");
    }
    let mut reader = tokio::io::BufReader::new(&wire[..]);
    for expected in &client_messages {
        let decoded: ClientMsg = read_frame_async(&mut reader)
            .await
            .expect("read client frame");
        assert_eq!(&decoded, expected);
    }
    assert!(matches!(
        read_frame_async::<_, ClientMsg>(&mut reader).await,
        Err(FrameError::Eof)
    ));

    let mut wire: Vec<u8> = Vec::new();
    let server_messages = sample_server_messages();
    for message in &server_messages {
        write_frame_async(&mut wire, message)
            .await
            .expect("write server frame");
    }
    let mut reader = tokio::io::BufReader::new(&wire[..]);
    for expected in &server_messages {
        let decoded: ServerMsg = read_frame_async(&mut reader)
            .await
            .expect("read server frame");
        assert_eq!(&decoded, expected);
    }
    assert!(matches!(
        read_frame_async::<_, ServerMsg>(&mut reader).await,
        Err(FrameError::Eof)
    ));
}

#[test]
fn async_and_sync_framing_produce_identical_bytes() {
    let message = ServerMsg::Pane(Box::new(sample_snapshot().panes.remove(0)));
    let sync = encode_frame(&message).expect("encode");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let mut wire = Vec::new();
    runtime
        .block_on(write_frame_async(&mut wire, &message))
        .expect("async write");

    assert_eq!(wire, sync);
    assert!(wire.ends_with(b"\n"));
    let text = String::from_utf8(wire).expect("utf8");
    assert_eq!(text.matches('\n').count(), 1, "frame must be a single line");
}

#[test]
fn invalid_and_empty_frames_are_reported() {
    assert!(matches!(
        decode_frame::<ClientMsg>(b""),
        Err(FrameError::Empty)
    ));
    assert!(matches!(
        decode_frame::<ClientMsg>(b"\r\n"),
        Err(FrameError::Empty)
    ));
    assert!(matches!(
        decode_frame::<ClientMsg>(b"{oops}\n"),
        Err(FrameError::Json(_))
    ));
    assert!(matches!(
        decode_frame::<ClientMsg>(b"{\"t\":\"nope\"}\n"),
        Err(FrameError::Json(_))
    ));

    // Unknown input event tag.
    assert!(matches!(
        decode_frame::<ClientMsg>(b"{\"t\":\"input\",\"e\":\"bogus\"}\n"),
        Err(FrameError::Json(_))
    ));
}

#[test]
fn sync_reader_handles_empty_line() {
    let mut reader = BufReader::new(&b"\n{\"t\":\"detach\"}\n"[..]);

    assert!(matches!(
        read_frame_sync::<_, ClientMsg>(&mut reader),
        Err(FrameError::Empty)
    ));
    let next: ClientMsg = read_frame_sync(&mut reader).expect("second frame");
    assert_eq!(next, ClientMsg::Detach);
}

#[tokio::test]
async fn async_reader_handles_empty_line() {
    let data = b"\n{\"t\":\"detach\"}\n";
    let mut reader = tokio::io::BufReader::new(&data[..]);

    assert!(matches!(
        read_frame_async::<_, ClientMsg>(&mut reader).await,
        Err(FrameError::Empty)
    ));
    let next: ClientMsg = read_frame_async(&mut reader).await.expect("second frame");
    assert_eq!(next, ClientMsg::Detach);
}

#[tokio::test]
async fn oversize_frames_are_rejected_without_unbounded_buffering() {
    let oversize = MAX_FRAME_BYTES + 1024;

    use std::io::Read;

    // sync reader over an endless stream of 'a' without a newline
    let repeat = std::io::repeat(b'a').take(oversize as u64);
    let mut reader = BufReader::new(repeat);
    assert!(matches!(
        read_frame_sync::<_, ClientMsg>(&mut reader),
        Err(FrameError::TooLarge)
    ));

    // async reader over the same oversized line
    let data = vec![b'a'; oversize];
    let mut reader = tokio::io::BufReader::new(&data[..]);
    assert!(matches!(
        read_frame_async::<_, ClientMsg>(&mut reader).await,
        Err(FrameError::TooLarge)
    ));
}

#[test]
fn frame_error_display_is_descriptive() {
    assert!(FrameError::Eof.to_string().contains("closed"));
    assert!(FrameError::TooLarge.to_string().contains("exceeds"));
    assert!(FrameError::Empty.to_string().contains("empty"));
    let io_error = FrameError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe"));
    assert!(io_error.to_string().contains("pipe"));
    let _: &dyn std::error::Error = &io_error;
}

#[test]
fn move_tab_and_workspace_commands_have_stable_wire_shape() {
    let move_tab = ClientMsg::Command(Command::MoveTab {
        tab: 2,
        dir: Dir::Left,
    });
    assert_eq!(
        serde_json::to_string(&move_tab).expect("json"),
        r#"{"t":"command","c":"move_tab","tab":2,"dir":"left"}"#
    );
    let decoded: ClientMsg =
        serde_json::from_str(r#"{"t":"command","c":"move_tab","tab":2,"dir":"right"}"#)
            .expect("decode move_tab");
    assert_eq!(
        decoded,
        ClientMsg::Command(Command::MoveTab {
            tab: 2,
            dir: Dir::Right,
        })
    );

    let move_workspace = ClientMsg::Command(Command::MoveWorkspace {
        workspace: 1,
        dir: Dir::Up,
    });
    assert_eq!(
        serde_json::to_string(&move_workspace).expect("json"),
        r#"{"t":"command","c":"move_workspace","workspace":1,"dir":"up"}"#
    );
    let decoded: ClientMsg =
        serde_json::from_str(r#"{"t":"command","c":"move_workspace","workspace":1,"dir":"down"}"#)
            .expect("decode move_workspace");
    assert_eq!(
        decoded,
        ClientMsg::Command(Command::MoveWorkspace {
            workspace: 1,
            dir: Dir::Down,
        })
    );
}

#[test]
fn stop_workspace_sessions_wire_shape_roundtrips() {
    let message = ClientMsg::Command(Command::StopWorkspaceSessions { workspace: 1 });
    assert_eq!(
        serde_json::to_string(&message).expect("json"),
        r#"{"t":"command","c":"stop_workspace_sessions","workspace":1}"#
    );
    let decoded: ClientMsg =
        serde_json::from_str(r#"{"t":"command","c":"stop_workspace_sessions","workspace":1}"#)
            .expect("decode stop_workspace_sessions");
    assert_eq!(
        decoded,
        ClientMsg::Command(Command::StopWorkspaceSessions { workspace: 1 })
    );
    let frame_roundtrip: ClientMsg =
        decode_frame(&encode_frame(&message).expect("encode")).expect("decode");
    assert_eq!(frame_roundtrip, message);
}

#[test]
fn running_workspaces_defaults_and_serializes_additively() {
    // Legacy peers omit `running_workspaces`; it decodes as an empty list.
    let mut view_value = serde_json::to_value(sample_snapshot().view).expect("view json");
    view_value
        .as_object_mut()
        .expect("view object")
        .remove("running_workspaces");
    let legacy: SessionView = serde_json::from_value(view_value.clone()).expect("legacy view");
    assert!(legacy.running_workspaces.is_empty());

    // Empty values are omitted from the wire shape.
    assert!(
        serde_json::to_value(&legacy)
            .expect("legacy json")
            .get("running_workspaces")
            .is_none()
    );

    // Present ids roundtrip in workspace order.
    let mut with_running = legacy;
    with_running.running_workspaces = vec![1, 4];
    let value = serde_json::to_value(&with_running).expect("view with running");
    assert_eq!(
        value["running_workspaces"],
        serde_json::json!([1, 4]),
        "workspace ids serialize as a list"
    );
    let decoded: SessionView = serde_json::from_value(value).expect("decode running");
    assert_eq!(decoded.running_workspaces, vec![1, 4]);
    assert_eq!(decoded, with_running);
}

#[test]
fn json_keys_are_stable_for_external_tools() {
    let snapshot = ServerMsg::Snapshot(Box::new(sample_snapshot()));
    let value = serde_json::to_value(&snapshot).expect("json");
    assert_eq!(value["t"], "snapshot");
    assert_eq!(value["view"]["config"]["language"], "ru");
    assert_eq!(value["view"]["config"]["on_close"], "quit");
    assert_eq!(value["view"]["config"]["auto_focus"], false);
    assert_eq!(value["view"]["runtime"][0]["exited"]["code"], 0);
    assert_eq!(value["view"]["focused"], 3);
    assert_eq!(value["panes"][0]["pane"], 3);
    assert_eq!(value["panes"][0]["body"]["kind"], "full");
    assert_eq!(value["panes"][0]["cursor"]["shape"], "beam");
    assert_eq!(value["panes"][0]["modes"]["mouse_reporting"], "drag");
    assert!(value["panes"][0].get("has_selection").is_none());
    assert_eq!(value["panes"][0]["body"]["lines"][0]["cells"][2][0], "中");
    // fg/bg/attrs are positional in CellWire: [symbol, fg, bg, attrs].
    assert_eq!(
        value["panes"][0]["body"]["lines"][0]["cells"][0][1],
        0x00D4D4D4
    );
    assert_eq!(
        value["panes"][0]["body"]["lines"][0]["cells"][0][3],
        ATTR_BOLD
    );

    let partial = ServerMsg::Pane(Box::new(PaneDelta {
        pane: 3,
        rev: 2,
        cols: 3,
        rows: 1,
        body: DeltaBody::Partial { lines: vec![] },
        cursor: CursorView::default(),
        modes: PaneModes::default(),
        display_offset: 0,
    }));
    let value = serde_json::to_value(&partial).expect("json");
    assert_eq!(value["t"], "pane");
    assert_eq!(value["body"]["kind"], "partial");
    assert!(
        value["body"]["lines"]
            .as_array()
            .expect("lines array")
            .is_empty()
    );

    let command = ClientMsg::Command(Command::SplitPane {
        pane: Some(3),
        axis: Axis::Horizontal,
        cwd: Some("/tmp".to_string()),
    });
    let value = serde_json::to_value(&command).expect("json");
    assert_eq!(
        value,
        serde_json::json!({
            "t": "command",
            "c": "split_pane",
            "pane": 3,
            "axis": "horizontal",
            "cwd": "/tmp"
        })
    );

    let status = ServerMsg::Status(Box::new(sample_status()));
    let value = serde_json::to_value(&status).expect("json");
    assert_eq!(value["t"], "status");
    assert_eq!(value["attached"]["cols"], 100);
}

#[test]
fn snapshot_carries_layout_geometry_on_the_wire() {
    let snapshot = ServerMsg::Snapshot(Box::new(sample_snapshot()));
    let value = serde_json::to_value(&snapshot).expect("json");
    let layout = &value["view"]["layout"];
    // 100x30 screen: sidebar 30 (cols/2) x 29, tab bar 70x2, workspace 70x27 at y=2, hint bar 1 row.
    assert_eq!(layout["cols"], 100);
    assert_eq!(layout["rows"], 30);
    assert_eq!(
        layout["sidebar"],
        serde_json::json!({"x":0,"y":0,"w":30,"h":29})
    );
    assert_eq!(
        layout["tab_bar"],
        serde_json::json!({"x":30,"y":0,"w":70,"h":2})
    );
    assert_eq!(
        layout["workspace"],
        serde_json::json!({"x":30,"y":2,"w":70,"h":27})
    );
    assert_eq!(
        layout["hint_bar"],
        serde_json::json!({"x":0,"y":29,"w":100,"h":1})
    );
    assert_eq!(layout["sidebar_items"][0]["workspace"], 1);
    // Sidebar items fill the full sidebar width; the sidebar has no frame.
    assert_eq!(
        layout["sidebar_items"][0]["rect"],
        serde_json::json!({"x":0,"y":0,"w":30,"h":2})
    );
    assert_eq!(layout["sidebar_items"][0]["show_path"], true);
    assert_eq!(
        layout["sidebar_toggle"],
        serde_json::json!({"x":30,"y":0,"w":3,"h":2})
    );
    // Untitled tab in Russian ("Вкладка", 7 cells) -> title slot 7 + 10 overhead = width 17,
    // placed after the 3-cell sidebar toggle.
    assert_eq!(layout["tab_items"][0]["tab"], 2);
    assert_eq!(
        layout["tab_items"][0]["rect"],
        serde_json::json!({"x":33,"y":0,"w":17,"h":2})
    );
    assert_eq!(
        layout["tab_items"][0]["close"],
        serde_json::json!({"x":45,"y":0,"w":3,"h":1})
    );
    // The "+" button (3x2) follows the last tab immediately.
    assert_eq!(
        layout["add_tab_button"],
        serde_json::json!({"x":50,"y":0,"w":3,"h":2})
    );
    // The help button sits at the right edge of the tab bar.
    assert_eq!(
        layout["help_button"],
        serde_json::json!({"x":97,"y":0,"w":3,"h":2})
    );
    assert_eq!(layout["panes"][0]["pane"], 3);
    assert_eq!(
        layout["panes"][0]["outer"],
        serde_json::json!({"x":30,"y":2,"w":70,"h":27})
    );
    assert_eq!(
        layout["panes"][0]["content"],
        serde_json::json!({"x":31,"y":3,"w":68,"h":25})
    );
    assert_eq!(layout["panes"][0]["floating"], false);
    assert_eq!(layout["panes"][0]["z"], 0);
    assert_eq!(layout["panes"][0]["buttons"], serde_json::Value::Null);
    assert_eq!(layout["dividers"], serde_json::json!([]));
    assert_eq!(layout["dock_preview"], serde_json::Value::Null);
    assert!(
        layout.get("zoomed_pane").is_none(),
        "zoom is transient and omitted from normal snapshots"
    );

    // The whole snapshot round-trips through the encoded frame and keeps the layout intact.
    let frame = encode_frame(&snapshot).expect("encode");
    let decoded: ServerMsg = decode_frame(&frame).expect("decode");
    match decoded {
        ServerMsg::Snapshot(decoded) => {
            assert_eq!(decoded.view.layout, sample_snapshot().view.layout);
            assert_eq!(*decoded, sample_snapshot());
        }
        other => panic!("expected snapshot, got {other:?}"),
    }

    // A view without the layout field (older peer) deserializes with an empty default layout.
    let mut without_layout = serde_json::to_value(sample_snapshot().view).expect("view json");
    without_layout
        .as_object_mut()
        .expect("object")
        .remove("layout");
    let view: SessionView = serde_json::from_value(without_layout).expect("default layout");
    assert_eq!(view.layout, fram::layout::LayoutSnapshot::default());
}

#[test]
fn dock_preview_wire_shape_and_backward_compatible_default() {
    let pane = fram::layout::PaneLayout {
        pane: 7,
        outer: fram::layout::Rect::new(24, 2, 33, 21),
        content: fram::layout::Rect::new(25, 3, 31, 19),
        frame: None,
        floating: false,
        z: 0,
        buttons: None,
    };
    let mut snapshot = sample_snapshot();
    snapshot.view.layout.dock_preview = Some(fram::layout::DockPreview {
        edge: Edge::Right,
        rect: fram::layout::Rect::new(60, 2, 40, 27),
        panes: vec![pane.clone()],
    });
    let value = serde_json::to_value(ServerMsg::Snapshot(Box::new(snapshot))).expect("json");
    assert_eq!(
        value["view"]["layout"]["dock_preview"],
        serde_json::json!({
            "edge": "right",
            "rect": {"x": 60, "y": 2, "w": 40, "h": 27},
            "panes": [{
                "pane": 7,
                "outer": {"x": 24, "y": 2, "w": 33, "h": 21},
                "content": {"x": 25, "y": 3, "w": 31, "h": 19},
                "floating": false,
                "z": 0,
                "buttons": null
            }]
        })
    );
    let decoded: ServerMsg = serde_json::from_value(value.clone()).expect("roundtrip");
    match decoded {
        ServerMsg::Snapshot(decoded) => {
            assert_eq!(
                decoded.view.layout.dock_preview,
                Some(fram::layout::DockPreview {
                    edge: Edge::Right,
                    rect: fram::layout::Rect::new(60, 2, 40, 27),
                    panes: vec![pane],
                })
            );
        }
        other => panic!("expected snapshot, got {other:?}"),
    }

    // Older peers omit `panes` inside an existing dock preview; it defaults to empty.
    let mut legacy_preview = value["view"]["layout"]["dock_preview"].clone();
    legacy_preview
        .as_object_mut()
        .expect("preview object")
        .remove("panes");
    let preview: fram::layout::DockPreview =
        serde_json::from_value(legacy_preview).expect("preview without panes");
    assert!(preview.panes.is_empty());
    assert_eq!(preview.edge, Edge::Right);

    // Older peers omit the field; it deserializes as `None`.
    let mut layout_value = value["view"]["layout"].clone();
    layout_value
        .as_object_mut()
        .expect("layout object")
        .remove("dock_preview");
    let layout: fram::layout::LayoutSnapshot =
        serde_json::from_value(layout_value).expect("layout without dock_preview");
    assert_eq!(layout.dock_preview, None);
}

#[test]
fn signed_pane_frame_wire_shape_and_backward_compatible_default() {
    let pane = fram::layout::PaneLayout {
        pane: 7,
        outer: fram::layout::Rect::new(24, 2, 20, 10),
        content: fram::layout::Rect::new(25, 3, 18, 8),
        frame: Some(fram::layout::SignedRect::new(-5, 2, 30, 10)),
        floating: true,
        z: 1,
        buttons: None,
    };
    let value = serde_json::to_value(&pane).expect("pane json");
    assert_eq!(
        value["frame"],
        serde_json::json!({"x": -5, "y": 2, "w": 30, "h": 10})
    );
    let json = serde_json::to_string(&pane).expect("pane string");
    assert!(json.contains(r#""frame":{"x":-5,"y":2,"w":30,"h":10}"#));
    let decoded: fram::layout::PaneLayout =
        serde_json::from_value(value).expect("pane with frame decodes");
    assert_eq!(decoded, pane);

    // `frame: None` is omitted from JSON and legacy payloads without it decode as None.
    let plain = fram::layout::PaneLayout {
        frame: None,
        ..pane.clone()
    };
    let plain_value = serde_json::to_value(&plain).expect("plain pane json");
    assert!(plain_value.get("frame").is_none());
    let json = serde_json::to_string(&plain).expect("plain pane string");
    assert!(!json.contains("\"frame\""));
    let decoded: fram::layout::PaneLayout =
        serde_json::from_value(plain_value.clone()).expect("legacy pane decodes");
    assert_eq!(decoded, plain);
    let mut null_frame = plain_value;
    null_frame
        .as_object_mut()
        .expect("pane object")
        .insert("frame".to_string(), serde_json::Value::Null);
    let decoded: fram::layout::PaneLayout =
        serde_json::from_value(null_frame).expect("null frame decodes");
    assert_eq!(decoded.frame, None);
}

#[test]
fn floating_pane_signed_coordinates_roundtrip_and_legacy_positive_decode() {
    let floating = FloatingPane {
        pane: 4,
        x: -120,
        y: 70_000,
        w: 30,
        h: 10,
        z: 1,
        minimized: false,
    };
    let json = serde_json::to_string(&floating).expect("floating json");
    assert_eq!(
        json,
        r#"{"pane":4,"x":-120,"y":70000,"w":30,"h":10,"z":1,"minimized":false}"#
    );
    let decoded: FloatingPane = serde_json::from_str(&json).expect("floating decode");
    assert_eq!(decoded, floating);

    // Legacy positive coordinates decode unchanged and keep the same JSON shape.
    let legacy: FloatingPane =
        serde_json::from_str(r#"{"pane":4,"x":1,"y":2,"w":30,"h":10,"z":1,"minimized":false}"#)
            .expect("legacy floating pane");
    assert_eq!((legacy.x, legacy.y), (1, 2));
    assert_eq!(
        serde_json::to_string(&legacy).expect("legacy json"),
        r#"{"pane":4,"x":1,"y":2,"w":30,"h":10,"z":1,"minimized":false}"#
    );

    // PersistedState round-trip preserves negative and large signed coordinates.
    let (mut state, _) = PersistedState::single_pane("ws", Path::new("/ws"), Path::new("/ws"));
    state.active_tab_mut().expect("active tab").floating = vec![floating.clone(), legacy.clone()];
    let state_json = serde_json::to_string(&state).expect("state json");
    assert!(state_json.contains(
        r#""floating":[{"pane":4,"x":-120,"y":70000,"w":30,"h":10,"z":1,"minimized":false},{"pane":4,"x":1,"y":2,"w":30,"h":10,"z":1,"minimized":false}]"#
    ));
    let parsed: PersistedState = serde_json::from_str(&state_json).expect("state decode");
    assert_eq!(
        parsed.active_tab().expect("active tab").floating,
        vec![floating, legacy]
    );
}

#[test]
fn zoom_and_floating_minimize_wire_shapes_are_stable() {
    let zoom = ClientMsg::Command(Command::ZoomPane { pane: 3 });
    assert_eq!(
        serde_json::to_string(&zoom).expect("json"),
        r#"{"t":"command","c":"zoom_pane","pane":3}"#
    );
    let minimize = ClientMsg::Command(Command::SetFloatingMinimized {
        pane: 3,
        minimized: true,
    });
    assert_eq!(
        serde_json::to_string(&minimize).expect("json"),
        r#"{"t":"command","c":"set_floating_minimized","pane":3,"minimized":true}"#
    );
    let restore = ClientMsg::Command(Command::SetFloatingMinimized {
        pane: 3,
        minimized: false,
    });
    assert_eq!(
        serde_json::to_string(&restore).expect("json"),
        r#"{"t":"command","c":"set_floating_minimized","pane":3,"minimized":false}"#
    );
    let menu_detach = ClientMsg::Command(Command::Detach);
    assert_eq!(
        serde_json::to_string(&menu_detach).expect("json"),
        r#"{"t":"command","c":"detach"}"#
    );
    let quit = ClientMsg::Command(Command::Quit);
    assert_eq!(
        serde_json::to_string(&quit).expect("json"),
        r#"{"t":"command","c":"quit"}"#
    );
    for message in [zoom, minimize, restore, menu_detach, quit] {
        let decoded: ClientMsg =
            decode_frame(&encode_frame(&message).expect("encode")).expect("decode");
        assert_eq!(decoded, message);
        let decoded_json: ClientMsg =
            serde_json::from_str(&serde_json::to_string(&message).expect("json")).expect("decode");
        assert_eq!(decoded_json, message);
    }

    // A zoomed layout carries the pane id; omitting the field means no zoom.
    let mut snapshot = sample_snapshot();
    snapshot.view.layout.zoomed_pane = Some(3);
    let value = serde_json::to_value(&snapshot).expect("json");
    assert_eq!(value["view"]["layout"]["zoomed_pane"], 3);
    let decoded: SessionView =
        serde_json::from_value(value["view"].clone()).expect("view with zoom");
    assert_eq!(decoded.layout.zoomed_pane, Some(3));

    // Older peers omit the field; it deserializes as `None`.
    let mut legacy_layout = value["view"]["layout"].clone();
    legacy_layout
        .as_object_mut()
        .expect("layout object")
        .remove("zoomed_pane");
    let layout: fram::layout::LayoutSnapshot =
        serde_json::from_value(legacy_layout).expect("layout without zoom");
    assert_eq!(layout.zoomed_pane, None);
}

#[test]
fn mouse_input_wire_shape_is_stable() {
    let message = ClientMsg::Input(InputEvent::Mouse(MouseInput {
        kind: MouseKindDto::Down,
        button: Some(MouseButtonDto::Left),
        col: 12,
        row: 4,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    }));
    let value = serde_json::to_value(&message).expect("json");
    assert_eq!(
        value,
        serde_json::json!({
            "t": "input",
            "e": "mouse",
            "kind": "down",
            "button": "left",
            "col": 12,
            "row": 4,
            "mods": { "shift": false, "ctrl": false, "alt": true, "super_key": false }
        })
    );
    let decoded: ClientMsg =
        decode_frame(&encode_frame(&message).expect("encode")).expect("decode");
    assert_eq!(decoded, message);

    // Wheel events carry no button.
    let wheel: ClientMsg = serde_json::from_str(
        r#"{"t":"input","e":"mouse","kind":"wheel_up","button":null,"col":3,"row":5,"mods":{"shift":false,"ctrl":false,"alt":false,"super_key":false}}"#,
    )
    .expect("wheel deserializes");
    assert!(matches!(
        wheel,
        ClientMsg::Input(InputEvent::Mouse(MouseInput {
            kind: MouseKindDto::WheelUp,
            button: None,
            col: 3,
            row: 5,
            ..
        }))
    ));
}

fn limited_sample_frame() -> Vec<u8> {
    encode_frame(&ClientMsg::Command(Command::AddWorkspace {
        name: Some("x".repeat(128)),
        path: "/tmp/work".to_string(),
    }))
    .expect("encode")
}

#[test]
fn limited_sync_reader_enforces_exact_and_smaller_limits() {
    let frame = limited_sample_frame();
    assert!(frame.len() > 64);
    assert!(frame.len() < MAX_FRAME_BYTES);

    let mut reader = BufReader::new(&frame[..]);
    let decoded: ClientMsg =
        read_frame_sync_limited(&mut reader, frame.len()).expect("frame at exact limit");
    assert!(matches!(
        decoded,
        ClientMsg::Command(Command::AddWorkspace { .. })
    ));

    let mut reader = BufReader::new(&frame[..]);
    assert!(matches!(
        read_frame_sync_limited::<_, ClientMsg>(&mut reader, frame.len() - 1),
        Err(FrameError::TooLarge)
    ));

    let mut reader = BufReader::new(&frame[..]);
    assert!(matches!(
        read_frame_sync_limited::<_, ClientMsg>(&mut reader, 64),
        Err(FrameError::TooLarge)
    ));

    let payload = vec![b'a'; 256];
    let mut reader = BufReader::new(&payload[..]);
    assert!(matches!(
        read_frame_sync_limited::<_, ClientMsg>(&mut reader, 128),
        Err(FrameError::TooLarge)
    ));

    let detach = encode_frame(&ClientMsg::Detach).expect("encode detach");
    let without_newline = &detach[..detach.len() - 1];
    let mut reader = BufReader::new(without_newline);
    let decoded: ClientMsg = read_frame_sync_limited(&mut reader, without_newline.len())
        .expect("unterminated final frame at exact limit");
    assert_eq!(decoded, ClientMsg::Detach);

    let mut reader = BufReader::new(without_newline);
    assert!(matches!(
        read_frame_sync_limited::<_, ClientMsg>(&mut reader, without_newline.len() - 1),
        Err(FrameError::TooLarge)
    ));

    let mut reader = BufReader::new(&frame[..]);
    let decoded: ClientMsg = read_frame_sync_limited(&mut reader, MAX_CLIENT_FRAME_BYTES)
        .expect("normal client frame well within limit");
    assert!(matches!(
        decoded,
        ClientMsg::Command(Command::AddWorkspace { .. })
    ));
}

#[tokio::test]
async fn limited_readers_leave_the_next_frame_in_the_buffer() {
    let frame = encode_frame(&ClientMsg::Detach).unwrap();
    let bytes = frame.repeat(2);
    let mut sync = &bytes[..];
    let mut asynchronous = tokio::io::BufReader::new(&bytes[..]);
    for _ in 0..2 {
        let a: ClientMsg = read_frame_sync_limited(&mut sync, frame.len()).unwrap();
        let b: ClientMsg = read_frame_async_limited(&mut asynchronous, frame.len())
            .await
            .unwrap();
        assert_eq!(a, ClientMsg::Detach);
        assert_eq!(b, ClientMsg::Detach);
    }
}

#[tokio::test]
async fn limited_async_reader_enforces_exact_and_smaller_limits() {
    let frame = limited_sample_frame();
    assert!(frame.len() > 64);
    assert!(frame.len() < MAX_FRAME_BYTES);

    let mut reader = tokio::io::BufReader::new(&frame[..]);
    let decoded: ClientMsg = read_frame_async_limited(&mut reader, frame.len())
        .await
        .expect("frame at exact limit");
    assert!(matches!(
        decoded,
        ClientMsg::Command(Command::AddWorkspace { .. })
    ));

    let mut reader = tokio::io::BufReader::new(&frame[..]);
    assert!(matches!(
        read_frame_async_limited::<_, ClientMsg>(&mut reader, frame.len() - 1).await,
        Err(FrameError::TooLarge)
    ));

    let mut reader = tokio::io::BufReader::new(&frame[..]);
    assert!(matches!(
        read_frame_async_limited::<_, ClientMsg>(&mut reader, 64).await,
        Err(FrameError::TooLarge)
    ));

    let payload = vec![b'a'; 256];
    let mut reader = tokio::io::BufReader::new(&payload[..]);
    assert!(matches!(
        read_frame_async_limited::<_, ClientMsg>(&mut reader, 128).await,
        Err(FrameError::TooLarge)
    ));

    let detach = encode_frame(&ClientMsg::Detach).expect("encode detach");
    let without_newline = &detach[..detach.len() - 1];
    let mut reader = tokio::io::BufReader::new(without_newline);
    let decoded: ClientMsg = read_frame_async_limited(&mut reader, without_newline.len())
        .await
        .expect("unterminated final frame at exact limit");
    assert_eq!(decoded, ClientMsg::Detach);

    let mut reader = tokio::io::BufReader::new(without_newline);
    assert!(matches!(
        read_frame_async_limited::<_, ClientMsg>(&mut reader, without_newline.len() - 1).await,
        Err(FrameError::TooLarge)
    ));

    let mut reader = tokio::io::BufReader::new(&frame[..]);
    let decoded: ClientMsg = read_frame_async_limited(&mut reader, MAX_CLIENT_FRAME_BYTES)
        .await
        .expect("normal client frame well within limit");
    assert!(matches!(
        decoded,
        ClientMsg::Command(Command::AddWorkspace { .. })
    ));
}

#[test]
fn model_types_used_by_protocol_serialize_inside_state() {
    let state = PersistedState {
        schema_version: 1,
        next_id: 10,
        sidebar_collapsed: false,
        workspaces: vec![Workspace {
            id: 1,
            name: "ws".to_string(),
            path: "/ws".into(),
            tabs: vec![Tab {
                id: 2,
                title: Some("main".to_string()),
                root: SplitNode::Split {
                    axis: Axis::Vertical,
                    ratio: 50,
                    first: Box::new(SplitNode::Leaf { pane: 3 }),
                    second: Box::new(SplitNode::Empty),
                },
                floating: vec![FloatingPane {
                    pane: 4,
                    x: 1,
                    y: 2,
                    w: 30,
                    h: 10,
                    z: 1,
                    minimized: true,
                }],
                panes: [(
                    3,
                    Pane {
                        id: 3,
                        cwd: "/ws".into(),
                        argv: vec!["/bin/sh".to_string()],
                        startup_command: None,
                        startup_command_delay_ms: 0,
                        title: None,
                    },
                )]
                .into_iter()
                .collect(),
                active_pane: Some(3),
            }],
            active_tab: Some(2),
        }],
        active_workspace: Some(1),
    };
    let json = serde_json::to_string(&state).expect("serialize");
    let parsed: PersistedState = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(parsed, state);

    let legacy = json.replace(",\"minimized\":true", "");
    let parsed: PersistedState = serde_json::from_str(&legacy).expect("deserialize legacy state");
    assert!(!parsed.active_tab().unwrap().floating[0].minimized);
}

#[test]
fn startup_command_and_restart_pane_wire_shapes_are_stable() {
    // A zero delay keeps the legacy wire shape; legacy payloads without delay_ms still decode.
    let set = ClientMsg::Command(Command::SetStartupCommand {
        pane: 3,
        command: Some("npm run dev".to_string()),
        delay_ms: 0,
    });
    assert_eq!(
        serde_json::to_string(&set).expect("json"),
        r#"{"t":"command","c":"set_startup_command","pane":3,"command":"npm run dev"}"#
    );
    let legacy_set: ClientMsg = serde_json::from_str(
        r#"{"t":"command","c":"set_startup_command","pane":3,"command":"npm run dev"}"#,
    )
    .expect("legacy set startup command");
    assert_eq!(legacy_set, set);

    let delayed = ClientMsg::Command(Command::SetStartupCommand {
        pane: 3,
        command: Some("npm run dev".to_string()),
        delay_ms: 1500,
    });
    assert_eq!(
        serde_json::to_string(&delayed).expect("json"),
        r#"{"t":"command","c":"set_startup_command","pane":3,"command":"npm run dev","delay_ms":1500}"#
    );

    let clear = ClientMsg::Command(Command::SetStartupCommand {
        pane: 3,
        command: None,
        delay_ms: 0,
    });
    assert_eq!(
        serde_json::to_string(&clear).expect("json"),
        r#"{"t":"command","c":"set_startup_command","pane":3,"command":null}"#
    );

    let restart = ClientMsg::Command(Command::RestartPane {
        pane: 3,
        skip_startup: false,
    });
    assert_eq!(
        serde_json::to_string(&restart).expect("json"),
        r#"{"t":"command","c":"restart_pane","pane":3}"#
    );

    let clean = ClientMsg::Command(Command::RestartPane {
        pane: 3,
        skip_startup: true,
    });
    let tab = ClientMsg::Command(Command::RestartTab {
        tab: 2,
        skip_startup: false,
    });
    let clean_tab = ClientMsg::Command(Command::RestartTab {
        tab: 2,
        skip_startup: true,
    });
    assert_eq!(
        serde_json::to_string(&clean).expect("json"),
        r#"{"t":"command","c":"restart_pane","pane":3,"skip_startup":true}"#
    );
    for message in [set, delayed, clear, restart, clean, tab, clean_tab] {
        let decoded: ClientMsg =
            decode_frame(&encode_frame(&message).expect("encode")).expect("decode");
        assert_eq!(decoded, message);
        let decoded_json: ClientMsg =
            serde_json::from_str(&serde_json::to_string(&message).expect("json")).expect("decode");
        assert_eq!(decoded_json, message);
    }
}

#[test]
fn startup_command_roundtrips_through_snapshot_and_view() {
    let mut snapshot = sample_snapshot();
    let pane_id = snapshot.view.state.active_tab_pane_ids()[0];
    {
        let tab = snapshot.view.state.active_tab_mut().expect("active tab");
        let pane = tab.panes.get_mut(&pane_id).expect("pane");
        pane.startup_command = Some("opencode".to_string());
        pane.startup_command_delay_ms = 1250;
    }

    let snapshot_value = serde_json::to_value(&snapshot).expect("snapshot json");
    let pane = &snapshot_value["view"]["state"]["workspaces"][0]["tabs"][0]["panes"][0][1];
    assert_eq!(pane["startup_command"], "opencode");
    assert_eq!(pane["startup_command_delay_ms"], 1250);

    let encoded = encode_frame(&ServerMsg::Snapshot(Box::new(snapshot.clone()))).expect("encode");
    let decoded: ServerMsg = decode_frame(&encoded).expect("decode");
    match decoded {
        ServerMsg::Snapshot(decoded) => {
            assert_eq!(
                decoded
                    .view
                    .state
                    .active_tab()
                    .expect("tab")
                    .panes
                    .get(&pane_id)
                    .expect("pane")
                    .startup_command
                    .as_deref(),
                Some("opencode")
            );
            assert_eq!(
                decoded
                    .view
                    .state
                    .active_tab()
                    .expect("tab")
                    .panes
                    .get(&pane_id)
                    .expect("pane")
                    .startup_command_delay_ms,
                1250
            );
            assert_eq!(*decoded, snapshot);
        }
        other => panic!("expected snapshot, got {other:?}"),
    }

    let view_message = ServerMsg::View(Box::new(snapshot.view.clone()));
    let encoded = encode_frame(&view_message).expect("encode");
    let decoded: ServerMsg = decode_frame(&encoded).expect("decode");
    assert_eq!(decoded, view_message);

    // None omits the field, and legacy JSON without the field decodes to None.
    let (state, plain_pane) =
        PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
    let state_value = serde_json::to_value(&state).expect("state json");
    let pane = &state_value["workspaces"][0]["tabs"][0]["panes"][0][1];
    assert!(pane.get("startup_command").is_none());
    assert!(pane.get("startup_command_delay_ms").is_none());
    let legacy: PersistedState = serde_json::from_value(state_value).expect("legacy state");
    let legacy_pane = legacy
        .active_tab()
        .expect("tab")
        .panes
        .get(&plain_pane)
        .expect("pane");
    assert_eq!(legacy_pane.startup_command, None);
    assert_eq!(legacy_pane.startup_command_delay_ms, 0);
}

#[test]
fn active_drag_wire_shape_roundtrips_and_omits_none() {
    use fram::layout::{ActiveDrag, DividerTarget, EdgeMask};
    use fram::model::SplitPath;

    let snapshot = sample_snapshot();
    let value = serde_json::to_value(&snapshot).expect("snapshot json");
    assert!(
        value["view"]["layout"].get("active_drag").is_none(),
        "idle layout omits active_drag"
    );
    let layout: fram::layout::LayoutSnapshot =
        serde_json::from_value(value["view"]["layout"].clone())
            .expect("layout without active_drag");
    assert_eq!(layout.active_drag, None);

    let column = DividerTarget {
        path: SplitPath(vec![]),
        axis: Axis::Horizontal,
    };
    let row = DividerTarget {
        path: SplitPath(vec![true]),
        axis: Axis::Vertical,
    };
    let mut edges = EdgeMask::default();
    edges.insert(Edge::Top);
    edges.insert(Edge::Left);
    let variants = vec![
        (
            ActiveDrag::Divider {
                path: SplitPath(vec![false]),
                axis: Axis::Vertical,
            },
            serde_json::json!({
                "kind": "divider",
                "path": [false],
                "axis": "vertical"
            }),
        ),
        (
            ActiveDrag::DividerJunction {
                dividers: vec![column.clone(), row.clone()],
            },
            serde_json::json!({
                "kind": "divider_junction",
                "dividers": [
                    {"path": [], "axis": "horizontal"},
                    {"path": [true], "axis": "vertical"}
                ]
            }),
        ),
        (
            ActiveDrag::FloatingResize { pane: 3, edges },
            serde_json::json!({
                "kind": "floating_resize",
                "pane": 3,
                "edges": 5
            }),
        ),
        (
            ActiveDrag::PaneTitle { pane: 3 },
            serde_json::json!({
                "kind": "pane_title",
                "pane": 3
            }),
        ),
        (
            ActiveDrag::SidebarResize,
            serde_json::json!({
                "kind": "sidebar_resize"
            }),
        ),
    ];
    for (drag, expected) in variants {
        let mut layout = sample_snapshot().view.layout;
        layout.active_drag = Some(drag.clone());
        let layout_value = serde_json::to_value(&layout).expect("layout json");
        assert_eq!(layout_value["active_drag"], expected);
        let decoded_layout: fram::layout::LayoutSnapshot =
            serde_json::from_value(layout_value).expect("decode layout");
        assert_eq!(decoded_layout.active_drag, Some(drag.clone()));

        let mut snapshot = sample_snapshot();
        snapshot.view.layout.active_drag = Some(drag.clone());
        let value = serde_json::to_value(ServerMsg::Snapshot(Box::new(snapshot))).expect("json");
        assert_eq!(value["view"]["layout"]["active_drag"], expected);
        let decoded: ServerMsg = serde_json::from_value(value).expect("decode");
        match decoded {
            ServerMsg::Snapshot(decoded) => {
                assert_eq!(decoded.view.layout.active_drag, Some(drag.clone()));
            }
            other => panic!("expected snapshot, got {other:?}"),
        }

        let mut view = sample_snapshot().view;
        view.layout.active_drag = Some(drag.clone());
        let view_value = serde_json::to_value(&view).expect("view json");
        let decoded_view: SessionView = serde_json::from_value(view_value).expect("decode view");
        assert_eq!(decoded_view.layout.active_drag, Some(drag));
    }
}

#[test]
fn computed_layout_buttons_serialize_null_and_legacy_buttons_decode() {
    let snapshot = sample_snapshot();
    let value = serde_json::to_value(&snapshot).expect("snapshot json");
    let layout = &value["view"]["layout"];
    assert_eq!(layout["panes"][0]["buttons"], serde_json::Value::Null);

    // Legacy layout payloads with a buttons object (and optional minimize) still decode.
    let mut legacy = value["view"]["layout"].clone();
    legacy["panes"][0]["buttons"] = serde_json::json!({
        "close": {"x": 60, "y": 2, "w": 3, "h": 1},
        "minimize": {"x": 57, "y": 2, "w": 3, "h": 1}
    });
    let decoded: fram::layout::LayoutSnapshot =
        serde_json::from_value(legacy).expect("legacy buttons");
    let buttons = decoded.panes[0]
        .buttons
        .as_ref()
        .expect("legacy buttons decoded");
    assert_eq!(buttons.close, fram::layout::Rect::new(60, 2, 3, 1));
    assert_eq!(buttons.minimize, fram::layout::Rect::new(57, 2, 3, 1));

    let mut legacy_close_only = value["view"]["layout"].clone();
    legacy_close_only["panes"][0]["buttons"] = serde_json::json!({
        "close": {"x": 60, "y": 2, "w": 3, "h": 1}
    });
    let decoded: fram::layout::LayoutSnapshot =
        serde_json::from_value(legacy_close_only).expect("legacy close-only buttons");
    let buttons = decoded.panes[0]
        .buttons
        .as_ref()
        .expect("close-only buttons");
    assert_eq!(buttons.close, fram::layout::Rect::new(60, 2, 3, 1));
    assert!(buttons.minimize.is_empty());

    // A layout payload missing buttons entirely also defaults to None.
    let mut legacy_no_buttons = value["view"]["layout"].clone();
    legacy_no_buttons["panes"][0]
        .as_object_mut()
        .expect("pane object")
        .remove("buttons");
    let decoded: fram::layout::LayoutSnapshot =
        serde_json::from_value(legacy_no_buttons).expect("layout without buttons");
    assert!(decoded.panes[0].buttons.is_none());
}
