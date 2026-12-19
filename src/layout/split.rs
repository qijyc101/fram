//! Split-tree helpers: focus movement, pointer-to-ratio math and edge insertion.

use crate::model::{Axis, Dir, Edge, PaneId, RATIO_EVEN, RATIO_MAX, RATIO_MIN, SplitNode};

use super::rect::Rect;

fn candidate_in_half_plane(from: Rect, to: Rect, dir: Dir) -> bool {
    let a = from.center();
    let b = to.center();
    match dir {
        Dir::Left => b.x < a.x,
        Dir::Right => b.x > a.x,
        Dir::Up => b.y < a.y,
        Dir::Down => b.y > a.y,
    }
}

/// Finds the best focus neighbor of `from` in direction `dir` among `rects`.
///
/// Candidates must lie strictly in the half-plane of `dir` (compared by centers). They are
/// ranked by: perpendicular overlap (overlapping first), gap along the primary axis, distance
/// of centers along the primary axis, distance of centers along the perpendicular axis, and
/// finally the pane id for determinism.
pub fn find_neighbor(rects: &[(PaneId, Rect)], from: PaneId, dir: Dir) -> Option<PaneId> {
    let from_rect = rects
        .iter()
        .find(|(pane, _)| *pane == from)
        .map(|(_, rect)| *rect)?;
    let from_center = from_rect.center();
    let mut best: Option<((u8, u16, u16, u16), PaneId)> = None;

    for &(pane, rect) in rects {
        if pane == from || rect.is_empty() {
            continue;
        }
        if !candidate_in_half_plane(from_rect, rect, dir) {
            continue;
        }
        let center = rect.center();
        let score = match dir {
            Dir::Left | Dir::Right => {
                let overlap = from_rect.y < rect.bottom() && rect.y < from_rect.bottom();
                let gap = if dir == Dir::Right {
                    rect.x.saturating_sub(from_rect.right())
                } else {
                    from_rect.x.saturating_sub(rect.right())
                };
                (
                    u8::from(!overlap),
                    gap,
                    center.x.abs_diff(from_center.x),
                    center.y.abs_diff(from_center.y),
                )
            }
            Dir::Up | Dir::Down => {
                let overlap = from_rect.x < rect.right() && rect.x < from_rect.right();
                let gap = if dir == Dir::Down {
                    rect.y.saturating_sub(from_rect.bottom())
                } else {
                    from_rect.y.saturating_sub(rect.bottom())
                };
                (
                    u8::from(!overlap),
                    gap,
                    center.y.abs_diff(from_center.y),
                    center.x.abs_diff(from_center.x),
                )
            }
        };
        let replace = match best {
            None => true,
            Some((best_score, best_pane)) => (score, pane) < (best_score, best_pane),
        };
        if replace {
            best = Some((score, pane));
        }
    }

    best.map(|(_, pane)| pane)
}

/// Converts a pointer position inside (or beyond) `split_rect` into a clamped split ratio.
pub fn ratio_from_pointer(split_rect: Rect, axis: Axis, col: u16, row: u16) -> u16 {
    let (offset, total) = match axis {
        Axis::Horizontal => (
            u32::from(col.saturating_sub(split_rect.x)),
            u32::from(split_rect.w),
        ),
        Axis::Vertical => (
            u32::from(row.saturating_sub(split_rect.y)),
            u32::from(split_rect.h),
        ),
    };
    let ratio = offset.saturating_mul(1000) / total.max(1);
    ratio.clamp(u32::from(RATIO_MIN), u32::from(RATIO_MAX)) as u16
}

