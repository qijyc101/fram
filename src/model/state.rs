//! Persistent layout model: workspaces, tabs, panes and the split tree.
//!
//! The layout tree is `Leaf(pane)` / `Split { axis, ratio, first, second }`. A ratio of `500`
//! (per mille of the space given to `first`) means an even split; valid ratios are
//! [`RATIO_MIN`]..=[`RATIO_MAX`]. Floating panes live in a separate per-tab list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ids::{FIRST_ID, PaneId, TabId, WorkspaceId};

/// Schema version written into `state.json`.
pub const STATE_SCHEMA_VERSION: u32 = 1;

/// Denominator of persisted split ratios.
pub const RATIO_SCALE: u32 = 1000;
/// Smallest ratio (per mille) a split node may carry.
pub const RATIO_MIN: u16 = 100;
/// Largest ratio (per mille) a split node may carry.
pub const RATIO_MAX: u16 = 900;
/// Even split (50%).
pub const RATIO_EVEN: u16 = 500;

/// Keep the floor convention used by existing state files.
pub(crate) fn split_offset(total: u16, ratio: u16) -> u32 {
    u32::from(total) * u32::from(ratio) / RATIO_SCALE
}

/// First ratio reaching the requested cell, or the closer neighbour if a large
/// split skips that cell. Ties favour the upper boundary.
pub(crate) fn split_ratio(total: u16, offset: u16) -> u16 {
    let target = u32::from(offset);
    let upper = (target * RATIO_SCALE)
        .div_ceil(u32::from(total).max(1))
        .clamp(u32::from(RATIO_MIN), u32::from(RATIO_MAX)) as u16;
    if upper > RATIO_MIN
        && split_offset(total, upper - 1).abs_diff(target)
            < split_offset(total, upper).abs_diff(target)
    {
        upper - 1
    } else {
        upper
    }
}

/// Smallest width a persisted floating pane is clamped to.
pub const FLOATING_MIN_WIDTH: u16 = 4;
/// Smallest height a persisted floating pane is clamped to.
pub const FLOATING_MIN_HEIGHT: u16 = 2;
/// Maximum size in bytes of a persisted pane startup command.
pub const STARTUP_COMMAND_MAX_BYTES: usize = 4096;
/// Maximum delay in milliseconds before a pane runs its startup command.
pub const STARTUP_COMMAND_DELAY_MAX_MS: u32 = 60_000;

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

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
    /// Optional shell command executed on restore or restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_command: Option<String>,
    /// Delay in milliseconds before this pane's startup command runs (`0` immediate).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub startup_command_delay_ms: u32,
    pub title: Option<String>,
}

/// Why a pane startup command is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupCommandError {
    /// The command contains a control character (including `\n`, `\r`, `\t`).
    ControlCharacter,
    /// The trimmed command exceeds [`STARTUP_COMMAND_MAX_BYTES`] UTF-8 bytes.
    TooLong,
}

impl std::fmt::Display for StartupCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartupCommandError::ControlCharacter => f.write_str("contains control characters"),
            StartupCommandError::TooLong => f.write_str("too long"),
        }
    }
}

impl std::error::Error for StartupCommandError {}

