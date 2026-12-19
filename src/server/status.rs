//! Builds [`StatusInfo`] snapshots for `fram ls` from the live server state.

use crate::i18n;
use crate::model::{PaneId, Tab, Workspace};
use crate::protocol::{AttachedInfo, PROTOCOL_VERSION, PaneStatus, StatusInfo, WorkspaceStatus};
use crate::server::core::ServerState;

/// Collects the status reply for a `Status` request.
pub fn build_status_info(state: &ServerState) -> StatusInfo {
    let attached = state.attached.as_ref().map(|client| AttachedInfo {
        pid: client.pid,
        cols: client.cols,
        rows: client.rows,
        version: client.version.clone(),
    });

    let workspaces = state
        .state
        .workspaces
        .iter()
        .map(|ws| workspace_status(state, ws))
        .collect();

    StatusInfo {
        pid: std::process::id(),
        version: crate::VERSION.to_string(),
        protocol: PROTOCOL_VERSION,
        uptime_secs: state.started.elapsed().as_secs(),
        attached,
        workspaces,
        state_path: state.paths.state_file().display().to_string(),
        log_dir: state.paths.logs_dir().display().to_string(),
    }
}

fn workspace_status(state: &ServerState, workspace: &Workspace) -> WorkspaceStatus {
    let active = state.state.active_workspace == Some(workspace.id);
    let active_tab = workspace.active_tab().and_then(|tab| tab.title.clone());

    let mut panes = Vec::new();
    for tab in &workspace.tabs {
        for pane in tab.pane_ids() {
            panes.push(pane_status(state, tab, pane));
        }
    }

    WorkspaceStatus {
        name: workspace.name.clone(),
        path: workspace.path.display().to_string(),
        active,
        active_tab,
        tabs: workspace.tabs.len(),
        panes,
    }
}

fn pane_status(state: &ServerState, tab: &Tab, pane: PaneId) -> PaneStatus {
    let runtime = state.runtime.get(&pane);
    let meta = tab.panes.get(&pane);

    let title = meta
        .and_then(|p| p.title.clone())
        .or_else(|| {
            runtime
                .and_then(|rt| rt.osc_title.clone())
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| i18n::t(state.config.language, "pane.default_title").to_string());
    let cwd = runtime
        .map(|rt| rt.cwd.display().to_string())
        .or_else(|| meta.map(|p| p.cwd.display().to_string()))
        .unwrap_or_default();
    let exited = runtime.is_some_and(|rt| rt.exited.is_some());

    PaneStatus {
        id: pane,
        title,
        cwd,
        floating: tab.is_floating(pane),
        exited,
        pid: runtime.and_then(|rt| rt.pid),
    }
}
