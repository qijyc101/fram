//! Persistent layout model: workspaces, tabs, panes and the split tree.
//!
//! The layout tree is `Leaf(pane)` / `Split { axis, ratio, first, second }`. A ratio of `500`
//! (per mille of the space given to `first`) means an even split; valid ratios are
//! [`RATIO_MIN`]..=[`RATIO_MAX`]. Floating panes live in a separate per-tab list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ids::{IdGen, PaneId, TabId, WorkspaceId};

/// Schema version written into `state.json`.
pub const STATE_SCHEMA_VERSION: u32 = 1;

/// Smallest ratio (per mille) a split node may carry.
pub const RATIO_MIN: u16 = 100;
/// Largest ratio (per mille) a split node may carry.
pub const RATIO_MAX: u16 = 900;
/// Even split (50%).
pub const RATIO_EVEN: u16 = 500;
/// Smallest width a persisted floating pane is clamped to.
pub const FLOATING_MIN_WIDTH: u16 = 4;
/// Smallest height a persisted floating pane is clamped to.
pub const FLOATING_MIN_HEIGHT: u16 = 2;

/// Path from the split-tree root to a node: `false` takes `first`, `true` takes `second`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SplitPath(pub Vec<bool>);

/// Split direction. `Horizontal` places the two children left and right of each other;
/// `Vertical` places them one above the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// Direction used for focus movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// A cell position or size anchor in the workspace area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pos {
    pub x: u16,
    pub y: u16,
}

/// Edge of the workspace area (used when tiling a floating pane back).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Binary split tree node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SplitNode {
    Empty,
    Leaf {
        pane: PaneId,
    },
    Split {
        axis: Axis,
        /// Per mille (`RATIO_MIN..=RATIO_MAX`) of the space given to `first`.
        ratio: u16,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    /// A tree holding a single pane.
    pub fn leaf(pane: PaneId) -> SplitNode {
        SplitNode::Leaf { pane }
    }

    /// Returns the pane id if this node is a leaf.
    pub fn as_leaf(&self) -> Option<PaneId> {
        match self {
            SplitNode::Leaf { pane } => Some(*pane),
            _ => None,
        }
    }

    /// Collects all pane ids in tree order.
    pub fn pane_ids(&self, out: &mut Vec<PaneId>) {
        match self {
            SplitNode::Empty => {}
            SplitNode::Leaf { pane } => out.push(*pane),
            SplitNode::Split { first, second, .. } => {
                first.pane_ids(out);
                second.pane_ids(out);
            }
        }
    }
}

/// A tiled terminal pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub id: PaneId,
    pub cwd: PathBuf,
    /// Program and arguments to run; empty means the configured/default shell.
    #[serde(default)]
    pub argv: Vec<String>,
    pub title: Option<String>,
}

/// A floating pane with its geometry inside the workspace area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingPane {
    pub pane: PaneId,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub z: u32,
}

/// Serializes the pane map as a list of `[pane_id, pane]` pairs.
///
/// JSON object keys are always strings, and serde's internally tagged enums (used by the
/// protocol for `Snapshot` and `View`) buffer values before knowing the target type, which
/// breaks integer map keys. A sequence of pairs keeps `Tab` usable inside those messages as
/// well as in `state.json`.
mod pane_map {
    use std::collections::BTreeMap;

    use serde::de::{Deserialize, Deserializer};
    use serde::ser::{SerializeSeq, Serializer};

    use super::{Pane, PaneId};

