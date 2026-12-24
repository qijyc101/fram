//! Hit-testing layout regions: sidebar, tab bar, dividers, pane borders and pane content.

use serde::{Deserialize, Serialize};

use crate::model::{Axis, Edge, PaneId, SplitPath, TabId, WorkspaceId};

use super::{LayoutSnapshot, PaneLayout, SignedPos, SignedRect};

/// Bit set of pane border edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EdgeMask(pub u8);

impl EdgeMask {
    pub const LEFT: u8 = 1;
    pub const RIGHT: u8 = 2;
    pub const TOP: u8 = 4;
    pub const BOTTOM: u8 = 8;

    pub fn contains(&self, edge: Edge) -> bool {
        self.0 & edge_bit(edge) != 0
    }

    pub fn insert(&mut self, edge: Edge) {
        self.0 |= edge_bit(edge);
    }

    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

fn edge_bit(edge: Edge) -> u8 {
    match edge {
        Edge::Left => EdgeMask::LEFT,
        Edge::Right => EdgeMask::RIGHT,
        Edge::Top => EdgeMask::TOP,
        Edge::Bottom => EdgeMask::BOTTOM,
    }
}

/// One axis of a divider junction: the split path and its split axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DividerTarget {
    pub path: SplitPath,
    pub axis: Axis,
}

/// What lies under a screen cell. Never serialized: produced by [`hit_test`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// Cell outside the screen or not belonging to any region.
    Outside,
    SidebarItem(WorkspaceId),
    SidebarEmpty,
    /// Right border of the visible sidebar (drag to resize/collapse).
    SidebarResize,
    /// Sidebar expand/collapse arrow at the left of the tab bar.
    SidebarToggle,
    Tab(TabId),
    TabClose(TabId),
    TabAdd,
    HelpButton,
    TabBarEmpty,
    /// Bottom contextual key-hint bar.
    HintBar,
    MinimizedPane(PaneId),
    Divider {
        path: SplitPath,
        axis: Axis,
    },
    /// Junction of two or more incident perpendicular dividers (unique targets in layout order).
    DividerJunction {
        dividers: Vec<DividerTarget>,
    },
    PaneBorder {
        pane: PaneId,
        floating: bool,
        edges: EdgeMask,
    },
    PaneContent {
        pane: PaneId,
        /// Column relative to the content rectangle.
        col: u16,
        /// Row relative to the content rectangle.
        row: u16,
    },
    WorkspaceEmpty {
        /// Column relative to the workspace rectangle.
        wx: u16,
        /// Row relative to the workspace rectangle.
        wy: u16,
    },
}

/// Resolves the cell `(col, row)` against a computed layout, treating divider bands as
/// dividers (used for resize drags).
pub fn hit_test(layout: &LayoutSnapshot, col: u16, row: u16) -> Hit {
    hit_test_impl(layout, col, row, false)
}

/// Like [`hit_test`], but skips the divider band step so cells on a divider resolve to the pane
/// border underneath (used by context menus and divider-click focus). Floating panes still take
/// priority over tiled panes and dividers.
pub fn hit_test_ignoring_dividers(layout: &LayoutSnapshot, col: u16, row: u16) -> Hit {
    hit_test_impl(layout, col, row, true)
}

fn hit_test_impl(layout: &LayoutSnapshot, col: u16, row: u16, ignore_dividers: bool) -> Hit {
    if col >= layout.cols || row >= layout.rows {
        return Hit::Outside;
    }

    if layout.sidebar.contains(col, row) {
        // The right border column is the resize handle and wins over the items.
        if col.saturating_add(1) == layout.sidebar.right() {
            return Hit::SidebarResize;
        }
        for item in &layout.sidebar_items {
            if item.rect.contains(col, row) {
                return Hit::SidebarItem(item.workspace);
            }
        }
        return Hit::SidebarEmpty;
    }

    if layout.hint_bar.contains(col, row) {
        if let Some(item) = layout
            .minimized_panes
            .iter()
            .find(|item| item.rect.contains(col, row))
        {
            return Hit::MinimizedPane(item.pane);
        }
        return Hit::HintBar;
    }

    if layout.tab_bar.contains(col, row) {
        if let Some(toggle) = layout.sidebar_toggle
            && toggle.contains(col, row)
        {
            return Hit::SidebarToggle;
        }
        if let Some(help) = layout.help_button
            && help.contains(col, row)
        {
            return Hit::HelpButton;
        }
        if let Some(add) = layout.add_tab_button
            && add.contains(col, row)
        {
            return Hit::TabAdd;
        }
        for item in &layout.tab_items {
            if item.close.contains(col, row) {
                return Hit::TabClose(item.tab);
            }
            if item.rect.contains(col, row) {
                return Hit::Tab(item.tab);
            }
        }
        return Hit::TabBarEmpty;
    }

    if layout.workspace.contains(col, row) {
        let pointer = SignedPos::new(i32::from(col), i32::from(row));
        let content_hit = |pane: &PaneLayout| {
            pane.content.contains(col, row).then(|| Hit::PaneContent {
                pane: pane.pane,
                col: col - pane.content.x,
                row: row - pane.content.y,
            })
        };
        let floating_content_hit = |pane: &PaneLayout| {
            let content = pane.signed_content();
            content.contains(pointer).then(|| Hit::PaneContent {
                pane: pane.pane,
                col: u16::try_from(pointer.x - content.x).unwrap_or(0),
                row: u16::try_from(pointer.y - content.y).unwrap_or(0),
            })
        };

        // Floating panes sit above dividers and tiled panes; iterate in reverse layout order
        // (ascending z in the layout) so the highest floating pane wins for overlaps.
        for pane in layout.panes.iter().rev().filter(|pane| pane.floating) {
            if let Some(hit) = floating_content_hit(pane) {
                return hit;
            }
            let outer = pane.signed_outer();
            if outer.contains(pointer) {
                return Hit::PaneBorder {
                    pane: pane.pane,
                    floating: true,
                    edges: touched_edges_signed(outer, pointer),
                };
            }
        }

        if !ignore_dividers && let Some(hit) = divider_hit(layout, col, row) {
            return hit;
        }

        // Tiled pane content takes precedence over the shared border ring.
        for pane in layout.panes.iter().rev().filter(|pane| !pane.floating) {
            if let Some(hit) = content_hit(pane) {
                return hit;
            }
        }
        for pane in layout.panes.iter().rev().filter(|pane| !pane.floating) {
            if !pane.outer.contains(col, row) {
                continue;
            }
            return Hit::PaneBorder {
                pane: pane.pane,
                floating: false,
                edges: touched_edges(pane, col, row),
            };
        }

        return Hit::WorkspaceEmpty {
            wx: col - layout.workspace.x,
            wy: row - layout.workspace.y,
        };
    }

    Hit::Outside
}

