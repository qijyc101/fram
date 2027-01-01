//! Read-only view helpers over the model shared by server and client.

use crate::config::Lang;
use crate::i18n;
use crate::model::ids::{PaneId, TabId, WorkspaceId};
use crate::model::state::{Pane, PersistedState, SplitNode, Tab, Workspace};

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

/// Returns `true` if `pane` has user-configured metadata that closing it would discard.
///
/// `cwd` is excluded because it is updated automatically from OSC 7; `id` is identity only.
pub fn pane_is_configured(pane: &Pane) -> bool {
    let has_startup_command = pane
        .startup_command
        .as_deref()
        .is_some_and(|command| !command.trim().is_empty());
    has_startup_command
        || pane.startup_command_delay_ms != 0
        || !pane.argv.is_empty()
        || pane_title_custom(pane).is_some()
}

/// Returns `true` if closing `tab` would discard configured content, layout or a custom title.
///
/// A single default pane with the default tab title and no configured pane metadata closes
/// without confirmation; any custom tab title, more than one pane or configured pane metadata
/// requires confirmation.
pub fn tab_needs_close_confirmation(tab: &Tab) -> bool {
    tab_custom_title(tab).is_some()
        || tab.pane_ids().len() > 1
        || tab.panes.values().any(pane_is_configured)
}

