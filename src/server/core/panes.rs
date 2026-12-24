use super::*;

// ---------------------------------------------------------------------------------------------
// Pane spawning and removal
// ---------------------------------------------------------------------------------------------

pub(super) fn home_dir_or_dot() -> PathBuf {
    match platform::home_dir() {
        Ok(home) => home,
        Err(error) => {
            tracing::warn!(error = %error, "cannot determine home directory; using current directory");
            PathBuf::from(".")
        }
    }
}

pub(super) fn dir_name_or_default(path: &Path, default: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(default)
        .to_string()
}

fn workspace_fallback_cwd(ws_path: &Path) -> PathBuf {
    if ws_path.is_dir() {
        ws_path.to_path_buf()
    } else {
        home_dir_or_dot()
    }
}

/// Resolves the working directory for a new pane.
///
/// A valid explicit `requested` directory wins. Otherwise the target pane's `base_cwd` (when it
/// still exists), then the workspace path, then the home directory are tried.
pub(super) fn resolve_pane_cwd(
    requested: Option<&str>,
    base_cwd: Option<&Path>,
    ws_path: &Path,
) -> PathBuf {
    let fallback = || {
        base_cwd
            .filter(|path| path.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace_fallback_cwd(ws_path))
    };
    match requested.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => {
            let path = PathBuf::from(text);
            if path.is_dir() {
                path
            } else {
                tracing::warn!(
                    path = text,
                    "requested working directory is not usable; using fallback"
                );
                fallback()
            }
        }
        None => fallback(),
    }
}

pub(super) fn layout_target_size(state: &ServerState, pane: PaneId) -> (u16, u16) {
    state
        .layout
        .panes
        .iter()
        .find(|layout| layout.pane == pane)
        .map(|layout| {
            let (content_w, content_h) = layout.content_size();
            clamp_screen_size(content_w, content_h)
        })
        .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS))
}

/// Shell program and arguments used when a pane has no explicit `argv`: the configured
/// `default_shell` (one program, no extra arguments) or the platform shell (with its flags).
fn default_shell_command(config: &Config) -> (String, Vec<String>) {
    let shell = platform::default_shell();
    let configured = config.default_shell.trim();
    let program = if configured.is_empty() {
        shell.program
    } else {
        configured.to_string()
    };
    (program, shell.args)
}

/// Starts `program` for `pane_id` in `cwd` and registers its runtime under a fresh generation.
fn try_spawn_runtime(
    state: &mut ServerState,
    pane_id: PaneId,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    target: (u16, u16),
) -> Result<(), String> {
    let generation = state.generation_counter;
    state.generation_counter = state.generation_counter.saturating_add(1);
    let spec = SpawnSpec {
        pane: pane_id,
        program: program.clone(),
        args,
        cwd,
    };
    match crate::terminal::spawn_pane(spec, target, generation, state.pane_tx.clone()) {
        Ok(rt) => {
            tracing::info!(
                pane = pane_id,
                pid = ?rt.pid,
                program = %program,
                "pane shell started"
            );
            state.runtime.insert(pane_id, rt);
            state.dirty_panes.insert(pane_id);
            state.force_full.insert(pane_id);
            state.view_dirty = true;
            Ok(())
        }
        Err(error) => {
            tracing::error!(
                pane = pane_id,
                error = %error,
                program = %program,
                "failed to start pane shell"
            );
            Err(error.to_string())
        }
    }
}

/// Starts a shell for `pane_id` in `cwd` (or the explicit `argv` program) and registers its
/// runtime. Returns `false` after showing a toast when spawning failed.
fn spawn_pane_for(
    state: &mut ServerState,
    pane_id: PaneId,
    cwd: PathBuf,
    argv: &[String],
    target: (u16, u16),
) -> bool {
    let (program, args) = if let Some((first, rest)) = argv.split_first() {
        (first.clone(), rest.to_vec())
    } else {
        default_shell_command(&state.config)
    };

    match try_spawn_runtime(state, pane_id, program, args, cwd, target) {
        Ok(()) => true,
        Err(error) => {
            let message = format!(
                "{}: {error}",
                i18n::t(state.config.language, "error.spawn_failed")
            );
            enqueue_toast(state, ToastLevel::Error, message);
            false
        }
    }
}

/// Spawns a pane whose layout position has just been added to the state.
pub(super) fn spawn_new_pane(
    state: &mut ServerState,
    pane_id: PaneId,
    cwd: PathBuf,
    argv: &[String],
) -> bool {
    state.layout_dirty = true;
    sync_layout(state);
    let target = layout_target_size(state, pane_id);
    spawn_pane_for(state, pane_id, cwd, argv, target)
}

/// Mutates the persisted metadata of `pane` in any workspace/tab. Returns `true` if found.
pub(super) fn with_pane_meta(
    state: &mut PersistedState,
    pane: PaneId,
    update: impl FnOnce(&mut Pane),
) -> bool {
    for ws in &mut state.workspaces {
        for tab in &mut ws.tabs {
            if let Some(meta) = tab.panes.get_mut(&pane) {
                update(meta);
                return true;
            }
        }
    }
    false
}

