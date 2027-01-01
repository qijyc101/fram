//! Shared, non-blocking file logging for the client and daemon.
use std::fs::OpenOptions;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::paths::Paths;

pub const LOG_ENV_VAR: &str = "FRAM_LOG";
pub const DEFAULT_LOG_FILTER: &str = "info";

pub(crate) fn init(paths: &Paths, filename: &str) -> Result<WorkerGuard, String> {
    let path = paths.logs_dir().join(filename);
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&path)
        .map_err(|error| format!("failed to open {}: {error}", path.display()))?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let filter =
        EnvFilter::try_from_env(LOG_ENV_VAR).unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init()
        .map_err(|error| format!("failed to initialize logging: {error}"))?;
    Ok(guard)
}

pub(crate) fn optional(result: Result<WorkerGuard, String>) -> Option<WorkerGuard> {
    result
        .map_err(|error| eprintln!("fram: warning: {error}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inaccessible_log_is_recoverable() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::from_config_dir(dir.path().into());
        paths.ensure_dirs().unwrap();
        let filename = "blocked.log";
        std::fs::create_dir(paths.logs_dir().join(filename)).unwrap();
        assert!(optional(init(&paths, filename)).is_none());
    }
}
