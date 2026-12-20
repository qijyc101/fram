//! Pure layout engine: computes screen geometry, pane rectangles, divider bands and
//! hit-testing for the current layout snapshot.
//!
//! Nothing in this module depends on ratatui or the terminal emulator; the resulting
//! [`LayoutSnapshot`] is serialized inside [`SessionView`](crate::protocol::SessionView) so the
//! client and the server always agree on where things are.

pub mod floating;
pub mod hit;
pub mod menu;
pub mod panels;
pub mod rect;
pub mod split;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::model::state::Axis;
use crate::model::{FloatingPane, PaneId, PersistedState, SplitNode, Tab, TabId, WorkspaceId};

pub use crate::model::{RATIO_EVEN, RATIO_MAX, RATIO_MIN, SplitPath};
pub use hit::{EdgeMask, FloatingButton, Hit, hit_test, hit_test_ignoring_dividers};
pub use menu::place_menu_at;
pub use panels::{display_width, truncate_to_width};
pub use rect::Rect;
pub use split::{find_neighbor, ratio_from_pointer, split_tree_insert_at_edge};

/// Screens narrower than this hide the workspaces sidebar entirely.
pub const SIDEBAR_MIN_COLS: u16 = 40;
/// Minimum visible width of the sidebar when it is shown.
pub const SIDEBAR_MIN_WIDTH: u16 = 12;
/// Thickness of the application-owned pane border in cells.
pub const BORDER: u16 = 1;
/// Maximum width reserved for a tab title in the tab bar.
pub const TAB_MAX_TITLE_COLS: u16 = 18;
/// Width of the add-tab button (`" + "`).
pub const ADD_TAB_BUTTON_WIDTH: u16 = 3;
/// Height of a sidebar entry with a visible path.
pub const SIDEBAR_ITEM_HEIGHT_WITH_PATH: u16 = 2;

/// One workspace entry in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarItemLayout {
    pub workspace: WorkspaceId,
    pub rect: Rect,
    pub show_path: bool,
}

/// One tab entry in the tab bar, including its close button area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabItemLayout {
    pub tab: TabId,
    pub rect: Rect,
    pub close: Rect,
}

/// One visible pane: its outer frame, the terminal content area inside and floating data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneLayout {
    pub pane: PaneId,
    pub outer: Rect,
    pub content: Rect,
    pub floating: bool,
    pub z: u32,
    pub buttons: Option<FloatingButtons>,
}

/// Clickable buttons drawn on a floating pane's title bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingButtons {
    pub tile: Rect,
    pub close: Rect,
}

/// Draggable split boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DividerLayout {
    pub path: SplitPath,
    pub axis: Axis,
    pub band: Rect,
    pub split_rect: Rect,
}

/// Geometry snapshot for one screen size; sent to clients inside `SessionView`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub sidebar: Rect,
    pub tab_bar: Rect,
    pub workspace: Rect,
    pub sidebar_items: Vec<SidebarItemLayout>,
    pub tab_items: Vec<TabItemLayout>,
    pub add_tab_button: Option<Rect>,
    pub panes: Vec<PaneLayout>,
    pub dividers: Vec<DividerLayout>,
}

/// Computes the layout for a `cols` × `rows` screen.
///
/// Tiled panes of the active tab come first in tree order, followed by its floating panes in
/// ascending `z` order. Floating geometry is stored workspace-relative and clamped for display
/// only (the persisted values are never modified here).
pub fn compute_layout(
    state: &PersistedState,
    config: &Config,
    cols: u16,
    rows: u16,
) -> LayoutSnapshot {
    let sidebar_w = if cols < SIDEBAR_MIN_COLS {
        0
    } else {
        config.sidebar_width.clamp(SIDEBAR_MIN_WIDTH, cols / 2)
    };
    let sidebar = Rect::new(0, 0, sidebar_w, rows);
    let bar_w = cols.saturating_sub(sidebar_w);
    let tab_bar = Rect::new(sidebar_w, 0, bar_w, u16::from(rows > 0));
    let workspace = Rect::new(sidebar_w, 1, bar_w, rows.saturating_sub(1));

    let sidebar_items = compute_sidebar_items(state, config, sidebar);
    let (tab_items, add_tab_button) = compute_tab_items(state, tab_bar);

    let mut panes = Vec::new();
    let mut dividers = Vec::new();
    if let Some(tab) = state.active_tab()
        && !workspace.is_empty()
    {
        let min_outer = (
            config.min_pane_width.saturating_add(2 * BORDER),
            config.min_pane_height.saturating_add(2 * BORDER),
        );
        compute_tiled(
            &tab.root,
            workspace,
            min_outer,
            &mut SplitPath::default(),
            &mut panes,
            &mut dividers,
        );
        compute_floating(&tab.floating, workspace, min_outer, &mut panes);
    }

    LayoutSnapshot {
        cols,
        rows,
        sidebar,
        tab_bar,
        workspace,
        sidebar_items,
        tab_items,
        add_tab_button,
        panes,
        dividers,
    }
}

