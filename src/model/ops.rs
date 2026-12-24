//! Pure model operations on [`PersistedState`]: workspaces, tabs, panes and split trees.
//!
//! None of these functions touch terminals, the filesystem or the protocol; the server maps
//! pane ids to running [`PaneRuntime`](crate::terminal::PaneRuntime) instances separately.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::ids::{FIRST_ID, IdGen, PaneId, TabId, WorkspaceId};
use super::state::{
    Axis, Edge, FLOATING_MIN_HEIGHT, FLOATING_MIN_WIDTH, FloatingPane, Pane, PersistedState,
    RATIO_EVEN, RATIO_MAX, RATIO_MIN, STARTUP_COMMAND_DELAY_MAX_MS, STATE_SCHEMA_VERSION,
    SplitNode, SplitPath, Tab, Workspace, normalize_startup_command,
};

/// Reserve all identifiers for a mutation of a validated model before editing it.
pub fn reserve_ids<const N: usize>(state: &mut PersistedState) -> Option<[u64; N]> {
    let mut ids = IdGen::new(state.next_id);
    let reserved = ids.reserve()?;
    state.next_id = ids.peek();
    Some(reserved)
}

pub fn alloc_id(state: &mut PersistedState) -> Option<u64> {
    let [id] = reserve_ids(state)?;
    Some(id)
}

fn build_tab(id: TabId, title: Option<String>, first_pane: PaneId, cwd: PathBuf) -> Tab {
    let pane = Pane {
        id: first_pane,
        cwd,
        argv: Vec::new(),
        startup_command: None,
        startup_command_delay_ms: 0,
        title: None,
    };
    let mut panes = BTreeMap::new();
    panes.insert(first_pane, pane);
    Tab {
        id,
        title,
        root: SplitNode::leaf(first_pane),
        floating: Vec::new(),
        panes,
        active_pane: Some(first_pane),
    }
}

/// Creates a workspace with one tab and one pane (`first_pane`) and makes it the active
/// workspace.
pub fn new_workspace(
    state: &mut PersistedState,
    name: String,
    path: PathBuf,
    first_pane: PaneId,
) -> Option<WorkspaceId> {
    let [workspace_id, tab_id] = reserve_ids(state)?;
    Some(insert_workspace(
        state,
        name,
        path,
        [first_pane, workspace_id, tab_id],
    ))
}

pub(crate) fn insert_workspace(
    state: &mut PersistedState,
    name: String,
    path: PathBuf,
    [first_pane, workspace_id, tab_id]: [u64; 3],
) -> WorkspaceId {
    let tab = build_tab(tab_id, None, first_pane, path.clone());
    let workspace = Workspace {
        id: workspace_id,
        name,
        path,
        tabs: vec![tab],
        active_tab: Some(tab_id),
    };
    state.workspaces.push(workspace);
    state.active_workspace = Some(workspace_id);
    workspace_id
}

/// Adds a new single-pane tab with the globally allocated `id` to `ws` and makes it active.
///
/// Tab ids come from the shared persisted counter ([`alloc_id`]) so every tab id is unique
/// across all workspaces of a state.
pub fn new_tab(ws: &mut Workspace, id: TabId, title: Option<String>, first_pane: PaneId) -> TabId {
    let tab = build_tab(id, title, first_pane, ws.path.clone());
    ws.tabs.push(tab);
    ws.active_tab = Some(id);
    id
}

fn tab_pane_ids(tab: &Tab) -> Vec<PaneId> {
    let mut ids = tab.pane_ids();
    for pane in tab.panes.keys() {
        if !ids.contains(pane) {
            ids.push(*pane);
        }
    }
    ids
}

/// Removes a tab, returning all pane ids it owned. When the active tab is closed the tab at
/// the same index (or the previous one) becomes active; no replacement tab is created.
pub fn close_tab(ws: &mut Workspace, tab: TabId) -> Vec<PaneId> {
    let Some(index) = ws.tabs.iter().position(|t| t.id == tab) else {
        return Vec::new();
    };
    if ws.tabs.len() <= 1 {
        return Vec::new();
    }
    let was_active = ws.active_tab == Some(tab);
    let removed = ws.tabs.remove(index);
    let panes = tab_pane_ids(&removed);
    if was_active {
        ws.active_tab = if ws.tabs.is_empty() {
            None
        } else {
            let next = index.min(ws.tabs.len() - 1);
            Some(ws.tabs[next].id)
        };
    }
    panes
}

/// Removes a workspace, returning all pane ids it owned. When the active workspace is closed
/// its neighbor becomes active (or `None` when none remain).
pub fn close_workspace(state: &mut PersistedState, id: WorkspaceId) -> Vec<PaneId> {
    let Some(index) = state.workspaces.iter().position(|ws| ws.id == id) else {
        return Vec::new();
    };
    let was_active = state.active_workspace == Some(id);
    let removed = state.workspaces.remove(index);
    let mut panes = Vec::new();
    for tab in &removed.tabs {
        for pane in tab_pane_ids(tab) {
            if !panes.contains(&pane) {
                panes.push(pane);
            }
        }
    }
    if was_active {
        state.active_workspace = if state.workspaces.is_empty() {
            None
        } else {
            let next = index.min(state.workspaces.len() - 1);
            Some(state.workspaces[next].id)
        };
    }
    panes
}

/// Moves tab `tab` to the final index `to` inside `ws`, clamping `to` to the last slot.
///
/// The active tab, active panes, pane metadata and split geometry are preserved because only
/// the `Vec` order changes. Returns `false` when `tab` is absent or already at the clamped index.
pub fn move_tab_to(ws: &mut Workspace, tab: TabId, to: usize) -> bool {
    let Some(from) = ws.tabs.iter().position(|t| t.id == tab) else {
        return false;
    };
    let target = to.min(ws.tabs.len().saturating_sub(1));
    if target == from {
        return false;
    }
    let moved = ws.tabs.remove(from);
    ws.tabs.insert(target, moved);
    true
}

/// Moves workspace `workspace` to the final index `to` in the sidebar order, clamping `to` to
/// the last slot.
///
/// The active workspace, tabs, panes and focus are preserved. Returns `false` when the workspace
/// is absent or already at the clamped index.
pub fn move_workspace_to(state: &mut PersistedState, workspace: WorkspaceId, to: usize) -> bool {
    let Some(from) = state.workspaces.iter().position(|ws| ws.id == workspace) else {
        return false;
    };
    let target = to.min(state.workspaces.len().saturating_sub(1));
    if target == from {
        return false;
    }
    let moved = state.workspaces.remove(from);
    state.workspaces.insert(target, moved);
    true
}

/// Splits the leaf holding `target` into a new split with `new_pane` as the second child.
pub fn split_leaf(
    root: &mut SplitNode,
    target: PaneId,
    axis: Axis,
    new_pane: PaneId,
    ratio: u16,
) -> bool {
    split_leaf_ordered(root, target, axis, new_pane, ratio, false)
}

/// Splits the leaf holding `target` along `axis`, placing `new_pane` as `first` when requested.
fn split_leaf_ordered(
    root: &mut SplitNode,
    target: PaneId,
    axis: Axis,
    new_pane: PaneId,
    ratio: u16,
    new_first: bool,
) -> bool {
    match root {
        SplitNode::Leaf { pane } if *pane == target => {
            let existing = Box::new(SplitNode::Leaf { pane: *pane });
            let incoming = Box::new(SplitNode::Leaf { pane: new_pane });
            let (first, second) = if new_first {
                (incoming, existing)
            } else {
                (existing, incoming)
            };
            *root = SplitNode::Split {
                axis,
                ratio: ratio.clamp(RATIO_MIN, RATIO_MAX),
                first,
                second,
            };
            true
        }
        SplitNode::Split { first, second, .. } => {
            split_leaf_ordered(first, target, axis, new_pane, ratio, new_first)
                || split_leaf_ordered(second, target, axis, new_pane, ratio, new_first)
        }
        _ => false,
    }
}

/// Splits the leaf holding `target` at `edge` so `new_pane` lands on that side of the target.
///
/// Left/Top place `new_pane` as the first child and Right/Bottom as the second child at an even
/// ratio. Returns `false` without mutating the tree when `target` is missing or `new_pane`
/// already exists in the tree.
pub fn split_leaf_at_edge(
    root: &mut SplitNode,
    target: PaneId,
    new_pane: PaneId,
    edge: Edge,
) -> bool {
    let mut existing = Vec::new();
    root.pane_ids(&mut existing);
    if existing.contains(&new_pane) || !existing.contains(&target) {
        return false;
    }
    let (axis, new_first) = match edge {
        Edge::Left => (Axis::Horizontal, true),
        Edge::Right => (Axis::Horizontal, false),
        Edge::Top => (Axis::Vertical, true),
        Edge::Bottom => (Axis::Vertical, false),
    };
    split_leaf_ordered(root, target, axis, new_pane, RATIO_EVEN, new_first)
}

/// Inserts `pane` into a tree: an empty tree becomes a leaf, otherwise the rightmost leaf is
/// split horizontally at an even ratio.
pub fn insert_root_pane(root: &mut SplitNode, pane: PaneId) -> bool {
    if matches!(root, SplitNode::Empty) {
        *root = SplitNode::Leaf { pane };
        return true;
    }
    match last_leaf(root) {
        Some(last) => split_leaf(root, last, Axis::Horizontal, pane, RATIO_EVEN),
        None => {
            *root = SplitNode::Leaf { pane };
            true
        }
    }
}

/// Removes the leaf holding `target`; splits with an empty child collapse to the sibling.
pub fn remove_leaf(root: &mut SplitNode, target: PaneId) -> bool {
    let removed = remove_leaf_inner(root, target);
    if removed {
        collapse_empty(root);
    }
    removed
}

fn remove_leaf_inner(node: &mut SplitNode, target: PaneId) -> bool {
    match node {
        SplitNode::Empty => false,
        SplitNode::Leaf { pane } => {
            if *pane == target {
                *node = SplitNode::Empty;
                true
            } else {
                false
            }
        }
        SplitNode::Split { first, second, .. } => {
            remove_leaf_inner(first, target) || remove_leaf_inner(second, target)
        }
    }
}

fn collapse_empty(node: &mut SplitNode) {
    if let SplitNode::Split { first, second, .. } = node {
        collapse_empty(first);
        collapse_empty(second);
        if matches!(**first, SplitNode::Empty) && matches!(**second, SplitNode::Empty) {
            *node = SplitNode::Empty;
        } else if matches!(**first, SplitNode::Empty) {
            let sibling = std::mem::replace(second.as_mut(), SplitNode::Empty);
            *node = sibling;
        } else if matches!(**second, SplitNode::Empty) {
            let sibling = std::mem::replace(first.as_mut(), SplitNode::Empty);
            *node = sibling;
        }
    }
}

/// Returns the split node reached by following `path` from `root`.
pub fn find_split_mut<'a>(root: &'a mut SplitNode, path: &SplitPath) -> Option<&'a mut SplitNode> {
    let mut node = root;
    for &go_second in &path.0 {
        match node {
            SplitNode::Split { first, second, .. } => {
                node = if go_second {
                    second.as_mut()
                } else {
                    first.as_mut()
                };
            }
            _ => return None,
        }
    }
    match node {
        SplitNode::Split { .. } => Some(node),
        _ => None,
    }
}

/// Rightmost leaf of the tree.
pub fn last_leaf(root: &SplitNode) -> Option<PaneId> {
    match root {
        SplitNode::Empty => None,
        SplitNode::Leaf { pane } => Some(*pane),
        SplitNode::Split { first, second, .. } => last_leaf(second).or_else(|| last_leaf(first)),
    }
}

