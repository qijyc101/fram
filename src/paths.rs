//! Unified file layout for fram.
//!
//! All user-visible files live under the same directory on every OS:
//! `~/.config/fram/` (or the directory named by the `FRAM_CONFIG_DIR` environment variable, which
//! is mainly useful for tests and portable setups).
//!
//! ```text
//! ~/.config/fram/
//!   config.toml
//!   config.toml.bak   (best-effort backup of an unusable config before rewriting)
//!   state.json
//!   state.json.tmp
//!   state.json.bak    (backup of an unusable state file)
//!   fram.lock         (Unix only; held while a server instance is running)
//!   logs/
//!   fram.sock         (Unix only; Windows uses the named pipe \\.\pipe\fram-<user>)
//! ```

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use crate::platform;

/// Environment variable that overrides the config directory (used by tests).
pub const ENV_CONFIG_DIR: &str = "FRAM_CONFIG_DIR";

const CONFIG_DIR_NAME: &str = "fram";
const CONFIG_FILE_NAME: &str = "config.toml";
const STATE_FILE_NAME: &str = "state.json";
const STATE_TMP_FILE_NAME: &str = "state.json.tmp";
const LOGS_DIR_NAME: &str = "logs";
const SOCKET_FILE_NAME: &str = "fram.sock";
const LOCK_FILE_NAME: &str = "fram.lock";
/// Permission bits of private files written atomically (config, state).
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Resolved locations of all fram files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    config_dir: PathBuf,
}

impl Paths {
    /// Resolves the config directory from the environment or the home directory.
    pub fn resolve() -> Result<Paths, String> {
        if let Some(dir) = env_config_dir() {
            return Ok(Paths {
                config_dir: PathBuf::from(dir),
            });
        }

        let home = platform::home_dir()?;

        Ok(Paths {
            config_dir: home.join(".config").join(CONFIG_DIR_NAME),
        })
    }

    /// Builds paths rooted at an explicit config directory (does not consult the environment).
    pub fn from_config_dir(dir: PathBuf) -> Paths {
        Paths { config_dir: dir }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join(CONFIG_FILE_NAME)
    }

    pub fn state_file(&self) -> PathBuf {
        self.config_dir.join(STATE_FILE_NAME)
    }

    pub fn state_tmp_file(&self) -> PathBuf {
        self.config_dir.join(STATE_TMP_FILE_NAME)
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.config_dir.join(LOGS_DIR_NAME)
    }

    pub fn socket_file(&self) -> PathBuf {
        self.config_dir.join(SOCKET_FILE_NAME)
    }

    pub fn lock_file(&self) -> PathBuf {
        self.config_dir.join(LOCK_FILE_NAME)
    }

    /// Human readable socket address (filesystem path on Unix, pipe path on Windows).
    pub fn socket_display(&self) -> String {
        platform::socket_display(self)
    }

    /// Creates the config directory and the logs directory.
    ///
    /// On Unix both directories are always restricted to mode `0700` (even when they already
    /// existed) because they hold the local socket, logs and state; a failure is logged as a
    /// warning and does not abort initialization.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        restrict_private_dir(&self.config_dir);

        let logs_dir = self.logs_dir();
        fs::create_dir_all(&logs_dir)?;
        restrict_private_dir(&logs_dir);
        Ok(())
    }
}

/// Restricts `path` to private permissions (best effort, warns on failure).
fn restrict_private_dir(path: &Path) {
    if let Err(error) = platform::secure_dir(path) {
        tracing::warn!(
            path = %path.display(),
            error = %error,
            "failed to restrict directory permissions"
        );
    }
}

fn env_config_dir() -> Option<OsString> {
    let dir = std::env::var_os(ENV_CONFIG_DIR)?;
    if dir.is_empty() {
        return None;
    }
    Some(dir)
}

/// Temporary sibling path used by [`write_atomic`] (`<name>.tmp` in the same directory).
pub(crate) fn tmp_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".tmp")
}

/// Backup path (`<name>.bak`) next to `path`.
pub(crate) fn backup_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".bak")
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Save the exact bytes we inspected. Keep the original until its replacement is ready.
pub(crate) fn backup_unusable(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let backup = backup_path(path);
    write_atomic(&backup, bytes)
        .map_err(|error| format!("failed to write backup {}: {error}", backup.display()))
}