    pub fn serialize<S>(map: &BTreeMap<PaneId, Pane>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(map.len()))?;
        for (id, pane) in map {
            seq.serialize_element(&(id, pane))?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<PaneId, Pane>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries = Vec::<(PaneId, Pane)>::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

/// A tab holds a split tree, optional floating panes and all pane metadata it owns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub title: Option<String>,
    pub root: SplitNode,
    #[serde(default)]
    pub floating: Vec<FloatingPane>,
    #[serde(default, with = "pane_map")]
    pub panes: BTreeMap<PaneId, Pane>,
    pub active_pane: Option<PaneId>,
}

impl Tab {
    /// Ids of all panes belonging to this tab: tiled panes in tree order followed by floating
    /// panes.
    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::new();
        self.root.pane_ids(&mut ids);
        for floating in &self.floating {
            if !ids.contains(&floating.pane) {
                ids.push(floating.pane);
            }
        }
        ids
    }

    /// Returns `true` if `pane` is one of the floating panes of this tab.
    pub fn is_floating(&self, pane: PaneId) -> bool {
        self.floating.iter().any(|f| f.pane == pane)
    }
}

/// A workspace is a named project folder with its own tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub path: PathBuf,
    pub tabs: Vec<Tab>,
    pub active_tab: Option<TabId>,
}

impl Workspace {
    /// The currently active tab, if any.
    pub fn active_tab(&self) -> Option<&Tab> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// The currently active tab, if any (mutable).
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active_tab?;
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }
}

/// Everything that is persisted to `state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedState {
    pub schema_version: u32,
    pub next_id: u64,
    pub workspaces: Vec<Workspace>,
    pub active_workspace: Option<WorkspaceId>,
    /// Whether the user collapsed the sidebar to the expand arrow on the tab bar.
    #[serde(default)]
    pub sidebar_collapsed: bool,
}

impl PersistedState {
    /// Builds the initial state for a fresh server: one workspace, one tab and one pane.
    ///
    /// Returns the state together with the id of the created pane.
    pub fn single_pane(
        workspace_name: &str,
        workspace_path: &Path,
        cwd: &Path,
    ) -> (PersistedState, PaneId) {
        let mut ids = IdGen::default();
        let workspace_id = ids.alloc();
        let tab_id = ids.alloc();
        let pane_id = ids.alloc();

        let pane = Pane {
            id: pane_id,
            cwd: cwd.to_path_buf(),
            argv: Vec::new(),
            title: None,
        };
        let mut panes = BTreeMap::new();
        panes.insert(pane_id, pane);

        let tab = Tab {
            id: tab_id,
            title: None,
            root: SplitNode::leaf(pane_id),
            floating: Vec::new(),
            panes,
            active_pane: Some(pane_id),
        };
        let workspace = Workspace {
            id: workspace_id,
            name: workspace_name.to_string(),
            path: workspace_path.to_path_buf(),
            tabs: vec![tab],
            active_tab: Some(tab_id),
        };

        let state = PersistedState {
            schema_version: STATE_SCHEMA_VERSION,
            next_id: ids.peek(),
            workspaces: vec![workspace],
            active_workspace: Some(workspace_id),
            sidebar_collapsed: false,
        };

        (state, pane_id)
    }

    /// The currently active workspace, if any.
    pub fn active_workspace(&self) -> Option<&Workspace> {
        let id = self.active_workspace?;
        self.workspaces.iter().find(|ws| ws.id == id)
    }

    /// The currently active workspace, if any (mutable).
    pub fn active_workspace_mut(&mut self) -> Option<&mut Workspace> {
        let id = self.active_workspace?;
        self.workspaces.iter_mut().find(|ws| ws.id == id)
    }

