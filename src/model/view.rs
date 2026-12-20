//! Read-only view helpers over the model shared by server and client.

use crate::config::Lang;
use crate::i18n;
use crate::model::ids::{PaneId, TabId, WorkspaceId};
use crate::model::state::{Pane, PersistedState, Tab, Workspace};

/// The display name of a workspace (never empty for well-formed state).
pub fn workspace_name(ws: &Workspace) -> &str {
    ws.name.as_str()
}

/// The custom title of a pane, if one is set and non-empty.
pub fn pane_title_custom(pane: &Pane) -> Option<&str> {
    pane.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

/// The custom title of a tab, if one is set and non-empty.
pub fn tab_custom_title(tab: &Tab) -> Option<&str> {
    tab.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

/// Resolves the displayed title label of a pane shared by rendering and hit-testing.
///
/// Priority: custom title, then the runtime OSC title, then the localized default pane title.
/// The localized exited suffix is appended when `exited` is set (with a single space).
pub fn pane_display_title(
    custom: Option<&str>,
    osc_title: Option<&str>,
    exited: bool,
    lang: Lang,
) -> String {
    let custom = custom.map(str::trim).filter(|title| !title.is_empty());
    let osc = osc_title.map(str::trim).filter(|title| !title.is_empty());
    let base = custom
        .or(osc)
        .unwrap_or_else(|| i18n::t(lang, "pane.default_title"));
    if exited {
        format!("{base} {}", i18n::t(lang, "pane.exited"))
    } else {
        base.to_string()
    }
}

/// Returns `true` if `pane` belongs to `tab` (tiled, floating or in its pane map).
pub fn tab_contains_pane(tab: &Tab, pane: PaneId) -> bool {
    tab.panes.contains_key(&pane) || tab.pane_ids().contains(&pane)
}

/// All pane ids of a tab: tiled panes in tree order followed by floating panes.
pub fn all_panes(tab: &Tab) -> Vec<PaneId> {
    tab.pane_ids()
}

/// Finds a workspace by id.
pub fn find_workspace(state: &PersistedState, id: WorkspaceId) -> Option<&Workspace> {
    state.workspaces.iter().find(|ws| ws.id == id)
}

/// Finds a workspace by id (mutable).
pub fn find_workspace_mut(state: &mut PersistedState, id: WorkspaceId) -> Option<&mut Workspace> {
    state.workspaces.iter_mut().find(|ws| ws.id == id)
}

/// Finds a tab within a workspace (mutable).
pub fn find_tab_mut(ws: &mut Workspace, tab: TabId) -> Option<&mut Tab> {
    ws.tabs.iter_mut().find(|t| t.id == tab)
}

/// Locates the tab owning `pane` across all workspaces: `(workspace id, tab id)`.
pub fn pane_owner(state: &PersistedState, pane: PaneId) -> Option<(WorkspaceId, TabId)> {
    for ws in &state.workspaces {
        for tab in &ws.tabs {
            if tab_contains_pane(tab, pane) {
                return Some((ws.id, tab.id));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ops;
    use std::path::PathBuf;

    #[test]
    fn helpers_read_names_and_titles() {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        let pane = ops::alloc_id(&mut state);
        let ws_id = ops::new_workspace(&mut state, "proj".to_string(), PathBuf::from("/p"), pane);
        let tab_id = {
            let ws = find_workspace(&state, ws_id).expect("workspace");
            assert_eq!(workspace_name(ws), "proj");

            let tab = ws.tabs.first().expect("tab");
            assert_eq!(tab_custom_title(tab), None);
            let pane_ref = tab.panes.get(&pane).expect("pane");
            assert_eq!(pane_title_custom(pane_ref), None);
            assert!(tab_contains_pane(tab, pane));
            assert!(!tab_contains_pane(tab, 999));
            assert_eq!(all_panes(tab), vec![pane]);
            assert_eq!(pane_owner(&state, pane), Some((ws_id, tab.id)));
            assert_eq!(pane_owner(&state, 999), None);
            tab.id
        };

        let ws = find_workspace_mut(&mut state, ws_id).expect("workspace");
        let tab = find_tab_mut(ws, tab_id).expect("tab");
        tab.title = Some("  logs  ".to_string());
        assert_eq!(tab_custom_title(tab), Some("logs"));
        tab.title = Some("   ".to_string());
        assert_eq!(tab_custom_title(tab), None);
        let pane = tab.panes.get_mut(&pane).expect("pane");
        pane.title = Some(" editor ".to_string());
        assert_eq!(pane_title_custom(pane), Some("editor"));
        pane.title = Some(String::new());
        assert_eq!(pane_title_custom(pane), None);
    }
}