fn compute_sidebar_items(
    state: &PersistedState,
    config: &Config,
    sidebar: Rect,
) -> Vec<SidebarItemLayout> {
    let mut items = Vec::new();
    if sidebar.is_empty() || state.workspaces.is_empty() {
        return items;
    }
    let item_h = if config.show_paths {
        SIDEBAR_ITEM_HEIGHT_WITH_PATH
    } else {
        1
    };
    let capacity = (sidebar.h / item_h) as usize;
    if capacity == 0 {
        return items;
    }

    let active = state
        .active_workspace
        .and_then(|id| state.workspaces.iter().position(|ws| ws.id == id))
        .unwrap_or(0);
    let mut lo = active;
    let mut hi = active;
    let mut count = 1usize;
    let mut prefer_left = true;
    while count < capacity {
        let can_left = lo > 0;
        let can_right = hi + 1 < state.workspaces.len();
        if !can_left && !can_right {
            break;
        }
        if prefer_left && can_left {
            lo -= 1;
        } else if can_right {
            hi += 1;
        } else {
            lo -= 1;
        }
        count += 1;
        prefer_left = !prefer_left;
    }

    for (offset, ws) in state.workspaces[lo..=hi].iter().enumerate() {
        let y = sidebar
            .y
            .saturating_add((offset as u16).saturating_mul(item_h));
        let rect = Rect::new(sidebar.x, y, sidebar.w, item_h);
        if let Some(clipped) = rect.intersection(&sidebar) {
            items.push(SidebarItemLayout {
                workspace: ws.id,
                rect: clipped,
                show_path: config.show_paths,
            });
        }
    }
    items
}

fn tab_title_slot(tab: &Tab) -> u16 {
    let width = crate::model::view::tab_custom_title(tab)
        .map(display_width)
        .unwrap_or(0);
    width.clamp(1, TAB_MAX_TITLE_COLS as usize) as u16
}

fn tab_item_width(tab: &Tab) -> u16 {
    tab_title_slot(tab) + 3
}

fn close_rect(rect: Rect) -> Rect {
    let w = rect.w.min(2);
    Rect::new(rect.right().saturating_sub(w), rect.y, w, rect.h)
}

fn compute_tab_items(state: &PersistedState, tab_bar: Rect) -> (Vec<TabItemLayout>, Option<Rect>) {
    let mut items = Vec::new();
    if tab_bar.w < 4 || tab_bar.h == 0 {
        return (items, None);
    }
    let add = Rect::new(
        tab_bar.x + tab_bar.w - ADD_TAB_BUTTON_WIDTH,
        tab_bar.y,
        ADD_TAB_BUTTON_WIDTH,
        1,
    );
    let available = tab_bar.w - ADD_TAB_BUTTON_WIDTH;
    let Some(ws) = state.active_workspace() else {
        return (items, Some(add));
    };
    if ws.tabs.is_empty() || available == 0 {
        return (items, Some(add));
    }

    let widths: Vec<u16> = ws.tabs.iter().map(tab_item_width).collect();
    let active = ws
        .active_tab
        .and_then(|id| ws.tabs.iter().position(|tab| tab.id == id))
        .unwrap_or(0);
    let active_w = widths[active];

    if active_w > available {
        let rect = Rect::new(tab_bar.x, tab_bar.y, available, 1);
        items.push(TabItemLayout {
            tab: ws.tabs[active].id,
            rect,
            close: close_rect(rect),
        });
        return (items, Some(add));
    }

    let mut lo = active;
    let mut hi = active;
    let mut used = active_w;
    while hi + 1 < ws.tabs.len() && used.saturating_add(widths[hi + 1]) <= available {
        hi += 1;
        used = used.saturating_add(widths[hi]);
    }
    while lo > 0 && used.saturating_add(widths[lo - 1]) <= available {
        lo -= 1;
        used = used.saturating_add(widths[lo]);
    }

    let mut x = tab_bar.x;
    for idx in lo..=hi {
        let w = widths[idx];
        let rect = Rect::new(x, tab_bar.y, w, 1);
        items.push(TabItemLayout {
            tab: ws.tabs[idx].id,
            rect,
            close: close_rect(rect),
        });
        x = x.saturating_add(w);
    }
    (items, Some(add))
}

/// Minimum outer size required by `node` along `axis`.
fn required_along(node: &SplitNode, axis: Axis, min_outer: (u16, u16)) -> u16 {
    match node {
        SplitNode::Empty => 0,
        SplitNode::Leaf { .. } => match axis {
            Axis::Horizontal => min_outer.0,
            Axis::Vertical => min_outer.1,
        },
        SplitNode::Split {
            axis: split_axis,
            first,
            second,
            ..
        } => {
            let a = required_along(first, axis, min_outer);
            let b = required_along(second, axis, min_outer);
            if *split_axis == axis {
                a.saturating_add(b)
            } else {
                a.max(b)
            }
        }
    }
}

