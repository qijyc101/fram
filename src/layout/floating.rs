//! Floating pane geometry helpers shared by the server and tested directly.
//!
//! All rectangles returned by the `*_ws` helpers are workspace-relative: `(0, 0)` is the
//! top-left cell of the workspace area, independent of where the sidebar/tab bar place it on
//! screen.

use crate::model::{Edge, Pos};

use super::hit::EdgeMask;
use super::rect::Rect;

/// Share of the workspace width/height a fresh floating pane covers (percent).
const DEFAULT_SIZE_PERCENT: u32 = 70;
/// Diagonal offset added per previously opened floating pane in the cascade.
const CASCADE_STEP: u16 = 2;
/// The edge drop band is `1 / EDGE_BAND_FRACTION` of the shorter workspace side.
const EDGE_BAND_FRACTION: u16 = 8;
/// Smallest title-bar width that fits the close button, the resize corner and a title cell.
pub const BUTTONS_MIN_WIDTH: u16 = 6;
/// Smallest title-bar height: the border row plus at least one row of content/ring.
pub const BUTTONS_MIN_HEIGHT: u16 = 2;
/// Number of cells one floating title-bar button occupies.
pub const BUTTON_WIDTH: u16 = 3;

/// Clamps `rect` into `bounds`, enforcing `min_size` where `bounds` allows it.
pub fn clamp_rect(rect: Rect, bounds: Rect, min_size: (u16, u16)) -> Rect {
    if bounds.is_empty() {
        return Rect::new(bounds.x, bounds.y, 0, 0);
    }
    let w = rect.w.max(min_size.0).min(bounds.w).max(1);
    let h = rect.h.max(min_size.1).min(bounds.h).max(1);
    let max_x = bounds.right().saturating_sub(w);
    let max_y = bounds.bottom().saturating_sub(h);
    let x = rect.x.clamp(bounds.x, max_x.max(bounds.x));
    let y = rect.y.clamp(bounds.y, max_y.max(bounds.y));
    Rect::new(x, y, w, h)
}

/// Returns the `index`-th cascaded position for a new floating pane inside `bounds`.
pub fn cascade_rect(bounds: Rect, index: usize, size: (u16, u16)) -> Rect {
    if bounds.is_empty() {
        return Rect::new(bounds.x, bounds.y, 0, 0);
    }
    let w = size.0.max(1).min(bounds.w);
    let h = size.1.max(1).min(bounds.h);
    let max_dx = bounds.w.saturating_sub(w);
    let max_dy = bounds.h.saturating_sub(h);
    let step = u16::try_from(index.saturating_mul(usize::from(CASCADE_STEP))).unwrap_or(u16::MAX);
    let dx = step.min(max_dx);
    let dy = step.min(max_dy);
    Rect::new(
        bounds.x.saturating_add(dx),
        bounds.y.saturating_add(dy),
        w,
        h,
    )
}

/// Default outer size of a floating pane: 70% of the workspace along each axis, raised to
/// `min_outer` and capped to the workspace itself (never zero for a non-empty workspace).
pub fn floating_default_size(workspace: Rect, min_outer: (u16, u16)) -> (u16, u16) {
    if workspace.is_empty() {
        return (0, 0);
    }
    let axis = |dim: u16, min: u16| -> u16 {
        let scaled =
            u16::try_from(u32::from(dim).saturating_mul(DEFAULT_SIZE_PERCENT) / 100).unwrap_or(dim);
        scaled.max(min).clamp(1, dim)
    };
    (
        axis(workspace.w, min_outer.0),
        axis(workspace.h, min_outer.1),
    )
}

/// Workspace-relative rect for a floating pane created at workspace-relative `at`: default
/// size, positioned at `at` clamped so the whole pane stays inside the workspace.
pub fn click_rect(workspace: Rect, at: Pos, min_outer: (u16, u16)) -> Rect {
    let (w, h) = floating_default_size(workspace, min_outer);
    let max_x = workspace.w.saturating_sub(w);
    let max_y = workspace.h.saturating_sub(h);
    Rect::new(at.x.min(max_x), at.y.min(max_y), w, h)
}

/// Workspace-relative rect for the `index`-th cascaded floating pane in `workspace`.
pub fn cascade_rect_ws(workspace: Rect, index: usize, min_outer: (u16, u16)) -> Rect {
    let size = floating_default_size(workspace, min_outer);
    let placed = cascade_rect(workspace, index, size);
    Rect::new(
        placed.x.saturating_sub(workspace.x),
        placed.y.saturating_sub(workspace.y),
        placed.w,
        placed.h,
    )
}