pub(super) fn pane_spawn_info(
    state: &PersistedState,
    pane: PaneId,
) -> Option<(PathBuf, Vec<String>, Option<String>, u32)> {
    for ws in &state.workspaces {
        for tab in &ws.tabs {
            if let Some(meta) = tab.panes.get(&pane) {
                let startup_command = meta
                    .startup_command
                    .as_deref()
                    .and_then(|raw| normalize_startup_command(raw).ok().flatten());
                let delay_ms = meta
                    .startup_command_delay_ms
                    .min(STARTUP_COMMAND_DELAY_MAX_MS);
                return Some((
                    meta.cwd.clone(),
                    meta.argv.clone(),
                    startup_command,
                    delay_ms,
                ));
            }
        }
    }
    None
}

/// Resolves the working directory of a pane restored from saved state or restarted by the
/// user. A missing saved directory falls back to the owning workspace path, then home.
pub(super) fn resolve_restored_cwd(pane: PaneId, saved_cwd: &Path, ws_path: &Path) -> PathBuf {
    if saved_cwd.is_dir() {
        saved_cwd.to_path_buf()
    } else if ws_path.is_dir() {
        tracing::warn!(
            pane,
            saved = %saved_cwd.display(),
            fallback = %ws_path.display(),
            "saved pane cwd is missing; using the workspace directory"
        );
        ws_path.to_path_buf()
    } else {
        let home = home_dir_or_dot();
        tracing::warn!(
            pane,
            saved = %saved_cwd.display(),
            fallback = %home.display(),
            "saved pane and workspace directories are missing; using home"
        );
        home
    }
}

pub(super) fn report_input_loss(state: &mut ServerState, pane: PaneId, reason: InputError) {
    let key = match reason {
        InputError::Full | InputError::ByteLimit => "toast.pty_full",
        InputError::Closed => "toast.pty_closed",
    };
    let now = Instant::now();
    if state
        .last_input_warning
        .is_some_and(|(last, at)| last == key && now.duration_since(at) < Duration::from_secs(2))
    {
        return;
    }
    state.last_input_warning = Some((key, now));
    tracing::warn!(pane, ?reason, "PTY input rejected");
    queue_pending_toast(
        state,
        ToastLevel::Error,
        i18n::t(state.config.language, key).into(),
    );
}

pub(super) fn write_startup_command(
    state: &mut ServerState,
    pane: PaneId,
    generation: u64,
    command: String,
) {
    let Some(rt) = state.runtime.get(&pane) else {
        tracing::debug!(pane, "startup command dropped: pane runtime is gone");
        return;
    };
    if rt.generation != generation {
        tracing::debug!(pane, "startup command dropped: pane runtime was replaced");
        return;
    }
    if rt.exited.is_some() {
        tracing::debug!(pane, "startup command dropped: pane shell already exited");
        return;
    }
    let mut bytes = command.into_bytes();
    bytes.push(b'\r');
    match rt.write_input(&bytes) {
        Ok(()) => tracing::info!(pane, "queued pane startup command"),
        Err(reason) => {
            tracing::warn!(pane, ?reason, "startup command rejected by PTY queue");
            let message = i18n::t(state.config.language, "toast.startup_rejected");
            queue_pending_toast(state, ToastLevel::Error, message.into());
        }
    }
}

/// Schedules a pane's startup command after its configured per-pane delay. A delay of
/// zero queues it immediately; otherwise a timer event injects it only if the same pane runtime
/// generation is still alive.
fn schedule_startup_command(
    state: &mut ServerState,
    pane: PaneId,
    command: Option<String>,
    delay_ms: u32,
) {
    let Some(command) = command else {
        return;
    };
    let Some(rt) = state.runtime.get(&pane) else {
        return;
    };
    let generation = rt.generation;
    if delay_ms == 0 {
        write_startup_command(state, pane, generation, command);
        return;
    }
    tracing::debug!(pane, delay_ms, "scheduled pane startup command");
    let tx = state.core_tx.clone();
    let delay = Duration::from_millis(u64::from(delay_ms));
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = tx
            .send(ServerEvent::StartupCommand {
                pane,
                generation,
                command,
            })
            .await;
    });
}

/// Queue recovery notices and defer each saved pane until its tab is first shown.
pub fn initialize_runtime(state: &mut ServerState, warnings: Vec<String>) {
    let lang = state.config.language;
    if !warnings.is_empty() {
        let reset = state_persist::state_was_reset(&warnings);
        let key = if state.state_read_only {
            "toast.state_read_only"
        } else if reset {
            "toast.state_reset"
        } else {
            "toast.state_repaired"
        };
        for warning in &warnings {
            tracing::warn!(warning = %warning, "state recovery notice");
        }
        queue_pending_toast(state, ToastLevel::Warn, i18n::t(lang, key).to_string());
    }

    state.pending_restore = state
        .state
        .workspaces
        .iter()
        .flat_map(|ws| &ws.tabs)
        .flat_map(|tab| tab.panes.keys().copied())
        .filter(|id| !state.runtime.contains_key(id))
        .collect();

    state.layout_dirty = true;
    state.view_dirty = true;
    // Persist the recovered state (cwd/argv fixes, a first state.json), debounced.
    mark_state_dirty(state);
}