/// Resolves `(col, row)` against the divider bands, grouping all incident perpendicular dividers
/// into a junction. Lower-row-only vertical band cells fall through to the pane border underneath.
fn divider_hit(layout: &LayoutSnapshot, col: u16, row: u16) -> Option<Hit> {
    let mut direct_column = None;
    let mut direct_row_upper = None;
    let mut direct_row_lower = None;
    for (index, divider) in layout.dividers.iter().enumerate() {
        if !divider.band.contains(col, row) {
            continue;
        }
        match divider.axis {
            Axis::Horizontal => {
                if direct_column.is_none() {
                    direct_column = Some(index);
                }
            }
            Axis::Vertical => {
                if row == divider.band.y {
                    if direct_row_upper.is_none() {
                        direct_row_upper = Some(index);
                    }
                } else if row == divider.band.y.saturating_add(1) && direct_row_lower.is_none() {
                    direct_row_lower = Some(index);
                }
            }
        }
    }
    if direct_column.is_none() && direct_row_upper.is_none() {
        return None;
    }

    let mut selected = vec![false; layout.dividers.len()];
    if let Some(index) = direct_column {
        selected[index] = true;
    }
    if let Some(index) = direct_row_upper.or(direct_row_lower)
        && !selected[index]
    {
        selected[index] = true;
    }

    // Grow the selection to every perpendicular divider genuinely incident at the pointer's
    // coordinate along each selected line.
    let mut changed = true;
    while changed {
        changed = false;
        for source in 0..layout.dividers.len() {
            if !selected[source] {
                continue;
            }
            let divider = &layout.dividers[source];
            for (index, candidate) in layout.dividers.iter().enumerate() {
                if selected[index]
                    || candidate.axis == divider.axis
                    || !divider.band.intersects(&candidate.band)
                {
                    continue;
                }
                let pointer_on_band = match divider.axis {
                    Axis::Horizontal => row >= candidate.band.y && row < candidate.band.bottom(),
                    Axis::Vertical => col >= candidate.band.x && col < candidate.band.right(),
                };
                if !pointer_on_band {
                    continue;
                }
                let duplicate_axis_band =
                    layout
                        .dividers
                        .iter()
                        .enumerate()
                        .any(|(other_index, other)| {
                            selected[other_index]
                                && other.axis == candidate.axis
                                && other.band == candidate.band
                        });
                if duplicate_axis_band {
                    continue;
                }
                selected[index] = true;
                changed = true;
            }
        }
    }

    let selected_dividers: Vec<DividerTarget> = layout
        .dividers
        .iter()
        .enumerate()
        .filter(|(index, _)| selected[*index])
        .map(|(_, divider)| DividerTarget {
            path: divider.path.clone(),
            axis: divider.axis,
        })
        .collect();
    if selected_dividers.len() == 1 {
        selected_dividers
            .into_iter()
            .next()
            .map(|target| Hit::Divider {
                path: target.path,
                axis: target.axis,
            })
    } else if selected_dividers.is_empty() {
        None
    } else {
        Some(Hit::DividerJunction {
            dividers: selected_dividers,
        })
    }
}

fn touched_edges(pane: &PaneLayout, col: u16, row: u16) -> EdgeMask {
    let outer = pane.outer;
    let mut mask = EdgeMask::default();
    if row == outer.y {
        mask.insert(Edge::Top);
    }
    if row.saturating_add(1) == outer.bottom() {
        mask.insert(Edge::Bottom);
    }
    if col == outer.x {
        mask.insert(Edge::Left);
    }
    if col.saturating_add(1) == outer.right() {
        mask.insert(Edge::Right);
    }
    mask
}