/// Inserts `pane` at the given edge of the whole tree (used when tiling a floating pane back).
///
/// Returns `false` if `pane` is already part of the tree.
pub fn split_tree_insert_at_edge(root: &mut SplitNode, pane: PaneId, edge: Edge) -> bool {
    let mut existing = Vec::new();
    root.pane_ids(&mut existing);
    if existing.contains(&pane) {
        return false;
    }
    if matches!(root, SplitNode::Empty) {
        *root = SplitNode::leaf(pane);
        return true;
    }

    let old = std::mem::replace(root, SplitNode::Empty);
    let (axis, new_first) = match edge {
        Edge::Left => (Axis::Horizontal, true),
        Edge::Right => (Axis::Horizontal, false),
        Edge::Top => (Axis::Vertical, true),
        Edge::Bottom => (Axis::Vertical, false),
    };
    let new_leaf = Box::new(SplitNode::leaf(pane));
    let (first, second) = if new_first {
        (new_leaf, Box::new(old))
    } else {
        (Box::new(old), new_leaf)
    };
    *root = SplitNode::Split {
        axis,
        ratio: RATIO_EVEN,
        first,
        second,
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Vec<(PaneId, Rect)> {
        // 2x2 grid of panes, ids 1..=4.
        vec![
            (1, Rect::new(0, 0, 20, 10)),
            (2, Rect::new(20, 0, 20, 10)),
            (3, Rect::new(0, 10, 20, 10)),
            (4, Rect::new(20, 10, 20, 10)),
        ]
    }

    #[test]
    fn neighbor_in_grid() {
        let rects = grid();
        assert_eq!(find_neighbor(&rects, 1, Dir::Right), Some(2));
        assert_eq!(find_neighbor(&rects, 1, Dir::Down), Some(3));
        assert_eq!(find_neighbor(&rects, 4, Dir::Left), Some(3));
        assert_eq!(find_neighbor(&rects, 4, Dir::Up), Some(2));
        assert_eq!(find_neighbor(&rects, 1, Dir::Left), None);
        assert_eq!(find_neighbor(&rects, 1, Dir::Up), None);
        assert_eq!(find_neighbor(&rects, 2, Dir::Right), None);
        assert_eq!(find_neighbor(&rects, 3, Dir::Down), None);
    }

    #[test]
    fn neighbor_prefers_overlap_over_gap() {
        let rects = vec![
            (1, Rect::new(0, 0, 10, 10)),
            // Directly right and overlapping vertically, far away.
            (2, Rect::new(30, 0, 10, 10)),
            // Closer but completely below the row.
            (3, Rect::new(11, 10, 10, 10)),
        ];
        assert_eq!(find_neighbor(&rects, 1, Dir::Right), Some(2));
    }

    #[test]
    fn neighbor_prefers_smallest_gap_then_center_distance() {
        let rects = vec![
            (1, Rect::new(0, 0, 10, 10)),
            (2, Rect::new(20, 0, 10, 10)),
            (3, Rect::new(12, 6, 6, 4)),
            (4, Rect::new(12, 1, 6, 8)),
        ];
        // 3 and 4 overlap vertically with pane 1 and have the same gap; both centers are
        // (15, 8) and (15, 5) for 3 and 4 -> 4 has smaller perpendicular distance.
        assert_eq!(find_neighbor(&rects, 1, Dir::Right), Some(4));
    }

    #[test]
    fn neighbor_handles_missing_source_and_empty() {
        assert_eq!(find_neighbor(&[], 1, Dir::Right), None);
        assert_eq!(find_neighbor(&grid(), 99, Dir::Right), None);
    }

    #[test]
    fn neighbor_with_floating_overlap() {
        let rects = vec![
            (1, Rect::new(0, 0, 20, 20)),
            (2, Rect::new(20, 0, 20, 20)),
            (3, Rect::new(10, 5, 10, 5)),
        ];
        // Floating pane 3 sits on the boundary of the two tiled panes.
        assert_eq!(find_neighbor(&rects, 3, Dir::Left), Some(1));
        assert_eq!(find_neighbor(&rects, 3, Dir::Right), Some(2));
        // Moving down from 3: pane 1 overlaps horizontally (x 0..20), pane 2 only touches at
        // x = 20 and is not considered overlapping.
        assert_eq!(find_neighbor(&rects, 3, Dir::Down), Some(1));
        assert_eq!(find_neighbor(&rects, 3, Dir::Up), None);
        // Pane 1 and floating pane 3 both start at the boundary of pane 2; pane 3 is closer
        // to pane 2's center.
        assert_eq!(find_neighbor(&rects, 2, Dir::Left), Some(3));
    }

    #[test]
    fn ratio_from_pointer_maps_and_clamps() {
        let r = Rect::new(10, 5, 100, 20);
        assert_eq!(ratio_from_pointer(r, Axis::Horizontal, 10, 5), RATIO_MIN);
        assert_eq!(ratio_from_pointer(r, Axis::Horizontal, 60, 5), 500);
        assert_eq!(ratio_from_pointer(r, Axis::Horizontal, 35, 5), 250);
        assert_eq!(ratio_from_pointer(r, Axis::Horizontal, 110, 5), RATIO_MAX);
        assert_eq!(ratio_from_pointer(r, Axis::Horizontal, 0, 5), RATIO_MIN);
        assert_eq!(ratio_from_pointer(r, Axis::Vertical, 0, 15), 500);
        assert_eq!(ratio_from_pointer(r, Axis::Vertical, 0, 2), RATIO_MIN);
        assert_eq!(ratio_from_pointer(r, Axis::Vertical, 0, 200), RATIO_MAX);
        // Zero-sized split rectangles do not divide by zero.
        let empty = Rect::new(4, 4, 0, 0);
        assert_eq!(ratio_from_pointer(empty, Axis::Horizontal, 4, 4), RATIO_MIN);
    }

    #[test]
    fn insert_at_edge_wraps_root() {
        let mut root = SplitNode::Empty;
        assert!(split_tree_insert_at_edge(&mut root, 1, Edge::Left));
        assert_eq!(root, SplitNode::leaf(1));

        assert!(split_tree_insert_at_edge(&mut root, 2, Edge::Right));
        assert_eq!(
            root,
            SplitNode::Split {
                axis: Axis::Horizontal,
                ratio: RATIO_EVEN,
                first: Box::new(SplitNode::leaf(1)),
                second: Box::new(SplitNode::leaf(2)),
            }
        );
        assert!(split_tree_insert_at_edge(&mut root, 3, Edge::Top));
        match &root {
            SplitNode::Split {
                axis,
                first,
                second,
                ..
            } => {
                assert_eq!(*axis, Axis::Vertical);
                assert_eq!(**first, SplitNode::leaf(3));
                assert!(matches!(**second, SplitNode::Split { .. }));
            }
            other => panic!("unexpected root: {other:?}"),
        }
        assert!(split_tree_insert_at_edge(&mut root, 4, Edge::Bottom));
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        assert_eq!(ids, vec![3, 1, 2, 4]);
        // Existing panes are rejected.
        assert!(!split_tree_insert_at_edge(&mut root, 1, Edge::Left));
    }
}