    /// The currently active tab of the active workspace, if any.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_workspace()?.active_tab()
    }

    /// The currently active tab of the active workspace, if any (mutable).
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_workspace_mut()?.active_tab_mut()
    }

    /// All pane ids of the active tab in tree order (tiled first, then floating).
    pub fn active_tab_pane_ids(&self) -> Vec<PaneId> {
        self.active_tab().map(Tab::pane_ids).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pane_builds_a_consistent_state() {
        let (state, pane_id) =
            PersistedState::single_pane("proj", Path::new("/work/proj"), Path::new("/work/proj"));

        assert_eq!(state.schema_version, STATE_SCHEMA_VERSION);
        assert_eq!(pane_id, 3);
        assert_eq!(state.next_id, 4);
        assert_eq!(state.workspaces.len(), 1);

        let workspace = state.active_workspace().expect("active workspace");
        assert_eq!(workspace.name, "proj");
        assert_eq!(workspace.path, PathBuf::from("/work/proj"));
        assert_eq!(workspace.id, 1);

        let tab = state.active_tab().expect("active tab");
        assert_eq!(tab.id, 2);
        assert_eq!(tab.active_pane, Some(pane_id));
        assert_eq!(tab.root, SplitNode::Leaf { pane: pane_id });
        assert!(tab.floating.is_empty());

        let pane = tab.panes.get(&pane_id).expect("pane");
        assert_eq!(pane.id, pane_id);
        assert_eq!(pane.cwd, PathBuf::from("/work/proj"));
        assert!(pane.argv.is_empty());
        assert_eq!(pane.title, None);
        assert_eq!(state.active_tab_pane_ids(), vec![pane_id]);
    }

    #[test]
    fn persisted_state_json_roundtrip() {
        let (state, pane_id) =
            PersistedState::single_pane("demo", Path::new("/tmp/demo"), Path::new("/tmp/demo"));
        let json = serde_json::to_string_pretty(&state).expect("serialize");
        let parsed: PersistedState = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed, state);
        assert_eq!(parsed.active_tab_pane_ids(), vec![pane_id]);
    }

    #[test]
    fn split_tree_json_roundtrip() {
        let tree = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 400,
            first: Box::new(SplitNode::Leaf { pane: 1 }),
            second: Box::new(SplitNode::Split {
                axis: Axis::Vertical,
                ratio: 500,
                first: Box::new(SplitNode::Leaf { pane: 2 }),
                second: Box::new(SplitNode::Empty),
            }),
        };
        let json = serde_json::to_string(&tree).expect("serialize");
        let parsed: SplitNode = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed, tree);
        assert!(json.contains("\"kind\":\"split\""));
        assert!(json.contains("\"axis\":\"horizontal\""));
    }

    #[test]
    fn split_tree_collects_panes_in_order() {
        let tree = SplitNode::Split {
            axis: Axis::Vertical,
            ratio: 50,
            first: Box::new(SplitNode::Leaf { pane: 7 }),
            second: Box::new(SplitNode::Leaf { pane: 9 }),
        };
        let mut ids = Vec::new();
        tree.pane_ids(&mut ids);

        assert_eq!(ids, vec![7, 9]);
        assert_eq!(SplitNode::Empty.as_leaf(), None);
        assert_eq!(tree.as_leaf(), None);
    }

    #[test]
    fn floating_and_tiled_panes_are_listed() {
        let tab = Tab {
            id: 2,
            title: Some("tabs".to_string()),
            root: SplitNode::Leaf { pane: 3 },
            floating: vec![FloatingPane {
                pane: 5,
                x: 1,
                y: 2,
                w: 30,
                h: 10,
                z: 1,
            }],
            panes: BTreeMap::new(),
            active_pane: Some(3),
        };

        assert_eq!(tab.pane_ids(), vec![3, 5]);
        assert!(tab.is_floating(5));
        assert!(!tab.is_floating(3));
    }

    #[test]
    fn wire_literals_for_enums() {
        assert_eq!(
            serde_json::to_string(&Axis::Horizontal).expect("axis"),
            "\"horizontal\""
        );
        assert_eq!(serde_json::to_string(&Dir::Down).expect("dir"), "\"down\"");
        assert_eq!(serde_json::to_string(&Edge::Top).expect("edge"), "\"top\"");
        assert_eq!(
            serde_json::to_string(&Pos { x: 3, y: 4 }).expect("pos"),
            "{\"x\":3,\"y\":4}"
        );
    }
}