/// Tiled pane ids in tree order (left to right, top to bottom).
pub fn tiled_panes(root: &SplitNode) -> Vec<PaneId> {
    let mut ids = Vec::new();
    root.pane_ids(&mut ids);
    ids
}

/// Clears the focused pane of a tab.
pub fn clear_active_panes(tab: &mut Tab) {
    tab.active_pane = None;
}

/// Sorts a tab's floating panes into ascending stacking order and renumbers their `z` values
/// to `1..=n`, so removing or raising a pane never leaves gaps in the persisted z-order.
pub fn normalize_floating_z(tab: &mut Tab) {
    tab.floating.sort_by_key(|floating| floating.z);
    for (index, floating) in tab.floating.iter_mut().enumerate() {
        floating.z = u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX);
    }
}

/// Whether `pane` can be detached from the tiling: it must be a tiled leaf and at least one
/// other tiled pane must remain in the tab.
pub fn can_make_floating(tab: &Tab, pane: PaneId) -> bool {
    if tab.floating.iter().any(|f| f.pane == pane) {
        return false;
    }
    let tiled = tiled_panes(&tab.root);
    tiled.contains(&pane) && tiled.len() > 1
}

/// Removes a tiled pane from the split tree and pushes it to the top of the floating list.
///
/// Refuses to float the last remaining tiled pane so every tab always keeps one regular pane.
pub fn make_floating(tab: &mut Tab, pane: PaneId, rect: (u16, u16, u16, u16)) -> bool {
    if !can_make_floating(tab, pane) {
        return false;
    }
    if !remove_leaf(&mut tab.root, pane) {
        return false;
    }
    let z = tab
        .floating
        .iter()
        .map(|f| f.z)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    tab.floating.push(FloatingPane {
        pane,
        x: i32::from(rect.0),
        y: i32::from(rect.1),
        w: rect.2,
        h: rect.3,
        z,
        minimized: false,
    });
    normalize_floating_z(tab);
    tab.active_pane = Some(pane);
    true
}

/// Wraps the whole tree in a new split at `zone` so `pane` lands on that workspace edge.
fn insert_edge(root: &mut SplitNode, pane: PaneId, zone: Edge) -> bool {
    if matches!(root, SplitNode::Empty) {
        *root = SplitNode::leaf(pane);
        return true;
    }
    let old = std::mem::replace(root, SplitNode::Empty);
    let new_leaf = SplitNode::leaf(pane);
    let (axis, first, second) = match zone {
        Edge::Left => (Axis::Horizontal, new_leaf, old),
        Edge::Right => (Axis::Horizontal, old, new_leaf),
        Edge::Top => (Axis::Vertical, new_leaf, old),
        Edge::Bottom => (Axis::Vertical, old, new_leaf),
    };
    *root = SplitNode::Split {
        axis,
        ratio: RATIO_EVEN,
        first: Box::new(first),
        second: Box::new(second),
    };
    true
}

/// Removes a floating pane and reinserts it beside the last tiled leaf (or as root).
pub fn tile_back(tab: &mut Tab, pane: PaneId) -> bool {
    tile_back_with(tab, pane, None, Axis::Horizontal)
}

/// Removes a floating pane and reinserts it into the tiling: at `zone` (wrapping the root tree
/// at that workspace edge) when given, otherwise splitting the last leaf along
/// `fallback_axis` at an even ratio.
pub fn tile_back_with(
    tab: &mut Tab,
    pane: PaneId,
    zone: Option<Edge>,
    fallback_axis: Axis,
) -> bool {
    let Some(index) = tab.floating.iter().position(|f| f.pane == pane) else {
        return false;
    };
    tab.floating.remove(index);
    normalize_floating_z(tab);
    match zone {
        Some(edge) => {
            insert_edge(&mut tab.root, pane, edge);
        }
        None => {
            if matches!(tab.root, SplitNode::Empty) {
                tab.root = SplitNode::leaf(pane);
            } else if let Some(last) = last_leaf(&tab.root) {
                if !split_leaf(&mut tab.root, last, fallback_axis, pane, RATIO_EVEN) {
                    insert_root_pane(&mut tab.root, pane);
                }
            } else {
                tab.root = SplitNode::leaf(pane);
            }
        }
    }
    tab.active_pane = Some(pane);
    true
}

/// Removes the floating `pane` and splits the tiled `target` at `edge` so `pane` lands there.
///
/// Both the floating pane and the tiled target are validated before any mutation; on failure the
/// tab is left untouched. On success the floating entry is removed, the remaining floating
/// z-order is normalized and `pane` becomes the focused pane.
pub fn tile_back_at_pane(tab: &mut Tab, pane: PaneId, target: PaneId, edge: Edge) -> bool {
    if !tab.is_floating(pane) {
        return false;
    }
    let mut tiled = Vec::new();
    tab.root.pane_ids(&mut tiled);
    if tiled.contains(&pane) || !tiled.contains(&target) {
        return false;
    }
    if !split_leaf_at_edge(&mut tab.root, target, pane, edge) {
        return false;
    }
    tab.floating.retain(|floating| floating.pane != pane);
    normalize_floating_z(tab);
    tab.active_pane = Some(pane);
    true
}

/// Whether `pane` may be removed from `tab`.
///
/// Tiled panes need at least one other tiled pane; floating panes may only be closed while a
/// tiled pane exists. Unknown/orphan entries are always removable.
pub fn can_remove_pane(tab: &Tab, pane: PaneId) -> bool {
    let tiled = tiled_panes(&tab.root);
    if tiled.contains(&pane) {
        return tiled.len() > 1;
    }
    if tab.floating.iter().any(|f| f.pane == pane) {
        return !tiled.is_empty();
    }
    true
}

/// Removes a pane from the split tree, the floating list and the pane map.
///
/// Refuses to remove the last tiled pane of a tab (the tree is left untouched).
pub fn remove_pane_everywhere(tab: &mut Tab, pane: PaneId) -> bool {
    if !can_remove_pane(tab, pane) {
        return false;
    }
    let mut removed = remove_leaf(&mut tab.root, pane);
    let floating_before = tab.floating.len();
    tab.floating.retain(|f| f.pane != pane);
    if tab.floating.len() != floating_before {
        normalize_floating_z(tab);
        removed = true;
    }
    if tab.panes.remove(&pane).is_some() {
        removed = true;
    }
    if tab.active_pane == Some(pane) {
        tab.active_pane = None;
    }
    removed
}

fn scan_leaves(node: &SplitNode, max: &mut u64) -> u64 {
    match node {
        SplitNode::Empty => 0,
        SplitNode::Leaf { pane } => {
            *max = (*max).max(*pane);
            1
        }
        SplitNode::Split { first, second, .. } => {
            scan_leaves(first, max) + scan_leaves(second, max)
        }
    }
}

/// Bound the number of fresh IDs needed even if every entity is a duplicate.
/// A missing tab needs a tab and a pane; an empty tree needs one leaf.
fn repair_bounds(state: &PersistedState) -> (u64, u64) {
    let mut max = 0u64;
    let mut budget = 0;
    for ws in &state.workspaces {
        max = max.max(ws.id);
        budget += if ws.tabs.is_empty() { 3 } else { 1 };
        for tab in &ws.tabs {
            max = max.max(tab.id);
            for pane in tab.panes.keys() {
                max = max.max(*pane);
            }
            budget += 1 + scan_leaves(&tab.root, &mut max).max(1) + tab.floating.len() as u64;
            for floating in &tab.floating {
                max = max.max(floating.pane);
            }
        }
    }
    (max, budget.max(3))
}

fn remap_tree(node: &mut SplitNode, ids: &BTreeMap<PaneId, PaneId>) {
    match node {
        SplitNode::Empty => {}
        SplitNode::Leaf { pane } => {
            if let Some(&new) = ids.get(pane) {
                *pane = new;
            }
        }
        SplitNode::Split { first, second, .. } => {
            remap_tree(first, ids);
            remap_tree(second, ids);
        }
    }
}

fn remap_panes(tab: &mut Tab, ids: &BTreeMap<PaneId, PaneId>) {
    if ids.is_empty() {
        return;
    }
    let replace = |id| ids.get(&id).copied().unwrap_or(id);
    remap_tree(&mut tab.root, ids);
    for floating in &mut tab.floating {
        floating.pane = replace(floating.pane);
    }
    tab.active_pane = tab.active_pane.map(replace);
    tab.panes = std::mem::take(&mut tab.panes)
        .into_iter()
        .map(|(key, mut pane)| {
            pane.id = replace(key);
            (pane.id, pane)
        })
        .collect();
}

/// Only used for extreme hand-edited IDs. Include dangling references so compaction
/// cannot turn an invalid selection into a reference to an unrelated entity.
fn compact_ids(state: &mut PersistedState) {
    let mut used = BTreeSet::new();
    used.extend(state.active_workspace);
    for ws in &state.workspaces {
        used.insert(ws.id);
        used.extend(ws.active_tab);
        for tab in &ws.tabs {
            used.insert(tab.id);
            used.extend(tab.active_pane);
            used.extend(tab.panes.keys().copied());
            used.extend(tab.pane_ids());
        }
    }
    let ids: BTreeMap<_, _> = used.into_iter().zip(FIRST_ID..).collect();
    let replace = |id| ids.get(&id).copied().unwrap_or(id);
    state.active_workspace = state.active_workspace.map(replace);
    for ws in &mut state.workspaces {
        ws.id = replace(ws.id);
        ws.active_tab = ws.active_tab.map(replace);
        for tab in &mut ws.tabs {
            tab.id = replace(tab.id);
            remap_panes(tab, &ids);
        }
    }
    state.next_id = FIRST_ID + ids.len() as u64;
}

fn prepare_repair_ids(state: &mut PersistedState, issues: &mut Vec<String>) -> u64 {
    let (max_used, budget) = repair_bounds(state);
    if let Some(next) = max_used
        .checked_add(1)
        .filter(|n| n.checked_add(budget).is_some())
    {
        if state.next_id < next || state.next_id.checked_add(budget).is_none() {
            issues.push(format!("next_id {} corrected to {next}", state.next_id));
            state.next_id = next;
        }
    } else {
        compact_ids(state);
        issues.push(format!(
            "compacted ids near exhaustion (maximum {max_used})"
        ));
    }
    budget
}

/// Draw from the range checked by `prepare_repair_ids`.
fn repair_id(next: &mut u64) -> u64 {
    let id = *next;
    *next += 1;
    id
}

