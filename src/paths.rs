//! Unified file layout for fram.
//!
//! All user-visible files live under the same directory on every OS:
//! `~/.config/fram/` (or the directory named by the `FRAM_CONFIG_DIR` environment variable, which
//! is mainly useful for tests and portable setups).
//!
//! ```text
//! ~/.config/fram/
//!   config.toml
//!   state.json
//!   state.json.tmp
//!   logs/
//!   fram.sock        (Unix only; Windows uses the named pipe \\.\pipe\fram-<user>)
//! ```

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::platform;

/// Environment variable that overrides the config directory (used by tests).
pub const ENV_CONFIG_DIR: &str = "FRAM_CONFIG_DIR";

const CONFIG_DIR_NAME: &str = "fram";
const CONFIG_FILE_NAME: &str = "config.toml";
const STATE_FILE_NAME: &str = "state.json";
const STATE_TMP_FILE_NAME: &str = "state.json.tmp";
const LOGS_DIR_NAME: &str = "logs";
const SOCKET_FILE_NAME: &str = "fram.sock";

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

    /// Human readable socket address (filesystem path on Unix, pipe path on Windows).
    pub fn socket_display(&self) -> String {
        platform::socket_display(self)
    }

    /// Creates the config directory and the logs directory.
    ///
    /// On Unix a freshly created config directory is restricted to mode `0700` because it holds
    /// the local socket and logs.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        if !self.config_dir.exists() {
            fs::create_dir_all(&self.config_dir)?;
            if let Err(e) = platform::secure_dir(&self.config_dir) {
                tracing::warn!(
                    path = %self.config_dir.display(),
                    error = %e,
                    "failed to restrict config directory permissions"
                );
            }
        }

        fs::create_dir_all(self.logs_dir())
    }
}

fn env_config_dir() -> Option<OsString> {
    let dir = std::env::var_os(ENV_CONFIG_DIR)?;
    if dir.is_empty() {
        return None;
    }
    Some(dir)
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

    #[test]
    fn socket_display_mentions_socket_name() {
        let paths = Paths::from_config_dir(PathBuf::from("/tmp/fram-display-test"));

        let display = paths.socket_display();

        assert!(
            display.contains("fram"),
            "unexpected socket display: {display}"
        );
    }
}
