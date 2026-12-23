//! Floating pane geometry helpers shared by the server and tested directly.
//!
//! All rectangles returned by the `*_ws` helpers are workspace-relative: `(0, 0)` is the
//! top-left cell of the workspace area, independent of where the sidebar/tab bar place it on
//! screen.

use crate::model::{Edge, Pos, SplitNode};

use super::hit::EdgeMask;
use super::rect::Rect;
use super::split::split_tree_insert_at_edge;
use super::{PaneLayout, SplitPath, compute_tiled};

/// Share of the workspace width/height a fresh floating pane covers (percent).
const DEFAULT_SIZE_PERCENT: u32 = 70;
/// Diagonal offset added per previously opened floating pane in the cascade.
const CASCADE_STEP: u16 = 2;
/// Distance (cells) from the workspace edge at which a floating pane can dock to that edge.
pub const DOCK_SNAP: u16 = 2;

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

/// Largest width/height of a detached floating pane on one axis: the configured standard size
/// when set (clamped to `min_outer` and `workspace`), otherwise `fallback` (the old value or
/// the 70% default) clamped to the workspace.
pub fn configured_dimension(
    configured: Option<u16>,
    fallback: u16,
    min_outer: u16,
    workspace: u16,
) -> u16 {
    if workspace == 0 {
        return 0;
    }
    match configured.filter(|value| *value > 0) {
        Some(value) => value.clamp(min_outer.min(workspace).max(1), workspace),
        None => fallback.clamp(1, workspace),
    }
}

/// Outer `(width, height)` of a floating pane: configured standard dimensions per axis, falling
/// back to [`floating_default_size`] when unset (or zero).
pub fn configured_floating_size(
    workspace: Rect,
    min_outer: (u16, u16),
    configured: (Option<u16>, Option<u16>),
) -> (u16, u16) {
    if workspace.is_empty() {
        return (0, 0);
    }
    let default = floating_default_size(workspace, min_outer);
    (
        configured_dimension(configured.0, default.0, min_outer.0, workspace.w),
        configured_dimension(configured.1, default.1, min_outer.1, workspace.h),
    )
}

/// Workspace-relative rect for a floating pane created at workspace-relative `at`: configured
/// standard size (or default 70% of the workspace), positioned at `at` clamped so the whole
/// pane stays inside the workspace.
pub fn click_rect(
    workspace: Rect,
    at: Pos,
    min_outer: (u16, u16),
    configured: (Option<u16>, Option<u16>),
) -> Rect {
    let (w, h) = configured_floating_size(workspace, min_outer, configured);
    let max_x = workspace.w.saturating_sub(w);
    let max_y = workspace.h.saturating_sub(h);
    Rect::new(at.x.min(max_x), at.y.min(max_y), w, h)
}

/// Workspace-relative rect for the `index`-th cascaded floating pane in `workspace`.
pub fn cascade_rect_ws(
    workspace: Rect,
    index: usize,
    min_outer: (u16, u16),
    configured: (Option<u16>, Option<u16>),
) -> Rect {
    let size = configured_floating_size(workspace, min_outer, configured);
    let placed = cascade_rect(workspace, index, size);
    Rect::new(
        placed.x.saturating_sub(workspace.x),
        placed.y.saturating_sub(workspace.y),
        placed.w,
        placed.h,
    )
}

/// Dominant direction of a floating pane's latest drag movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatMoveDir {
    Left,
    Right,
    Up,
    Down,
}

/// Perpendicular movement (cells) a floating drag tolerates before switching docking axis.
pub const DOCK_DIRECTION_BUFFER: i32 = 1;

impl FloatMoveDir {
    fn from_horizontal(dx: i32) -> Self {
        if dx > 0 { Self::Right } else { Self::Left }
    }

    fn from_vertical(dy: i32) -> Self {
        if dy > 0 { Self::Down } else { Self::Up }
    }

    fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Docking-direction intent for a floating-pane drag with a one-cell perpendicular hysteresis
/// buffer.
///
/// The first non-zero movement locks the dominant axis. While locked, movement along that axis
/// updates the direction immediately (reversing along the same axis); perpendicular micro-motion
/// within [`DOCK_DIRECTION_BUFFER`] cells keeps the current direction and preview. Only net
/// perpendicular movement beyond the buffer switches to the other axis, which resets the
/// perpendicular accumulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FloatMoveIntent {
    dir: Option<FloatMoveDir>,
    perpendicular: i32,
}