/// Checks the state invariants and repairs every violation it can find.
///
/// Returns human readable descriptions of all repairs that were applied. The function never
/// panics on malformed data.
pub fn validate_and_repair(state: &mut PersistedState) -> Vec<String> {
    let mut issues = Vec::new();

    if state.schema_version != STATE_SCHEMA_VERSION {
        issues.push(format!(
            "schema_version {} replaced with {STATE_SCHEMA_VERSION}",
            state.schema_version
        ));
        state.schema_version = STATE_SCHEMA_VERSION;
    }

    let budget = prepare_repair_ids(state, &mut issues);

    // Duplicate workspace ids: the first occurrence keeps its id.
    let mut seen_workspaces = BTreeSet::new();
    for index in 0..state.workspaces.len() {
        let id = state.workspaces[index].id;
        if !seen_workspaces.insert(id) {
            let new_id = repair_id(&mut state.next_id);
            issues.push(format!(
                "duplicate workspace id {id}; reassigned to {new_id}"
            ));
            state.workspaces[index].id = new_id;
            seen_workspaces.insert(new_id);
        }
    }

    match state.active_workspace {
        Some(id) if seen_workspaces.contains(&id) => {}
        _ => {
            let replacement = state.workspaces.first().map(|ws| ws.id);
            issues.push(format!(
                "active workspace {:?} does not exist; selected {:?}",
                state.active_workspace, replacement
            ));
            state.active_workspace = replacement;
        }
    }

    // Tab ids are globally unique across all workspaces.
    let mut seen_tabs = BTreeSet::new();
    let mut seen_panes = BTreeSet::new();
    for ws_index in 0..state.workspaces.len() {
        let ws_id = state.workspaces[ws_index].id;
        let ws_path = state.workspaces[ws_index].path.clone();

        if state.workspaces[ws_index].tabs.is_empty() {
            issues.push(format!(
                "workspace {ws_id} has no tabs; created a default tab"
            ));
            let tab_id = repair_id(&mut state.next_id);
            let pane_id = repair_id(&mut state.next_id);
            let tab = build_tab(tab_id, None, pane_id, ws_path.clone());
            state.workspaces[ws_index].tabs.push(tab);
            state.workspaces[ws_index].active_tab = Some(tab_id);
        }

        let ws = &mut state.workspaces[ws_index];
        let mut ws_tabs = BTreeSet::new();
        for tab_index in 0..ws.tabs.len() {
            let id = ws.tabs[tab_index].id;
            if !seen_tabs.insert(id) {
                let new_id = repair_id(&mut state.next_id);
                if ws.active_tab == Some(id) && !ws_tabs.contains(&id) {
                    ws.active_tab = Some(new_id);
                }
                issues.push(format!(
                    "workspace {ws_id} has duplicate tab id {id}; reassigned to {new_id}"
                ));
                ws.tabs[tab_index].id = new_id;
                seen_tabs.insert(new_id);
            }
            ws_tabs.insert(ws.tabs[tab_index].id);
        }

        match ws.active_tab {
            Some(id) if ws_tabs.contains(&id) => {}
            other => {
                let replacement = ws.tabs.first().map(|tab| tab.id);
                issues.push(format!(
                    "workspace {ws_id} active tab {other:?} does not exist; selected {replacement:?}"
                ));
                ws.active_tab = replacement;
            }
        }

        let next_id = &mut state.next_id;
        for tab in &mut ws.tabs {
            repair_tab(tab, &ws_path, next_id, &mut issues);
            // Local floating/tiled conflicts have already been resolved. Keep the
            // first tab's IDs and move each later tab's own metadata with its panes.
            let mut replacements = BTreeMap::new();
            for id in tab.pane_ids() {
                if !seen_panes.insert(id) {
                    let new = repair_id(next_id);
                    issues.push(format!(
                        "tab {} duplicate pane id {id}; reassigned to {new}",
                        tab.id
                    ));
                    replacements.insert(id, new);
                    seen_panes.insert(new);
                }
            }
            remap_panes(tab, &replacements);
        }
    }

    // A repair may have consumed the last available IDs. Leave the resulting
    // model ready for another load without a second round of renumbering.
    if state.next_id.checked_add(budget).is_none() {
        prepare_repair_ids(state, &mut issues);
    }

    issues
}

