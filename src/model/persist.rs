//! Persistence of [`PersistedState`] (`state.json`).
//!
//! Loading is tolerant: a missing file yields a fresh single-pane state, while an unreadable,
//! malformed or outdated file is moved aside to `<name>.bak` and replaced by a fresh state with
//! warnings. Valid states are passed through [`ops::validate_and_repair`]. Saving is atomic:
//! the pretty-printed JSON is written to `<name>.tmp` in the same directory, synced and renamed
//! over the target.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::Lang;
use crate::i18n;
use crate::paths::{backup_path as shared_backup_path, write_atomic};

use super::ops;
use super::state::{PersistedState, STATE_SCHEMA_VERSION};

/// Prefix of warnings produced when the saved state was unusable and a fresh state was created.
pub const RESET_WARNING_PREFIX: &str = "state reset:";

/// Returns `true` when `warnings` came from [`load_or_default`] discarding an unusable state.
pub fn state_was_reset(warnings: &[String]) -> bool {
    warnings
        .iter()
        .any(|warning| warning.starts_with(RESET_WARNING_PREFIX))
}

/// Backup location used when the state file is unreadable, malformed or of an unknown schema:
/// `<path>.bak` (`state.json.bak`).
pub fn backup_path(path: &Path) -> PathBuf {
    shared_backup_path(path)
}

/// Fresh single-pane state for `fallback_cwd`: one workspace named after the directory.
fn default_state(fallback_cwd: &Path) -> PersistedState {
    let name = fallback_cwd
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| i18n::t(Lang::En, "workspace.default_name"));
    let (state, _pane) = PersistedState::single_pane(name, fallback_cwd, fallback_cwd);
    state
}

/// Moves an unusable state file aside (best effort). Failures are only logged.
fn backup_state_file(path: &Path) {
    let backup = backup_path(path);
    match fs::rename(path, &backup) {
        Ok(()) => {}
        Err(rename_error) => match fs::copy(path, &backup) {
            Ok(_) => {
                if let Err(error) = fs::remove_file(path) {
                    tracing::debug!(
                        path = %path.display(),
                        error = %error,
                        "failed to remove backed-up state file"
                    );
                }
            }
            Err(copy_error) => tracing::debug!(
                path = %path.display(),
                backup = %backup.display(),
                error = %copy_error,
                rename_error = %rename_error,
                "failed to back up unusable state file"
            ),
        },
    }
}

/// Loads `path`, falling back to a fresh single-pane state in `fallback_cwd`.
///
/// * Missing file: fresh default state, no warnings.
/// * Unreadable / non-UTF-8 / malformed JSON / unsupported `schema_version`: logged, the file is
///   moved aside to `<path>.bak` (best effort) and a fresh default state is returned with a
///   warning starting with [`RESET_WARNING_PREFIX`].
/// * Valid state: repaired with [`ops::validate_and_repair`]; every repair becomes a warning.
///   An empty workspace list is replaced by the default state.
pub fn load_or_default(path: &Path, fallback_cwd: PathBuf) -> (PersistedState, Vec<String>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (default_state(&fallback_cwd), Vec::new());
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to read state file; starting fresh"
            );
            backup_state_file(path);
            return (
                default_state(&fallback_cwd),
                vec![format!(
                    "{RESET_WARNING_PREFIX} failed to read {}: {error}",
                    path.display()
                )],
            );
        }
    };

    let mut state: PersistedState = match serde_json::from_str(&text) {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "state file is not valid JSON; starting fresh"
            );
            backup_state_file(path);
            return (
                default_state(&fallback_cwd),
                vec![format!(
                    "{RESET_WARNING_PREFIX} invalid JSON in {}: {error}",
                    path.display()
                )],
            );
        }
    };

    if state.schema_version != STATE_SCHEMA_VERSION {
        tracing::warn!(
            path = %path.display(),
            found = state.schema_version,
            expected = STATE_SCHEMA_VERSION,
            "state schema version is not supported; starting fresh"
        );
        backup_state_file(path);
        return (
            default_state(&fallback_cwd),
            vec![format!(
                "{RESET_WARNING_PREFIX} unsupported schema_version {} in {} (expected {STATE_SCHEMA_VERSION})",
                state.schema_version,
                path.display()
            )],
        );
    }

    let mut warnings = ops::validate_and_repair(&mut state);
    if state.workspaces.is_empty() {
        let previous_next_id = state.next_id;
        state = default_state(&fallback_cwd);
        state.next_id = state.next_id.max(previous_next_id);
        warnings.push("state had no workspaces; created a default workspace".to_string());
    }

    if !warnings.is_empty() {
        tracing::warn!(
            path = %path.display(),
            repairs = warnings.len(),
            "state file was repaired while loading"
        );
        for warning in &warnings {
            tracing::warn!(repair = %warning, "state repair");
        }
    }

    (state, warnings)
}