/// All persisted pane ids of a workspace across every tab (tiled, floating and metadata-only).
pub(super) fn workspace_pane_ids(state: &PersistedState, workspace: WorkspaceId) -> Vec<PaneId> {
    state
        .workspaces
        .iter()
        .find(|ws| ws.id == workspace)
        .map(|ws| {
            ws.tabs
                .iter()
                .flat_map(|tab| tab.panes.keys().copied())
                .collect()
        })
        .unwrap_or_default()
}

/// Clears the transient dormant marker of the currently active workspace.
pub(super) fn wake_active_workspace(state: &mut ServerState) {
    if let Some(workspace) = state.state.active_workspace {
        state.dormant_workspaces.remove(&workspace);
    }
}

pub(super) fn restore_active_tab(state: &mut ServerState) {
    if state
        .state
        .active_workspace
        .is_some_and(|workspace| state.dormant_workspaces.contains(&workspace))
    {
        return;
    }
    let Some(ws) = state.state.active_workspace() else {
        return;
    };
    let Some(tab) = ws.active_tab() else { return };
    let panes: Vec<_> = tab
        .panes
        .keys()
        .copied()
        .filter(|id| state.pending_restore.remove(id))
        .collect();
    if panes.is_empty() {
        return;
    }
    let path = ws.path.clone();
    for pane in panes {
        spawn_saved_pane(state, pane, &path, PaneLaunch::Restore);
    }
}

#[derive(Clone, Copy)]
pub(super) enum PaneLaunch {
    Restore,
    Restart { skip_startup: bool },
}

/// Only automatic restore attempts explicit argv. A manual restart always opens a shell.
pub(super) fn spawn_saved_pane(
    state: &mut ServerState,
    pane_id: PaneId,
    ws_path: &Path,
    launch: PaneLaunch,
) {
    let Some((saved_cwd, argv, startup_command, startup_delay_ms)) =
        pane_spawn_info(&state.state, pane_id)
    else {
        return;
    };

    let resolved_cwd = resolve_restored_cwd(pane_id, &saved_cwd, ws_path);
    if resolved_cwd != saved_cwd
        && with_pane_meta(&mut state.state, pane_id, |meta| {
            meta.cwd = resolved_cwd.clone();
        })
    {
        mark_state_dirty(state);
    }

    let target = layout_target_size(state, pane_id);
    if matches!(launch, PaneLaunch::Restore)
        && let Some((first, rest)) = argv.split_first()
    {
        let error = match try_spawn_runtime(
            state,
            pane_id,
            first.clone(),
            rest.to_vec(),
            resolved_cwd.clone(),
            target,
        ) {
            // The explicit program takes precedence over the pane startup command.
            Ok(()) => return,
            Err(error) => error,
        };
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.spawn_failed")
        );
        queue_pending_toast(state, ToastLevel::Error, message);
        tracing::warn!(
            pane = pane_id,
            "explicit pane argv failed; falling back to the default shell"
        );
        if with_pane_meta(&mut state.state, pane_id, |meta| meta.argv.clear()) {
            mark_state_dirty(state);
        }
    }

    let skip_startup = matches!(launch, PaneLaunch::Restart { skip_startup: true });
    let (program, base_args) = default_shell_command(&state.config);
    let ShellStartupPlan {
        args,
        injected_command,
    } = plan_shell_startup(
        &program,
        &base_args,
        startup_command,
        startup_delay_ms,
        skip_startup,
    );
    if let Err(error) = try_spawn_runtime(state, pane_id, program, args, resolved_cwd, target) {
        let message = format!(
            "{}: {error}",
            i18n::t(state.config.language, "error.spawn_failed")
        );
        queue_pending_toast(state, ToastLevel::Error, message);
        tracing::error!(pane = pane_id, "pane has no runtime after its shell failed");
        return;
    }
    if let Some(command) = injected_command {
        schedule_startup_command(state, pane_id, Some(command), startup_delay_ms);
    }
}

pub(super) fn kill_runtime(state: &mut ServerState, pane: PaneId) {
    state.pending_restore.remove(&pane);
    if let Some(mut rt) = state.runtime.remove(&pane) {
        rt.flush_sync();
        if rt.exited.is_none() {
            tracing::info!(pane, pid = ?rt.pid, "terminating pane");
            platform::terminate_pane(rt.killer.as_mut(), rt.pid);
        } else {
            tracing::debug!(pane, "pane already exited; skipping termination signal");
        }
    }
    state.dirty_panes.remove(&pane);
    state.force_full.remove(&pane);
    state.sync_scheduled.remove(&pane);
    if state
        .selection_drag
        .is_some_and(|anchor| anchor.pane == pane)
    {
        state.selection_drag = None;
    }
}