impl FloatMoveIntent {
    /// Feeds one drag event's actual pane delta `(dx, dy)` and returns the current direction.
    ///
    /// Zero deltas preserve the existing direction and accumulator (for example while the pane is
    /// clamped at a workspace boundary).
    pub fn update(&mut self, dx: i32, dy: i32) -> Option<FloatMoveDir> {
        if dx == 0 && dy == 0 {
            return self.dir;
        }
        let ax = dx.unsigned_abs();
        let ay = dy.unsigned_abs();
        match self.dir {
            None => {
                self.dir = Some(if dx != 0 && ax >= ay {
                    FloatMoveDir::from_horizontal(dx)
                } else {
                    FloatMoveDir::from_vertical(dy)
                });
                self.perpendicular = 0;
            }
            Some(dir) if dir.is_horizontal() => {
                if dx != 0 && ax >= ay {
                    self.dir = Some(FloatMoveDir::from_horizontal(dx));
                    self.perpendicular = 0;
                } else {
                    self.perpendicular = self.perpendicular.saturating_add(dy);
                    if self.perpendicular.unsigned_abs() > DOCK_DIRECTION_BUFFER.unsigned_abs() {
                        self.dir = Some(FloatMoveDir::from_vertical(self.perpendicular));
                        self.perpendicular = 0;
                    }
                }
            }
            Some(_) => {
                if dy != 0 && ay >= ax {
                    self.dir = Some(FloatMoveDir::from_vertical(dy));
                    self.perpendicular = 0;
                } else {
                    self.perpendicular = self.perpendicular.saturating_add(dx);
                    if self.perpendicular.unsigned_abs() > DOCK_DIRECTION_BUFFER.unsigned_abs() {
                        self.dir = Some(FloatMoveDir::from_horizontal(self.perpendicular));
                        self.perpendicular = 0;
                    }
                }
            }
        }
        self.dir
    }
}

/// Returns the workspace edge a floating pane docks to when its outer edge is within
/// [`DOCK_SNAP`] cells of that boundary and its latest movement pushes toward it.
///
/// `workspace` and `floating` are in the same coordinate space. Only the edge matching the
/// dominant movement direction is considered, so moving a pane horizontally never docks it to
/// the top or bottom even when it sits flush against that edge, and moving away from an edge
/// never docks to it.
pub fn dock_edge(workspace: Rect, floating: Rect, motion: Option<FloatMoveDir>) -> Option<Edge> {
    if workspace.is_empty() || floating.is_empty() || !workspace.intersects(&floating) {
        return None;
    }
    let motion = motion?;
    let (within_snap, edge) = match motion {
        FloatMoveDir::Left => (floating.x.abs_diff(workspace.x) <= DOCK_SNAP, Edge::Left),
        FloatMoveDir::Right => (
            floating.right().abs_diff(workspace.right()) <= DOCK_SNAP,
            Edge::Right,
        ),
        FloatMoveDir::Up => (floating.y.abs_diff(workspace.y) <= DOCK_SNAP, Edge::Top),
        FloatMoveDir::Down => (
            floating.bottom().abs_diff(workspace.bottom()) <= DOCK_SNAP,
            Edge::Bottom,
        ),
    };
    within_snap.then_some(edge)
}

/// Simulated post-dock tiled geometry: the destination rect of the incoming pane and the final
/// layout of the tab's existing tiled panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockPreviewLayout {
    pub rect: Rect,
    pub panes: Vec<PaneLayout>,
}

