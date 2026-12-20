//! Unix socket and filesystem hardening tests (instance lock, socket safety, permissions).

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};

use fram::paths::Paths;
use fram::platform::{self, BindError};
use tempfile::TempDir;

const PRIVATE_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;

fn test_paths() -> (TempDir, Paths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::from_config_dir(dir.path().to_path_buf());
    (dir, paths)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

fn mode_of(path: &std::path::Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn second_instance_is_rejected_and_first_socket_stays_live() {
    let (_dir, paths) = test_paths();
    let runtime = runtime();
    let _guard = runtime.enter();

    let (first_lock, first_listener) =
        platform::bind_server_listener(&paths).expect("first bind succeeds");
    assert_eq!(mode_of(paths.config_dir()), PRIVATE_DIR_MODE);
    assert_eq!(mode_of(&paths.logs_dir()), PRIVATE_DIR_MODE);
    assert_eq!(mode_of(&paths.lock_file()), PRIVATE_FILE_MODE);

    let second = platform::bind_server_listener(&paths);
    assert!(
        matches!(second, Err(BindError::AlreadyRunning)),
        "second instance must be rejected by the instance lock"
    );

    let socket_meta = fs::symlink_metadata(paths.socket_file()).expect("socket exists");
    assert!(socket_meta.file_type().is_socket());
    assert_eq!(mode_of(&paths.socket_file()), PRIVATE_FILE_MODE);
    let stream = platform::connect_sync(&paths).expect("first listener still accepts clients");
    drop(stream);

    drop(first_listener);
    drop(first_lock);
}

#[test]
fn stale_socket_is_cleaned_up_after_lock_is_released() {
    let (_dir, paths) = test_paths();
    let runtime = runtime();
    let _guard = runtime.enter();

    let (first_lock, first_listener) =
        platform::bind_server_listener(&paths).expect("first bind succeeds");
    drop(first_listener);
    drop(first_lock);

    // Ensure a stale socket remains even if the first listener unlinked its own socket on drop.
    if fs::symlink_metadata(paths.socket_file()).is_err() {
        let stale = std::os::unix::net::UnixListener::bind(paths.socket_file())
            .expect("create stale socket");
        drop(stale);
    }
    let stale_meta = fs::symlink_metadata(paths.socket_file()).expect("stale socket exists");
    assert!(stale_meta.file_type().is_socket());

    let (second_lock, second_listener) =
        platform::bind_server_listener(&paths).expect("stale socket is removed and rebound");
    let stream = platform::connect_sync(&paths).expect("new listener accepts clients");
    drop(stream);
    assert_eq!(mode_of(&paths.socket_file()), PRIVATE_FILE_MODE);

    drop(second_listener);
    drop(second_lock);
}

#[test]
fn regular_file_at_socket_path_is_rejected_and_kept() {
    let (_dir, paths) = test_paths();
    let runtime = runtime();
    let _guard = runtime.enter();
    paths.ensure_dirs().expect("ensure dirs");
    fs::write(paths.socket_file(), b"do not delete").expect("write regular file");

    let result = platform::bind_server_listener(&paths);

    let Err(error) = result else {
        panic!("bind must fail when a regular file occupies the socket path");
    };
    match error {
        BindError::Message(message) => {
            assert!(
                message.contains("refusing to remove non-socket"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected BindError::Message, got {other:?}"),
    }
    assert_eq!(
        fs::read(paths.socket_file()).expect("regular file remains"),
        b"do not delete"
    );
}

#[test]
fn symlink_at_socket_path_is_rejected_and_target_is_untouched() {
    let (_dir, paths) = test_paths();
    let runtime = runtime();
    let _guard = runtime.enter();
    paths.ensure_dirs().expect("ensure dirs");
    let victim = paths.config_dir().join("victim.txt");
    fs::write(&victim, b"victim content").expect("write victim");
    std::os::unix::fs::symlink(&victim, paths.socket_file()).expect("create socket symlink");

    let result = platform::bind_server_listener(&paths);

    let Err(error) = result else {
        panic!("bind must fail when a symlink occupies the socket path");
    };
    match error {
        BindError::Message(message) => {
            assert!(
                message.contains("refusing to remove non-socket"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected BindError::Message, got {other:?}"),
    }
    assert_eq!(
        fs::read(&victim).expect("victim remains readable"),
        b"victim content"
    );
    let meta = fs::symlink_metadata(paths.socket_file()).expect("symlink itself remains");
    assert!(meta.file_type().is_symlink());
}