fn compute_tiled(
    node: &SplitNode,
    rect: Rect,
    min_outer: (u16, u16),
    path: &mut SplitPath,
    panes: &mut Vec<PaneLayout>,
    dividers: &mut Vec<DividerLayout>,
) {
    match node {
        SplitNode::Empty => {}
        SplitNode::Leaf { pane } => {
            if !rect.is_empty() {
                panes.push(PaneLayout {
                    pane: *pane,
                    outer: rect,
                    content: rect.shrink(BORDER),
                    floating: false,
                    z: 0,
                    buttons: None,
                });
            }
        }
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let total = match axis {
                Axis::Horizontal => rect.w,
                Axis::Vertical => rect.h,
            };
            if total == 0 {
                return;
            }
            let req_first = u32::from(required_along(first, *axis, min_outer));
            let req_second = u32::from(required_along(second, *axis, min_outer));
            let total_u32 = u32::from(total);
            let ideal = total_u32.saturating_mul(u32::from(*ratio)) / 1000;
            let first_size = if total_u32 >= req_first.saturating_add(req_second) {
                ideal.clamp(req_first, total_u32 - req_second)
            } else {
                ideal
            };
            let first_size = first_size.min(total_u32) as u16;
            let second_size = total - first_size;

            let (first_rect, second_rect) = match axis {
                Axis::Horizontal => (
                    Rect::new(rect.x, rect.y, first_size, rect.h),
                    Rect::new(
                        rect.x.saturating_add(first_size),
                        rect.y,
                        second_size,
                        rect.h,
                    ),
                ),
                Axis::Vertical => (
                    Rect::new(rect.x, rect.y, rect.w, first_size),
                    Rect::new(
                        rect.x,
                        rect.y.saturating_add(first_size),
                        rect.w,
                        second_size,
                    ),
                ),
            };

            if first_size > 0 && second_size > 0 {
                let band = match axis {
                    Axis::Horizontal => {
                        let x = rect.x.saturating_add(first_size.saturating_sub(1));
                        let w = 2.min(rect.right().saturating_sub(x)).min(rect.w);
                        Rect::new(x, rect.y, w, rect.h)
                    }
                    Axis::Vertical => {
                        let y = rect.y.saturating_add(first_size.saturating_sub(1));
                        let h = 2.min(rect.bottom().saturating_sub(y)).min(rect.h);
                        Rect::new(rect.x, y, rect.w, h)
                    }
                };
                dividers.push(DividerLayout {
                    path: path.clone(),
                    axis: *axis,
                    band,
                    split_rect: rect,
                });
            }

            path.0.push(false);
            compute_tiled(first, first_rect, min_outer, path, panes, dividers);
            path.0.pop();
            path.0.push(true);
            compute_tiled(second, second_rect, min_outer, path, panes, dividers);
            path.0.pop();
        }
    }
}

/// Displays a floating pane's persisted workspace-relative geometry clamped into `workspace`.
///
/// The size is raised to `min_outer` (capped to the workspace) and limited to the workspace, then
/// the position is shifted so the whole rect stays inside; the stored values stay untouched.
fn floating_screen_rect(fp: &FloatingPane, workspace: Rect, min_outer: (u16, u16)) -> Rect {
    if workspace.is_empty() {
        return Rect::new(workspace.x, workspace.y, 0, 0);
    }
    let min_w = min_outer.0.min(workspace.w).max(1);
    let min_h = min_outer.1.min(workspace.h).max(1);
    let w = fp.w.clamp(min_w, workspace.w);
    let h = fp.h.clamp(min_h, workspace.h);
    let x = workspace.x.saturating_add(fp.x.min(workspace.w - w));
    let y = workspace.y.saturating_add(fp.y.min(workspace.h - h));
    Rect::new(x, y, w, h)
}

fn compute_floating(
    floating: &[FloatingPane],
    workspace: Rect,
    min_outer: (u16, u16),
    panes: &mut Vec<PaneLayout>,
) {
    let mut ordered: Vec<&FloatingPane> = floating.iter().collect();
    ordered.sort_by_key(|fp| fp.z);
    for fp in ordered {
        let outer = floating_screen_rect(fp, workspace, min_outer);
        if outer.is_empty() {
            continue;
        }
        panes.push(PaneLayout {
            pane: fp.pane,
            outer,
            content: outer.shrink(BORDER),
            floating: true,
            z: fp.z,
            buttons: floating_buttons(outer),
        });
    }
}

/// Clicks on the right side of a floating top border are reserved as a resize corner.
pub const FLOAT_BUTTON_W: u16 = 3;
/// Minimum floating outer width that fits the tile button, close button, corner and a title cell.
pub const FLOAT_BUTTONS_MIN_WIDTH: u16 = 9;
/// Minimum floating outer height that fits a title-bar button row plus content/ring.
pub const FLOAT_BUTTONS_MIN_HEIGHT: u16 = 2;