fn repair_tab(tab: &mut Tab, ws_path: &Path, next_id: &mut u64, issues: &mut Vec<String>) {
    let tab_id = tab.id;

    // A pane cannot be both floating and tiled: the floating entry wins.
    let floating_ids: BTreeSet<PaneId> = tab.floating.iter().map(|f| f.pane).collect();
    let mut tiled = BTreeSet::new();
    repair_node(
        &mut tab.root,
        &mut tab.panes,
        &floating_ids,
        &mut tiled,
        ws_path,
        tab_id,
        issues,
    );

    // Floating entries: synthesize missing pane metadata, drop duplicates.
    let mut seen_floating = BTreeSet::new();
    let mut index = 0usize;
    while index < tab.floating.len() {
        let pane = tab.floating[index].pane;
        if !seen_floating.insert(pane) {
            issues.push(format!(
                "tab {tab_id} lists pane {pane} more than once as floating; dropped duplicate"
            ));
            tab.floating.remove(index);
            continue;
        }
        tab.panes.entry(pane).or_insert_with(|| {
            issues.push(format!(
                "floating pane {pane} in tab {tab_id} has no metadata; recreated"
            ));
            Pane {
                id: pane,
                cwd: ws_path.to_path_buf(),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            }
        });
        let floating = &mut tab.floating[index];
        if floating.w < FLOATING_MIN_WIDTH || floating.h < FLOATING_MIN_HEIGHT {
            let w = floating.w.max(FLOATING_MIN_WIDTH);
            let h = floating.h.max(FLOATING_MIN_HEIGHT);
            issues.push(format!(
                "floating pane {pane} in tab {tab_id} has size {}x{}; clamped to {w}x{h}",
                floating.w, floating.h
            ));
            floating.w = w;
            floating.h = h;
        }
        index += 1;
    }

    // Orphaned pane metadata.
    let valid_panes: BTreeSet<PaneId> = tiled.iter().chain(seen_floating.iter()).copied().collect();
    let orphans: Vec<PaneId> = tab
        .panes
        .keys()
        .copied()
        .filter(|pane| !valid_panes.contains(pane))
        .collect();
    for pane in orphans {
        issues.push(format!(
            "tab {tab_id} has orphaned pane metadata {pane}; removed"
        ));
        tab.panes.remove(&pane);
    }

    // Every tab must keep at least one tiled pane, even when it only has floating panes:
    // otherwise the close/float guards would see an empty tiling.
    if tab.root == SplitNode::Empty {
        let new_pane = repair_id(next_id);
        issues.push(format!(
            "tab {tab_id} has no tiled panes; created pane {new_pane}"
        ));
        tab.panes.insert(
            new_pane,
            Pane {
                id: new_pane,
                cwd: ws_path.to_path_buf(),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.root = SplitNode::leaf(new_pane);
        let floating_focus = tab
            .active_pane
            .is_some_and(|pane| tab.floating.iter().any(|floating| floating.pane == pane));
        if !floating_focus {
            tab.active_pane = Some(new_pane);
        }
    }

    // Floating z-order: distinct, positive and sorted ascending, preserving relative order.
    if !tab.floating.is_empty() {
        let before: Vec<(PaneId, u32)> = tab
            .floating
            .iter()
            .map(|floating| (floating.pane, floating.z))
            .collect();
        normalize_floating_z(tab);
        let after: Vec<(PaneId, u32)> = tab
            .floating
            .iter()
            .map(|floating| (floating.pane, floating.z))
            .collect();
        if before != after {
            issues.push(format!("tab {tab_id} floating z-order was normalized"));
        }
    }

    // A fresh pane created above is a valid focus target too.
    let valid_panes: BTreeSet<PaneId> = tab.pane_ids().into_iter().collect();
    if let Some(active) = tab.active_pane
        && !valid_panes.contains(&active)
    {
        issues.push(format!(
            "tab {tab_id} active pane {active} does not exist; cleared focus"
        ));
        tab.active_pane = None;
    }
    if let Some(active) = tab.active_pane
        && tab.is_minimized(active)
    {
        issues.push(format!(
            "tab {tab_id} focused a minimized pane {active}; moved focus"
        ));
        tab.active_pane = last_leaf(&tab.root);
    }

    // Normalize or clear persisted startup commands, never logging their contents.
    for (&pane_id, pane) in &mut tab.panes {
        if pane.id != pane_id {
            issues.push(format!(
                "tab {tab_id} corrected pane metadata id {} to {pane_id}",
                pane.id
            ));
            pane.id = pane_id;
        }
        if pane.startup_command_delay_ms > STARTUP_COMMAND_DELAY_MAX_MS {
            let raw = pane.startup_command_delay_ms;
            pane.startup_command_delay_ms = STARTUP_COMMAND_DELAY_MAX_MS;
            issues.push(format!(
                "pane {pane_id} in tab {tab_id} startup_command_delay_ms {raw} was out of range; clamped to {STARTUP_COMMAND_DELAY_MAX_MS}"
            ));
        }
        let Some(raw) = pane.startup_command.clone() else {
            continue;
        };
        match normalize_startup_command(&raw) {
            Ok(Some(normalized)) if normalized == raw => {}
            Ok(Some(normalized)) => {
                issues.push(format!(
                    "pane {pane_id} in tab {tab_id} startup_command whitespace was trimmed"
                ));
                pane.startup_command = Some(normalized);
            }
            Ok(None) => {
                issues.push(format!(
                    "pane {pane_id} in tab {tab_id} startup_command was empty; cleared"
                ));
                pane.startup_command = None;
            }
            Err(error) => {
                issues.push(format!(
                    "pane {pane_id} in tab {tab_id} has invalid startup_command ({error}); cleared"
                ));
                pane.startup_command = None;
            }
        }
    }
}

fn repair_node(
    node: &mut SplitNode,
    panes: &mut BTreeMap<PaneId, Pane>,
    floating: &BTreeSet<PaneId>,
    seen: &mut BTreeSet<PaneId>,
    ws_path: &Path,
    tab_id: TabId,
    issues: &mut Vec<String>,
) {
    match node {
        SplitNode::Empty => {}
        SplitNode::Leaf { pane } => {
            let pane_id = *pane;
            let mut replace_with_empty = false;
            if floating.contains(&pane_id) {
                issues.push(format!(
                    "pane {pane_id} in tab {tab_id} is both tiled and floating; removed from the split tree"
                ));
                replace_with_empty = true;
            } else if !seen.insert(pane_id) {
                issues.push(format!(
                    "pane {pane_id} appears more than once in the tree of tab {tab_id}; removed duplicate"
                ));
                replace_with_empty = true;
            } else if let std::collections::btree_map::Entry::Vacant(entry) = panes.entry(pane_id) {
                issues.push(format!(
                    "tiled pane {pane_id} in tab {tab_id} has no metadata; recreated"
                ));
                entry.insert(Pane {
                    id: pane_id,
                    cwd: ws_path.to_path_buf(),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                });
            }
            if replace_with_empty {
                *node = SplitNode::Empty;
            }
        }
        SplitNode::Split {
            ratio,
            first,
            second,
            ..
        } => {
            if !(RATIO_MIN..=RATIO_MAX).contains(ratio) {
                let clamped = (*ratio).clamp(RATIO_MIN, RATIO_MAX);
                issues.push(format!(
                    "split ratio {ratio} in tab {tab_id} is out of range; clamped to {clamped}"
                ));
                *ratio = clamped;
            }
            repair_node(first, panes, floating, seen, ws_path, tab_id, issues);
            repair_node(second, panes, floating, seen, ws_path, tab_id, issues);
            if matches!(**first, SplitNode::Empty) && matches!(**second, SplitNode::Empty) {
                issues.push(format!("empty split in tab {tab_id} collapsed"));
                *node = SplitNode::Empty;
            } else if matches!(**first, SplitNode::Empty) {
                issues.push(format!(
                    "split with an empty branch in tab {tab_id} collapsed to its sibling"
                ));
                let sibling = std::mem::replace(second.as_mut(), SplitNode::Empty);
                *node = sibling;
            } else if matches!(**second, SplitNode::Empty) {
                issues.push(format!(
                    "split with an empty branch in tab {tab_id} collapsed to its sibling"
                ));
                let sibling = std::mem::replace(first.as_mut(), SplitNode::Empty);
                *node = sibling;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) use super::*;

    pub(crate) fn alloc_id(state: &mut PersistedState) -> u64 {
        super::alloc_id(state).expect("fixture id")
    }

    pub(crate) fn new_workspace(
        state: &mut PersistedState,
        name: String,
        path: PathBuf,
        first_pane: PaneId,
    ) -> WorkspaceId {
        super::new_workspace(state, name, path, first_pane).expect("fixture workspace")
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use crate::model::state::{STARTUP_COMMAND_MAX_BYTES, Workspace};

    fn empty_state() -> PersistedState {
        PersistedState {
            schema_version: STATE_SCHEMA_VERSION,
            next_id: FIRST_ID,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        }
    }

    fn single_workspace() -> (PersistedState, PaneId, WorkspaceId) {
        let mut state = empty_state();
        let pane = alloc_id(&mut state);
        let ws = new_workspace(
            &mut state,
            "proj".to_string(),
            PathBuf::from("/work/proj"),
            pane,
        );
        (state, pane, ws)
    }

    fn tree_ids(root: &SplitNode) -> Vec<PaneId> {
        tiled_panes(root)
    }

    #[test]
    fn alloc_id_bumps_counter() {
        let mut state = empty_state();
        assert_eq!(alloc_id(&mut state), 1);
        assert_eq!(alloc_id(&mut state), 2);
        assert_eq!(state.next_id, 3);
    }

    #[test]
    fn new_workspace_creates_tab_pane_and_selects_it() {
        let mut state = empty_state();
        let first = alloc_id(&mut state);
        let id = new_workspace(
            &mut state,
            "proj".to_string(),
            PathBuf::from("/work/proj"),
            first,
        );

        assert_eq!(state.active_workspace, Some(id));
        let ws = state.active_workspace().expect("active workspace");
        assert_eq!(ws.name, "proj");
        assert_eq!(ws.tabs.len(), 1);
        let tab = ws.active_tab().expect("active tab");
        assert_eq!(tab.root, SplitNode::Leaf { pane: first });
        assert_eq!(tab.active_pane, Some(first));
        let pane = tab.panes.get(&first).expect("pane");
        assert_eq!(pane.cwd, PathBuf::from("/work/proj"));
        assert!(pane.argv.is_empty());
        assert_eq!(pane.startup_command, None);
        assert_eq!(state.next_id, 4);
    }

    #[test]
    fn new_tab_adds_a_single_pane_tab_and_selects_it() {
        let (mut state, first, ws_id) = single_workspace();
        let second = alloc_id(&mut state);
        let tab_id = alloc_id(&mut state);
        let ws = state
            .workspaces
            .iter_mut()
            .find(|w| w.id == ws_id)
            .expect("ws");
        new_tab(ws, tab_id, Some("logs".to_string()), second);

        assert_ne!(tab_id, ws.tabs[0].id);
        assert_eq!(ws.active_tab, Some(tab_id));
        assert_eq!(ws.tabs.len(), 2);
        let tab = ws.tabs.iter().find(|t| t.id == tab_id).expect("tab");
        assert_eq!(tab.title.as_deref(), Some("logs"));
        assert_eq!(tab.root, SplitNode::Leaf { pane: second });
        assert_eq!(tab.panes.get(&second).expect("pane").cwd, ws.path);
        assert_eq!(tab.panes.get(&second).expect("pane").startup_command, None);
        assert_eq!(tab.active_pane, Some(second));
        assert_eq!(ws.tabs[0].active_pane, Some(first));
    }

    #[test]
    fn close_tab_picks_same_index_or_previous() {
        let (mut state, first, ws_id) = single_workspace();
        let pane2 = alloc_id(&mut state);
        let pane3 = alloc_id(&mut state);
        let tab2_id = alloc_id(&mut state);
        let tab3_id = alloc_id(&mut state);
        let (tab1, tab2, tab3) = {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws_id)
                .expect("ws");
            let tab2 = new_tab(ws, tab2_id, None, pane2);
            let tab3 = new_tab(ws, tab3_id, None, pane3);
            (ws.tabs[0].id, tab2, tab3)
        };

        let ws = &mut state.workspaces[0];
        let panes = close_tab(ws, tab2);
        assert_eq!(panes, vec![pane2]);
        assert_eq!(
            ws.active_tab,
            Some(tab3),
            "tab after the closed one is selected"
        );
        let panes = close_tab(ws, tab3);
        assert_eq!(panes, vec![pane3]);
        assert_eq!(
            ws.active_tab,
            Some(tab1),
            "previous tab is selected at the end"
        );
        // The last tab of a workspace cannot be closed.
        let panes = close_tab(ws, tab1);
        assert!(panes.is_empty());
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.tabs[0].id, tab1);
        assert_eq!(ws.active_tab, Some(tab1));
        assert_eq!(first, ws.tabs[0].active_pane.unwrap_or(0));
    }

    #[test]
    fn close_tab_keeps_active_when_closing_another_tab() {
        let (mut state, first, ws_id) = single_workspace();
        let pane2 = alloc_id(&mut state);
        let tab2_id = alloc_id(&mut state);
        let (tab1, tab2) = {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws_id)
                .expect("ws");
            let tab2 = new_tab(ws, tab2_id, None, pane2);
            (ws.tabs[0].id, tab2)
        };
        // tab2 is active now; close tab1 (inactive).
        let ws = &mut state.workspaces[0];
        let panes = close_tab(ws, tab1);
        assert_eq!(panes, vec![first]);
        assert_eq!(ws.active_tab, Some(tab2));
        assert_eq!(ws.tabs.len(), 1);
        assert!(close_tab(ws, 999).is_empty());
    }

    #[test]
    fn close_tab_returns_floating_and_tiled_panes() {
        let mut state = empty_state();
        let first = alloc_id(&mut state);
        let ws = new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), first);
        let tab = state.workspaces[0].tabs[0].id;
        let extra = alloc_id(&mut state);
        let other_pane = alloc_id(&mut state);
        let other_tab = alloc_id(&mut state);
        {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws)
                .expect("ws");
            let tab_ref = ws.tabs.iter_mut().find(|t| t.id == tab).expect("tab");
            insert_root_pane(&mut tab_ref.root, extra);
            assert!(make_floating(tab_ref, first, (1, 1, 10, 5)));
            // A workspace needs at least two tabs to close one of them.
            new_tab(ws, other_tab, None, other_pane);
            assert_eq!(close_tab(ws, tab), vec![extra, first]);
            assert_eq!(ws.tabs.len(), 1);
            assert_eq!(ws.tabs[0].id, other_tab);
        }
    }

    #[test]
    fn close_workspace_picks_neighbor_and_returns_all_panes() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let w1 = new_workspace(&mut state, "one".to_string(), PathBuf::from("/one"), p1);
        let p2 = alloc_id(&mut state);
        let w2 = new_workspace(&mut state, "two".to_string(), PathBuf::from("/two"), p2);
        let p2t = alloc_id(&mut state);
        let p2t_tab = alloc_id(&mut state);
        {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == w2)
                .expect("w2");
            let t2 = ws.tabs[0].id;
            new_tab(ws, p2t_tab, None, p2t);
            let _ = t2;
            let pane = ws.tabs[0].panes.get_mut(&p2).expect("pane");
            pane.title = Some("x".to_string());
        }
        let panes = close_workspace(&mut state, w2);
        assert_eq!(panes, vec![p2, p2t]);
        assert_eq!(state.active_workspace, Some(w1));
        let panes = close_workspace(&mut state, w1);
        assert_eq!(panes, vec![p1]);
        assert!(state.workspaces.is_empty());
        assert_eq!(state.active_workspace, None);
        assert!(close_workspace(&mut state, 12345).is_empty());
    }

    #[test]
    fn close_non_active_workspace_keeps_active() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let w1 = new_workspace(&mut state, "one".to_string(), PathBuf::from("/one"), p1);
        let p2 = alloc_id(&mut state);
        let w2 = new_workspace(&mut state, "two".to_string(), PathBuf::from("/two"), p2);
        let panes = close_workspace(&mut state, w1);
        assert_eq!(panes, vec![p1]);
        assert_eq!(state.active_workspace, Some(w2));
    }

    #[test]
    fn move_tab_to_reorders_and_preserves_active_state() {
        let (mut state, first, ws_id) = single_workspace();
        let pane2 = alloc_id(&mut state);
        let pane3 = alloc_id(&mut state);
        let tab2_id = alloc_id(&mut state);
        let tab3_id = alloc_id(&mut state);
        let (tab1, tab2, tab3) = {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws_id)
                .expect("ws");
            let tab2 = new_tab(ws, tab2_id, Some("two".to_string()), pane2);
            let tab3 = new_tab(ws, tab3_id, Some("three".to_string()), pane3);
            (ws.tabs[0].id, tab2, tab3)
        };

        let ws = state
            .workspaces
            .iter_mut()
            .find(|w| w.id == ws_id)
            .expect("ws");
        ws.active_tab = Some(tab2);
        let original_tabs = ws.tabs.clone();
        let original_active = ws.active_tab;
        let original_active_panes: Vec<(TabId, Option<PaneId>)> = ws
            .tabs
            .iter()
            .map(|tab| (tab.id, tab.active_pane))
            .collect();

        // Move the first tab to the end; the active tab and every tab's active pane survive.
        assert!(move_tab_to(ws, tab1, 2));
        assert_eq!(
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![tab2, tab3, tab1]
        );
        assert_eq!(ws.active_tab, original_active);
        for tab in &ws.tabs {
            let before = original_tabs
                .iter()
                .find(|candidate| candidate.id == tab.id)
                .expect("original tab");
            assert_eq!(tab, before);
            assert_eq!(
                tab.active_pane,
                original_active_panes
                    .iter()
                    .find(|(id, _)| *id == tab.id)
                    .map(|(_, active)| *active)
                    .expect("original active pane")
            );
        }

        // Move the last tab to the front (left move) and clamp a far-right target.
        assert!(move_tab_to(ws, tab3, 0));
        assert_eq!(
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![tab3, tab2, tab1]
        );
        assert!(move_tab_to(ws, tab3, 99));
        assert_eq!(
            ws.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![tab2, tab1, tab3]
        );
        assert_eq!(ws.active_tab, original_active);
        let first_tab = ws
            .tabs
            .iter()
            .find(|tab| tab.id == tab1)
            .expect("first tab");
        assert_eq!(first_tab.active_pane, Some(first));

        // Same-index, already-clamped and unknown tabs are no-ops.
        let before = ws.tabs.clone();
        assert!(!move_tab_to(ws, tab2, 0));
        assert!(!move_tab_to(ws, tab3, 99));
        assert!(!move_tab_to(ws, 12345, 0));
        assert_eq!(ws.tabs, before);
    }

    #[test]
    fn move_workspace_to_reorders_and_preserves_active_state() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let w1 = new_workspace(&mut state, "one".to_string(), PathBuf::from("/one"), p1);
        let p2 = alloc_id(&mut state);
        let w2 = new_workspace(&mut state, "two".to_string(), PathBuf::from("/two"), p2);
        let p3 = alloc_id(&mut state);
        let w3 = new_workspace(&mut state, "three".to_string(), PathBuf::from("/three"), p3);
        state.active_workspace = Some(w2);
        let original_workspaces = state.workspaces.clone();

        // Move the first workspace down to the end; active workspace and contents survive.
        assert!(move_workspace_to(&mut state, w1, 2));
        assert_eq!(
            state.workspaces.iter().map(|ws| ws.id).collect::<Vec<_>>(),
            vec![w2, w3, w1]
        );
        assert_eq!(state.active_workspace, Some(w2));
        for ws in &state.workspaces {
            let before = original_workspaces
                .iter()
                .find(|candidate| candidate.id == ws.id)
                .expect("original workspace");
            assert_eq!(ws, before);
        }

        // Move the last workspace up to the front and clamp a far-down target.
        assert!(move_workspace_to(&mut state, w3, 0));
        assert_eq!(
            state.workspaces.iter().map(|ws| ws.id).collect::<Vec<_>>(),
            vec![w3, w2, w1]
        );
        assert!(move_workspace_to(&mut state, w3, 99));
        assert_eq!(
            state.workspaces.iter().map(|ws| ws.id).collect::<Vec<_>>(),
            vec![w2, w1, w3]
        );
        assert_eq!(state.active_workspace, Some(w2));

        // Same-index, already-clamped and unknown workspaces are no-ops.
        let before = state.workspaces.clone();
        assert!(!move_workspace_to(&mut state, w2, 0));
        assert!(!move_workspace_to(&mut state, w3, 99));
        assert!(!move_workspace_to(&mut state, 12345, 0));
        assert_eq!(state.workspaces, before);
    }

    #[test]
    fn move_workspace_to_handles_a_single_workspace() {
        let (mut state, _pane, ws_id) = single_workspace();
        let before = state.workspaces.clone();
        assert!(!move_workspace_to(&mut state, ws_id, 0));
        assert!(!move_workspace_to(&mut state, ws_id, 5));
        assert_eq!(state.workspaces, before);
        assert!(!move_workspace_to(&mut state, 999, 0));
    }

    #[test]
    fn split_leaf_replaces_target_with_split() {
        let mut root = SplitNode::leaf(1);
        assert!(!split_leaf(&mut root, 99, Axis::Horizontal, 2, 500));
        assert!(split_leaf(&mut root, 1, Axis::Horizontal, 2, 500));
        assert_eq!(
            root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: 500,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::leaf(2)),
            }
        );

        // Splitting the second leaf nests below the root.
        assert!(split_leaf(&mut root, 2, Axis::Vertical, 3, 2500));
        assert_eq!(tree_ids(&root), vec![1, 2, 3]);
        match &root {
            SplitNode::Split { ratio, second, .. } => {
                assert_eq!(*ratio, 500);
                match &**second {
                    SplitNode::Split { axis, ratio, .. } => {
                        assert_eq!(*axis, Axis::Vertical);
                        assert_eq!(*ratio, RATIO_MAX, "ratio is clamped");
                    }
                    other => panic!("unexpected second node: {other:?}"),
                }
            }
            other => panic!("unexpected root: {other:?}"),
        }
    }

    #[test]
    fn split_leaf_clamps_low_ratio() {
        let mut root = SplitNode::leaf(1);
        assert!(split_leaf(&mut root, 1, Axis::Vertical, 2, 10));
        assert!(matches!(
            root,
            SplitNode::Split {
                ratio: RATIO_MIN,
                ..
            }
        ));
    }

    #[test]
    fn insert_root_pane_on_empty_and_split_tree() {
        let mut root = SplitNode::Empty;
        assert!(insert_root_pane(&mut root, 7));
        assert_eq!(root, SplitNode::leaf(7));

        assert!(insert_root_pane(&mut root, 8));
        assert_eq!(
            root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: RATIO_EVEN,
                first: Box::new(SplitNode::leaf(7)),
                second: Box::new(SplitNode::leaf(8)),
            }
        );
        assert!(insert_root_pane(&mut root, 9));
        assert_eq!(tree_ids(&root), vec![7, 8, 9]);
        assert_eq!(last_leaf(&root), Some(9));
    }

    #[test]
    fn remove_leaf_collapses_splits() {
        let mut root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::Split {
                axis: Axis::Vertical,
                ratio: 400,
                first: Box::new(SplitNode::leaf(2)),
                second: Box::new(SplitNode::leaf(3)),
            }),
        };

        assert!(!remove_leaf(&mut root, 99));
        assert!(remove_leaf(&mut root, 2));
        assert_eq!(tree_ids(&root), vec![1, 3]);
        assert!(remove_leaf(&mut root, 1));
        assert_eq!(root, SplitNode::leaf(3));
        assert!(remove_leaf(&mut root, 3));
        assert_eq!(root, SplitNode::Empty);
        assert!(!remove_leaf(&mut root, 3));
    }

    #[test]
    fn remove_leaf_collapses_parent_after_nested_removal() {
        let mut root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::Split {
                axis: Axis::Vertical,
                ratio: 500,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::leaf(2)),
            }),
            second: Box::new(SplitNode::leaf(3)),
        };
        assert!(remove_leaf(&mut root, 1));
        assert_eq!(tree_ids(&root), vec![2, 3]);
        assert!(matches!(
            root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ..
            }
        ));
    }

    #[test]
    fn find_split_mut_follows_the_path() {
        let mut root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::Split {
                axis: Axis::Vertical,
                ratio: 300,
                first: Box::new(SplitNode::leaf(2)),
                second: Box::new(SplitNode::leaf(3)),
            }),
        };
        let second = find_split_mut(&mut root, &SplitPath(vec![true])).expect("second split");
        if let SplitNode::Split { ratio, .. } = second {
            *ratio = 700;
        }
        assert_eq!(
            find_split_mut(&mut root, &SplitPath(vec![])).map(|n| matches!(
                n,
                SplitNode::Split {
                    axis: Axis::Horizontal,
                    ..
                }
            )),
            Some(true)
        );
        assert!(find_split_mut(&mut root, &SplitPath(vec![false])).is_none());
        assert!(find_split_mut(&mut root, &SplitPath(vec![true, true])).is_none());
        assert!(find_split_mut(&mut root, &SplitPath(vec![true, true, false])).is_none());
        match &root {
            SplitNode::Split { second, .. } => match &**second {
                SplitNode::Split { ratio, .. } => assert_eq!(*ratio, 700),
                other => panic!("unexpected node: {other:?}"),
            },
            other => panic!("unexpected root: {other:?}"),
        }
    }

    #[test]
    fn tiled_panes_and_last_leaf_follow_tree_order() {
        let mut root = SplitNode::Empty;
        assert_eq!(last_leaf(&root), None);
        assert!(tiled_panes(&root).is_empty());
        assert!(insert_root_pane(&mut root, 5));
        assert!(split_leaf(&mut root, 5, Axis::Vertical, 6, 500));
        assert!(split_leaf(&mut root, 5, Axis::Horizontal, 7, 500));
        assert_eq!(tiled_panes(&root), vec![5, 7, 6]);
        assert_eq!(last_leaf(&root), Some(6));
    }

    #[test]
    fn clear_active_panes_clears_focus() {
        let (mut state, _first, ws_id) = single_workspace();
        let tab = state.workspaces[0].tabs.first_mut().expect("tab");
        assert!(tab.active_pane.is_some());
        clear_active_panes(tab);
        assert_eq!(tab.active_pane, None);
        let _ = ws_id;
    }

    #[test]
    fn make_floating_removes_leaf_and_stacks_z() {
        let mut root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let mut tab = Tab {
            id: 10,
            title: None,
            root: std::mem::replace(&mut root, SplitNode::Empty),
            floating: Vec::new(),
            panes: BTreeMap::new(),
            active_pane: Some(1),
        };
        assert!(!make_floating(&mut tab, 99, (0, 0, 5, 5)));
        assert!(make_floating(&mut tab, 1, (2, 3, 20, 8)));
        assert_eq!(tree_ids(&tab.root), vec![2]);
        assert_eq!(tab.active_pane, Some(1));
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(
            tab.floating[0],
            FloatingPane {
                pane: 1,
                x: 2,
                y: 3,
                w: 20,
                h: 8,
                z: 1,
                minimized: false,
            }
        );
        // The last remaining tiled pane cannot be floated.
        assert!(!make_floating(&mut tab, 2, (4, 5, 10, 4)));
        assert_eq!(tree_ids(&tab.root), vec![2]);
        assert_eq!(tab.floating.len(), 1);
        // Already floating.
        assert!(!make_floating(&mut tab, 1, (0, 0, 1, 1)));
    }

    #[test]
    fn tile_back_reinserts_beside_last_leaf() {
        // With an empty tree the tiled pane becomes the single root leaf.
        let mut tab = empty_tab(SplitNode::Empty, vec![floating_at(1)]);
        assert!(tile_back(&mut tab, 1));
        assert_eq!(tab.root, SplitNode::leaf(1));
        assert_eq!(tab.active_pane, Some(1));
        assert!(tab.floating.is_empty());
        assert!(!tile_back(&mut tab, 1));

        // With an existing tiled leaf it is split beside the last leaf.
        let mut root = SplitNode::leaf(2);
        assert!(split_leaf(&mut root, 2, Axis::Horizontal, 3, 500));
        let mut tab = empty_tab(root, Vec::new());
        assert!(make_floating(&mut tab, 3, (0, 0, 5, 5)));
        assert_eq!(tree_ids(&tab.root), vec![2]);
        assert!(tile_back(&mut tab, 3));
        assert_eq!(tree_ids(&tab.root), vec![2, 3]);
    }

    #[test]
    fn remove_pane_everywhere_handles_tiled_floating_and_focus() {
        let mut tab = Tab {
            id: 1,
            title: None,
            root: SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: 500,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::leaf(2)),
            },
            floating: vec![FloatingPane {
                pane: 3,
                x: 0,
                y: 0,
                w: 5,
                h: 5,
                z: 1,
                minimized: false,
            }],
            panes: BTreeMap::new(),
            active_pane: Some(3),
        };
        for id in 1..=3 {
            tab.panes.insert(
                id,
                Pane {
                    id,
                    cwd: PathBuf::from("/"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
        }
        assert!(remove_pane_everywhere(&mut tab, 3));
        assert!(tab.floating.is_empty());
        assert_eq!(tab.active_pane, None);
        assert!(!tab.panes.contains_key(&3));
        assert!(remove_pane_everywhere(&mut tab, 1));
        assert_eq!(tab.root, SplitNode::leaf(2));
        assert!(!remove_pane_everywhere(&mut tab, 42));
        // The last tiled pane cannot be closed; the tree stays intact.
        assert!(!remove_pane_everywhere(&mut tab, 2));
        assert_eq!(tab.root, SplitNode::leaf(2));
        assert!(tab.panes.contains_key(&2));
    }

    #[test]
    fn last_tiled_pane_cannot_close_or_float_but_floating_can_close() {
        let mut tab = empty_tab(SplitNode::leaf(1), Vec::new());
        tab.active_pane = Some(1);
        assert!(!can_remove_pane(&tab, 1));
        assert!(!can_make_floating(&tab, 1));
        assert!(!remove_pane_everywhere(&mut tab, 1));
        assert!(!make_floating(&mut tab, 1, (0, 0, 10, 5)));
        assert_eq!(tab.root, SplitNode::leaf(1));
        assert!(tab.floating.is_empty());

        // A floating pane may close while a tiled pane remains.
        let mut tab = empty_tab(SplitNode::leaf(1), vec![floating_at(2)]);
        tab.active_pane = Some(2);
        assert!(can_remove_pane(&tab, 2));
        assert!(remove_pane_everywhere(&mut tab, 2));
        assert_eq!(tab.root, SplitNode::leaf(1));
        assert!(tab.floating.is_empty());

        // With two tiled panes both closing one and floating one succeed.
        let root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let mut tab = empty_tab(root, Vec::new());
        assert!(can_make_floating(&tab, 1));
        assert!(make_floating(&mut tab, 1, (0, 0, 10, 5)));
        assert_eq!(tree_ids(&tab.root), vec![2]);
        assert!(!can_remove_pane(&tab, 2));
        let root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let mut tab = empty_tab(root, Vec::new());
        assert!(remove_pane_everywhere(&mut tab, 1));
        assert_eq!(tree_ids(&tab.root), vec![2]);
    }

    #[test]
    fn extreme_counters_recover_without_changing_normal_ids() {
        for counter in [u64::MAX - 1, u64::MAX] {
            let (mut state, _, _) = single_workspace();
            let expected = state.clone();
            state.next_id = counter;
            assert!(!validate_and_repair(&mut state).is_empty());
            assert_eq!(state, expected);
            assert_eq!(reserve_ids::<3>(&mut state), Some([4, 5, 6]));
        }
    }

    #[test]
    fn large_usable_ids_are_stable_but_final_repairs_leave_headroom() {
        let (mut state, _, _) = single_workspace();
        let high = u64::MAX - 100;
        state.workspaces[0].id = high;
        state.active_workspace = Some(high);
        state.next_id = high + 1;
        assert!(validate_and_repair(&mut state).is_empty());
        assert_eq!(state.active_workspace, Some(high));

        state.workspaces.push(state.workspaces[0].clone());
        state.next_id = u64::MAX - 6;
        assert!(!validate_and_repair(&mut state).is_empty());
        assert!(state.next_id.checked_add(6).is_some());
        assert!(validate_and_repair(&mut state).is_empty());
    }

    #[test]
    fn occupied_maximum_is_renumbered_with_all_references() {
        let (mut state, pane, _) = single_workspace();
        let ws = &mut state.workspaces[0];
        ws.id = u64::MAX - 2;
        state.active_workspace = Some(ws.id);
        let tab = &mut ws.tabs[0];
        tab.id = u64::MAX - 1;
        ws.active_tab = Some(tab.id);
        let mut meta = tab.panes.remove(&pane).unwrap();
        meta.id = u64::MAX;
        tab.panes.insert(meta.id, meta);
        tab.root = SplitNode::leaf(u64::MAX);
        tab.active_pane = Some(u64::MAX);
        state.next_id = u64::MAX;

        assert!(!validate_and_repair(&mut state).is_empty());
        let tab = state.active_tab().unwrap();
        let id = tab.active_pane.unwrap();
        assert_eq!(tab.root.as_leaf(), Some(id));
        assert_eq!(tab.panes[&id].id, id);
        assert!(state.next_id > repair_bounds(&state).0);
        assert!(validate_and_repair(&mut state).is_empty());
    }

    #[test]
    fn copied_tiled_pane_does_not_take_a_later_unregistered_leaf_id() {
        let (mut state, pane, _) = single_workspace();
        let ws = &mut state.workspaces[0];
        let mut copied = ws.tabs[0].clone();
        copied.id = 4;
        copied.panes.get_mut(&pane).unwrap().id = 91;
        ws.tabs.push(copied);
        let mut later = ws.tabs[0].clone();
        later.id = 5;
        later.root = SplitNode::leaf(6);
        later.panes.clear();
        later.active_pane = Some(6);
        ws.tabs.push(later);
        state.next_id = 6;

        let issues = validate_and_repair(&mut state);
        assert!(issues.iter().any(|issue| issue.contains("metadata id 91")));
        let tabs = &state.workspaces[0].tabs;
        assert_eq!(tabs[0].root.as_leaf(), Some(pane));
        assert_eq!(tabs[1].root.as_leaf(), Some(7));
        assert_eq!(tabs[1].active_pane, Some(7));
        assert_eq!(tabs[1].panes[&7].id, 7);
        assert_eq!(tabs[2].panes[&6].id, 6);
        assert!(validate_and_repair(&mut state).is_empty());
    }

    #[test]
    fn validate_repairs_next_id_schema_and_active_workspace() {
        let (mut state, _first, ws) = single_workspace();
        state.schema_version = 0;
        state.next_id = 1;
        state.active_workspace = Some(999);

        let issues = validate_and_repair(&mut state);

        assert_eq!(state.schema_version, STATE_SCHEMA_VERSION);
        // Out-of-range ids are clamped to the valid window.
        assert_eq!(state.next_id, 4);
        assert_eq!(state.active_workspace, Some(ws));
        assert!(issues.iter().any(|i| i.contains("schema_version")));
        assert!(issues.iter().any(|i| i.contains("next_id")));
        assert!(issues.iter().any(|i| i.contains("active workspace")));
    }

    #[test]
    fn validate_repairs_clean_state_without_issues() {
        let (mut state, first, ws_id) = single_workspace();
        let pane = alloc_id(&mut state);
        state.workspaces[0].tabs[0].root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(first)),
            second: Box::new(SplitNode::leaf(pane)),
        };
        state.workspaces[0].tabs[0].panes.insert(
            pane,
            Pane {
                id: pane,
                cwd: PathBuf::from("/work/proj"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        let mut state_copy = state.clone();
        let issues = validate_and_repair(&mut state_copy);
        assert!(issues.is_empty(), "unexpected issues: {issues:?}");
        assert_eq!(state_copy, state);
        let _ = ws_id;
    }

    #[test]
    fn validate_repairs_broken_tree_floating_and_metadata() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let ws_id = new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        let ws = &mut state.workspaces[0];
        let tab = &mut ws.tabs[0];
        // Ratio out of range, duplicate leaf, missing metadata, orphan metadata.
        tab.root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 3,
            first: Box::new(SplitNode::leaf(p1)),
            second: Box::new(SplitNode::Split {
                axis: Axis::Vertical,
                ratio: 2000,
                first: Box::new(SplitNode::leaf(p1)),
                second: Box::new(SplitNode::leaf(50)),
            }),
        };
        tab.panes.insert(
            60,
            Pane {
                id: 60,
                cwd: PathBuf::from("/w"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.floating.push(FloatingPane {
            pane: 70,
            x: 0,
            y: 0,
            w: 10,
            h: 5,
            z: 0,
            minimized: false,
        });
        tab.floating.push(FloatingPane {
            pane: 70,
            x: 1,
            y: 1,
            w: 10,
            h: 5,
            z: 0,
            minimized: false,
        });
        tab.active_pane = Some(1234);

        let issues = validate_and_repair(&mut state);

        let ws = &state.workspaces[0];
        assert_eq!(ws.id, ws_id);
        let tab = &ws.tabs[0];
        assert_eq!(
            tab.panes.get(&50).expect("synthesized pane").cwd,
            PathBuf::from("/w")
        );
        assert!(tab.panes.contains_key(&70), "floating metadata synthesized");
        assert!(!tab.panes.contains_key(&60), "orphan removed");
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].z, 1);
        assert_eq!(tab.active_pane, None);
        assert_eq!(tree_ids(&tab.root), vec![p1, 50]);
        if let SplitNode::Split { ratio, .. } = &tab.root {
            assert_eq!(*ratio, RATIO_MIN);
        } else {
            panic!("root should be a split");
        }
        // No duplicate leaf remains.
        let count_p1 = tree_ids(&tab.root).iter().filter(|&&p| p == p1).count();
        assert_eq!(count_p1, 1);
        assert!(issues.len() >= 6, "expected repairs, got: {issues:?}");

        // Repairing again must be a no-op.
        let mut again = state.clone();
        assert!(validate_and_repair(&mut again).is_empty());
    }

    #[test]
    fn validate_repairs_floating_and_tiled_conflict() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        let tab = &mut state.workspaces[0].tabs[0];
        tab.floating.push(FloatingPane {
            pane: p1,
            x: 0,
            y: 0,
            w: 10,
            h: 5,
            z: 5,
            minimized: false,
        });

        let issues = validate_and_repair(&mut state);

        let tab = &state.workspaces[0].tabs[0];
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, p1);
        assert_eq!(tab.floating[0].z, 1);
        // The conflicting tiled copy is removed, then a fresh tiled pane keeps the tab valid.
        let tiled = tab.root.as_leaf().expect("fresh tiled leaf");
        assert_ne!(tiled, p1);
        assert!(tab.panes.contains_key(&tiled));
        assert_eq!(tab.active_pane, Some(p1));
        assert!(issues.iter().any(|i| i.contains("both tiled and floating")));
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_creates_tab_for_empty_workspace_and_dedupes_ids() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let w1 = new_workspace(&mut state, "a".to_string(), PathBuf::from("/a"), p1);
        state.workspaces.push(Workspace {
            id: w1,
            name: "dup".to_string(),
            path: PathBuf::from("/dup"),
            tabs: Vec::new(),
            active_tab: None,
        });

        let issues = validate_and_repair(&mut state);

        assert_eq!(state.workspaces.len(), 2);
        assert_ne!(state.workspaces[0].id, state.workspaces[1].id);
        let second = &state.workspaces[1];
        assert_eq!(second.tabs.len(), 1);
        assert_eq!(second.active_tab, Some(second.tabs[0].id));
        assert_eq!(second.tabs[0].panes.len(), 1);
        assert!(issues.iter().any(|i| i.contains("duplicate workspace id")));
        assert!(issues.iter().any(|i| i.contains("no tabs")));
    }

    #[test]
    fn validate_handles_duplicate_tab_ids_and_missing_active_tab() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        let ws = &mut state.workspaces[0];
        let mut clone = ws.tabs[0].clone();
        clone.id = ws.tabs[0].id;
        ws.tabs.push(clone);
        ws.active_tab = Some(4242);

        let issues = validate_and_repair(&mut state);

        let ws = &state.workspaces[0];
        assert_eq!(ws.tabs.len(), 2);
        assert_ne!(ws.tabs[0].id, ws.tabs[1].id);
        assert_eq!(ws.active_tab, Some(ws.tabs[0].id));
        assert!(issues.iter().any(|i| i.contains("duplicate tab id")));
        assert!(issues.iter().any(|i| i.contains("active tab")));
    }

    #[test]
    fn validate_dedupes_tab_ids_across_workspaces() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        let w1 = new_workspace(&mut state, "one".to_string(), PathBuf::from("/one"), p1);
        let p2 = alloc_id(&mut state);
        let w2 = new_workspace(&mut state, "two".to_string(), PathBuf::from("/two"), p2);
        // Force two tabs in different workspaces to share an id.
        let tab1 = state.workspaces[0].tabs[0].id;
        {
            let ws2 = state
                .workspaces
                .iter_mut()
                .find(|ws| ws.id == w2)
                .expect("ws2");
            ws2.tabs[0].id = tab1;
            ws2.active_tab = Some(tab1);
        }
        assert_eq!(state.workspaces[0].id, w1);

        let issues = validate_and_repair(&mut state);

        let second_tab = state.workspaces[1].tabs[0].id;
        assert_ne!(second_tab, tab1);
        assert_eq!(state.workspaces[1].active_tab, Some(second_tab));
        assert!(issues.iter().any(|i| i.contains("duplicate tab id")));
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_creates_fresh_pane_for_empty_tab() {
        let (mut state, _first, _ws_id) = single_workspace();
        let tab = &mut state.workspaces[0].tabs[0];
        tab.root = SplitNode::Empty;
        tab.floating.clear();
        tab.panes.clear();
        tab.active_pane = None;
        let next_before = state.next_id;

        let issues = validate_and_repair(&mut state);

        let tab = &state.workspaces[0].tabs[0];
        let pane = tab.active_pane.expect("fresh pane is focused");
        assert!(pane >= next_before, "fresh pane id comes from next_id");
        assert_eq!(tab.root, SplitNode::leaf(pane));
        assert_eq!(tab.panes.len(), 1);
        let meta = tab.panes.get(&pane).expect("pane metadata");
        assert_eq!(meta.id, pane);
        assert_eq!(meta.cwd, PathBuf::from("/work/proj"));
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        assert!(state.next_id > pane);
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_adds_tiled_pane_to_a_floating_only_tab() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        let float_a = alloc_id(&mut state);
        let float_b = alloc_id(&mut state);
        let next_before = state.next_id;
        {
            let tab = &mut state.workspaces[0].tabs[0];
            tab.root = SplitNode::Empty;
            tab.panes.clear();
            tab.panes.insert(
                float_a,
                Pane {
                    id: float_a,
                    cwd: PathBuf::from("/float-a"),
                    argv: vec!["sh".to_string()],
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: Some("A".to_string()),
                },
            );
            tab.panes.insert(
                float_b,
                Pane {
                    id: float_b,
                    cwd: PathBuf::from("/float-b"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
            // Deliberately out of z order: normalization sorts by z but keeps metadata.
            tab.floating = vec![
                FloatingPane {
                    pane: float_a,
                    x: 1,
                    y: 2,
                    w: 20,
                    h: 8,
                    z: 7,
                    minimized: false,
                },
                FloatingPane {
                    pane: float_b,
                    x: 3,
                    y: 4,
                    w: 24,
                    h: 9,
                    z: 3,
                    minimized: false,
                },
            ];
            tab.active_pane = Some(float_a);
        }

        let issues = validate_and_repair(&mut state);

        let tab = &state.workspaces[0].tabs[0];
        let tiled = tab.root.as_leaf().expect("fresh tiled leaf");
        assert!(tiled >= next_before, "fresh id comes from next_id");
        assert!(
            state.next_id > tiled,
            "next_id is bumped past the fresh pane"
        );
        let tiled_meta = tab.panes.get(&tiled).expect("fresh tiled metadata");
        assert_eq!(tiled_meta.id, tiled);
        assert_eq!(tiled_meta.cwd, PathBuf::from("/w"));
        assert!(tiled_meta.argv.is_empty());
        assert_eq!(tiled_meta.title, None);

        // Floating entries, geometry, metadata and relative z order are preserved.
        let order: Vec<(PaneId, u32)> = tab.floating.iter().map(|f| (f.pane, f.z)).collect();
        assert_eq!(order, vec![(float_b, 1), (float_a, 2)]);
        let a = tab.floating.iter().find(|f| f.pane == float_a).expect("a");
        assert_eq!((a.x, a.y, a.w, a.h), (1, 2, 20, 8));
        let b = tab.floating.iter().find(|f| f.pane == float_b).expect("b");
        assert_eq!((b.x, b.y, b.w, b.h), (3, 4, 24, 9));
        let meta_a = tab.panes.get(&float_a).expect("float a metadata");
        assert_eq!(meta_a.cwd, PathBuf::from("/float-a"));
        assert_eq!(meta_a.argv, vec!["sh".to_string()]);
        assert_eq!(meta_a.title.as_deref(), Some("A"));
        assert_eq!(
            tab.panes.get(&float_b).expect("float b metadata").cwd,
            PathBuf::from("/float-b")
        );
        assert_eq!(tab.active_pane, Some(float_a), "floating focus is kept");
        assert_eq!(tab.pane_ids(), vec![tiled, float_b, float_a]);
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        // Repairing again is a no-op.
        assert!(validate_and_repair(&mut state.clone()).is_empty());

        // Floating panes stay closable while the fresh tiled pane keeps the tab alive.
        let tab = &mut state.workspaces[0].tabs[0];
        assert!(can_remove_pane(tab, float_a));
        assert!(remove_pane_everywhere(tab, float_a));
        assert_eq!(tab.root, SplitNode::leaf(tiled));
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, float_b);
        assert!(tab.panes.contains_key(&tiled));
        assert!(!tab.panes.contains_key(&float_a));
        assert_eq!(
            tab.active_pane, None,
            "closing the focused pane clears focus"
        );
        assert!(can_remove_pane(tab, float_b));
        assert!(remove_pane_everywhere(tab, float_b));
        assert!(tab.floating.is_empty());
        assert_eq!(tab.root, SplitNode::leaf(tiled));
    }

    #[test]
    fn validate_focuses_fresh_tiled_pane_when_floating_only_tab_has_no_focus() {
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        let floating = alloc_id(&mut state);
        {
            let tab = &mut state.workspaces[0].tabs[0];
            tab.root = SplitNode::Empty;
            tab.panes.clear();
            tab.panes.insert(
                floating,
                Pane {
                    id: floating,
                    cwd: PathBuf::from("/w"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: Some("float".to_string()),
                },
            );
            tab.floating = vec![floating_at(floating)];
            tab.active_pane = None;
        }

        let issues = validate_and_repair(&mut state);

        let tab = &state.workspaces[0].tabs[0];
        let tiled = tab.root.as_leaf().expect("fresh tiled leaf");
        assert_eq!(tab.active_pane, Some(tiled), "fresh tiled pane gets focus");
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, floating);
        assert_eq!(
            tab.panes
                .get(&floating)
                .expect("floating metadata")
                .title
                .as_deref(),
            Some("float")
        );
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_clamps_floating_geometry() {
        let (mut state, first, _ws_id) = single_workspace();
        {
            let tab = &mut state.workspaces[0].tabs[0];
            tab.floating.push(FloatingPane {
                pane: first,
                x: 2,
                y: 3,
                w: 0,
                h: 1,
                z: 1,
                minimized: false,
            });
        }

        let issues = validate_and_repair(&mut state);

        let tab = &state.workspaces[0].tabs[0];
        // The conflicting tiled copy is gone; floating stays and a fresh tiled pane is created.
        let tiled = tab.root.as_leaf().expect("fresh tiled leaf");
        assert_ne!(tiled, first);
        assert!(tab.panes.contains_key(&tiled));
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, first);
        assert_eq!(tab.floating[0].w, FLOATING_MIN_WIDTH);
        assert_eq!(tab.floating[0].h, FLOATING_MIN_HEIGHT);
        assert_eq!(tab.floating[0].x, 2);
        assert_eq!(tab.floating[0].y, 3);
        assert!(issues.iter().any(|i| i.contains("clamped to 4x2")));
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    fn empty_tab(root: SplitNode, floating: Vec<FloatingPane>) -> Tab {
        let mut panes = BTreeMap::new();
        for id in 1..=9u64 {
            if tiled_panes(&root).contains(&id) || floating.iter().any(|f| f.pane == id) {
                panes.insert(
                    id,
                    Pane {
                        id,
                        cwd: PathBuf::from("/w"),
                        argv: Vec::new(),
                        startup_command: None,
                        startup_command_delay_ms: 0,
                        title: None,
                    },
                );
            }
        }
        Tab {
            id: 99,
            title: None,
            root,
            floating,
            panes,
            active_pane: None,
        }
    }

    #[test]
    fn make_floating_and_tile_back_keep_z_dense() {
        let mut root = SplitNode::leaf(1);
        assert!(split_leaf(&mut root, 1, Axis::Horizontal, 2, 500));
        assert!(split_leaf(&mut root, 2, Axis::Horizontal, 3, 500));
        let mut tab = empty_tab(root, Vec::new());

        assert!(make_floating(&mut tab, 1, (0, 0, 10, 5)));
        assert!(make_floating(&mut tab, 2, (2, 1, 10, 5)));
        let z: Vec<u32> = tab.floating.iter().map(|f| f.z).collect();
        assert_eq!(z, vec![1, 2]);
        assert_eq!(tree_ids(&tab.root), vec![3]);

        // Tiling the bottom pane back leaves the remaining one renumbered to 1.
        assert!(tile_back(&mut tab, 1));
        assert_eq!(tab.floating.len(), 1);
        assert_eq!(tab.floating[0].pane, 2);
        assert_eq!(tab.floating[0].z, 1);
        assert_eq!(tab.active_pane, Some(1));
        assert_eq!(tree_ids(&tab.root), vec![3, 1]);

        // The next floating pane goes on top with z = 2.
        assert!(make_floating(&mut tab, 3, (0, 0, 10, 5)));
        assert_eq!(tab.floating.last().map(|f| (f.pane, f.z)), Some((3, 2)));

        assert!(tile_back(&mut tab, 2));
        assert_eq!(tab.floating.len(), 1);
        assert_eq!((tab.floating[0].pane, tab.floating[0].z), (3, 1));
        assert!(tile_back(&mut tab, 3));
        assert!(tab.floating.is_empty());
        let tiled = tree_ids(&tab.root);
        assert_eq!(tiled.len(), 3);
        assert!(tiled.contains(&1) && tiled.contains(&2) && tiled.contains(&3));
        // Tiling a tiled pane is a no-op.
        assert!(!tile_back(&mut tab, 1));
    }

    fn floating_at(pane: PaneId) -> FloatingPane {
        FloatingPane {
            pane,
            x: 3,
            y: 4,
            w: 20,
            h: 8,
            z: 1,
            minimized: false,
        }
    }

    #[test]
    fn tile_back_with_zone_wraps_the_whole_tree() {
        // Empty root: any edge simply installs the leaf.
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            let mut tab = empty_tab(SplitNode::Empty, vec![floating_at(5)]);
            assert!(tile_back_with(&mut tab, 5, Some(edge), Axis::Horizontal));
            assert_eq!(tab.root, SplitNode::leaf(5));
            assert!(tab.floating.is_empty());
            assert_eq!(tab.active_pane, Some(5));
        }

        // Single tiled leaf: the edge decides axis and child order.
        let cases = [
            (Edge::Left, 2, 1),
            (Edge::Right, 1, 2),
            (Edge::Top, 2, 1),
            (Edge::Bottom, 1, 2),
        ];
        for (edge, first_pane, second_pane) in cases {
            let mut tab = empty_tab(SplitNode::leaf(1), vec![floating_at(2)]);
            assert!(tile_back_with(&mut tab, 2, Some(edge), Axis::Horizontal));
            let expected_axis = match edge {
                Edge::Left | Edge::Right => Axis::Horizontal,
                Edge::Top | Edge::Bottom => Axis::Vertical,
            };
            assert_eq!(
                tab.root,
                SplitNode::Split {
                    axis: expected_axis,
                    ratio: RATIO_EVEN,
                    first: Box::new(SplitNode::leaf(first_pane)),
                    second: Box::new(SplitNode::leaf(second_pane)),
                },
                "{edge:?}"
            );
        }

        // Nested tree: the new edge split wraps the entire existing root at an even ratio.
        let nested = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 400,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let mut tab = empty_tab(nested.clone(), vec![floating_at(3)]);
        assert!(tile_back_with(
            &mut tab,
            3,
            Some(Edge::Bottom),
            Axis::Horizontal
        ));
        assert_eq!(
            tab.root,
            SplitNode::Split {
                axis: Axis::Vertical,
                ratio: RATIO_EVEN,
                first: Box::new(nested),
                second: Box::new(SplitNode::leaf(3)),
            }
        );
        assert_eq!(tree_ids(&tab.root), vec![1, 2, 3]);
    }

    #[test]
    fn split_leaf_at_edge_orders_children_and_rejects_invalid_calls() {
        let cases = [
            (Edge::Left, Axis::Horizontal, 2, 1),
            (Edge::Right, Axis::Horizontal, 1, 2),
            (Edge::Top, Axis::Vertical, 2, 1),
            (Edge::Bottom, Axis::Vertical, 1, 2),
        ];
        for (edge, axis, first_pane, second_pane) in cases {
            let mut root = SplitNode::leaf(1);
            assert!(split_leaf_at_edge(&mut root, 1, 2, edge));
            assert_eq!(
                root,
                SplitNode::Split {
                    axis,
                    ratio: RATIO_EVEN,
                    first: Box::new(SplitNode::leaf(first_pane)),
                    second: Box::new(SplitNode::leaf(second_pane)),
                },
                "{edge:?}"
            );
        }

        // The new pane replaces only the addressed leaf inside a nested tree.
        let mut root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 400,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        assert!(split_leaf_at_edge(&mut root, 2, 3, Edge::Top));
        assert_eq!(
            root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: 400,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::Split {
                    axis: Axis::Vertical,
                    ratio: RATIO_EVEN,
                    first: Box::new(SplitNode::leaf(3)),
                    second: Box::new(SplitNode::leaf(2)),
                }),
            }
        );

        // Missing targets, duplicate incoming ids and empty/self splits never mutate the tree.
        let mut root = SplitNode::leaf(1);
        let before = root.clone();
        assert!(!split_leaf_at_edge(&mut root, 9, 2, Edge::Left));
        assert_eq!(root, before);
        assert!(!split_leaf_at_edge(&mut root, 1, 1, Edge::Left));
        assert_eq!(root, before);
        let mut nested = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let before = nested.clone();
        assert!(!split_leaf_at_edge(&mut nested, 1, 2, Edge::Left));
        assert_eq!(nested, before);
        let mut empty = SplitNode::Empty;
        assert!(!split_leaf_at_edge(&mut empty, 1, 2, Edge::Left));
        assert_eq!(empty, SplitNode::Empty);
    }

    #[test]
    fn tile_back_at_pane_splits_target_and_keeps_failures_atomic() {
        let nested = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: 500,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let mut tab = empty_tab(nested.clone(), vec![floating_at(3), floating_at(4)]);
        tab.active_pane = Some(3);
        let before = tab.clone();
        assert!(!tile_back_at_pane(&mut tab, 3, 9, Edge::Bottom));
        assert_eq!(tab, before);
        assert!(!tile_back_at_pane(&mut tab, 1, 2, Edge::Left));
        assert_eq!(tab, before);
        assert!(!tile_back_at_pane(&mut tab, 3, 3, Edge::Left));
        assert_eq!(tab, before);

        assert!(tile_back_at_pane(&mut tab, 3, 2, Edge::Top));
        assert_eq!(
            tab.root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: 500,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::Split {
                    axis: Axis::Vertical,
                    ratio: RATIO_EVEN,
                    first: Box::new(SplitNode::leaf(3)),
                    second: Box::new(SplitNode::leaf(2)),
                }),
            }
        );
        assert_eq!(tree_ids(&tab.root), vec![1, 3, 2]);
        assert_eq!(tab.floating.len(), 1);
        assert_eq!((tab.floating[0].pane, tab.floating[0].z), (4, 1));
        assert_eq!(tab.active_pane, Some(3));

        let before = tab.clone();
        assert!(!tile_back_at_pane(&mut tab, 4, 9, Edge::Left));
        assert_eq!(tab, before);
    }

    #[test]
    fn tile_back_without_zone_uses_fallback_axis_beside_last_leaf() {
        let mut tab = empty_tab(SplitNode::leaf(1), vec![floating_at(2)]);
        assert!(tile_back_with(&mut tab, 2, None, Axis::Vertical));
        assert_eq!(
            tab.root,
            SplitNode::Split {
                axis: Axis::Vertical,
                ratio: RATIO_EVEN,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::leaf(2)),
            }
        );
        let mut tab = empty_tab(SplitNode::Empty, vec![floating_at(2)]);
        assert!(tile_back_with(&mut tab, 2, None, Axis::Vertical));
        assert_eq!(tab.root, SplitNode::leaf(2));
        assert!(!tile_back_with(&mut tab, 2, None, Axis::Vertical));
    }

    #[test]
    fn normalize_floating_z_sorts_and_remove_pane_renumbers() {
        let floating = vec![
            FloatingPane {
                pane: 4,
                x: 0,
                y: 0,
                w: 10,
                h: 5,
                z: 3,
                minimized: false,
            },
            FloatingPane {
                pane: 5,
                x: 0,
                y: 0,
                w: 10,
                h: 5,
                z: 1,
                minimized: false,
            },
            FloatingPane {
                pane: 6,
                x: 0,
                y: 0,
                w: 10,
                h: 5,
                z: 2,
                minimized: false,
            },
        ];
        let mut tab = empty_tab(SplitNode::leaf(1), floating);
        tab.panes.insert(
            4,
            Pane {
                id: 4,
                cwd: PathBuf::from("/w"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.panes.insert(
            5,
            Pane {
                id: 5,
                cwd: PathBuf::from("/w"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        tab.panes.insert(
            6,
            Pane {
                id: 6,
                cwd: PathBuf::from("/w"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        normalize_floating_z(&mut tab);
        let order: Vec<(PaneId, u32)> = tab.floating.iter().map(|f| (f.pane, f.z)).collect();
        assert_eq!(order, vec![(5, 1), (6, 2), (4, 3)]);

        // Removing a floating pane through remove_pane_everywhere renumbers the rest.
        assert!(remove_pane_everywhere(&mut tab, 6));
        let order: Vec<(PaneId, u32)> = tab.floating.iter().map(|f| (f.pane, f.z)).collect();
        assert_eq!(order, vec![(5, 1), (4, 2)]);
        assert!(!tab.panes.contains_key(&6));
    }

    #[test]
    fn validate_normalizes_unordered_floating_z_once() {
        let mut floating = vec![
            FloatingPane {
                pane: 8,
                x: 0,
                y: 0,
                w: 10,
                h: 5,
                z: 9,
                minimized: false,
            },
            FloatingPane {
                pane: 9,
                x: 1,
                y: 1,
                w: 12,
                h: 6,
                z: 4,
                minimized: false,
            },
        ];
        floating.push(FloatingPane {
            pane: 10,
            x: 2,
            y: 2,
            w: 14,
            h: 7,
            z: 9,
            minimized: false,
        });
        let mut state = empty_state();
        let p1 = alloc_id(&mut state);
        new_workspace(&mut state, "w".to_string(), PathBuf::from("/w"), p1);
        {
            let tab = &mut state.workspaces[0].tabs[0];
            tab.floating = floating;
            for id in [8, 9, 10] {
                tab.panes.insert(
                    id,
                    Pane {
                        id,
                        cwd: PathBuf::from("/w"),
                        argv: Vec::new(),
                        startup_command: None,
                        startup_command_delay_ms: 0,
                        title: None,
                    },
                );
            }
        }
        let issues = validate_and_repair(&mut state);
        let tab = &state.workspaces[0].tabs[0];
        let order: Vec<(PaneId, u32)> = tab.floating.iter().map(|f| (f.pane, f.z)).collect();
        // Relative order by previous z is preserved; ties keep their list order.
        assert_eq!(order, vec![(9, 1), (8, 2), (10, 3)]);
        assert!(issues.iter().any(|i| i.contains("z-order was normalized")));
        assert!(
            validate_and_repair(&mut state.clone()).is_empty(),
            "second validation is clean"
        );
    }

    #[test]
    fn validate_keeps_clean_startup_command_unchanged() {
        let (mut state, first, _ws_id) = single_workspace();
        let pane = state.workspaces[0].tabs[0]
            .panes
            .get_mut(&first)
            .expect("pane");
        pane.startup_command = Some("cargo test".to_string());
        pane.startup_command_delay_ms = 250;
        let before = state.clone();

        let issues = validate_and_repair(&mut state);

        assert!(issues.is_empty(), "unexpected issues: {issues:?}");
        assert_eq!(state, before);
        let pane = state.workspaces[0].tabs[0].panes.get(&first).expect("pane");
        assert_eq!(pane.startup_command.as_deref(), Some("cargo test"));
        assert_eq!(pane.startup_command_delay_ms, 250);
    }

    #[test]
    fn validate_clamps_out_of_range_startup_command_delay() {
        let (mut state, first, _ws_id) = single_workspace();
        state.workspaces[0].tabs[0]
            .panes
            .get_mut(&first)
            .expect("pane")
            .startup_command_delay_ms = STARTUP_COMMAND_DELAY_MAX_MS + 250;

        let issues = validate_and_repair(&mut state);

        let pane = state.workspaces[0].tabs[0].panes.get(&first).expect("pane");
        assert_eq!(pane.startup_command_delay_ms, STARTUP_COMMAND_DELAY_MAX_MS);
        assert_eq!(issues.len(), 1, "issues: {issues:?}");
        assert!(
            issues[0].contains("startup_command_delay_ms"),
            "issues: {issues:?}"
        );
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_trims_startup_command_whitespace_without_leaking_contents() {
        let (mut state, first, _ws_id) = single_workspace();
        state.workspaces[0].tabs[0]
            .panes
            .get_mut(&first)
            .expect("pane")
            .startup_command = Some("  secret-command --flag  ".to_string());

        let issues = validate_and_repair(&mut state);

        let pane = state.workspaces[0].tabs[0].panes.get(&first).expect("pane");
        assert_eq!(
            pane.startup_command.as_deref(),
            Some("secret-command --flag")
        );
        assert_eq!(issues.len(), 1, "issues: {issues:?}");
        assert!(
            issues[0].contains("startup_command whitespace was trimmed"),
            "issues: {issues:?}"
        );
        assert!(
            !issues[0].contains("secret-command"),
            "warning leaked command: {}",
            issues[0]
        );
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }

    #[test]
    fn validate_clears_empty_and_invalid_startup_commands() {
        let (base, first, _ws_id) = single_workspace();
        let too_long = "x".repeat(STARTUP_COMMAND_MAX_BYTES + 1);
        let cases = [
            ("", "was empty"),
            ("   ", "was empty"),
            (
                "echo secret\nrm -rf",
                "invalid startup_command (contains control characters)",
            ),
            (
                "echo secret\u{1b}[31m",
                "invalid startup_command (contains control characters)",
            ),
            (too_long.as_str(), "invalid startup_command (too long)"),
        ];
        for (raw, expected) in cases {
            let mut state = base.clone();
            state.workspaces[0].tabs[0]
                .panes
                .get_mut(&first)
                .expect("pane")
                .startup_command = Some(raw.to_string());

            let issues = validate_and_repair(&mut state);

            let pane = state.workspaces[0].tabs[0].panes.get(&first).expect("pane");
            assert_eq!(pane.startup_command, None, "raw={raw:?}");
            assert_eq!(issues.len(), 1, "raw={raw:?} issues={issues:?}");
            assert!(
                issues[0].contains(expected),
                "raw={raw:?} issues={issues:?}"
            );
            assert!(!issues[0].contains("secret"), "raw leaked: {:?}", issues);
            assert!(!issues[0].contains("xxxx"), "raw leaked: {:?}", issues);
            assert!(validate_and_repair(&mut state.clone()).is_empty());
        }
    }

    #[test]
    fn new_and_synthesized_panes_have_no_startup_command() {
        let mut state = empty_state();
        let first = alloc_id(&mut state);
        let ws_id = new_workspace(
            &mut state,
            "proj".to_string(),
            PathBuf::from("/work/proj"),
            first,
        );
        assert_eq!(
            state.workspaces[0].tabs[0]
                .panes
                .get(&first)
                .expect("pane")
                .startup_command,
            None
        );

        let second = alloc_id(&mut state);
        let tab_id = alloc_id(&mut state);
        {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|ws| ws.id == ws_id)
                .expect("ws");
            new_tab(ws, tab_id, Some("logs".to_string()), second);
            let tab = ws.tabs.iter().find(|tab| tab.id == tab_id).expect("tab");
            assert_eq!(tab.panes.get(&second).expect("pane").startup_command, None);

            let first_tab = ws
                .tabs
                .iter_mut()
                .find(|tab| tab.id != tab_id)
                .expect("first tab");
            first_tab.root = SplitNode::Empty;
            first_tab.floating.clear();
            first_tab.panes.clear();
            first_tab.active_pane = None;
        }

        let issues = validate_and_repair(&mut state);

        let first_tab = state.workspaces[0]
            .tabs
            .iter()
            .find(|tab| tab.id != tab_id)
            .expect("first tab");
        let synthesized = first_tab.active_pane.expect("fresh pane");
        assert_eq!(
            first_tab
                .panes
                .get(&synthesized)
                .expect("pane")
                .startup_command,
            None
        );
        assert!(issues.iter().any(|i| i.contains("has no tiled panes")));
        assert!(validate_and_repair(&mut state.clone()).is_empty());
    }
}