/// Returns the workspace edge under `(col, row)` when it lies inside the drop band, or `None`
/// outside the workspace. Bands are `min(w, h) / 8` cells thick (at least one cell); the
/// closest boundary wins with ties resolved in Left, Right, Top, Bottom order.
pub fn edge_drop_zone(workspace: Rect, col: u16, row: u16) -> Option<Edge> {
    if !workspace.contains(col, row) {
        return None;
    }
    let band = (workspace.w.min(workspace.h) / EDGE_BAND_FRACTION).max(1);
    let rel_x = col - workspace.x;
    let rel_y = row - workspace.y;
    let candidates = [
        (rel_x < band, Edge::Left, rel_x),
        (
            rel_x >= workspace.w.saturating_sub(band),
            Edge::Right,
            workspace.w.saturating_sub(1).saturating_sub(rel_x),
        ),
        (rel_y < band, Edge::Top, rel_y),
        (
            rel_y >= workspace.h.saturating_sub(band),
            Edge::Bottom,
            workspace.h.saturating_sub(1).saturating_sub(rel_y),
        ),
    ];
    let mut best: Option<(Edge, u16)> = None;
    for (applies, edge, distance) in candidates {
        if applies && best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((edge, distance));
        }
    }
    best.map(|(edge, _)| edge)
}