/// The custom title of a tab, if one is set and non-empty.
pub fn tab_custom_title(tab: &Tab) -> Option<&str> {
    tab.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

/// Keep tab sizing and rendering in agreement without allocating during layout.
pub fn tab_display_title(tab: &Tab, lang: Lang) -> &str {
    tab_custom_title(tab)
        .or_else(|| {
            tab.active_pane
                .and_then(|id| tab.panes.get(&id))
                .and_then(pane_title_custom)
        })
        .unwrap_or_else(|| i18n::t(lang, "tab.default_title"))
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

/// Returns `true` if `node` holds a leaf for `pane`.
fn tree_contains_pane(node: &SplitNode, pane: PaneId) -> bool {
    match node {
        SplitNode::Empty => false,
        SplitNode::Leaf { pane: leaf } => *leaf == pane,
        SplitNode::Split { first, second, .. } => {
            tree_contains_pane(first, pane) || tree_contains_pane(second, pane)
        }
    }
}

/// Returns `true` if `pane` belongs to `tab` (tiled, floating or in its pane map).
pub fn tab_contains_pane(tab: &Tab, pane: PaneId) -> bool {
    tab.panes.contains_key(&pane) || tab.is_floating(pane) || tree_contains_pane(&tab.root, pane)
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
    state.workspaces.iter().find_map(|ws| {
        ws.tabs
            .iter()
            .find(|tab| tab_contains_pane(tab, pane))
            .map(|tab| (ws.id, tab.id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ops::fixtures as ops;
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

    #[test]
    fn pane_owner_covers_tiled_floating_and_metadata_only_panes() {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        let first = ops::alloc_id(&mut state);
        let ws1 = ops::new_workspace(&mut state, "one".to_string(), PathBuf::from("/one"), first);
        let second = ops::alloc_id(&mut state);
        let ws2 = ops::new_workspace(&mut state, "two".to_string(), PathBuf::from("/two"), second);
        let tiled = ops::alloc_id(&mut state);
        let floating = ops::alloc_id(&mut state);
        let metadata_only = ops::alloc_id(&mut state);
        let tab1 = state.workspaces[0].tabs[0].id;
        let tab2 = state.workspaces[1].tabs[0].id;
        {
            let ws = find_workspace_mut(&mut state, ws2).expect("ws2");
            let tab = find_tab_mut(ws, tab2).expect("tab2");
            assert!(ops::split_leaf(
                &mut tab.root,
                second,
                crate::model::Axis::Horizontal,
                tiled,
                500
            ));
            for id in [tiled, floating, metadata_only] {
                tab.panes.insert(
                    id,
                    Pane {
                        id,
                        cwd: PathBuf::from("/two"),
                        argv: Vec::new(),
                        startup_command: None,
                        startup_command_delay_ms: 0,
                        title: None,
                    },
                );
            }
            tab.floating.push(crate::model::FloatingPane {
                pane: floating,
                x: 1,
                y: 2,
                w: 10,
                h: 5,
                z: 1,
                minimized: false,
            });
        }

        let ws2_tab = (ws2, tab2);
        assert_eq!(pane_owner(&state, first), Some((ws1, tab1)));
        assert_eq!(pane_owner(&state, second), Some(ws2_tab));
        assert_eq!(pane_owner(&state, tiled), Some(ws2_tab));
        assert_eq!(pane_owner(&state, floating), Some(ws2_tab));
        assert_eq!(pane_owner(&state, metadata_only), Some(ws2_tab));
        assert_eq!(pane_owner(&state, 999), None);
        assert_eq!(find_workspace(&state, 999), None);

        let mut cloned = state.clone();
        let tab = find_tab_mut(&mut cloned.workspaces[1], tab2).expect("tab2");
        assert!(tab_contains_pane(tab, second));
        assert!(tab_contains_pane(tab, tiled));
        assert!(tab_contains_pane(tab, floating));
        assert!(tab_contains_pane(tab, metadata_only));
        assert!(!tab_contains_pane(tab, first));
        assert!(!tab_contains_pane(tab, 999));
        assert_eq!(all_panes(tab), vec![second, tiled, floating]);

        // Moving panes between floating and tiled keeps the same owner.
        let mut moved = state.clone();
        {
            let tab = moved.workspaces[1].tabs.first_mut().expect("tab2");
            assert!(ops::tile_back(tab, floating));
            assert!(!tab.is_floating(floating));
            assert_eq!(all_panes(tab), vec![second, tiled, floating]);
            assert!(ops::make_floating(tab, tiled, (1, 2, 10, 5)));
            assert!(tab.is_floating(tiled));
        }
        assert_eq!(pane_owner(&moved, floating), Some(ws2_tab));
        assert_eq!(pane_owner(&moved, tiled), Some(ws2_tab));
        assert_eq!(pane_owner(&moved, 999), None);
    }

    #[test]
    fn pane_is_configured_checks_every_metadata_field() {
        let base = Pane {
            id: 3,
            cwd: PathBuf::from("/tmp/work"),
            argv: Vec::new(),
            startup_command: None,
            startup_command_delay_ms: 0,
            title: None,
        };
        assert!(!pane_is_configured(&base));

        // cwd alone (updated automatically from OSC 7) is not configuration.
        let moved = Pane {
            cwd: PathBuf::from("/tmp/elsewhere"),
            ..base.clone()
        };
        assert!(!pane_is_configured(&moved));

        let blank_title = Pane {
            title: Some("   ".to_string()),
            ..base.clone()
        };
        assert!(!pane_is_configured(&blank_title));
        let titled = Pane {
            title: Some(" editor ".to_string()),
            ..base.clone()
        };
        assert!(pane_is_configured(&titled));

        let with_argv = Pane {
            argv: vec!["zsh".to_string(), "-l".to_string()],
            ..base.clone()
        };
        assert!(pane_is_configured(&with_argv));

        let delayed = Pane {
            startup_command_delay_ms: 10,
            ..base.clone()
        };
        assert!(pane_is_configured(&delayed));

        let blank_command = Pane {
            startup_command: Some("   ".to_string()),
            ..base.clone()
        };
        assert!(!pane_is_configured(&blank_command));
        let command = Pane {
            startup_command: Some(" cargo test ".to_string()),
            ..base
        };
        assert!(pane_is_configured(&command));
    }

    #[test]
    fn tab_close_confirmation_checks_title_pane_count_and_metadata() {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        let pane_id = ops::alloc_id(&mut state);
        let ws_id =
            ops::new_workspace(&mut state, "proj".to_string(), PathBuf::from("/p"), pane_id);
        let ws = find_workspace(&state, ws_id).expect("workspace");
        let tab = ws.tabs.first().expect("tab");
        assert!(!tab_needs_close_confirmation(tab));
        assert!(!pane_is_configured(tab.panes.get(&pane_id).expect("pane")));

        // A custom tab title requires confirmation; a blank one does not.
        let ws = find_workspace_mut(&mut state, ws_id).expect("workspace");
        let tab = ws.tabs.first_mut().expect("tab");
        tab.title = Some("  ".to_string());
        assert!(!tab_needs_close_confirmation(tab));
        tab.title = Some(" logs ".to_string());
        assert!(tab_needs_close_confirmation(tab));
        tab.title = None;

        // Any configured pane metadata inside the single-pane tab requires confirmation.
        tab.panes.get_mut(&pane_id).expect("pane").startup_command = Some("cargo test".to_string());
        assert!(tab_needs_close_confirmation(tab));
        tab.panes.get_mut(&pane_id).expect("pane").startup_command = None;
        assert!(!tab_needs_close_confirmation(tab));

        // More than one pane in the tab requires confirmation even when both are default.
        let second = ops::alloc_id(&mut state);
        {
            let ws = find_workspace_mut(&mut state, ws_id).expect("workspace");
            let tab = ws.tabs.first_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                pane_id,
                crate::model::Axis::Horizontal,
                second,
                500
            ));
            let panes = &mut tab.panes;
            let mut second_pane = panes.get(&pane_id).expect("pane").clone();
            second_pane.id = second;
            panes.insert(second, second_pane);
        }
        let ws = find_workspace(&state, ws_id).expect("workspace");
        let tab = ws.tabs.first().expect("tab");
        assert!(tab_needs_close_confirmation(tab));
    }

    #[test]
    fn pane_display_title_prefers_custom_then_osc_then_default() {
        let default = i18n::t(Lang::En, "pane.default_title");
        let exited = i18n::t(Lang::En, "pane.exited");
        assert_eq!(
            pane_display_title(Some("  custom  "), Some(" osc "), false, Lang::En),
            "custom"
        );
        assert_eq!(
            pane_display_title(Some("   "), Some(" osc "), false, Lang::En),
            "osc"
        );
        assert_eq!(pane_display_title(None, None, false, Lang::En), default);
        assert_eq!(
            pane_display_title(Some("custom"), Some("osc"), true, Lang::En),
            format!("custom {exited}")
        );
        assert_eq!(
            pane_display_title(None, Some(" "), true, Lang::En),
            format!("{default} {exited}")
        );
    }
}