/// Lays out the whole tiled tree as it will look after docking a pane at `edge`.
///
/// Simulates the same root-wrapping insert at [`crate::model::RATIO_EVEN`] that
/// [`crate::model::ops::tile_back_with`] performs and runs the shared tiled-pane layout math, so
/// the returned destination rect and the existing panes' post-dock geometry match the real
/// post-drop layout exactly. Returns `None` for an empty workspace or when insertion fails.
pub fn dock_preview_layout(
    root: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    edge: Edge,
) -> Option<DockPreviewLayout> {
    if workspace.is_empty() {
        return None;
    }
    let mut used = Vec::new();
    root.pane_ids(&mut used);
    let sentinel = if !used.contains(&0) {
        0
    } else {
        used.iter().copied().max().unwrap_or(0).checked_add(1)?
    };
    let mut simulated = root.clone();
    if !split_tree_insert_at_edge(&mut simulated, sentinel, edge) {
        return None;
    }
    let mut layout_panes = Vec::new();
    let mut dividers = Vec::new();
    compute_tiled(
        &simulated,
        workspace,
        min_outer,
        &mut SplitPath::default(),
        &mut layout_panes,
        &mut dividers,
    );
    let rect = layout_panes
        .iter()
        .find(|pane| pane.pane == sentinel)
        .map(|pane| pane.outer)?;
    let panes = layout_panes
        .into_iter()
        .filter(|pane| pane.pane != sentinel)
        .collect();
    Some(DockPreviewLayout { rect, panes })
}