fn parent_directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Atomically replaces `path` with `bytes`.
///
/// The content is written to a sibling `<name>.tmp` opened with `create_new` (plus mode `0600`
/// and `O_NOFOLLOW | O_CLOEXEC` on Unix), synced and renamed over `path`; the parent directory
/// is synced best-effort on Unix. A stale temp path (including a symlink) is unlinked first and
/// never followed. On failure the temp file is removed.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;

    fs::create_dir_all(parent_directory(path))?;
    let tmp = tmp_path(path);

    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let write_result = (|| -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options
                .mode(PRIVATE_FILE_MODE)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }

        let mut file = options.open(&tmp)?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }

    #[cfg(unix)]
    sync_parent_dir(path);
    Ok(())
}

/// Best-effort fsync of the directory containing `path` after an atomic rename (Unix only).
#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    let parent = parent_directory(path);
    match fs::File::open(parent) {
        Ok(dir) => {
            if let Err(error) = dir.sync_all() {
                tracing::debug!(
                    path = %parent.display(),
                    error = %error,
                    "failed to sync directory after atomic rename"
                );
            }
        }
        Err(error) => {
            tracing::debug!(
                path = %parent.display(),
                error = %error,
                "failed to open directory for sync after atomic rename"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_config_dir_builds_unified_layout() {
        let paths = Paths::from_config_dir(PathBuf::from("/tmp/fram-test"));
        let root = Path::new("/tmp/fram-test");

        assert_eq!(paths.config_dir(), root);
        assert_eq!(paths.config_file(), root.join("config.toml"));
        assert_eq!(paths.state_file(), root.join("state.json"));
        assert_eq!(paths.state_tmp_file(), root.join("state.json.tmp"));
        assert_eq!(paths.logs_dir(), root.join("logs"));
        assert_eq!(paths.socket_file(), root.join("fram.sock"));
        assert_eq!(paths.lock_file(), root.join("fram.lock"));
    }

    #[test]
    fn ensure_dirs_creates_config_and_logs() {
        let dir = tempfile::tempdir();
        let Ok(dir) = dir else {
            return;
        };
        let paths = Paths::from_config_dir(dir.path().join("nested").join("fram"));

        let result = paths.ensure_dirs();

        assert!(result.is_ok());
        assert!(paths.config_dir().is_dir());
        assert!(paths.logs_dir().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dirs_restricts_existing_config_and_logs_dirs_to_0700() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("fram");
        let logs = root.join("logs");
        fs::create_dir_all(&logs).expect("pre-create dirs");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("chmod config");
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).expect("chmod logs");
        let paths = Paths::from_config_dir(root.clone());

        paths.ensure_dirs().expect("ensure dirs");

        let config_mode = fs::metadata(&root)
            .expect("config meta")
            .permissions()
            .mode()
            & 0o777;
        let logs_mode = fs::metadata(&logs).expect("logs meta").permissions().mode() & 0o777;
        assert_eq!(config_mode, 0o700);
        assert_eq!(logs_mode, 0o700);
    }

    #[test]
    fn socket_display_mentions_socket_name() {
        let paths = Paths::from_config_dir(PathBuf::from("/tmp/fram-display-test"));

        let display = paths.socket_display();

        assert!(
            display.contains("fram"),
            "unexpected socket display: {display}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn backup_is_private_and_replaces_a_symlink_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let backup = backup_path(&path);
        fs::write(&path, b"original").unwrap();
        std::os::unix::fs::symlink(&path, &backup).unwrap();

        backup_unusable(&path, b"snapshot").unwrap();

        assert_eq!(fs::read(path).unwrap(), b"original");
        assert_eq!(fs::read(&backup).unwrap(), b"snapshot");
        assert_eq!(
            fs::metadata(backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_sets_private_mode_and_replaces_stale_temp_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        let tmp = tmp_path(&path);
        fs::write(&tmp, b"stale temp").expect("write stale temp");

        write_atomic(&path, b"fresh content").expect("atomic write");

        assert_eq!(fs::read(&path).expect("read target"), b"fresh content");
        assert!(
            fs::symlink_metadata(&tmp).is_err(),
            "temp file is renamed away"
        );
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_does_not_follow_symlink_at_temp_path() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"untouched").expect("write victim");
        let tmp = tmp_path(&path);
        symlink(&victim, &tmp).expect("symlink temp");

        write_atomic(&path, b"new config").expect("atomic write succeeds");

        assert_eq!(fs::read(&path).expect("read target"), b"new config");
        assert_eq!(fs::read(&victim).expect("read victim"), b"untouched");
        assert!(fs::symlink_metadata(&tmp).is_err());
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
