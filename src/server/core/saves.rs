use super::*;

// ---------------------------------------------------------------------------------------------
// State persistence
// ---------------------------------------------------------------------------------------------

/// Marks `state.json` dirty and arms the debounced save timer when none is scheduled (or when
/// the new deadline is earlier than the pending timer, for example after a failed save retry).
pub(super) fn mark_state_dirty(state: &mut ServerState) {
    if state.state_read_only {
        return;
    }
    state.persist.mark(Instant::now());
    if state.saves.state_due.is_some() {
        return;
    }
    if let Some(deadline) = state.persist.deadline()
        && state
            .persist_timer_scheduled
            .is_none_or(|scheduled| deadline < scheduled)
    {
        schedule_persist_tick(state, deadline);
    }
}

pub(super) fn schedule_persist_tick(state: &mut ServerState, deadline: Instant) {
    state.persist_generation = state.persist_generation.wrapping_add(1);
    let generation = state.persist_generation;
    state.persist_timer_scheduled = Some(deadline);
    let tx = state.core_tx.clone();
    let when = tokio::time::Instant::from_std(deadline);
    tokio::spawn(async move {
        tokio::time::sleep_until(when).await;
        let _ = tx.send(ServerEvent::PersistTick { generation }).await;
    });
}

/// Only clone a snapshot when the writer is available. While busy, the actor's model
/// itself is the latest pending revision.
pub(super) fn flush_state_now(state: &mut ServerState) {
    request_state_save(state, SaveReason::Flush);
}

pub(super) fn request_state_save(state: &mut ServerState, reason: SaveReason) {
    if state.state_read_only {
        return;
    }
    // The dirty scheduler moves into the worker's revision during a write.
    // Remember a detach even if there have been no subsequent edits.
    let flushing_active =
        reason == SaveReason::Flush && matches!(state.saves.active, Some(Save::State(_)));
    if !state.persist.is_dirty() && !flushing_active {
        return;
    }
    state.persist_generation = state.persist_generation.wrapping_add(1);
    state.persist_timer_scheduled = None;
    state.saves.state_due = Some(reason);
    start_save(state, true);
}

pub(super) fn start_save(state: &mut ServerState, prefer_state: bool) {
    if state.saves.active.is_some() {
        return;
    }
    let has_config = state.saves.settings.is_some() || state.saves.sidebar;
    if state.saves.state_due.is_some() && (prefer_state || !has_config) {
        state.saves.state_due = None;
        // Edits during this write get their own quiet period and maximum deadline.
        let pending = PersistScheduler::new(state.persist.debounce);
        let saving = std::mem::replace(&mut state.persist, pending);
        let snapshot = state.state.clone();
        let path = state.paths.state_file();
        launch_save(state, Save::State(saving), move || {
            state_persist::save_atomic(&path, &snapshot)
        });
    } else if has_config {
        let path = state.paths.config_file();
        let (save, snapshot) = if let Some(mut config) = state.saves.settings.take() {
            let warnings = config.sanitize();
            for warning in &warnings {
                tracing::warn!(%warning, "configuration value was adjusted");
            }
            let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
            let snapshot = config.clone();
            let replaces_sidebar = std::mem::take(&mut state.saves.sidebar);
            (
                Save::Settings {
                    config,
                    warning,
                    previous_width: state.config.sidebar_width,
                    replaces_sidebar,
                },
                snapshot,
            )
        } else {
            state.saves.sidebar = false;
            (Save::Sidebar, Box::new(state.config.clone()))
        };
        launch_save(state, save, move || snapshot.save_preserving(&path));
    }
}

pub(super) fn launch_save(
    state: &mut ServerState,
    save: Save,
    write: impl FnOnce() -> Result<(), String> + Send + 'static,
) {
    state.saves.revision = state.saves.revision.wrapping_add(1);
    let revision = state.saves.revision;
    state.saves.active = Some(save);
    let tx = state.core_tx.clone();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(write)
            .await
            .unwrap_or_else(|error| Err(format!("persistence worker failed: {error}")));
        let _ = tx
            .send(ServerEvent::SaveFinished { revision, result })
            .await;
    });
}

pub(super) fn finish_save(state: &mut ServerState, revision: u64, result: Result<(), String>) {
    if revision != state.saves.revision {
        return;
    }
    let Some(save) = state.saves.active.take() else {
        return;
    };
    let was_state = matches!(save, Save::State(_));
    if was_state && result.is_ok() && !state.persist.is_dirty() {
        // The in-flight snapshot already satisfied the pending flush.
        state.saves.state_due = None;
    }
    match (save, result) {
        (Save::State(mut saving), Err(error)) => {
            tracing::error!(%error, "failed to save state file");
            let message = format!(
                "{}: {error}",
                i18n::t(state.config.language, "error.state_save_failed")
            );
            enqueue_toast(state, ToastLevel::Error, message);
            // A detach or shutdown requested during the failed write still gets
            // its own attempt. Only background saves must observe the backoff.
            if state.saves.state_due == Some(SaveReason::Flush) {
                state.persist = saving;
            } else if !state.shutdown {
                state.saves.state_due = None;
                saving.defer(Instant::now(), PERSIST_RETRY_DELAY);
                state.persist = saving;
                if let Some(deadline) = state.persist.deadline() {
                    schedule_persist_tick(state, deadline);
                }
            }
        }
        (
            Save::Settings {
                mut config,
                warning,
                previous_width,
                ..
            },
            Ok(()),
        ) => {
            if state.saves.sidebar || state.config.sidebar_width != previous_width {
                config.sidebar_width = state.config.sidebar_width;
            }
            apply_saved_config(state, *config, warning);
        }
        (save, Err(error)) => {
            if matches!(
                save,
                Save::Settings {
                    replaces_sidebar: true,
                    ..
                }
            ) {
                state.saves.sidebar = true;
            }
            tracing::error!(%error, "failed to save configuration");
            let message = format!(
                "{}: {error}",
                i18n::t(state.config.language, "error.config_save_failed")
            );
            toast_error(state, message);
        }
        (Save::State(_), Ok(())) if state.shutdown && state.saves.state_due.is_none() => {
            tracing::info!(revision, "state saved on shutdown");
        }
        (_, Ok(())) => tracing::debug!(revision, "save complete"),
    }
    start_save(state, !was_state);
}