/// Button rectangles on a floating pane's top border (`[⇱]` tile, `[×]` close), or `None` when
/// the pane is too small to show them. The rightmost corner cell stays free for resizing.
pub fn floating_buttons(outer: Rect) -> Option<FloatingButtons> {
    if outer.w < FLOAT_BUTTONS_MIN_WIDTH || outer.h < FLOAT_BUTTONS_MIN_HEIGHT {
        return None;
    }
    let right = outer.right();
    let min_x = outer.x.saturating_add(1);
    let close_x = right.saturating_sub(4).max(min_x);
    let tile_x = right.saturating_sub(7).max(min_x);
    Some(FloatingButtons {
        tile: Rect::new(tile_x, outer.y, FLOAT_BUTTON_W, 1),
        close: Rect::new(close_x, outer.y, FLOAT_BUTTON_W, 1),
    })
}

/// Returns the sidebar item height for the given config.
pub fn sidebar_item_height(show_paths: bool) -> u16 {
    if show_paths {
        SIDEBAR_ITEM_HEIGHT_WITH_PATH
    } else {
        1
    }
}

/// Helper used by unit tests in sibling layout modules.
#[cfg(test)]
pub(crate) fn test_config() -> Config {
    Config::default()
}

/// A workspace named `proj` with one tab and one pane (id 3) in `/work/proj`.
#[cfg(test)]
pub(crate) fn test_state() -> PersistedState {
    PersistedState::single_pane(
        "proj",
        std::path::Path::new("/work/proj"),
        std::path::Path::new("/work/proj"),
    )
    .0
}