/// Outer rectangle where a floating pane lands when tiled back into `root` at `edge`.
///
/// Simulates the same root-wrapping insert at [`crate::model::RATIO_EVEN`] that
/// [`crate::model::ops::tile_back_with`] performs and lays it out with the shared tiled-pane
/// math, so the preview matches the real post-drop outer rectangle exactly.
pub fn dock_destination_rect(
    root: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    edge: Edge,
) -> Option<Rect> {
    dock_preview_layout(root, workspace, min_outer, edge).map(|preview| preview.rect)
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
        let none = (None, None);
        let rect = click_rect(WS, Pos { x: 5, y: 4 }, MIN, none);
        assert_eq!(rect, Rect::new(5, 4, 56, 16));
        // Near the right/bottom edge it is shifted back inside the workspace.
        assert_eq!(
            click_rect(WS, Pos { x: 70, y: 22 }, MIN, none),
            Rect::new(80 - 56, 24 - 16, 56, 16)
        );
        // Beyond the workspace clamps to the far corner.
        assert_eq!(
            click_rect(WS, Pos { x: 500, y: 500 }, MIN, none),
            Rect::new(24, 8, 56, 16)
        );
        // Minimum size applies when the default would be smaller.
        assert_eq!(
            click_rect(Rect::new(0, 0, 30, 9), Pos { x: 0, y: 0 }, MIN, none),
            Rect::new(0, 0, 22, 7)
        );
        assert_eq!(
            click_rect(Rect::new(0, 0, 0, 0), Pos { x: 3, y: 4 }, MIN, none),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn configured_floating_size_applies_per_axis_and_clamps() {
        // Configured size overrides only the configured axes; zero disables an axis.
        assert_eq!(
            configured_floating_size(WS, MIN, (Some(40), Some(10))),
            (40, 10)
        );
        assert_eq!(
            configured_floating_size(WS, MIN, (Some(40), None)),
            (40, 16)
        );
        assert_eq!(
            configured_floating_size(WS, MIN, (Some(0), Some(10))),
            (56, 10)
        );
        // Too small clamps up to min_outer; too large clamps down to the workspace.
        assert_eq!(
            configured_floating_size(WS, MIN, (Some(1), Some(100))),
            (22, 24)
        );
        // Tiny workspace caps the configured size to the workspace itself.
        assert_eq!(
            configured_floating_size(Rect::new(0, 0, 12, 5), MIN, (Some(40), Some(10))),
            (12, 5)
        );
        assert_eq!(
            configured_floating_size(Rect::new(0, 0, 0, 0), MIN, (Some(40), Some(10))),
            (0, 0)
        );
    }

    #[test]
    fn click_and_cascade_use_configured_size() {
        let configured = (Some(30), Some(8));
        assert_eq!(
            click_rect(WS, Pos { x: 5, y: 4 }, MIN, configured),
            Rect::new(5, 4, 30, 8)
        );
        assert_eq!(
            click_rect(WS, Pos { x: 500, y: 500 }, MIN, configured),
            Rect::new(50, 16, 30, 8)
        );
        assert_eq!(
            cascade_rect_ws(WS, 0, MIN, configured),
            Rect::new(0, 0, 30, 8)
        );
        assert_eq!(
            cascade_rect_ws(WS, 2, MIN, configured),
            Rect::new(4, 4, 30, 8)
        );
        // Tiny workspaces clamp the configured size to the workspace itself.
        let tiny = Rect::new(0, 0, 10, 4);
        assert_eq!(
            click_rect(tiny, Pos { x: 20, y: 20 }, MIN, configured),
            Rect::new(0, 0, 10, 4)
        );
        assert_eq!(
            cascade_rect_ws(tiny, 5, MIN, configured),
            Rect::new(0, 0, 10, 4)
        );
        // Detach helper: configured shrinks a full-width full-height pane, None keeps current.
        assert_eq!(configured_dimension(Some(30), 80, 22, 80), 30);
        assert_eq!(configured_dimension(Some(10), 80, 22, 80), 22);
        assert_eq!(configured_dimension(Some(99), 80, 22, 30), 30);
        assert_eq!(configured_dimension(None, 80, 22, 80), 80);
        assert_eq!(configured_dimension(Some(0), 80, 22, 80), 80);
        assert_eq!(configured_dimension(Some(30), 80, 22, 0), 0);
    }

    #[test]
    fn cascade_rect_ws_is_relative_to_the_workspace() {
        let none = (None, None);
        let first = cascade_rect_ws(WS, 0, MIN, none);
        assert_eq!(first, Rect::new(0, 0, 56, 16));
        let second = cascade_rect_ws(WS, 1, MIN, none);
        assert_eq!(second, Rect::new(2, 2, 56, 16));
        // Clamped to the bottom-right corner of the workspace (max dx 24, dy 8).
        let clamped = cascade_rect_ws(WS, 50, MIN, none);
        assert_eq!(clamped, Rect::new(24, 8, 56, 16));
        assert_eq!(
            cascade_rect_ws(Rect::new(0, 0, 0, 0), 0, MIN, none),
            Rect::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn dock_edge_uses_direction_and_pane_edge_proximity() {
        let ws = Rect::new(20, 2, 80, 27);
        // Pane flush at the top; a rightward drag inside the workspace never docks Top.
        let top_mid = Rect::new(35, 2, 56, 18);
        assert_eq!(dock_edge(ws, top_mid, Some(FloatMoveDir::Right)), None);
        assert_eq!(
            dock_edge(ws, top_mid, Some(FloatMoveDir::Up)),
            Some(Edge::Top)
        );
        // Flush at the left boundary but moving right (away from it) never docks Left.
        let top_left = Rect::new(20, 2, 56, 18);
        assert_eq!(dock_edge(ws, top_left, Some(FloatMoveDir::Right)), None);

        // Right edge flush with the workspace: rightward motion docks Right only.
        let flush_right = Rect::new(44, 2, 56, 18);
        assert_eq!(flush_right.right(), ws.right());
        assert_eq!(
            dock_edge(ws, flush_right, Some(FloatMoveDir::Right)),
            Some(Edge::Right)
        );
        assert_eq!(dock_edge(ws, flush_right, Some(FloatMoveDir::Left)), None);
        // Within the snap threshold (2 cells) docks; 3 cells away does not.
        let near_right = Rect::new(42, 2, 56, 18);
        assert_eq!(near_right.right(), ws.right() - DOCK_SNAP);
        assert_eq!(
            dock_edge(ws, near_right, Some(FloatMoveDir::Right)),
            Some(Edge::Right)
        );
        let far_right = Rect::new(41, 2, 56, 18);
        assert_eq!(dock_edge(ws, far_right, Some(FloatMoveDir::Right)), None);

        // Left edge proximity with leftward motion.
        let flush_left = Rect::new(20, 8, 56, 18);
        assert_eq!(
            dock_edge(ws, flush_left, Some(FloatMoveDir::Left)),
            Some(Edge::Left)
        );
        let near_left = Rect::new(22, 8, 56, 18);
        assert_eq!(
            dock_edge(ws, near_left, Some(FloatMoveDir::Left)),
            Some(Edge::Left)
        );
        let far_left = Rect::new(23, 8, 56, 18);
        assert_eq!(dock_edge(ws, far_left, Some(FloatMoveDir::Left)), None);

        // Vertical motion only matches its own boundary.
        let flush_bottom = Rect::new(30, 11, 56, 18);
        assert_eq!(flush_bottom.bottom(), ws.bottom());
        assert_eq!(
            dock_edge(ws, flush_bottom, Some(FloatMoveDir::Down)),
            Some(Edge::Bottom)
        );
        assert_eq!(dock_edge(ws, flush_bottom, Some(FloatMoveDir::Right)), None);
        let flush_top = Rect::new(30, 2, 56, 18);
        assert_eq!(
            dock_edge(ws, flush_top, Some(FloatMoveDir::Up)),
            Some(Edge::Top)
        );
        assert_eq!(dock_edge(ws, flush_top, Some(FloatMoveDir::Down)), None);

        // No motion never docks (clicks and resize drags stay floating).
        assert_eq!(dock_edge(ws, flush_top, None), None);
        // Moving vertically while flush right does not dock Top away from the top boundary.
        let right_mid_rows = Rect::new(44, 12, 56, 13);
        assert_eq!(right_mid_rows.right(), ws.right());
        assert_eq!(dock_edge(ws, right_mid_rows, Some(FloatMoveDir::Up)), None);

        // Corner flush on three sides: the movement direction picks the edge deterministically.
        let corner = Rect::new(44, 2, 56, 27);
        assert_eq!(
            dock_edge(ws, corner, Some(FloatMoveDir::Right)),
            Some(Edge::Right)
        );
        assert_eq!(
            dock_edge(ws, corner, Some(FloatMoveDir::Up)),
            Some(Edge::Top)
        );
        assert_eq!(
            dock_edge(ws, corner, Some(FloatMoveDir::Down)),
            Some(Edge::Bottom)
        );

        // Empty rects and panes completely outside the workspace never dock.
        assert_eq!(
            dock_edge(Rect::new(0, 0, 0, 0), corner, Some(FloatMoveDir::Right)),
            None
        );
        assert_eq!(
            dock_edge(ws, Rect::new(0, 0, 0, 0), Some(FloatMoveDir::Right)),
            None
        );
        assert_eq!(
            dock_edge(ws, Rect::new(20, 29, 56, 18), Some(FloatMoveDir::Up)),
            None
        );
    }

    #[test]
    fn float_move_intent_locks_initial_direction() {
        let mut idle = FloatMoveIntent::default();
        assert_eq!(idle.update(0, 0), None);

        let mut right = FloatMoveIntent::default();
        assert_eq!(right.update(3, 0), Some(FloatMoveDir::Right));

        // An exact diagonal ties toward the horizontal axis.
        let mut diagonal = FloatMoveIntent::default();
        assert_eq!(diagonal.update(-4, 4), Some(FloatMoveDir::Left));

        let mut down = FloatMoveIntent::default();
        assert_eq!(down.update(-1, 3), Some(FloatMoveDir::Down));

        let mut up = FloatMoveIntent::default();
        assert_eq!(up.update(0, -2), Some(FloatMoveDir::Up));
    }

    #[test]
    fn float_move_intent_horizontal_buffer_keeps_left_through_vertical_jitter() {
        let mut intent = FloatMoveIntent::default();
        assert_eq!(intent.update(-4, 0), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, -1), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, 0), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, -1), Some(FloatMoveDir::Left));
        // Exactly two net cells perpendicular switch to vertical.
        assert_eq!(intent.update(0, -2), Some(FloatMoveDir::Up));

        // Two single-cell steps accumulate to the same switch.
        let mut stepped = FloatMoveIntent::default();
        assert_eq!(stepped.update(-4, 0), Some(FloatMoveDir::Left));
        assert_eq!(stepped.update(0, -1), Some(FloatMoveDir::Left));
        assert_eq!(stepped.update(0, -1), Some(FloatMoveDir::Up));
    }

    #[test]
    fn float_move_intent_vertical_buffer_keeps_up_through_horizontal_jitter() {
        let mut intent = FloatMoveIntent::default();
        assert_eq!(intent.update(0, -3), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(-1, 0), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(1, 0), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(0, 0), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(1, 0), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(-1, 0), Some(FloatMoveDir::Up));
        assert_eq!(intent.update(2, 0), Some(FloatMoveDir::Right));

        let mut left = FloatMoveIntent::default();
        assert_eq!(left.update(0, -3), Some(FloatMoveDir::Up));
        assert_eq!(left.update(-1, 0), Some(FloatMoveDir::Up));
        assert_eq!(left.update(-1, 0), Some(FloatMoveDir::Left));

        let mut left_one_event = FloatMoveIntent::default();
        assert_eq!(left_one_event.update(0, -3), Some(FloatMoveDir::Up));
        assert_eq!(left_one_event.update(-2, 0), Some(FloatMoveDir::Left));
    }

    #[test]
    fn float_move_intent_reverses_along_axis_and_resets_buffer_on_axis_switch() {
        let mut intent = FloatMoveIntent::default();
        assert_eq!(intent.update(-5, 0), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(4, 0), Some(FloatMoveDir::Right));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Right));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Down));
        // The new vertical axis starts with a clean perpendicular buffer.
        assert_eq!(intent.update(-1, 0), Some(FloatMoveDir::Down));
        assert_eq!(intent.update(-1, 0), Some(FloatMoveDir::Left));
        // Switching back to horizontal resets the vertical-axis buffer too.
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Down));
        assert_eq!(intent.update(2, 0), Some(FloatMoveDir::Right));
        assert_eq!(intent.update(0, 1), Some(FloatMoveDir::Right));
    }

    #[test]
    fn float_move_intent_diagonal_motion_keeps_locked_axis() {
        let mut intent = FloatMoveIntent::default();
        assert_eq!(intent.update(-4, 0), Some(FloatMoveDir::Left));
        // Horizontal-dominant diagonals stay horizontal and use the horizontal sign.
        assert_eq!(intent.update(-3, -1), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(-2, 2), Some(FloatMoveDir::Left));
        assert_eq!(intent.update(1, -1), Some(FloatMoveDir::Right));
        // A clearly dominant perpendicular event beyond the buffer switches axis.
        assert_eq!(intent.update(1, -3), Some(FloatMoveDir::Up));

        let mut vertical = FloatMoveIntent::default();
        assert_eq!(vertical.update(0, -4), Some(FloatMoveDir::Up));
        assert_eq!(vertical.update(-1, -3), Some(FloatMoveDir::Up));
        assert_eq!(vertical.update(2, -2), Some(FloatMoveDir::Up));
        assert_eq!(vertical.update(-3, 1), Some(FloatMoveDir::Left));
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

    #[test]
    fn resize_top_upward_and_all_four_corners_anchor_opposite_sides() {
        let start = Rect::new(10, 5, 30, 10);
        let ws = (70, 20);
        // Dragging the top edge upward decreases y while the bottom edge stays anchored.
        let upward = resize_rect(start, mask(&[Edge::Top]), 0, -4, ws, MIN);
        assert_eq!(upward, Rect::new(10, 1, 30, 14));
        assert_eq!(upward.y, start.y - 4);
        assert_eq!(upward.bottom(), start.bottom());
        // Every corner combines both axes and keeps the opposite corner anchored.
        let top_left = resize_rect(start, mask(&[Edge::Left, Edge::Top]), -2, -3, ws, MIN);
        assert_eq!(top_left, Rect::new(8, 2, 32, 13));
        assert_eq!(top_left.right(), start.right());
        assert_eq!(top_left.bottom(), start.bottom());
        let top_right = resize_rect(start, mask(&[Edge::Right, Edge::Top]), 4, -2, ws, MIN);
        assert_eq!(top_right, Rect::new(10, 3, 34, 12));
        assert_eq!(top_right.y, start.y - 2);
        let bottom_left = resize_rect(start, mask(&[Edge::Left, Edge::Bottom]), -2, 4, ws, MIN);
        assert_eq!(bottom_left, Rect::new(8, 5, 32, 14));
        let bottom_right = resize_rect(start, mask(&[Edge::Right, Edge::Bottom]), 3, 2, ws, MIN);
        assert_eq!(bottom_right, Rect::new(10, 5, 33, 12));
        // Opposite-side corners clamp independently to minimum and workspace bounds.
        assert_eq!(
            resize_rect(start, mask(&[Edge::Left, Edge::Bottom]), -100, 100, ws, MIN),
            Rect::new(0, 5, 70, 15)
        );
        assert_eq!(
            resize_rect(start, mask(&[Edge::Right, Edge::Top]), 100, -100, ws, MIN),
            Rect::new(10, 0, 60, 20)
        );
    }
}