fn touched_edges_signed(outer: SignedRect, pointer: SignedPos) -> EdgeMask {
    let mut mask = EdgeMask::default();
    if pointer.y == outer.y {
        mask.insert(Edge::Top);
    }
    if pointer.y.saturating_add(1) == outer.bottom() {
        mask.insert(Edge::Bottom);
    }
    if pointer.x == outer.x {
        mask.insert(Edge::Left);
    }
    if pointer.x.saturating_add(1) == outer.right() {
        mask.insert(Edge::Right);
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::super::{Rect, SignedRect, computed_layout_for_tests, test_config, test_state};
    use super::*;

    #[test]
    fn edge_mask_bits() {
        let mut mask = EdgeMask::default();
        assert!(mask.is_empty());
        mask.insert(Edge::Left);
        mask.insert(Edge::Bottom);
        assert!(mask.contains(Edge::Left));
        assert!(mask.contains(Edge::Bottom));
        assert!(!mask.contains(Edge::Right));
        assert!(!mask.contains(Edge::Top));
        assert!(!mask.is_empty());
        assert_eq!(EdgeMask::LEFT, 1);
        assert_eq!(EdgeMask::RIGHT, 2);
        assert_eq!(EdgeMask::TOP, 4);
        assert_eq!(EdgeMask::BOTTOM, 8);
    }

    #[test]
    fn hit_test_outside_screen() {
        let layout = computed_layout_for_tests(60, 20);
        assert_eq!(hit_test(&layout, 60, 0), Hit::Outside);
        assert_eq!(hit_test(&layout, 0, 20), Hit::Outside);
        assert_eq!(hit_test(&layout, 500, 500), Hit::Outside);
    }

    #[test]
    fn hit_test_sidebar_regions() {
        let state = test_state();
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 60, 20);
        // Sidebar is 24 wide without a frame; the first item is at (0,0,24,2).
        assert_eq!(hit_test(&layout, 0, 0), Hit::SidebarItem(1));
        assert_eq!(hit_test(&layout, 1, 1), Hit::SidebarItem(1));
        assert_eq!(hit_test(&layout, 22, 2), Hit::SidebarEmpty);
        // The rightmost column is the resize handle for the whole sidebar height.
        assert_eq!(hit_test(&layout, 23, 0), Hit::SidebarResize);
        assert_eq!(hit_test(&layout, 23, 18), Hit::SidebarResize);
        assert_eq!(hit_test(&layout, 5, 10), Hit::SidebarEmpty);
    }

    #[test]
    fn hit_test_hint_bar_owns_the_bottom_row() {
        let state = test_state();
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 60, 20);
        assert_eq!(layout.hint_bar, Rect::new(0, 19, 60, 1));
        assert_eq!(hit_test(&layout, 0, 19), Hit::HintBar);
        assert_eq!(hit_test(&layout, 30, 19), Hit::HintBar);
        assert_eq!(hit_test(&layout, 59, 19), Hit::HintBar);
        // The row above is still sidebar resize, tab bar and workspace.
        assert_eq!(hit_test(&layout, 23, 18), Hit::SidebarResize);
    }

    #[test]
    fn hit_test_collapsed_sidebar_toggle() {
        let mut state = test_state();
        state.sidebar_collapsed = true;
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 60, 20);
        assert_eq!(layout.sidebar_toggle, Some(Rect::new(0, 0, 3, 2)));
        for row in 0..2 {
            for col in 0..3 {
                assert_eq!(hit_test(&layout, col, row), Hit::SidebarToggle);
            }
        }
        assert_eq!(hit_test(&layout, 3, 0), Hit::Tab(layout.tab_items[0].tab));
        assert_eq!(hit_test(&layout, 3, 1), Hit::Tab(layout.tab_items[0].tab));
        assert!(matches!(
            hit_test(&layout, 0, 2),
            Hit::PaneBorder {
                floating: false,
                ..
            }
        ));
    }

    #[test]
    fn hit_test_tab_bar_regions() {
        let state = test_state();
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        let item = layout.tab_items.first().expect("tab item");
        // The whole 3-cell close hit rect (padding + glyph) closes the tab.
        assert_eq!(item.close.w, 3);
        for x in item.close.x..item.close.x + item.close.w {
            assert_eq!(hit_test(&layout, x, item.close.y), Hit::TabClose(item.tab));
        }
        assert_eq!(
            hit_test(&layout, item.rect.x, item.rect.y),
            Hit::Tab(item.tab)
        );
        // Both rows of the tab widget belong to the tab; the close rect only covers the × cell.
        assert_eq!(
            hit_test(&layout, item.rect.x, item.rect.y + 1),
            Hit::Tab(item.tab)
        );
        let add = layout.add_tab_button.expect("add button");
        assert_eq!(add.h, 2);
        assert_eq!(hit_test(&layout, add.x + 1, add.y), Hit::TabAdd);
        assert_eq!(hit_test(&layout, add.x + 1, add.y + 1), Hit::TabAdd);
        // Cell after the add button is empty tab bar.
        assert_eq!(hit_test(&layout, add.right() + 1, 0), Hit::TabBarEmpty);
        assert_eq!(hit_test(&layout, add.right() + 1, 1), Hit::TabBarEmpty);
        // The help button sits at the right end of the tab bar.
        let help = layout.help_button.expect("help button");
        assert_eq!(help, Rect::new(77, 0, 3, 2));
        for row in 0..2 {
            for col in help.x..help.right() {
                assert_eq!(hit_test(&layout, col, row), Hit::HelpButton);
            }
        }
        assert_eq!(hit_test(&layout, help.x - 1, 0), Hit::TabBarEmpty);
    }

    #[test]
    fn hit_test_pane_content_border_and_dividers() {
        let (state, _) = test_state_with_split();
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        assert_eq!(layout.panes.len(), 2);
        let (left, right) = (&layout.panes[0], &layout.panes[1]);

        // Content center gives relative coordinates.
        let hit = hit_test(&layout, left.content.x + 1, left.content.y + 2);
        assert_eq!(
            hit,
            Hit::PaneContent {
                pane: left.pane,
                col: 1,
                row: 2
            }
        );

        // Top-left corner of the left pane is a border hit touching top and left edges.
        let hit = hit_test(&layout, left.outer.x, left.outer.y);
        match hit {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, left.pane);
                assert!(!floating);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected PaneBorder, got {other:?}"),
        }

        // Bottom-left corner touches bottom and left (the bottom-right corner lies on the
        // divider band, which takes precedence).
        match hit_test(&layout, left.outer.x, left.outer.bottom() - 1) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected PaneBorder, got {other:?}"),
        }

        // Top-right corner of the right pane touches top and right.
        match hit_test(&layout, right.outer.right() - 1, right.outer.y) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
            }
            other => panic!("expected PaneBorder, got {other:?}"),
        }
        // Cells on the band belong to the divider, including the pane corner inside it.
        assert_eq!(
            hit_test(&layout, left.outer.right() - 1, left.outer.bottom() - 1),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal
            }
        );

        // The divider band sits between the two panes and wins over pane borders.
        let divider = layout.dividers.first().expect("divider");
        assert_eq!(divider.axis, Axis::Horizontal);
        assert_eq!(divider.path, SplitPath(vec![]));
        for col in [divider.band.x, divider.band.x + 1] {
            for row in [divider.band.y, divider.band.y + 1] {
                assert_eq!(
                    hit_test(&layout, col, row),
                    Hit::Divider {
                        path: SplitPath(vec![]),
                        axis: Axis::Horizontal
                    },
                    "horizontal divider band both columns and rows ({col}, {row})"
                );
            }
        }

        // Right pane content still resolves correctly.
        let hit = hit_test(&layout, right.content.x, right.content.y);
        assert_eq!(
            hit,
            Hit::PaneContent {
                pane: right.pane,
                col: 0,
                row: 0
            }
        );
    }

    #[test]
    fn hit_test_workspace_empty_and_tiny_pane_border() {
        let layout = LayoutSnapshot {
            cols: 30,
            rows: 10,
            sidebar: Rect::new(0, 0, 0, 9),
            tab_bar: Rect::new(0, 0, 30, 1),
            workspace: Rect::new(0, 1, 30, 8),
            hint_bar: Rect::new(0, 9, 30, 1),
            minimized_panes: Vec::new(),
            sidebar_items: Vec::new(),
            tab_items: Vec::new(),
            add_tab_button: None,
            help_button: None,
            sidebar_toggle: None,
            dividers: Vec::new(),
            dock_preview: None,
            zoomed_pane: None,
            active_drag: None,
            panes: vec![PaneLayout {
                pane: 7,
                outer: Rect::new(2, 2, 2, 2),
                content: Rect::new(3, 3, 0, 0),
                frame: None,
                floating: false,
                z: 0,
                buttons: None,
            }],
        };
        assert_eq!(hit_test(&layout, 0, 0), Hit::TabBarEmpty);
        assert_eq!(
            hit_test(&layout, 5, 5),
            Hit::WorkspaceEmpty { wx: 5, wy: 4 }
        );
        // A pane whose content is empty is all border.
        match hit_test(&layout, 2, 2) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 7);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected PaneBorder, got {other:?}"),
        }
        match hit_test(&layout, 3, 3) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 7);
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Top));
            }
            other => panic!("expected PaneBorder, got {other:?}"),
        }
    }

    #[test]
    fn hit_test_floating_border_ignores_legacy_buttons_and_header() {
        let layout = LayoutSnapshot {
            cols: 40,
            rows: 12,
            sidebar: Rect::new(0, 0, 0, 11),
            tab_bar: Rect::new(0, 0, 40, 1),
            workspace: Rect::new(0, 1, 40, 10),
            hint_bar: Rect::new(0, 11, 40, 1),
            minimized_panes: Vec::new(),
            sidebar_items: Vec::new(),
            tab_items: Vec::new(),
            add_tab_button: None,
            help_button: None,
            sidebar_toggle: None,
            dividers: Vec::new(),
            dock_preview: None,
            zoomed_pane: None,
            active_drag: None,
            panes: vec![
                PaneLayout {
                    pane: 1,
                    outer: Rect::new(0, 1, 40, 11),
                    content: Rect::new(1, 2, 38, 9),
                    frame: None,
                    floating: false,
                    z: 0,
                    buttons: None,
                },
                PaneLayout {
                    pane: 2,
                    outer: Rect::new(5, 3, 12, 6),
                    content: Rect::new(6, 4, 10, 4),
                    frame: None,
                    floating: true,
                    z: 1,
                    buttons: Some(super::super::FloatingButtons {
                        close: Rect::new(14, 3, 2, 1),
                        minimize: Rect::new(11, 3, 3, 1),
                    }),
                },
            ],
        };
        // Legacy button cells now resolve to the floating pane's top border.
        assert_eq!(
            hit_test(&layout, 14, 3),
            Hit::PaneBorder {
                pane: 2,
                floating: true,
                edges: {
                    let mut mask = EdgeMask::default();
                    mask.insert(Edge::Top);
                    mask
                }
            }
        );
        // Every non-corner cell on the top row is the same top border, not a header hit.
        for col in 6..=15 {
            assert_eq!(
                hit_test(&layout, col, 3),
                Hit::PaneBorder {
                    pane: 2,
                    floating: true,
                    edges: {
                        let mut mask = EdgeMask::default();
                        mask.insert(Edge::Top);
                        mask
                    }
                },
                "top border cell {col},3"
            );
        }
        // Top corners resize along both touched sides.
        for (col, side) in [(5, Edge::Left), (16, Edge::Right)] {
            match hit_test(&layout, col, 3) {
                Hit::PaneBorder {
                    pane,
                    floating,
                    edges,
                } => {
                    assert_eq!(pane, 2);
                    assert!(floating);
                    assert!(edges.contains(Edge::Top));
                    assert!(edges.contains(side));
                }
                other => panic!("expected top corner border, got {other:?}"),
            }
        }
        // The row below the top border is terminal content, not a header strip.
        assert_eq!(
            hit_test(&layout, 8, 4),
            Hit::PaneContent {
                pane: 2,
                col: 2,
                row: 0
            }
        );
        assert_eq!(
            hit_test(&layout, 7, 5),
            Hit::PaneContent {
                pane: 2,
                col: 1,
                row: 1
            }
        );
        // Outside the floating pane the tiled pane is still reachable.
        assert_eq!(
            hit_test(&layout, 2, 2),
            Hit::PaneContent {
                pane: 1,
                col: 1,
                row: 0
            }
        );
    }

    fn floating_layout(floating: Vec<PaneLayout>) -> LayoutSnapshot {
        let mut panes = vec![PaneLayout {
            pane: 1,
            outer: Rect::new(0, 1, 40, 11),
            content: Rect::new(1, 2, 38, 9),
            frame: None,
            floating: false,
            z: 0,
            buttons: None,
        }];
        panes.extend(floating);
        LayoutSnapshot {
            cols: 40,
            rows: 12,
            sidebar: Rect::new(0, 0, 0, 11),
            tab_bar: Rect::new(0, 0, 40, 1),
            workspace: Rect::new(0, 1, 40, 10),
            hint_bar: Rect::new(0, 11, 40, 1),
            minimized_panes: Vec::new(),
            sidebar_items: Vec::new(),
            tab_items: Vec::new(),
            add_tab_button: None,
            help_button: None,
            sidebar_toggle: None,
            panes,
            dividers: vec![super::super::DividerLayout {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
                band: Rect::new(19, 1, 2, 11),
                split_rect: Rect::new(0, 1, 40, 11),
            }],
            dock_preview: None,
            zoomed_pane: None,
            active_drag: None,
        }
    }

    fn floating_pane(
        pane: PaneId,
        outer: Rect,
        z: u32,
        buttons: Option<super::super::FloatingButtons>,
    ) -> PaneLayout {
        PaneLayout {
            pane,
            outer,
            content: outer.shrink(1),
            frame: None,
            floating: true,
            z,
            buttons,
        }
    }

    #[test]
    fn hit_test_floating_z_order_and_priority_over_tiled_and_dividers() {
        // Low pane z=1 at (5,3,12,6), high pane z=2 at (8,4,10,4) overlapping it.
        let layout = floating_layout(vec![
            floating_pane(2, Rect::new(5, 3, 12, 6), 1, None),
            floating_pane(3, Rect::new(8, 4, 10, 4), 2, None),
        ]);
        // Overlap cell belongs to the higher-z pane.
        assert_eq!(
            hit_test(&layout, 9, 5),
            Hit::PaneContent {
                pane: 3,
                col: 0,
                row: 0
            }
        );
        assert_eq!(
            hit_test(&layout, 16, 6),
            Hit::PaneContent {
                pane: 3,
                col: 7,
                row: 1
            }
        );
        // The bottom ring row of the high pane still belongs to it.
        match hit_test(&layout, 10, 7) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 3);
                assert!(floating);
                assert!(edges.contains(Edge::Bottom));
            }
            other => panic!("expected bottom border, got {other:?}"),
        }
        // Cell only covered by the lower-z pane hits the lower pane.
        assert_eq!(
            hit_test(&layout, 6, 4),
            Hit::PaneContent {
                pane: 2,
                col: 0,
                row: 0
            }
        );
        // The high pane's left ring covers the low pane's content there.
        assert_eq!(
            hit_test(&layout, 8, 5),
            Hit::PaneBorder {
                pane: 3,
                floating: true,
                edges: {
                    let mut mask = EdgeMask::default();
                    mask.insert(Edge::Left);
                    mask
                }
            }
        );
        // Floating content hides the tiled pane content underneath.
        assert_eq!(
            hit_test(&layout, 6, 4),
            Hit::PaneContent {
                pane: 2,
                col: 0,
                row: 0
            }
        );
        // The low pane's left ring over the tiled content is its border.
        match hit_test(&layout, 5, 5) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 2);
                assert!(floating);
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected floating border, got {other:?}"),
        }
        // Divider cells outside both floating panes still resolve to the divider.
        assert_eq!(
            hit_test(&layout, 19, 5),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal
            }
        );
        // Tiled content outside floating panes is reachable.
        assert_eq!(
            hit_test(&layout, 1, 2),
            Hit::PaneContent {
                pane: 1,
                col: 0,
                row: 0
            }
        );
        // A floating pane over the divider hides the divider.
        let over_divider =
            floating_layout(vec![floating_pane(4, Rect::new(18, 6, 10, 4), 1, None)]);
        assert_eq!(
            hit_test(&over_divider, 20, 7),
            Hit::PaneContent {
                pane: 4,
                col: 1,
                row: 0
            }
        );
        assert_eq!(
            hit_test(&over_divider, 18, 6),
            Hit::PaneBorder {
                pane: 4,
                floating: true,
                edges: {
                    let mut mask = EdgeMask::default();
                    mask.insert(Edge::Top);
                    mask.insert(Edge::Left);
                    mask
                }
            }
        );
    }

    #[test]
    fn hit_test_floating_ring_all_sides_corners_content_and_legacy_buttons() {
        // Legacy buttons are present on the pane but never consulted by hit-testing.
        let buttons = super::super::FloatingButtons {
            close: Rect::new(13, 3, 3, 1),
            minimize: Rect::new(10, 3, 3, 1),
        };
        let layout = floating_layout(vec![floating_pane(
            2,
            Rect::new(5, 3, 12, 6),
            1,
            Some(buttons),
        )]);
        // Every interior top-row cell (including the old button cells) is the top border.
        for x in 6..=15 {
            match hit_test(&layout, x, 3) {
                Hit::PaneBorder {
                    pane,
                    floating,
                    edges,
                } => {
                    assert_eq!(pane, 2);
                    assert!(floating);
                    assert!(edges.contains(Edge::Top));
                    assert!(!edges.contains(Edge::Bottom));
                    assert!(!edges.contains(Edge::Left));
                    assert!(!edges.contains(Edge::Right));
                }
                other => panic!("expected top border at {x},3, got {other:?}"),
            }
        }
        // Top corners are resize handles (TOP plus the side), not header cells.
        for (x, side) in [(5, Edge::Left), (16, Edge::Right)] {
            match hit_test(&layout, x, 3) {
                Hit::PaneBorder {
                    pane,
                    floating,
                    edges,
                } => {
                    assert_eq!(pane, 2);
                    assert!(floating);
                    assert!(edges.contains(Edge::Top));
                    assert!(edges.contains(side));
                    assert!(!edges.contains(Edge::Bottom));
                    assert!(!edges.contains(if side == Edge::Left {
                        Edge::Right
                    } else {
                        Edge::Left
                    }));
                }
                other => panic!("expected corner border at {x},3, got {other:?}"),
            }
        }
        // All four ring sides.
        match hit_test(&layout, 5, 5) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected left border, got {other:?}"),
        }
        match hit_test(&layout, 16, 5) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected right border, got {other:?}"),
        }
        for (x, expected) in [
            (5, (Edge::Left, Edge::Bottom)),
            (9, (Edge::Bottom, Edge::Bottom)),
            (16, (Edge::Bottom, Edge::Right)),
        ] {
            match hit_test(&layout, x, 8) {
                Hit::PaneBorder { edges, .. } => {
                    assert!(edges.contains(expected.0));
                    assert!(edges.contains(expected.1));
                    assert!(!edges.contains(Edge::Top));
                }
                other => panic!("expected bottom border at {x},8, got {other:?}"),
            }
        }
        // Content relative coordinates.
        assert_eq!(
            hit_test(&layout, 6, 4),
            Hit::PaneContent {
                pane: 2,
                col: 0,
                row: 0
            }
        );
        assert_eq!(
            hit_test(&layout, 15, 7),
            Hit::PaneContent {
                pane: 2,
                col: 9,
                row: 3
            }
        );
    }

    #[test]
    fn hit_test_small_floating_panes_and_degenerate_edge_masks() {
        // 6x4 pane: the top row is border cells; corners touch two edges.
        let layout = floating_layout(vec![floating_pane(2, Rect::new(25, 2, 6, 4), 1, None)]);
        for x in 26..=29 {
            match hit_test(&layout, x, 2) {
                Hit::PaneBorder { pane, edges, .. } => {
                    assert_eq!(pane, 2);
                    assert!(edges.contains(Edge::Top));
                    assert!(!edges.contains(Edge::Bottom));
                    assert!(!edges.contains(Edge::Left));
                    assert!(!edges.contains(Edge::Right));
                }
                other => panic!("expected top border at {x},2, got {other:?}"),
            }
        }
        match hit_test(&layout, 25, 2) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected top-left corner, got {other:?}"),
        }
        match hit_test(&layout, 30, 2) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Left));
            }
            other => panic!("expected top-right corner, got {other:?}"),
        }

        // One row high: corners carry TOP|BOTTOM plus the side; inner cells carry TOP|BOTTOM.
        let flat = floating_layout(vec![floating_pane(5, Rect::new(24, 10, 8, 1), 1, None)]);
        match hit_test(&flat, 24, 10) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 5);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected flat corner border, got {other:?}"),
        }
        match hit_test(&flat, 27, 10) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 5);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected flat top/bottom border, got {other:?}"),
        }
        match hit_test(&flat, 31, 10) {
            Hit::PaneBorder { edges, .. } => {
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Right));
            }
            other => panic!("expected flat right corner, got {other:?}"),
        }

        // One column wide: every cell touches both left and right borders; end cells also top/bottom.
        let skinny = floating_layout(vec![floating_pane(6, Rect::new(33, 2, 1, 3), 1, None)]);
        match hit_test(&skinny, 33, 2) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 6);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Left));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected skinny top corner, got {other:?}"),
        }
        match hit_test(&skinny, 33, 3) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 6);
                assert!(edges.contains(Edge::Left));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected skinny side border, got {other:?}"),
        }
        match hit_test(&skinny, 33, 4) {
            Hit::PaneBorder { pane, edges, .. } => {
                assert_eq!(pane, 6);
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Left));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Top));
            }
            other => panic!("expected skinny bottom corner, got {other:?}"),
        }
    }

    #[test]
    fn hit_test_partially_clipped_floating_pane_uses_full_signed_geometry() {
        let workspace = Rect::new(0, 1, 40, 10);
        let frame = SignedRect::new(-3, 1, 12, 6);
        let outer = frame.intersection_rect(workspace).expect("visible outer");
        let content = frame
            .shrink(1)
            .intersection_rect(workspace)
            .expect("visible content");
        let mut pane = floating_pane(2, outer, 1, None);
        pane.content = content;
        pane.frame = Some(frame);
        let layout = floating_layout(vec![pane]);
        // Visible content cells resolve relative to the full (unclipped) content origin.
        assert_eq!(
            hit_test(&layout, 0, 2),
            Hit::PaneContent {
                pane: 2,
                col: 2,
                row: 0
            }
        );
        assert_eq!(
            hit_test(&layout, 7, 5),
            Hit::PaneContent {
                pane: 2,
                col: 9,
                row: 3
            }
        );
        // Only visible borders report the sides actually present on screen: the left border
        // (frame x=-3) is offscreen, so visible cells never report Left.
        match hit_test(&layout, 0, 1) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 2);
                assert!(floating);
                assert!(edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected top border, got {other:?}"),
        }
        match hit_test(&layout, 8, 2) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 2);
                assert!(floating);
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected right border, got {other:?}"),
        }
        match hit_test(&layout, 0, 6) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 2);
                assert!(floating);
                assert!(edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected bottom border, got {other:?}"),
        }
        // Cells outside the floating frame fall through to the tiled pane.
        assert_eq!(
            hit_test(&layout, 30, 5),
            Hit::PaneContent {
                pane: 1,
                col: 29,
                row: 3
            }
        );

        // A frame extending above/below the workspace never hits outside the workspace guard.
        let high_frame = SignedRect::new(5, -4, 10, 12);
        let high_outer = high_frame.intersection_rect(workspace).expect("high outer");
        let high_content = high_frame
            .shrink(1)
            .intersection_rect(workspace)
            .expect("high content");
        let mut high = floating_pane(5, high_outer, 2, None);
        high.content = high_content;
        high.frame = Some(high_frame);
        let layout = floating_layout(vec![high]);
        // Row 0 belongs to the tab bar; the floating frame extending there does not hit it.
        assert_eq!(hit_test(&layout, 7, 0), Hit::TabBarEmpty);
        // The visible portion inside the workspace still resolves with full content offsets.
        assert_eq!(
            hit_test(&layout, 7, 1),
            Hit::PaneContent {
                pane: 5,
                col: 1,
                row: 4
            }
        );

        // A frame extending into the hint bar below the workspace does not swallow hint cells.
        let low_frame = SignedRect::new(5, 5, 10, 10);
        let low_outer = low_frame.intersection_rect(workspace).expect("low outer");
        let low_content = low_frame
            .shrink(1)
            .intersection_rect(workspace)
            .expect("low content");
        let mut low = floating_pane(6, low_outer, 3, None);
        low.content = low_content;
        low.frame = Some(low_frame);
        let layout = floating_layout(vec![low]);
        assert_eq!(hit_test(&layout, 7, 11), Hit::HintBar);
    }

    fn split_state(axis: Axis) -> crate::model::PersistedState {
        let mut state = test_state();
        let pane_id = crate::model::ops::alloc_id(&mut state).unwrap();
        let tab = state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane_id,
            crate::model::Pane {
                id: pane_id,
                cwd: tab
                    .panes
                    .values()
                    .next()
                    .map(|p| p.cwd.clone())
                    .unwrap_or_default(),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        assert!(crate::model::ops::split_leaf(
            &mut tab.root,
            3,
            axis,
            pane_id,
            500
        ));
        state
    }

    fn test_state_with_split() -> (crate::model::PersistedState, ()) {
        (split_state(Axis::Horizontal), ())
    }

    fn add_pane_meta(state: &mut crate::model::PersistedState, pane: PaneId) {
        let cwd = state
            .active_tab()
            .and_then(|tab| tab.panes.get(&3))
            .map(|p| p.cwd.clone())
            .unwrap_or_default();
        let tab = state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            crate::model::Pane {
                id: pane,
                cwd,
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
    }

    fn split_with(
        state: &mut crate::model::PersistedState,
        target: PaneId,
        axis: Axis,
        ratio: u16,
    ) -> PaneId {
        let pane = crate::model::ops::alloc_id(state).unwrap();
        add_pane_meta(state, pane);
        let tab = state.active_tab_mut().expect("active tab");
        assert!(crate::model::ops::split_leaf(
            &mut tab.root,
            target,
            axis,
            pane,
            ratio
        ));
        pane
    }

    #[test]
    fn hit_test_ignoring_dividers_resolves_adjacent_pane_borders() {
        // Horizontal split: the 2-column divider band covers the right border of the left
        // pane and the left border of the right pane.
        let state = split_state(Axis::Horizontal);
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        let divider = layout.dividers.first().expect("divider");
        let (left, right) = (&layout.panes[0], &layout.panes[1]);
        let row = divider.band.y + 3;
        assert_eq!(
            hit_test(&layout, divider.band.x, row),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal
            }
        );
        match hit_test_ignoring_dividers(&layout, divider.band.x, row) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, left.pane);
                assert!(edges.contains(Edge::Right));
            }
            other => panic!("expected left pane right border, got {other:?}"),
        }
        match hit_test_ignoring_dividers(&layout, divider.band.x + 1, row) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, right.pane);
                assert!(edges.contains(Edge::Left));
            }
            other => panic!("expected right pane left border, got {other:?}"),
        }

        // Vertical split: the top band row resolves to the upper pane's bottom border and the
        // lower band row (where the lower pane's title is drawn) resolves to the lower pane's
        // top border.
        let state = split_state(Axis::Vertical);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        let divider = layout.dividers.first().expect("divider");
        let (top, bottom) = (&layout.panes[0], &layout.panes[1]);
        assert_eq!(divider.axis, Axis::Vertical);
        let col = divider.band.x + 5;
        let top_row = divider.band.y;
        let bottom_row = divider.band.y + 1;
        assert!(matches!(
            hit_test(&layout, col, top_row),
            Hit::Divider {
                axis: Axis::Vertical,
                ..
            }
        ));
        assert!(matches!(
            hit_test(&layout, col, bottom_row),
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } if pane == bottom.pane && edges.contains(crate::model::Edge::Top)
        ));
        match hit_test_ignoring_dividers(&layout, col, top_row) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, top.pane);
                assert!(edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Top));
            }
            other => panic!("expected upper pane bottom border, got {other:?}"),
        }
        match hit_test_ignoring_dividers(&layout, col, bottom_row) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, bottom.pane);
                assert!(edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected lower pane top border, got {other:?}"),
        }
    }

    #[test]
    fn hit_test_ignoring_dividers_keeps_floating_priority_and_other_regions() {
        // Floating pane over the divider still wins; cells outside it resolve to the tiled
        // border under the divider instead of Divider.
        let layout = floating_layout(vec![floating_pane(4, Rect::new(18, 6, 10, 4), 1, None)]);
        assert_eq!(
            hit_test_ignoring_dividers(&layout, 20, 7),
            Hit::PaneContent {
                pane: 4,
                col: 1,
                row: 0
            }
        );
        match hit_test_ignoring_dividers(&layout, 19, 1) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, 1);
                assert!(edges.contains(Edge::Top));
            }
            other => panic!("expected tiled top border under divider, got {other:?}"),
        }
        // Regions outside the workspace resolve exactly like hit_test.
        assert_eq!(hit_test_ignoring_dividers(&layout, 0, 0), Hit::TabBarEmpty);
        assert_eq!(hit_test_ignoring_dividers(&layout, 50, 2), Hit::Outside);
    }

    #[test]
    fn hit_test_root_horizontal_and_child_vertical_dividers_intersect() {
        let config = test_config();
        let mut state = test_state();
        let _right = split_with(&mut state, 3, Axis::Horizontal, 500);
        let left_bottom = split_with(&mut state, 3, Axis::Vertical, 500);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        // Root band (51,2,2,21); left child vertical band (24,11,28,2).
        let column = DividerTarget {
            path: SplitPath(vec![]),
            axis: Axis::Horizontal,
        };
        let row = DividerTarget {
            path: SplitPath(vec![false]),
            axis: Axis::Vertical,
        };
        let junction = Hit::DividerJunction {
            dividers: vec![column.clone(), row.clone()],
        };
        // Both rows of the nested band and both columns of the root band belong to the junction.
        for row_index in [11u16, 12] {
            for col in [51u16, 52] {
                assert_eq!(
                    hit_test(&layout, col, row_index),
                    junction,
                    "junction cell ({col},{row_index})"
                );
            }
        }
        assert_eq!(
            hit_test(&layout, 51, 13),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
            }
        );
        assert_eq!(
            hit_test(&layout, 30, 11),
            Hit::Divider {
                path: SplitPath(vec![false]),
                axis: Axis::Vertical,
            }
        );
        // Lower-row-only cells fall through to the lower pane's top border.
        match hit_test(&layout, 30, 12) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, left_bottom);
                assert!(edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected lower-row pane border, got {other:?}"),
        }
        // Ignoring dividers resolves the crossing to the tiled pane corner underneath.
        match hit_test_ignoring_dividers(&layout, 51, 11) {
            Hit::PaneBorder {
                pane,
                floating,
                edges,
            } => {
                assert_eq!(pane, 3);
                assert!(!floating);
                assert!(edges.contains(Edge::Bottom));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Left));
            }
            other => panic!("expected tiled corner under intersection, got {other:?}"),
        }
    }

    #[test]
    fn hit_test_root_vertical_and_bottom_horizontal_dividers_intersect() {
        let config = test_config();
        let mut state = test_state();
        let bottom = split_with(&mut state, 3, Axis::Vertical, 500);
        let _bottom_right = split_with(&mut state, bottom, Axis::Horizontal, 500);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        // Root band rows 11..=12; bottom child horizontal band cols 51..=52 from row 12.
        let junction = Hit::DividerJunction {
            dividers: vec![
                DividerTarget {
                    path: SplitPath(vec![]),
                    axis: Axis::Vertical,
                },
                DividerTarget {
                    path: SplitPath(vec![true]),
                    axis: Axis::Horizontal,
                },
            ],
        };
        for col in [51u16, 52] {
            for row_index in [11u16, 12] {
                assert_eq!(
                    hit_test(&layout, col, row_index),
                    junction,
                    "junction cell ({col},{row_index})"
                );
            }
            assert_eq!(
                hit_test(&layout, col, 13),
                Hit::Divider {
                    path: SplitPath(vec![true]),
                    axis: Axis::Horizontal,
                }
            );
        }
        assert_eq!(
            hit_test(&layout, 40, 11),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            }
        );
        // The lower band row outside the bottom horizontal band is the pane's top border.
        match hit_test(&layout, 40, 12) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, bottom);
                assert!(edges.contains(Edge::Top));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
            }
            other => panic!("expected lower-row pane top border, got {other:?}"),
        }
        match hit_test_ignoring_dividers(&layout, 51, 12) {
            Hit::PaneBorder {
                pane,
                floating: false,
                edges,
            } => {
                assert_eq!(pane, bottom);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Left));
            }
            other => panic!("expected lower pane top-right border, got {other:?}"),
        }
    }

    #[test]
    fn hit_test_differing_vertical_dividers_per_root_column() {
        let config = test_config();
        let mut state = test_state();
        let right = split_with(&mut state, 3, Axis::Horizontal, 500);
        let _left_bottom = split_with(&mut state, 3, Axis::Vertical, 500);
        let _right_bottom = split_with(&mut state, right, Axis::Vertical, 600);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        // Root horizontal band columns 51, 52; left child vertical band rows 11, 12;
        // right child vertical band rows 13, 14.
        let column = DividerTarget {
            path: SplitPath(vec![]),
            axis: Axis::Horizontal,
        };
        let left_row = DividerTarget {
            path: SplitPath(vec![false]),
            axis: Axis::Vertical,
        };
        let right_row = DividerTarget {
            path: SplitPath(vec![true]),
            axis: Axis::Vertical,
        };
        let left_junction = Hit::DividerJunction {
            dividers: vec![column.clone(), left_row.clone()],
        };
        let right_junction = Hit::DividerJunction {
            dividers: vec![column.clone(), right_row.clone()],
        };
        for row_index in [11u16, 12] {
            for col in [51u16, 52] {
                assert_eq!(
                    hit_test(&layout, col, row_index),
                    left_junction,
                    "left junction cell ({col},{row_index})"
                );
            }
        }
        for row_index in [13u16, 14] {
            for col in [51u16, 52] {
                assert_eq!(
                    hit_test(&layout, col, row_index),
                    right_junction,
                    "right junction cell ({col},{row_index})"
                );
            }
        }
        assert_eq!(
            hit_test(&layout, 30, 11),
            Hit::Divider {
                path: SplitPath(vec![false]),
                axis: Axis::Vertical,
            }
        );
        assert_eq!(
            hit_test(&layout, 60, 13),
            Hit::Divider {
                path: SplitPath(vec![true]),
                axis: Axis::Vertical,
            }
        );
    }

    #[test]
    fn hit_test_aligned_four_pane_root_horizontal_groups_all_three_divider_targets() {
        let config = test_config();
        let mut state = test_state();
        let right = split_with(&mut state, 3, Axis::Horizontal, 500);
        let _left_bottom = split_with(&mut state, 3, Axis::Vertical, 500);
        let _right_bottom = split_with(&mut state, right, Axis::Vertical, 500);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        // Root horizontal band cols 51..=52; both child vertical bands rows 11..=12.
        let junction = Hit::DividerJunction {
            dividers: vec![
                DividerTarget {
                    path: SplitPath(vec![]),
                    axis: Axis::Horizontal,
                },
                DividerTarget {
                    path: SplitPath(vec![false]),
                    axis: Axis::Vertical,
                },
                DividerTarget {
                    path: SplitPath(vec![true]),
                    axis: Axis::Vertical,
                },
            ],
        };
        for col in [51u16, 52] {
            for row in [11u16, 12] {
                assert_eq!(
                    hit_test(&layout, col, row),
                    junction,
                    "2x2 center cell ({col},{row})"
                );
            }
        }
        assert_eq!(
            hit_test(&layout, 30, 11),
            Hit::Divider {
                path: SplitPath(vec![false]),
                axis: Axis::Vertical,
            }
        );
        assert_eq!(
            hit_test(&layout, 60, 11),
            Hit::Divider {
                path: SplitPath(vec![true]),
                axis: Axis::Vertical,
            }
        );
        assert_eq!(
            hit_test(&layout, 51, 13),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
            }
        );
    }

    #[test]
    fn hit_test_aligned_four_pane_root_vertical_groups_all_three_divider_targets() {
        let config = test_config();
        let mut state = test_state();
        let bottom = split_with(&mut state, 3, Axis::Vertical, 500);
        let _top_right = split_with(&mut state, 3, Axis::Horizontal, 500);
        let _bottom_right = split_with(&mut state, bottom, Axis::Horizontal, 500);
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        // Root vertical band rows 11..=12; both child horizontal bands cols 51..=52.
        let junction = Hit::DividerJunction {
            dividers: vec![
                DividerTarget {
                    path: SplitPath(vec![]),
                    axis: Axis::Vertical,
                },
                DividerTarget {
                    path: SplitPath(vec![false]),
                    axis: Axis::Horizontal,
                },
                DividerTarget {
                    path: SplitPath(vec![true]),
                    axis: Axis::Horizontal,
                },
            ],
        };
        for col in [51u16, 52] {
            for row in [11u16, 12] {
                assert_eq!(
                    hit_test(&layout, col, row),
                    junction,
                    "2x2 center cell ({col},{row})"
                );
            }
        }
        assert_eq!(
            hit_test(&layout, 51, 5),
            Hit::Divider {
                path: SplitPath(vec![false]),
                axis: Axis::Horizontal,
            }
        );
        assert_eq!(
            hit_test(&layout, 51, 18),
            Hit::Divider {
                path: SplitPath(vec![true]),
                axis: Axis::Horizontal,
            }
        );
        assert_eq!(
            hit_test(&layout, 30, 11),
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Vertical,
            }
        );
    }

    #[test]
    fn hit_test_same_axis_overlaps_pick_first_divider_and_floating_wins_junction() {
        let mut layout = floating_layout(Vec::new());
        let split_rect = layout.workspace;
        layout.dividers = vec![
            super::super::DividerLayout {
                path: SplitPath(vec![false]),
                axis: Axis::Horizontal,
                band: Rect::new(10, 1, 3, 10),
                split_rect,
            },
            super::super::DividerLayout {
                path: SplitPath(vec![true]),
                axis: Axis::Horizontal,
                band: Rect::new(10, 1, 3, 10),
                split_rect,
            },
            super::super::DividerLayout {
                path: SplitPath(vec![false, false]),
                axis: Axis::Vertical,
                band: Rect::new(0, 5, 40, 2),
                split_rect,
            },
            super::super::DividerLayout {
                path: SplitPath(vec![true, false]),
                axis: Axis::Vertical,
                band: Rect::new(0, 5, 40, 2),
                split_rect,
            },
        ];
        let first_column = DividerTarget {
            path: SplitPath(vec![false]),
            axis: Axis::Horizontal,
        };
        let first_row = DividerTarget {
            path: SplitPath(vec![false, false]),
            axis: Axis::Vertical,
        };
        let expected = Hit::DividerJunction {
            dividers: vec![first_column.clone(), first_row.clone()],
        };
        for row_index in [5u16, 6] {
            assert_eq!(hit_test(&layout, 10, row_index), expected);
        }
        assert_eq!(
            hit_test(&layout, 5, 5),
            Hit::Divider {
                path: SplitPath(vec![false, false]),
                axis: Axis::Vertical,
            }
        );
        // Lower-row-only cells fall through to tiled content instead of a divider hit.
        assert_eq!(
            hit_test(&layout, 5, 6),
            Hit::PaneContent {
                pane: 1,
                col: 4,
                row: 4,
            }
        );
        assert_eq!(
            hit_test(&layout, 13, 5),
            Hit::Divider {
                path: SplitPath(vec![false, false]),
                axis: Axis::Vertical,
            }
        );

        // A floating pane over the crossing wins for cells inside its ring/content.
        layout.panes.push(PaneLayout {
            pane: 9,
            outer: Rect::new(9, 4, 3, 3),
            content: Rect::new(10, 5, 1, 1),
            frame: None,
            floating: true,
            z: 1,
            buttons: None,
        });
        assert_eq!(
            hit_test(&layout, 10, 5),
            Hit::PaneContent {
                pane: 9,
                col: 0,
                row: 0,
            }
        );
        match hit_test(&layout, 9, 4) {
            Hit::PaneBorder {
                pane,
                floating: true,
                edges,
            } => {
                assert_eq!(pane, 9);
                assert!(edges.contains(Edge::Top));
                assert!(edges.contains(Edge::Left));
                assert!(!edges.contains(Edge::Right));
                assert!(!edges.contains(Edge::Bottom));
            }
            other => panic!("expected floating top-left corner, got {other:?}"),
        }
        match hit_test(&layout, 10, 6) {
            Hit::PaneBorder {
                pane,
                floating: true,
                edges,
            } => {
                assert_eq!(pane, 9);
                assert!(edges.contains(Edge::Bottom));
                assert!(!edges.contains(Edge::Top));
            }
            other => panic!("expected floating bottom border, got {other:?}"),
        }
        // Outside the floating pane the crossing still resolves as a junction of both dividers.
        assert_eq!(hit_test(&layout, 12, 5), expected);
    }
}