/// Validates and normalizes a persisted pane startup command.
///
/// Control characters are rejected before trimming, so newlines, tabs and escape sequences
/// cannot slip in through surrounding whitespace. Outer whitespace is trimmed; an empty result
/// clears the command (`Ok(None)`) and oversized input is rejected rather than truncated.
pub fn normalize_startup_command(raw: &str) -> Result<Option<String>, StartupCommandError> {
    if raw.chars().any(char::is_control) {
        return Err(StartupCommandError::ControlCharacter);
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    if trimmed.len() > STARTUP_COMMAND_MAX_BYTES {
        return Err(StartupCommandError::TooLong);
    }

    Ok(Some(trimmed.to_string()))
}

/// A floating pane with its workspace-relative geometry.
///
/// `x` and `y` are signed offsets from the workspace origin and may be negative or extend beyond
/// the workspace (the pane can be dragged partially or fully off-screen); `w` and `h` are sizes in
/// cells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingPane {
    pub pane: PaneId,
    pub x: i32,
    pub y: i32,
    pub w: u16,
    pub h: u16,
    pub z: u32,
    #[serde(default)]
    pub minimized: bool,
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

    pub fn is_minimized(&self, pane: PaneId) -> bool {
        self.floating.iter().any(|f| f.pane == pane && f.minimized)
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
    /// Whether the user collapsed the sidebar to the toggle button on the tab bar.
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
        let workspace_id = FIRST_ID;
        let tab_id = workspace_id + 1;
        let pane_id = tab_id + 1;

        let pane = Pane {
            id: pane_id,
            cwd: cwd.to_path_buf(),
            argv: Vec::new(),
            startup_command: None,
            startup_command_delay_ms: 0,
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
            next_id: pane_id + 1,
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
        assert_eq!(pane.startup_command, None);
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
                minimized: false,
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

    #[test]
    fn normalize_startup_command_trims_and_preserves_inner_text() {
        assert_eq!(
            normalize_startup_command("  cargo test -- --nocapture  "),
            Ok(Some("cargo test -- --nocapture".to_string()))
        );
        assert_eq!(
            normalize_startup_command("  echo  привет   мир  "),
            Ok(Some("echo  привет   мир".to_string()))
        );
    }

    #[test]
    fn normalize_startup_command_empty_or_blank_is_none() {
        assert_eq!(normalize_startup_command(""), Ok(None));
        assert_eq!(normalize_startup_command("   "), Ok(None));
        assert_eq!(normalize_startup_command(" \u{00A0} "), Ok(None));
    }

    #[test]
    fn normalize_startup_command_rejects_control_characters_before_trim() {
        let cases = [
            "echo hi\n",
            "\necho hi",
            "echo\nhi",
            "echo\thi",
            "\techo hi",
            "echo\rhi",
            "echo\0hi",
            "\u{1b}[31mred",
            "echo hi\u{7f}",
            "echo hi\u{0085}",
            "echo\u{0085}hi",
        ];
        for raw in cases {
            assert_eq!(
                normalize_startup_command(raw),
                Err(StartupCommandError::ControlCharacter),
                "raw={raw:?}"
            );
        }
        assert_eq!(
            StartupCommandError::ControlCharacter.to_string(),
            "contains control characters"
        );
        assert_eq!(StartupCommandError::TooLong.to_string(), "too long");
    }

    #[test]
    fn normalize_startup_command_enforces_byte_limit() {
        let exact = "a".repeat(STARTUP_COMMAND_MAX_BYTES);
        assert_eq!(normalize_startup_command(&exact), Ok(Some(exact.clone())));
        let padded = format!("  {exact}  ");
        assert_eq!(normalize_startup_command(&padded), Ok(Some(exact.clone())));

        let too_long = "a".repeat(STARTUP_COMMAND_MAX_BYTES + 1);
        assert_eq!(
            normalize_startup_command(&too_long),
            Err(StartupCommandError::TooLong)
        );

        // Multibyte characters are counted in UTF-8 bytes, not scalar values.
        let multibyte_exact = "я".repeat(STARTUP_COMMAND_MAX_BYTES / 2);
        assert_eq!(multibyte_exact.len(), STARTUP_COMMAND_MAX_BYTES);
        assert_eq!(
            normalize_startup_command(&multibyte_exact),
            Ok(Some(multibyte_exact.clone()))
        );
        let multibyte_over = format!("{multibyte_exact}я");
        assert_eq!(multibyte_over.len(), STARTUP_COMMAND_MAX_BYTES + 2);
        assert_eq!(
            normalize_startup_command(&multibyte_over),
            Err(StartupCommandError::TooLong)
        );
    }

    #[test]
    fn startup_command_serde_roundtrip_and_omission() {
        let pane = Pane {
            id: 3,
            cwd: PathBuf::from("/work/proj"),
            argv: Vec::new(),
            startup_command: Some("opencode".to_string()),
            startup_command_delay_ms: 1500,
            title: None,
        };
        let json = serde_json::to_string(&pane).expect("serialize");
        assert!(json.contains("\"startup_command\":\"opencode\""));
        assert!(json.contains("\"startup_command_delay_ms\":1500"));
        let parsed: Pane = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, pane);

        let mut plain = pane;
        plain.startup_command = None;
        plain.startup_command_delay_ms = 0;
        let value = serde_json::to_value(&plain).expect("serialize");
        assert!(value.get("startup_command").is_none());
        assert!(value.get("startup_command_delay_ms").is_none());
        let reparsed: Pane = serde_json::from_value(value).expect("deserialize");
        assert_eq!(reparsed.startup_command, None);
        assert_eq!(reparsed.startup_command_delay_ms, 0);
    }

    #[test]
    fn legacy_pane_json_without_startup_command_decodes_to_none() {
        let legacy = serde_json::json!({
            "id": 3,
            "cwd": "/work/proj",
            "argv": [],
            "title": null
        });
        let pane: Pane = serde_json::from_value(legacy).expect("legacy pane");

        assert_eq!(pane.id, 3);
        assert_eq!(pane.startup_command, None);
        assert_eq!(pane.startup_command_delay_ms, 0);
    }
}