/// Computes the workspace-relative rect after dragging the selected `edges` of `start` by
/// `(dx, dy)` cells. Edge drags keep the opposite side anchored, respect `min_outer` (capped to
/// the workspace) and never exceed the workspace size.
pub fn resize_rect(
    start: Rect,
    edges: EdgeMask,
    dx: i32,
    dy: i32,
    ws_size: (u16, u16),
    min_outer: (u16, u16),
) -> Rect {
    let (ws_w, ws_h) = ws_size;
    if ws_w == 0 || ws_h == 0 {
        return Rect::new(0, 0, start.w.min(ws_w), start.h.min(ws_h));
    }
    let lo_w = i64::from(min_outer.0.clamp(1, ws_w));
    let lo_h = i64::from(min_outer.1.clamp(1, ws_h));
    let ws_w_i = i64::from(ws_w);
    let ws_h_i = i64::from(ws_h);
    let to_u16 =
        |value: i64| -> u16 { u16::try_from(value.clamp(0, i64::from(u16::MAX))).unwrap_or(0) };

    let mut x = i64::from(start.x);
    let mut w = i64::from(start.w);
    if edges.contains(Edge::Left) && !edges.contains(Edge::Right) {
        let right = i64::from(start.x) + i64::from(start.w);
        let new_w = (w - i64::from(dx)).clamp(lo_w, ws_w_i);
        x = (right - new_w).clamp(0, (ws_w_i - new_w).max(0));
        w = new_w;
    } else if edges.contains(Edge::Right) {
        let max_w = (ws_w_i - i64::from(start.x)).max(lo_w).min(ws_w_i);
        w = (w + i64::from(dx)).clamp(lo_w, max_w);
    }

    let mut y = i64::from(start.y);
    let mut h = i64::from(start.h);
    if edges.contains(Edge::Top) && !edges.contains(Edge::Bottom) {
        let bottom = i64::from(start.y) + i64::from(start.h);
        let new_h = (h - i64::from(dy)).clamp(lo_h, ws_h_i);
        y = (bottom - new_h).clamp(0, (ws_h_i - new_h).max(0));
        h = new_h;
    } else if edges.contains(Edge::Bottom) {
        let max_h = (ws_h_i - i64::from(start.y)).max(lo_h).min(ws_h_i);
        h = (h + i64::from(dy)).clamp(lo_h, max_h);
    }

    Rect::new(to_u16(x), to_u16(y), to_u16(w), to_u16(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: Rect = Rect::new(10, 2, 80, 24);
    const MIN: (u16, u16) = (22, 7);

    #[test]
    fn clamp_rect_keeps_rect_inside_bounds() {
        let bounds = Rect::new(0, 0, 40, 20);
        let rect = Rect::new(35, 18, 10, 5);
        let clamped = clamp_rect(rect, bounds, (6, 3));
        assert_eq!(clamped, Rect::new(30, 15, 10, 5));

        let too_small = clamp_rect(Rect::new(5, 5, 1, 1), bounds, (8, 4));
        assert_eq!(too_small, Rect::new(5, 5, 8, 4));
    }

    #[test]
    fn clamp_rect_respects_bounds_larger_min_size() {
        let bounds = Rect::new(2, 3, 10, 4);
        let clamped = clamp_rect(Rect::new(0, 20, 50, 50), bounds, (12, 6));
        assert_eq!(clamped, Rect::new(2, 3, 10, 4));
        assert_eq!(
            clamp_rect(Rect::new(0, 0, 5, 5), Rect::new(0, 0, 0, 0), (4, 4)),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn cascade_moves_diagonally_and_stops_at_edges() {
        let bounds = Rect::new(2, 1, 20, 10);
        assert_eq!(cascade_rect(bounds, 0, (10, 5)), Rect::new(2, 1, 10, 5));
        assert_eq!(cascade_rect(bounds, 1, (10, 5)), Rect::new(4, 3, 10, 5));
        assert_eq!(cascade_rect(bounds, 3, (10, 5)), Rect::new(8, 6, 10, 5));
        // Clamped at the right/bottom edges.
        assert_eq!(cascade_rect(bounds, 50, (10, 5)), Rect::new(12, 6, 10, 5));
        // Larger than bounds is clipped to bounds.
        assert_eq!(cascade_rect(bounds, 0, (99, 99)), Rect::new(2, 1, 20, 10));
        assert_eq!(
            cascade_rect(Rect::new(0, 0, 0, 0), 0, (4, 4)),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn default_size_is_seventy_percent_bounded_by_min_and_workspace() {
        // 70% of 80x24 is 56x16 (above min 22x7).
        assert_eq!(floating_default_size(WS, MIN), (56, 16));
        // 70% of 20x8 is 14x5, raised to the minimum 22x7 then capped to the workspace.
        assert_eq!(floating_default_size(Rect::new(0, 0, 20, 8), MIN), (20, 7));
        // 70% of 30x9 is 21x6 -> min width 22, height raised to 7.
        assert_eq!(floating_default_size(Rect::new(0, 0, 30, 9), MIN), (22, 7));
        // Tiny workspace: capped to the workspace, never zero.
        assert_eq!(floating_default_size(Rect::new(0, 0, 1, 1), MIN), (1, 1));
        assert_eq!(floating_default_size(Rect::new(0, 0, 0, 10), MIN), (0, 0));
    }

    #[test]
    fn click_rect_places_default_sized_pane_at_click_clamped_inside() {
        let rect = click_rect(WS, Pos { x: 5, y: 4 }, MIN);
        assert_eq!(rect, Rect::new(5, 4, 56, 16));
        // Near the right/bottom edge it is shifted back inside the workspace.
        assert_eq!(
            click_rect(WS, Pos { x: 70, y: 22 }, MIN),
            Rect::new(80 - 56, 24 - 16, 56, 16)
        );
        // Beyond the workspace clamps to the far corner.
        assert_eq!(
            click_rect(WS, Pos { x: 500, y: 500 }, MIN),
            Rect::new(24, 8, 56, 16)
        );
        // Minimum size applies when the default would be smaller.
        assert_eq!(
            click_rect(Rect::new(0, 0, 30, 9), Pos { x: 0, y: 0 }, MIN),
            Rect::new(0, 0, 22, 7)
        );
        assert_eq!(
            click_rect(Rect::new(0, 0, 0, 0), Pos { x: 3, y: 4 }, MIN),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn cascade_rect_ws_is_relative_to_the_workspace() {
        let first = cascade_rect_ws(WS, 0, MIN);
        assert_eq!(first, Rect::new(0, 0, 56, 16));
        let second = cascade_rect_ws(WS, 1, MIN);
        assert_eq!(second, Rect::new(2, 2, 56, 16));
        // Clamped to the bottom-right corner of the workspace (max dx 24, dy 8).
        let clamped = cascade_rect_ws(WS, 50, MIN);
        assert_eq!(clamped, Rect::new(24, 8, 56, 16));
        assert_eq!(
            cascade_rect_ws(Rect::new(0, 0, 0, 0), 0, MIN),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn edge_drop_zone_detects_bands_and_closest_edge() {
        let ws = Rect::new(10, 2, 80, 24);
        // band = min(80, 24) / 8 = 3.
        assert_eq!(edge_drop_zone(ws, 10, 10), Some(Edge::Left));
        assert_eq!(edge_drop_zone(ws, 12, 10), Some(Edge::Left));
        assert_eq!(edge_drop_zone(ws, 13, 10), None);
        assert_eq!(edge_drop_zone(ws, 89, 10), Some(Edge::Right));
        assert_eq!(edge_drop_zone(ws, 87, 10), Some(Edge::Right));
        assert_eq!(edge_drop_zone(ws, 86, 10), None);
        assert_eq!(edge_drop_zone(ws, 40, 2), Some(Edge::Top));
        assert_eq!(edge_drop_zone(ws, 40, 4), Some(Edge::Top));
        assert_eq!(edge_drop_zone(ws, 40, 5), None);
        assert_eq!(edge_drop_zone(ws, 40, 25), Some(Edge::Bottom));
        assert_eq!(edge_drop_zone(ws, 40, 23), Some(Edge::Bottom));
        assert_eq!(edge_drop_zone(ws, 40, 22), None);
        // Corners resolve to the closer boundary; equal distances prefer L, R, T, B.
        assert_eq!(edge_drop_zone(ws, 10, 2), Some(Edge::Left));
        assert_eq!(edge_drop_zone(ws, 11, 3), Some(Edge::Left));
        assert_eq!(edge_drop_zone(ws, 89, 25), Some(Edge::Right));
        // Outside the workspace there is no drop zone.
        assert_eq!(edge_drop_zone(ws, 9, 10), None);
        assert_eq!(edge_drop_zone(ws, 10, 1), None);
        assert_eq!(edge_drop_zone(ws, 90, 10), None);
        // Narrow workspace: band is at least one cell.
        let narrow = Rect::new(0, 0, 4, 4);
        assert_eq!(edge_drop_zone(narrow, 0, 1), Some(Edge::Left));
        assert_eq!(edge_drop_zone(narrow, 1, 1), None);
        assert_eq!(edge_drop_zone(narrow, 3, 1), Some(Edge::Right));
    }

    fn mask(edges: &[Edge]) -> EdgeMask {
        let mut mask = EdgeMask::default();
        for edge in edges {
            mask.insert(*edge);
        }
        mask
    }

    #[test]
    fn resize_right_and_bottom_edges() {
        let start = Rect::new(10, 5, 30, 10);
        let ws = (70, 20);
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right]), 5, 0, ws, MIN),
            Rect::new(10, 5, 35, 10)
        );
        assert_eq!(
            resize_rect(start, mask(&[Edge::Bottom]), 0, 3, ws, MIN),
            Rect::new(10, 5, 30, 13)
        );
        // Shrinking stops at the minimum outer size.
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right]), -100, 0, ws, MIN),
            Rect::new(10, 5, 22, 10)
        );
        assert_eq!(
            resize_rect(start, mask(&[Edge::Bottom]), 0, -100, ws, MIN),
            Rect::new(10, 5, 30, 7)
        );
        // Growing stops at the workspace bounds.
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right]), 100, 0, ws, MIN),
            Rect::new(10, 5, 60, 10)
        );
        assert_eq!(
            resize_rect(start, mask(&[Edge::Bottom]), 0, 100, ws, MIN),
            Rect::new(10, 5, 30, 15)
        );
    }

    #[test]
    fn resize_left_and_top_edges_keep_far_side_anchored() {
        let start = Rect::new(10, 5, 30, 10);
        let ws = (70, 20);
        // Dragging the left edge left grows the pane while the right edge stays at x=40.
        let grown = resize_rect(start, mask(&[Edge::Left]), -8, 0, ws, MIN);
        assert_eq!(grown, Rect::new(2, 5, 38, 10));
        assert_eq!(grown.right(), start.right());
        // Dragging right shrinks to the minimum; the right edge is unchanged.
        let shrunk = resize_rect(start, mask(&[Edge::Left]), 100, 0, ws, MIN);
        assert_eq!(shrunk, Rect::new(40 - 22, 5, 22, 10));
        // Growing far beyond the left boundary clamps the resulting rect into the workspace.
        let clamped = resize_rect(start, mask(&[Edge::Left]), -100, 0, ws, MIN);
        assert_eq!(clamped, Rect::new(0, 5, 70, 10));
        // Top edge behaves the same vertically.
        let top = resize_rect(start, mask(&[Edge::Top]), 0, -3, ws, MIN);
        assert_eq!(top, Rect::new(10, 2, 30, 13));
        assert_eq!(top.bottom(), start.bottom());
        let top_min = resize_rect(start, mask(&[Edge::Top]), 0, 50, ws, MIN);
        assert_eq!(top_min, Rect::new(10, 8, 30, 7));
        let top_clamped = resize_rect(start, mask(&[Edge::Top]), 0, -50, ws, MIN);
        assert_eq!(top_clamped, Rect::new(10, 0, 30, 20));
    }

    #[test]
    fn resize_corners_combine_both_axes_and_clamp_min_to_workspace() {
        let start = Rect::new(10, 5, 30, 10);
        let ws = (70, 20);
        assert_eq!(
            resize_rect(start, mask(&[Edge::Left, Edge::Bottom]), -2, 4, ws, MIN),
            Rect::new(8, 5, 32, 14)
        );
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right, Edge::Top]), 3, -2, ws, MIN),
            Rect::new(10, 3, 33, 12)
        );
        // Minimum larger than the workspace is reduced to the workspace size.
        let tiny = resize_rect(start, mask(&[Edge::Right]), 50, 0, (12, 8), (22, 7));
        assert_eq!(tiny, Rect::new(10, 5, 12, 10));
        // Degenerate zero-size workspace never panics.
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right]), 5, 5, (0, 0), MIN),
            Rect::new(0, 0, 0, 0)
        );
    }
}