/// Serializes `state` and atomically replaces `path` (`<path>.tmp` -> rename).
pub fn save_atomic(path: &Path, state: &PersistedState) -> Result<(), String> {
    let mut rendered =
        serde_json::to_vec_pretty(state).map_err(|e| format!("failed to serialize state: {e}"))?;
    rendered.push(b'\n');

    write_atomic(path, &rendered)
        .map_err(|error| format!("failed to write state file {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ops;
    use crate::model::{Axis, STATE_SCHEMA_VERSION, SplitNode};
    use crate::paths::tmp_path;

    fn tmp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn sample_state() -> PersistedState {
        PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj")).0
    }

    #[test]
    fn missing_file_yields_default_single_pane_state() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let fallback = PathBuf::from("/work/demo");

        let (state, warnings) = load_or_default(&path, fallback.clone());

        assert!(warnings.is_empty());
        assert_eq!(state.schema_version, STATE_SCHEMA_VERSION);
        assert_eq!(state.workspaces.len(), 1);
        let ws = state.active_workspace().expect("workspace");
        assert_eq!(ws.name, "demo");
        assert_eq!(ws.path, fallback);
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.tabs[0].panes.len(), 1);
        assert_eq!(state.active_tab().expect("tab").panes.len(), 1);
        assert!(!backup_path(&path).exists());
        assert!(!state_was_reset(&warnings));
    }

    #[test]
    fn missing_file_with_root_fallback_uses_default_workspace_name() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");

        let (state, warnings) = load_or_default(&path, PathBuf::from("/"));

        assert!(warnings.is_empty());
        assert_eq!(state.workspaces[0].name, "workspace");
    }

    #[test]
    fn save_atomic_roundtrips_and_leaves_no_temp_file() {
        let dir = tmp_dir();
        let path = dir.path().join("nested").join("state.json");
        let state = sample_state();

        save_atomic(&path, &state).expect("save state");
        let text = fs::read_to_string(&path).expect("read state");
        assert!(text.starts_with('{'), "pretty JSON object expected");
        assert!(text.ends_with('\n'));
        assert!(!tmp_path(&path).exists());
        assert!(
            serde_json::from_str::<PersistedState>(&text).is_ok(),
            "saved file must be valid JSON"
        );

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));
        assert!(warnings.is_empty());
        assert_eq!(loaded, state);
    }

    #[cfg(unix)]
    #[test]
    fn save_atomic_writes_private_state_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tmp_dir();
        let path = dir.path().join("state.json");

        save_atomic(&path, &sample_state()).expect("save state");

        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn backup_state_file_renames_over_previous_backup() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let backup = backup_path(&path);
        fs::write(&backup, "older backup").expect("write old backup");
        fs::write(&path, "new broken state").expect("write state");

        backup_state_file(&path);

        assert_eq!(
            fs::read_to_string(&backup).expect("read backup"),
            "new broken state"
        );
        assert!(!path.exists());
    }

    #[test]
    fn corrupt_json_is_backed_up_and_replaced_by_default() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        fs::write(&path, "{ definitely not valid state").expect("write corrupt state");

        let (state, warnings) = load_or_default(&path, PathBuf::from("/work/fresh"));

        assert!(state_was_reset(&warnings));
        assert!(!warnings.is_empty());
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].path, PathBuf::from("/work/fresh"));
        let backup = backup_path(&path);
        assert_eq!(backup, dir.path().join("state.json.bak"));
        assert_eq!(
            fs::read_to_string(&backup).expect("backup exists"),
            "{ definitely not valid state"
        );
        assert!(!path.exists(), "unusable state was moved aside");
    }

    #[test]
    fn non_utf8_state_is_backed_up_and_replaced_by_default() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        fs::write(&path, [0xff, 0xfe, 0x00, 0x80]).expect("write binary state");

        let (state, warnings) = load_or_default(&path, PathBuf::from("/work/fresh"));

        assert!(state_was_reset(&warnings));
        assert_eq!(state.workspaces[0].path, PathBuf::from("/work/fresh"));
        assert!(backup_path(&path).exists());
        assert!(!path.exists());
    }

    #[test]
    fn unsupported_schema_version_is_backed_up_and_replaced_by_default() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let mut state = sample_state();
        state.schema_version = STATE_SCHEMA_VERSION + 1;
        state.workspaces[0].name = "old".to_string();
        fs::write(&path, serde_json::to_string(&state).expect("json")).expect("write old state");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/work/fresh"));

        assert!(state_was_reset(&warnings));
        assert_eq!(loaded.schema_version, STATE_SCHEMA_VERSION);
        assert_eq!(loaded.workspaces[0].name, "fresh");
        assert!(backup_path(&path).exists());
        assert!(!path.exists());
    }

    #[test]
    fn valid_state_with_violations_is_repaired_without_backup() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (mut state, pane) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        state.next_id = 1;
        state.active_workspace = Some(999);
        let tab = &mut state.workspaces[0].tabs[0];
        tab.root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 1,
            first: Box::new(SplitNode::leaf(pane)),
            second: Box::new(SplitNode::leaf(pane)),
        };
        state.workspaces[0].active_tab = Some(4242);
        fs::write(&path, serde_json::to_string(&state).expect("json")).expect("write state");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(!warnings.is_empty());
        assert!(!state_was_reset(&warnings));
        assert!(!backup_path(&path).exists());
        assert_eq!(loaded.next_id, 4);
        assert_eq!(loaded.active_workspace, Some(1));
        assert_eq!(loaded.workspaces[0].active_tab, Some(2));
        let ws = loaded.active_workspace().expect("workspace");
        // Both leaves referenced the same pane, so the duplicate was dropped and the root
        // collapsed to a single leaf.
        assert_eq!(ws.tabs[0].root, SplitNode::leaf(pane));
        assert!(warnings.iter().any(|w| w.contains("duplicate")));
    }

    #[test]
    fn empty_workspace_list_is_replaced_by_default_and_keeps_next_id() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let state = PersistedState {
            schema_version: STATE_SCHEMA_VERSION,
            next_id: 50,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        fs::write(&path, serde_json::to_string(&state).expect("json")).expect("write state");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/work/fresh"));

        assert!(!warnings.is_empty());
        assert!(!state_was_reset(&warnings));
        assert_eq!(loaded.workspaces.len(), 1);
        assert_eq!(loaded.workspaces[0].name, "fresh");
        assert_eq!(loaded.next_id, 50);
    }

    #[test]
    fn save_atomic_reports_errors_without_panicking() {
        let dir = tmp_dir();
        // A directory at the target path makes the rename fail.
        let path = dir.path().join("state.json");
        fs::create_dir(&path).expect("create directory at target");

        let error = save_atomic(&path, &sample_state()).expect_err("rename over a dir fails");

        assert!(error.contains("state.json"), "error: {error}");
        assert!(
            !tmp_path(&path).exists(),
            "temp file is cleaned up on failure"
        );
    }

    #[test]
    fn repair_keeps_a_valid_state_unchanged_and_clean() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (mut state, _pane) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        // Root split with ratio 1 and an empty second branch is repaired to a clean state.
        let second = ops::alloc_id(&mut state);
        {
            let tab = &mut state.workspaces[0].tabs[0];
            tab.panes.insert(
                second,
                crate::model::Pane {
                    id: second,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Vertical,
                second,
                500
            ));
        }
        save_atomic(&path, &state).expect("save");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(warnings.is_empty(), "unexpected repairs: {warnings:?}");
        assert_eq!(loaded, state);
    }

    #[test]
    fn load_or_default_accepts_a_state_with_only_a_root_and_repairs_tab_ids() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (mut state, _pane) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        let clone = state.workspaces[0].tabs[0].clone();
        state.workspaces[0].tabs.push(clone);
        state.next_id = 4;
        fs::write(&path, serde_json::to_string(&state).expect("json")).expect("write");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(!warnings.is_empty());
        assert!(warnings.iter().any(|w| w.contains("duplicate tab id")));
        assert_ne!(
            loaded.workspaces[0].tabs[0].id,
            loaded.workspaces[0].tabs[1].id
        );
        assert!(loaded.next_id > 4);
    }

    #[test]
    fn saved_state_omits_startup_command_when_none() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let state = sample_state();

        save_atomic(&path, &state).expect("save");

        let text = fs::read_to_string(&path).expect("read state");
        assert!(!text.contains("startup_command"));
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let pane = value["workspaces"][0]["tabs"][0]["panes"][0][1]
            .as_object()
            .expect("pane object");
        assert!(!pane.contains_key("startup_command"));
        assert!(!pane.contains_key("startup_command_delay_ms"));
    }

    #[test]
    fn legacy_state_without_startup_command_loads_none_without_warnings() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (state, pane_id) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        let mut value = serde_json::to_value(&state).expect("json");
        let pane = value["workspaces"][0]["tabs"][0]["panes"][0][1]
            .as_object_mut()
            .expect("pane object");
        assert!(pane.remove("startup_command").is_none());
        assert!(pane.remove("startup_command_delay_ms").is_none());
        fs::write(&path, serde_json::to_string(&value).expect("json")).expect("write state");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let pane = loaded.workspaces[0].tabs[0]
            .panes
            .get(&pane_id)
            .expect("pane");
        assert_eq!(pane.startup_command, None);
        assert_eq!(pane.startup_command_delay_ms, 0);
    }

    #[test]
    fn save_and_load_roundtrip_startup_command() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (mut state, pane_id) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        {
            let pane = state.workspaces[0].tabs[0]
                .panes
                .get_mut(&pane_id)
                .expect("pane");
            pane.startup_command = Some("npm run dev".to_string());
            pane.startup_command_delay_ms = 750;
        }

        save_atomic(&path, &state).expect("save");
        let text = fs::read_to_string(&path).expect("read state");
        assert!(text.contains("\"startup_command\": \"npm run dev\""));
        assert!(text.contains("\"startup_command_delay_ms\": 750"));

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, state);
        let pane = loaded.workspaces[0].tabs[0]
            .panes
            .get(&pane_id)
            .expect("pane");
        assert_eq!(pane.startup_command.as_deref(), Some("npm run dev"));
        assert_eq!(pane.startup_command_delay_ms, 750);
    }

    #[test]
    fn hand_edited_invalid_startup_command_is_cleared_without_backup() {
        let dir = tmp_dir();
        let path = dir.path().join("state.json");
        let (mut state, pane_id) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));
        state.workspaces[0].tabs[0]
            .panes
            .get_mut(&pane_id)
            .expect("pane")
            .startup_command = Some("echo hi\necho secret".to_string());
        fs::write(&path, serde_json::to_string(&state).expect("json")).expect("write state");

        let (loaded, warnings) = load_or_default(&path, PathBuf::from("/fallback"));

        assert!(!warnings.is_empty());
        assert!(!state_was_reset(&warnings));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("invalid startup_command"))
        );
        assert!(
            warnings.iter().all(|w| !w.contains("secret")),
            "warning leaked command: {warnings:?}"
        );
        assert_eq!(
            loaded.workspaces[0].tabs[0]
                .panes
                .get(&pane_id)
                .expect("pane")
                .startup_command,
            None
        );
        assert!(path.exists(), "repaired in place, file is retained");
        assert!(!backup_path(&path).exists(), "no backup reset");
    }
}
