//! Hit-testing layout regions: sidebar, tab bar, dividers, pane borders and pane content.

use serde::{Deserialize, Serialize};

use crate::model::{Axis, Edge, PaneId, SplitPath, TabId, WorkspaceId};

use super::rect::Rect;
use super::{LayoutSnapshot, PaneLayout};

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

/// Action button on a floating pane header/border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatingButton {
    TileBack,
    Close,
}

/// What lies under a screen cell. Never serialized: produced by [`hit_test`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// Cell outside the screen or not belonging to any region.
    Outside,
    SidebarItem(WorkspaceId),
    SidebarEmpty,
    Tab(TabId),
    TabClose(TabId),
    TabAdd,
    TabBarEmpty,
    Divider {
        path: SplitPath,
        axis: Axis,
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
    FloatingHeader {
        pane: PaneId,
    },
    FloatingButton {
        pane: PaneId,
        button: FloatingButton,
    },
    WorkspaceEmpty {
        /// Column relative to the workspace rectangle.
        wx: u16,
        /// Row relative to the workspace rectangle.
        wy: u16,
    },
}

/// Resolves the cell `(col, row)` against a computed layout.
pub fn hit_test(layout: &LayoutSnapshot, col: u16, row: u16) -> Hit {
    if col >= layout.cols || row >= layout.rows {
        return Hit::Outside;
    }

    if layout.sidebar.contains(col, row) {
        for item in &layout.sidebar_items {
            if item.rect.contains(col, row) {
                return Hit::SidebarItem(item.workspace);
            }
        }
        return Hit::SidebarEmpty;
    }

    if layout.tab_bar.contains(col, row) {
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
        let content_hit = |pane: &PaneLayout| {
            pane.content.contains(col, row).then(|| Hit::PaneContent {
                pane: pane.pane,
                col: col - pane.content.x,
                row: row - pane.content.y,
            })
        };

        // Floating panes sit above dividers and tiled panes; iterate in reverse so higher
        // panes win for overlapping floating panes.
        for pane in layout.panes.iter().rev().filter(|pane| pane.floating) {
            if let Some(buttons) = &pane.buttons {
                if buttons.close.contains(col, row) {
                    return Hit::FloatingButton {
                        pane: pane.pane,
                        button: FloatingButton::Close,
                    };
                }
                if buttons.tile.contains(col, row) {
                    return Hit::FloatingButton {
                        pane: pane.pane,
                        button: FloatingButton::TileBack,
                    };
                }
            }
            if !pane.outer.contains(col, row) {
                continue;
            }
            if floating_header_rect(pane.outer).contains(col, row) {
                return Hit::FloatingHeader { pane: pane.pane };
            }
            if let Some(hit) = content_hit(pane) {
                return hit;
            }
            return Hit::PaneBorder {
                pane: pane.pane,
                floating: true,
                edges: touched_edges(pane, col, row),
            };
        }

        for divider in &layout.dividers {
            if divider.band.contains(col, row) {
                return Hit::Divider {
                    path: divider.path.clone(),
                    axis: divider.axis,
                };
            }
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

/// Header strip of a floating pane: the top border row and the row below it.
fn floating_header_rect(outer: Rect) -> Rect {
    Rect::new(outer.x, outer.y, outer.w, outer.h.min(2))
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

#[cfg(test)]
mod tests {
    use super::super::{computed_layout_for_tests, test_config, test_state};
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
        // Sidebar is 24 wide; first item (2 rows with paths) starts at (0,0).
        assert_eq!(hit_test(&layout, 0, 0), Hit::SidebarItem(1));
        assert_eq!(hit_test(&layout, 23, 1), Hit::SidebarItem(1));
        assert_eq!(hit_test(&layout, 5, 10), Hit::SidebarEmpty);
    }

    #[test]
    fn hit_test_tab_bar_regions() {
        let state = test_state();
        let config = test_config();
        let layout = super::super::compute_layout(&state, &config, 80, 24);
        let item = layout.tab_items.first().expect("tab item");
        assert_eq!(
            hit_test(&layout, item.close.x, item.close.y),
            Hit::TabClose(item.tab)
        );
        assert_eq!(
            hit_test(&layout, item.rect.x, item.rect.y),
            Hit::Tab(item.tab)
        );
        let add = layout.add_tab_button.expect("add button");
        assert_eq!(hit_test(&layout, add.x + 1, add.y), Hit::TabAdd);
        // Cell between the tab and the add button.
        assert_eq!(hit_test(&layout, add.x - 1, 0), Hit::TabBarEmpty);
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
        let hit = hit_test(&layout, divider.band.x, divider.band.y + 1);
        assert_eq!(
            hit,
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal
            }
        );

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
            sidebar: Rect::new(0, 0, 0, 10),
            tab_bar: Rect::new(0, 0, 30, 1),
            workspace: Rect::new(0, 1, 30, 9),
            sidebar_items: Vec::new(),
            tab_items: Vec::new(),
            add_tab_button: None,
            dividers: Vec::new(),
            panes: vec![PaneLayout {
                pane: 7,
                outer: Rect::new(2, 2, 2, 2),
                content: Rect::new(3, 3, 0, 0),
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
    fn hit_test_floating_header_and_buttons() {
        let layout = LayoutSnapshot {
            cols: 40,
            rows: 12,
            sidebar: Rect::new(0, 0, 0, 12),
            tab_bar: Rect::new(0, 0, 40, 1),
            workspace: Rect::new(0, 1, 40, 11),
            sidebar_items: Vec::new(),
            tab_items: Vec::new(),
            add_tab_button: None,
            dividers: Vec::new(),
            panes: vec![
                PaneLayout {
                    pane: 1,
                    outer: Rect::new(0, 1, 40, 11),
                    content: Rect::new(1, 2, 38, 9),
                    floating: false,
                    z: 0,
                    buttons: None,
                },
                PaneLayout {
                    pane: 2,
                    outer: Rect::new(5, 3, 12, 6),
                    content: Rect::new(6, 4, 10, 4),
                    floating: true,
                    z: 1,
                    buttons: Some(super::super::FloatingButtons {
                        tile: Rect::new(10, 3, 2, 1),
                        close: Rect::new(14, 3, 2, 1),
                    }),
                },
            ],
        };
        assert_eq!(
            hit_test(&layout, 14, 3),
            Hit::FloatingButton {
                pane: 2,
                button: FloatingButton::Close
            }
        );
        assert_eq!(
            hit_test(&layout, 10, 3),
            Hit::FloatingButton {
                pane: 2,
                button: FloatingButton::TileBack
            }
        );
        assert_eq!(hit_test(&layout, 8, 3), Hit::FloatingHeader { pane: 2 });
        assert_eq!(hit_test(&layout, 8, 4), Hit::FloatingHeader { pane: 2 });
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

    fn test_state_with_split() -> (crate::model::PersistedState, ()) {
        let mut state = test_state();
        let pane_id = crate::model::ops::alloc_id(&mut state);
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
                title: None,
            },
        );
        assert!(crate::model::ops::split_leaf(
            &mut tab.root,
            3,
            Axis::Horizontal,
            pane_id,
            500
        ));
        (state, ())
    }
}