#[cfg(test)]
pub(crate) fn computed_layout_for_tests(cols: u16, rows: u16) -> LayoutSnapshot {
    compute_layout(&test_state(), &test_config(), cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ops;
    use std::path::PathBuf;

    fn state_with_workspaces(count: usize) -> PersistedState {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
        };
        for i in 0..count {
            let pane = ops::alloc_id(&mut state);
            ops::new_workspace(
                &mut state,
                format!("ws{i}"),
                PathBuf::from(format!("/w{i}")),
                pane,
            );
        }
        state
    }

    fn state_with_tabs(titles: &[Option<&str>]) -> PersistedState {
        let mut state = test_state();
        for title in titles {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, title.map(str::to_string), pane);
        }
        state
    }

    #[test]
    fn sidebar_hidden_on_narrow_screens_and_clamped_when_shown() {
        let state = test_state();
        let mut config = test_config();

        let narrow = compute_layout(&state, &config, 39, 24);
        assert_eq!(narrow.sidebar.w, 0);
        assert_eq!(narrow.sidebar_items.len(), 0);
        assert_eq!(narrow.tab_bar, Rect::new(0, 0, 39, 1));
        assert_eq!(narrow.workspace, Rect::new(0, 1, 39, 23));

        // At exactly the threshold sidebar_width=24 is clamped to cols/2 = 20.
        let threshold = compute_layout(&state, &config, 40, 24);
        assert_eq!(threshold.sidebar.w, 20);
        assert_eq!(threshold.sidebar_items.len(), 1);
        assert_eq!(threshold.sidebar_items[0].rect, Rect::new(0, 0, 20, 2));

        // Wide enough: configured width used.
        let wide = compute_layout(&state, &config, 100, 30);
        assert_eq!(wide.sidebar, Rect::new(0, 0, 24, 30));
        assert_eq!(wide.tab_bar, Rect::new(24, 0, 76, 1));
        assert_eq!(wide.workspace, Rect::new(24, 1, 76, 29));

        // Small configured width is raised to SIDEBAR_MIN_WIDTH.
        config.sidebar_width = 4;
        let clamped = compute_layout(&state, &config, 100, 30);
        assert_eq!(clamped.sidebar.w, SIDEBAR_MIN_WIDTH);
    }

    #[test]
    fn layout_handles_zero_and_tiny_rows() {
        let state = test_state();
        let config = test_config();
        let zero = compute_layout(&state, &config, 80, 0);
        assert_eq!(zero.tab_bar.h, 0);
        assert_eq!(zero.workspace.h, 0);
        assert!(zero.panes.is_empty());
        assert!(zero.add_tab_button.is_none());

        let one = compute_layout(&state, &config, 80, 1);
        assert_eq!(one.tab_bar, Rect::new(24, 0, 56, 1));
        assert_eq!(one.workspace, Rect::new(24, 1, 56, 0));
        assert!(one.panes.is_empty());
    }

    #[test]
    fn sidebar_items_window_keeps_active_visible() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        // 10 rows / 2 rows per item = 5 visible.
        let active_id = state.workspaces[7].id;
        state.active_workspace = Some(active_id);
        let layout = compute_layout(&state, &config, 80, 10);
        assert_eq!(layout.sidebar_items.len(), 5);
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        assert!(ids.contains(&active_id));
        // Items are stacked without gaps and clipped to the sidebar.
        for (i, item) in layout.sidebar_items.iter().enumerate() {
            assert_eq!(item.rect.x, 0);
            assert_eq!(item.rect.w, 24);
            assert_eq!(item.rect.y, (i as u16) * 2);
            assert_eq!(item.rect.h, 2);
            assert!(item.show_path);
        }
        // Active workspace near the end clamps the window to the tail.
        assert_eq!(
            ids,
            vec![
                state.workspaces[5].id,
                state.workspaces[6].id,
                state.workspaces[7].id,
                state.workspaces[8].id,
                state.workspaces[9].id
            ]
        );

        // Without paths each item is one row, so more fit.
        let mut no_paths = config.clone();
        no_paths.show_paths = false;
        let layout = compute_layout(&state, &no_paths, 80, 10);
        assert_eq!(layout.sidebar_items.len(), 10);
        assert!(
            layout
                .sidebar_items
                .iter()
                .all(|i| i.rect.h == 1 && !i.show_path)
        );
        assert!(layout.sidebar_items.iter().all(|i| i.rect.bottom() <= 10));
        // First/second visible items have height 1 and start at y=0,1,...
        assert_eq!(layout.sidebar_items[0].rect.y, 0);
        assert_eq!(layout.sidebar_items[1].rect.y, 1);
    }

    #[test]
    fn sidebar_window_expands_around_active_start() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        state.active_workspace = Some(state.workspaces[0].id);
        let layout = compute_layout(&state, &config, 80, 8); // 4 items
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        let expected: Vec<WorkspaceId> = state.workspaces[0..4].iter().map(|ws| ws.id).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn sidebar_window_centers_active_in_the_middle() {
        let mut state = state_with_workspaces(10);
        let config = test_config();
        state.active_workspace = Some(state.workspaces[4].id);
        let layout = compute_layout(&state, &config, 80, 6); // 3 items
        let ids: Vec<WorkspaceId> = layout.sidebar_items.iter().map(|i| i.workspace).collect();
        let expected: Vec<WorkspaceId> = state.workspaces[3..6].iter().map(|ws| ws.id).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn tab_items_measure_titles_and_window_around_active() {
        let state = state_with_tabs(&[None]); // one extra untitled tab: 2 total
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Two untitled tabs each have width 1 + 3 = 4.
        assert_eq!(layout.tab_items.len(), 2);
        assert_eq!(layout.tab_items[0].rect, Rect::new(24, 0, 4, 1));
        assert_eq!(layout.tab_items[0].close, Rect::new(26, 0, 2, 1));
        assert_eq!(layout.tab_items[1].rect, Rect::new(28, 0, 4, 1));
        let add = layout.add_tab_button.expect("add button");
        assert_eq!(add, Rect::new(80 - 3, 0, 3, 1));

        let state = state_with_tabs(&[Some("tabs"), Some("a very long tab title indeed")]);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Existing tab (untitled) width 4, "tabs" width 4+3=7, long title clamped to 18+3=21.
        let ws = state.active_workspace().expect("ws");
        let widths: Vec<u16> = layout.tab_items.iter().map(|i| i.rect.w).collect();
        let expected: Vec<u16> = ws.tabs.iter().map(tab_item_width).collect();
        assert_eq!(widths, expected);
        assert_eq!(expected, vec![4, 7, 21]);
        assert_eq!(
            layout.tab_items[2].close,
            Rect::new(layout.tab_items[2].rect.x + 19, 0, 2, 1)
        );
    }

    #[test]
    fn tab_items_window_fits_available_space() {
        let mut state = test_state();
        for _ in 0..6 {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, Some("tab".to_string()), pane); // width 6 each
        }
        // 7 tabs total, each 6 wide. Screen 40 -> sidebar 20, tab_bar 20 wide, avail 17 -> 2 tabs.
        let layout = compute_layout(&state, &test_config(), 40, 24);
        assert_eq!(layout.tab_items.len(), 2);
        // Active is the last tab (index 6), and expansion goes right first (none), then left.
        let ws = state.active_workspace().expect("ws");
        assert_eq!(layout.tab_items[0].tab, ws.tabs[5].id);
        assert_eq!(layout.tab_items[1].tab, ws.tabs[6].id);
        assert!(
            layout
                .tab_items
                .iter()
                .all(|i| i.rect.right() <= layout.add_tab_button.expect("add").x)
        );

        // Active tab wider than the available area is the only item and is clipped.
        let state = state_with_tabs(&[Some("a very long tab title indeed")]);
        let layout = compute_layout(&state, &test_config(), 41, 24);
        // sidebar 20 -> tab_bar 21, available 18; active width 21 > 18.
        assert_eq!(layout.tab_items.len(), 1);
        assert_eq!(layout.tab_items[0].rect, Rect::new(20, 0, 18, 1));
        assert_eq!(layout.tab_items[0].close, Rect::new(36, 0, 2, 1));
    }

    #[test]
    fn tab_bar_too_narrow_shows_no_tabs_or_add_button() {
        let state = test_state();
        let layout = compute_layout(&state, &test_config(), 42, 24);
        // sidebar 21 -> tab_bar 21 >= 4; add button exists.
        assert!(layout.add_tab_button.is_some());

        // On screens narrower than 4 columns the tab bar is too small for tabs or "+".
        let layout = compute_layout(&state, &test_config(), 3, 5);
        assert_eq!(layout.sidebar.w, 0);
        assert_eq!(layout.tab_bar.w, 3);
        assert!(layout.tab_items.is_empty());
        assert!(layout.add_tab_button.is_none());
    }

    #[test]
    fn single_pane_fills_workspace_with_one_cell_border() {
        let layout = computed_layout_for_tests(80, 24);
        assert_eq!(layout.panes.len(), 1);
        let pane = &layout.panes[0];
        assert_eq!(pane.outer, Rect::new(24, 1, 56, 23));
        assert_eq!(pane.content, Rect::new(25, 2, 54, 21));
        assert_eq!(pane.pane, 3);
        assert!(!pane.floating);
        assert_eq!(pane.z, 0);
        assert!(pane.buttons.is_none());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn horizontal_split_math_and_divider_band() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                500
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Workspace is (24,1,56,23).
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.panes[0].outer, Rect::new(24, 1, 28, 23));
        assert_eq!(layout.panes[0].content, Rect::new(25, 2, 26, 21));
        assert_eq!(layout.panes[1].outer, Rect::new(52, 1, 28, 23));
        assert_eq!(layout.panes[1].content, Rect::new(53, 2, 26, 21));
        assert_eq!(layout.dividers.len(), 1);
        let divider = &layout.dividers[0];
        assert_eq!(divider.path, SplitPath(vec![]));
        assert_eq!(divider.axis, Axis::Horizontal);
        assert_eq!(divider.split_rect, Rect::new(24, 1, 56, 23));
        assert_eq!(divider.band, Rect::new(24 + 28 - 1, 1, 2, 23));
        // Sum of child widths equals the workspace width.
        assert_eq!(layout.panes[0].outer.w + layout.panes[1].outer.w, 56);
    }

    #[test]
    fn split_ratio_is_clamped_to_minimum_pane_size() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                RATIO_MIN
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // min_outer width = 20 + 2 = 22; workspace width 56.
        assert_eq!(layout.panes[0].outer.w, 22);
        assert_eq!(layout.panes[1].outer.w, 34);

        // Ratio 900 clamps first to 56 - 22 = 34.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                RATIO_MAX
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(layout.panes[0].outer.w, 34);
        assert_eq!(layout.panes[1].outer.w, 22);
    }

    #[test]
    fn split_degrades_proportionally_when_space_is_insufficient() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, pane, 250));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        // 10 rows total -> workspace height 9. min_outer height = 5+2 = 7, 2*7=14 > 9.
        let layout = compute_layout(&state, &test_config(), 80, 10);
        assert_eq!(layout.panes.len(), 2);
        // ideal = 9 * 250 / 1000 = 2 -> first 2, second 7.
        assert_eq!(layout.panes[0].outer.h, 2);
        assert_eq!(layout.panes[1].outer.h, 7);
        assert_eq!(layout.dividers[0].band, Rect::new(24, 1 + 2 - 1, 56, 2));
    }

    #[test]
    fn zero_sized_split_children_do_not_produce_panes_or_dividers() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                400
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        // Workspace width 2 -> split ratio 400 gives first_size 0: only the second child fits.
        let layout = compute_layout(&state, &test_config(), 2, 5);
        assert_eq!(layout.workspace.w, 2);
        assert_eq!(layout.panes.len(), 1);
        assert_eq!(layout.panes[0].pane, pane);
        assert_eq!(layout.panes[0].outer.w, 2);
        assert!(layout.panes[0].content.is_empty());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn nested_splits_use_requirement_max_for_perpendicular_axis() {
        // Root horizontal [ A (vertical [B, C]), D ].
        let mut state = test_state();
        let p1 = ops::alloc_id(&mut state);
        let p2 = ops::alloc_id(&mut state);
        let p3 = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Horizontal, p1, 500));
            // Splitting the first leaf nests a vertical split under the left child.
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, p2, 500));
            // The original right leaf (p1) gets a horizontal split (400).
            assert!(ops::split_leaf(
                &mut tab.root,
                p1,
                Axis::Horizontal,
                p3,
                400
            ));
            for id in [p1, p2, p3] {
                tab.panes.insert(
                    id,
                    crate::model::Pane {
                        id,
                        cwd: PathBuf::from("/work/proj"),
                        argv: Vec::new(),
                        title: None,
                    },
                );
            }
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // Left subtree (vertical split of 2 leaves) requires max(22,22)=22 horizontally.
        // Right subtree (horizontal split of 2 leaves) requires 22+22=44.
        // Total 66 > 56 -> proportional degradation (no clamping).
        // Root ideal = 56 * 500 / 1000 = 28 -> left 28, right 28.
        assert_eq!(layout.panes.len(), 4);
        assert_eq!(layout.panes[0].outer, Rect::new(24, 1, 28, 11));
        assert_eq!(layout.panes[1].outer, Rect::new(24, 12, 28, 12));
        assert_eq!(layout.panes[2].outer, Rect::new(52, 1, 11, 23)); // 28 * 400/1000 = 11
        assert_eq!(layout.panes[3].outer, Rect::new(63, 1, 17, 23));
        assert_eq!(layout.dividers.len(), 3);
        assert_eq!(layout.dividers[0].path, SplitPath(vec![]));
        assert_eq!(layout.dividers[1].path, SplitPath(vec![false]));
        assert_eq!(layout.dividers[1].axis, Axis::Vertical);
        assert_eq!(layout.dividers[2].path, SplitPath(vec![true]));
        assert_eq!(layout.dividers[2].axis, Axis::Horizontal);
        assert_eq!(layout.dividers[2].split_rect, Rect::new(52, 1, 28, 23));
        assert_eq!(layout.dividers[2].band, Rect::new(52 + 11 - 1, 1, 2, 23));
    }

    #[test]
    fn vertical_split_band_and_min_clamp() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(&mut tab.root, 3, Axis::Vertical, pane, 500));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        // workspace height 23, min_outer height 7: first = clamp(11, 7, 16) = 11.
        assert_eq!(layout.panes[0].outer, Rect::new(24, 1, 56, 11));
        assert_eq!(layout.panes[1].outer, Rect::new(24, 12, 56, 12));
        assert_eq!(layout.dividers[0].axis, Axis::Vertical);
        assert_eq!(layout.dividers[0].band, Rect::new(24, 1 + 11 - 1, 56, 2));
        assert_eq!(layout.panes[0].outer.h + layout.panes[1].outer.h, 23);
    }

    #[test]
    fn tiny_panes_have_zero_sized_content() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        {
            let tab = state.active_tab_mut().expect("tab");
            assert!(ops::split_leaf(
                &mut tab.root,
                3,
                Axis::Horizontal,
                pane,
                500
            ));
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
        }
        // Workspace width 2 -> one column per pane, content is empty.
        let layout = compute_layout(&state, &test_config(), 2, 5);
        assert_eq!(layout.workspace.w, 2);
        assert_eq!(layout.panes.len(), 2);
        assert_eq!(layout.panes[0].outer.w, 1);
        assert!(layout.panes[0].content.is_empty());
        assert!(layout.panes[1].content.is_empty());
    }

    #[test]
    fn empty_tree_produces_no_panes() {
        let mut state = test_state();
        state.active_tab_mut().expect("tab").root = SplitNode::Empty;
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert!(layout.panes.is_empty());
        assert!(layout.dividers.is_empty());
    }

    #[test]
    fn sidebar_item_height_helper() {
        assert_eq!(sidebar_item_height(true), 2);
        assert_eq!(sidebar_item_height(false), 1);
    }

    fn add_floating(
        state: &mut PersistedState,
        pane: PaneId,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        z: u32,
    ) {
        let tab = state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            crate::model::Pane {
                id: pane,
                cwd: PathBuf::from("/work/proj"),
                argv: Vec::new(),
                title: None,
            },
        );
        tab.floating.push(FloatingPane {
            pane,
            x,
            y,
            w,
            h,
            z,
        });
    }

    #[test]
    fn floating_panes_follow_tiled_in_z_order() {
        let mut state = test_state();
        let top = ops::alloc_id(&mut state);
        let bottom = ops::alloc_id(&mut state);
        // Pushed out of z order on purpose: the layout sorts by ascending z.
        add_floating(&mut state, top, 5, 4, 30, 10, 2);
        add_floating(&mut state, bottom, 1, 2, 24, 8, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);

        assert_eq!(layout.panes.len(), 3);
        assert_eq!(layout.panes[0].pane, 3);
        assert!(!layout.panes[0].floating);
        let first = &layout.panes[1];
        assert_eq!(first.pane, bottom);
        assert!(first.floating);
        assert_eq!(first.z, 1);
        assert_eq!(first.outer, Rect::new(24 + 1, 1 + 2, 24, 8));
        assert_eq!(first.content, Rect::new(26, 4, 22, 6));
        let buttons = first
            .buttons
            .as_ref()
            .expect("wide floating pane has buttons");
        assert_eq!(
            buttons.close,
            Rect::new(first.outer.right() - 4, first.outer.y, 3, 1)
        );
        assert_eq!(
            buttons.tile,
            Rect::new(first.outer.right() - 7, first.outer.y, 3, 1)
        );
        // Button rects stay inside the outer rect and leave both corners free.
        assert!(buttons.tile.x > first.outer.x);
        assert!(buttons.tile.x + 3 <= buttons.close.x);
        assert!(buttons.close.x + 3 < first.outer.right());
        let second = &layout.panes[2];
        assert_eq!(second.pane, top);
        assert_eq!(second.z, 2);
        assert_eq!(second.outer, Rect::new(24 + 5, 1 + 4, 30, 10));
    }

    #[test]
    fn floating_geometry_is_clamped_for_display_without_mutating_state() {
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        // Too small and hanging off the bottom-right corner of the workspace (24,1,56,23).
        add_floating(&mut state, pane, 90, 90, 4, 2, 1);
        let before = state.active_tab().expect("tab").floating.clone();
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        // min_outer = (22, 7); clamped to workspace: w=22, h=7 at the far corner.
        assert_eq!(floating.outer, Rect::new(24 + 34, 1 + 16, 22, 7));
        assert_eq!(floating.content, Rect::new(24 + 35, 1 + 17, 20, 5));
        assert_eq!(state.active_tab().expect("tab").floating, before);

        // Oversized floating pane covers exactly the workspace.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 0, 0, 500, 500, 1);
        let layout = compute_layout(&state, &test_config(), 80, 24);
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.outer, layout.workspace);
        assert_eq!(floating.content, layout.workspace.shrink(1));
        assert_eq!(state.active_tab().expect("tab").floating[0].w, 500);
    }

    #[test]
    fn floating_panes_handle_tiny_workspaces() {
        // Workspace 22x9: equal to the minimum outer width, taller than the minimum height.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 50, 50, 3, 1, 1);
        // cols 44 -> sidebar w 22, workspace 22x9.
        let layout = compute_layout(&state, &test_config(), 44, 10);
        assert_eq!(layout.workspace, Rect::new(22, 1, 22, 9));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.outer, Rect::new(22, 3, 22, 7));
        assert_eq!(floating.content, Rect::new(23, 4, 20, 5));
        assert!(floating.buttons.is_some());

        // Workspace narrower than min_outer (21 columns) and shorter than min height (2 rows).
        let layout = compute_layout(&state, &test_config(), 41, 3);
        assert_eq!(layout.workspace, Rect::new(20, 1, 21, 2));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.outer, Rect::new(20, 1, 21, 2));
        assert!(floating.content.is_empty());
        assert!(floating.buttons.is_some(), "21x2 still fits the buttons");

        // Workspace only 8 columns wide: too small for title-bar buttons.
        let mut state = test_state();
        let pane = ops::alloc_id(&mut state);
        add_floating(&mut state, pane, 0, 0, 4, 2, 1);
        let layout = compute_layout(&state, &test_config(), 8, 4);
        assert_eq!(layout.workspace, Rect::new(0, 1, 8, 3));
        let floating = layout.panes.iter().find(|p| p.floating).expect("floating");
        assert_eq!(floating.outer, Rect::new(0, 1, 8, 3));
        assert!(floating.buttons.is_none());

        // Empty workspace: floating panes are skipped entirely.
        let layout = compute_layout(&state, &test_config(), 80, 1);
        assert!(layout.workspace.is_empty());
        assert!(layout.panes.is_empty());
    }

    #[test]
    fn floating_panes_only_belong_to_the_active_tab() {
        let mut state = state_with_tabs(&[None]);
        let other_tab = state
            .active_workspace()
            .expect("ws")
            .tabs
            .iter()
            .find(|tab| tab.id != state.active_tab().expect("active").id)
            .expect("second tab")
            .id;
        let pane = ops::alloc_id(&mut state);
        {
            let ws = state.active_workspace_mut().expect("ws");
            let tab = ws.tabs.iter_mut().find(|t| t.id == other_tab).expect("tab");
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    title: None,
                },
            );
            tab.floating.push(FloatingPane {
                pane,
                x: 0,
                y: 0,
                w: 20,
                h: 10,
                z: 1,
            });
        }
        let layout = compute_layout(&state, &test_config(), 80, 24);
        assert_eq!(layout.panes.len(), 1);
        assert!(!layout.panes[0].floating);
    }

    #[test]
    fn floating_button_rects_require_minimum_space() {
        assert!(floating_buttons(Rect::new(0, 0, 8, 5)).is_none());
        assert!(floating_buttons(Rect::new(0, 0, 20, 1)).is_none());
        let buttons = floating_buttons(Rect::new(3, 4, 9, 2)).expect("buttons at minimum size");
        // Columns: 3 (corner), 4 (title), 5..=7 tile, 8..=10 close, 11 (resize corner).
        assert_eq!(buttons.tile, Rect::new(5, 4, 3, 1));
        assert_eq!(buttons.close, Rect::new(8, 4, 3, 1));
        let wide = floating_buttons(Rect::new(10, 2, 22, 7)).expect("buttons");
        assert_eq!(wide.tile, Rect::new(10 + 22 - 7, 2, 3, 1));
        assert_eq!(wide.close, Rect::new(10 + 22 - 4, 2, 3, 1));
    }
}
