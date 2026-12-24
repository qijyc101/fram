//! Floating pane geometry helpers shared by the server and tested directly.
//!
//! All rectangles returned by the `*_ws` helpers are workspace-relative: `(0, 0)` is the
//! top-left cell of the workspace area, independent of where the sidebar/tab bar place it on
//! screen.

use crate::model::ops::split_leaf_at_edge;
use crate::model::{Edge, FloatingPane, PaneId, Pos, SplitNode};

use super::hit::EdgeMask;
use super::rect::Rect;
use super::split::split_tree_insert_at_edge;
use super::{PaneLayout, SignedPos, SignedRect, SplitPath, compute_tiled};

/// Share of the workspace width/height a fresh floating pane covers (percent).
const DEFAULT_SIZE_PERCENT: u32 = 70;
/// Diagonal offset added per previously opened floating pane in the cascade.
const CASCADE_STEP: u16 = 2;
/// Width (cells) of the pointer's outer workspace-edge band for workspace-edge docking.
pub const DOCK_SNAP: u16 = 1;

/// Fixed deterministic tie order for workspace-edge candidates equidistant from the pointer.
const WORKSPACE_EDGE_ORDER: [Edge; 4] = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];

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

/// Effective outer `(w, h)` of a floating pane for `workspace`, clamped to `min_outer` and the
/// workspace.
fn effective_floating_size(
    fp: &FloatingPane,
    workspace: Rect,
    min_outer: (u16, u16),
) -> (u16, u16) {
    let min_w = min_outer.0.min(workspace.w).max(1);
    let min_h = min_outer.1.min(workspace.h).max(1);
    (
        fp.w.clamp(min_w, workspace.w),
        fp.h.clamp(min_h, workspace.h),
    )
}

/// Full signed screen-space outer frame of a floating pane.
///
/// The size is clamped to `min_outer` and the workspace, but the position is not clamped:
/// `fp.x`/`fp.y` are workspace-relative signed offsets and may place the frame partially or fully
/// outside `workspace`. Returns an empty frame when `workspace` is empty.
pub fn floating_frame(fp: &FloatingPane, workspace: Rect, min_outer: (u16, u16)) -> SignedRect {
    if workspace.is_empty() {
        return SignedRect::new(i32::from(workspace.x), i32::from(workspace.y), 0, 0);
    }
    let (w, h) = effective_floating_size(fp, workspace, min_outer);
    let x = i32::from(workspace.x).saturating_add(fp.x);
    let y = i32::from(workspace.y).saturating_add(fp.y);
    SignedRect::new(x, y, w, h)
}

/// Clamps a floating pane's workspace-relative position back inside the workspace.
///
/// The effective size is computed like [`floating_frame`]; the returned `(x, y)` are
/// workspace-relative and clamp `fp.x`/`fp.y` into `0..=max_rel`, bringing partially or fully
/// offscreen panes inside near their nearest edge. Panes already inside are unchanged. Returns
/// `(0, 0)` for an empty workspace.
pub fn restore_floating_position(
    fp: &FloatingPane,
    workspace: Rect,
    min_outer: (u16, u16),
) -> (i32, i32) {
    if workspace.is_empty() {
        return (0, 0);
    }
    let (w, h) = effective_floating_size(fp, workspace, min_outer);
    let max_rel_x = i32::from(workspace.w.saturating_sub(w));
    let max_rel_y = i32::from(workspace.h.saturating_sub(h));
    (fp.x.clamp(0, max_rel_x), fp.y.clamp(0, max_rel_y))
}

/// Whether a floating pane's frame has no intersection with `workspace`.
///
/// Touching the workspace boundary counts as outside. An empty workspace returns `false`.
pub fn floating_is_fully_outside(
    fp: &FloatingPane,
    workspace: Rect,
    min_outer: (u16, u16),
) -> bool {
    if workspace.is_empty() {
        return false;
    }
    !floating_frame(fp, workspace, min_outer).intersects_rect(workspace)
}

/// Where a floating pane lands when released: on a workspace edge or beside a tiled pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockPlacement {
    WorkspaceEdge(Edge),
    PaneEdge { pane: PaneId, edge: Edge },
}

impl DockPlacement {
    /// Edge representing this placement in [`DockPreview`](crate::layout::DockPreview) payloads.
    pub fn edge(self) -> Edge {
        match self {
            Self::WorkspaceEdge(edge) | Self::PaneEdge { edge, .. } => edge,
        }
    }
}

/// Resolved docking candidate: its destination and the exact simulated post-dock geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDock {
    pub placement: DockPlacement,
    pub preview: DockPreviewLayout,
}

/// Whether `pointer` lies in the outer [`DOCK_SNAP`]-cell band of `edge` of `workspace`.
///
/// Points outside the workspace on the edge's side count as well, so dragging past a boundary
/// keeps that edge selected.
pub fn pointer_at_workspace_edge(workspace: Rect, pointer: SignedPos, edge: Edge) -> bool {
    if workspace.is_empty() {
        return false;
    }
    let x = i32::from(workspace.x);
    let y = i32::from(workspace.y);
    let right = i32::from(workspace.right());
    let bottom = i32::from(workspace.bottom());
    let snap = i32::from(DOCK_SNAP);
    match edge {
        Edge::Left => pointer.x < x.saturating_add(snap),
        Edge::Right => pointer.x >= right.saturating_sub(snap),
        Edge::Top => pointer.y < y.saturating_add(snap),
        Edge::Bottom => pointer.y >= bottom.saturating_sub(snap),
    }
}

/// Whether a `pointer` lies within the unsigned `target` rectangle.
fn rect_contains_signed(target: Rect, pointer: SignedPos) -> bool {
    !target.is_empty()
        && pointer.x >= i32::from(target.x)
        && pointer.x < i32::from(target.right())
        && pointer.y >= i32::from(target.y)
        && pointer.y < i32::from(target.bottom())
}

/// Candidate dock edges for `pointer` inside `target`, ordered primary then secondary.
///
/// The quadrant is computed on doubled, aspect-normalized coordinates so wide or tall panes
/// still split along the axis nearest the cursor: `dx2 = 2*col + 1 - (2*x + w)`,
/// `dy2 = 2*row + 1 - (2*y + h)`. Horizontal dominates when `|dx2| * h >= |dy2| * w`.
/// An exact pane-center pointer defaults to [`Edge::Left`] then [`Edge::Top`].
pub fn pane_drop_edges(target: Rect, pointer: SignedPos) -> [Edge; 2] {
    if target.is_empty() {
        return [Edge::Left, Edge::Top];
    }
    let x = i64::from(target.x);
    let y = i64::from(target.y);
    let w = i64::from(target.w);
    let h = i64::from(target.h);
    let dx2 = 2 * i64::from(pointer.x) + 1 - (2 * x + w);
    let dy2 = 2 * i64::from(pointer.y) + 1 - (2 * y + h);
    let horizontal = dx2.abs().saturating_mul(h) >= dy2.abs().saturating_mul(w);
    if horizontal {
        let primary = if dx2 > 0 { Edge::Right } else { Edge::Left };
        let secondary = if dy2 <= 0 { Edge::Top } else { Edge::Bottom };
        [primary, secondary]
    } else {
        let primary = if dy2 > 0 { Edge::Bottom } else { Edge::Top };
        let secondary = if dx2 > 0 { Edge::Right } else { Edge::Left };
        [primary, secondary]
    }
}

/// Simulated post-dock tiled geometry: the destination rect of the incoming pane and the final
/// layout of the tab's existing tiled panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockPreviewLayout {
    pub rect: Rect,
    pub panes: Vec<PaneLayout>,
}

/// Fresh pane id not present in `root`, used as the simulated incoming pane in previews.
fn preview_sentinel(root: &SplitNode) -> Option<PaneId> {
    let mut used = Vec::new();
    root.pane_ids(&mut used);
    if !used.contains(&0) {
        Some(0)
    } else {
        used.iter().copied().max().unwrap_or(0).checked_add(1)
    }
}

fn preview_from_tree(
    simulated: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    sentinel: PaneId,
) -> Option<DockPreviewLayout> {
    let mut layout_panes = Vec::new();
    let mut dividers = Vec::new();
    compute_tiled(
        simulated,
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
    let sentinel = preview_sentinel(root)?;
    let mut simulated = root.clone();
    if !split_tree_insert_at_edge(&mut simulated, sentinel, edge) {
        return None;
    }
    preview_from_tree(&simulated, workspace, min_outer, sentinel)
}

/// Lays out the tiled tree as it will look after splitting `target` at `edge` for a new pane.
///
/// Simulates the same leaf split at [`crate::model::RATIO_EVEN`] that
/// [`crate::model::ops::tile_back_at_pane`] performs, so the returned destination rect and the
/// existing panes' post-dock geometry match the real post-drop layout exactly.
pub fn dock_preview_at_pane(
    root: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    target: PaneId,
    edge: Edge,
) -> Option<DockPreviewLayout> {
    if workspace.is_empty() {
        return None;
    }
    let sentinel = preview_sentinel(root)?;
    let mut simulated = root.clone();
    if !split_leaf_at_edge(&mut simulated, target, sentinel, edge) {
        return None;
    }
    preview_from_tree(&simulated, workspace, min_outer, sentinel)
}

/// Distance from `pointer` to the boundary cell of `edge` on `workspace`.
fn workspace_edge_distance(workspace: Rect, pointer: SignedPos, edge: Edge) -> i64 {
    let boundary = match edge {
        Edge::Left => i64::from(workspace.x),
        Edge::Right => i64::from(workspace.right().saturating_sub(1)),
        Edge::Top => i64::from(workspace.y),
        Edge::Bottom => i64::from(workspace.bottom().saturating_sub(1)),
    };
    let pointer_axis = match edge {
        Edge::Left | Edge::Right => i64::from(pointer.x),
        Edge::Top | Edge::Bottom => i64::from(pointer.y),
    };
    (pointer_axis - boundary).abs()
}

/// Whether a pane-relative preview keeps every resulting pane non-empty and at least the
/// effective minimum outer size, and retains every existing tiled pane.
fn pane_preview_is_valid(
    root: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    preview: &DockPreviewLayout,
) -> bool {
    let min_w = min_outer.0.min(workspace.w);
    let min_h = min_outer.1.min(workspace.h);
    let fits = |rect: Rect| !rect.is_empty() && rect.w >= min_w && rect.h >= min_h;
    if !fits(preview.rect) || !preview.panes.iter().all(|pane| fits(pane.outer)) {
        return false;
    }
    let mut existing = Vec::new();
    root.pane_ids(&mut existing);
    existing
        .iter()
        .all(|id| preview.panes.iter().any(|pane| pane.pane == *id))
}

/// Resolves the docking destination for a dragged floating pane at `pointer`.
///
/// Callers gate docking on a held modifier and prior drag motion. `pointer` is signed (normalized
/// from wire coordinates with [`SignedPos::from_wire`]) and may lie outside the workspace.
///
/// Workspace edges are checked first: every edge whose outer [`DOCK_SNAP`]-cell pointer band
/// contains the pointer (including pointers outside the workspace on that side) is tried nearest
/// boundary first with the fixed Left, Right, Top, Bottom tie order, so the outer band and
/// outside positions always win over pane splits; workspace-edge placement keeps the permissive
/// root-wrap behavior. Only when no workspace-edge candidate applies does a pointer over a tiled
/// pane target that pane: its [`pane_drop_edges`] are tried in order (primary then secondary) and
/// pane-relative placement rejects layouts where the incoming or any existing pane would be empty
/// or below the effective minimum size. No floating-frame proximity is required for either.
pub fn resolve_dock(
    root: &SplitNode,
    workspace: Rect,
    min_outer: (u16, u16),
    pointer: SignedPos,
    tiled: &[(PaneId, Rect)],
) -> Option<ResolvedDock> {
    if workspace.is_empty() {
        return None;
    }
    let mut candidates = Vec::new();
    for (index, edge) in WORKSPACE_EDGE_ORDER.into_iter().enumerate() {
        if pointer_at_workspace_edge(workspace, pointer, edge) {
            candidates.push((
                workspace_edge_distance(workspace, pointer, edge),
                index,
                edge,
            ));
        }
    }
    candidates.sort_by_key(|(distance, index, _)| (*distance, *index));
    for (_, _, edge) in candidates {
        let Some(preview) = dock_preview_layout(root, workspace, min_outer, edge) else {
            continue;
        };
        return Some(ResolvedDock {
            placement: DockPlacement::WorkspaceEdge(edge),
            preview,
        });
    }
    if let Some((target, target_rect)) = tiled
        .iter()
        .copied()
        .find(|(_, rect)| rect_contains_signed(*rect, pointer))
    {
        for edge in pane_drop_edges(target_rect, pointer) {
            let Some(preview) = dock_preview_at_pane(root, workspace, min_outer, target, edge)
            else {
                continue;
            };
            if !pane_preview_is_valid(root, workspace, min_outer, &preview) {
                continue;
            }
            return Some(ResolvedDock {
                placement: DockPlacement::PaneEdge { pane: target, edge },
                preview,
            });
        }
    }
    None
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
    use crate::model::{Axis, RATIO_EVEN};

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

    fn tiled_layout(root: &SplitNode, workspace: Rect, min_outer: (u16, u16)) -> Vec<PaneLayout> {
        let mut panes = Vec::new();
        let mut dividers = Vec::new();
        compute_tiled(
            root,
            workspace,
            min_outer,
            &mut SplitPath::default(),
            &mut panes,
            &mut dividers,
        );
        panes
    }

    fn tiled_pairs(
        root: &SplitNode,
        workspace: Rect,
        min_outer: (u16, u16),
    ) -> Vec<(PaneId, Rect)> {
        tiled_layout(root, workspace, min_outer)
            .into_iter()
            .map(|pane| (pane.pane, pane.outer))
            .collect()
    }

    #[test]
    fn floating_frame_keeps_signed_position_unclamped_and_clamps_size() {
        let ws = Rect::new(10, 2, 80, 20);
        let fp = |x: i32, y: i32, w: u16, h: u16| FloatingPane {
            pane: 1,
            x,
            y,
            w,
            h,
            z: 1,
            minimized: false,
        };
        // Negative workspace-relative x yields a signed screen-space origin left of the workspace.
        let off_left = floating_frame(&fp(-20, 30, 10, 5), ws, MIN);
        assert_eq!(off_left, SignedRect::new(-10, 32, 22, 7));
        assert!(!off_left.intersects_rect(ws));
        // Interior panes keep their frame inside the workspace.
        assert_eq!(
            floating_frame(&fp(5, 4, 30, 10), ws, MIN),
            SignedRect::new(15, 6, 30, 10)
        );
        // Oversized panes clamp to the workspace size.
        assert_eq!(
            floating_frame(&fp(0, 0, 500, 500), ws, MIN),
            SignedRect::new(10, 2, 80, 20)
        );
        // Empty workspaces produce an empty frame at the workspace origin.
        let empty = floating_frame(&fp(3, 4, 10, 5), Rect::new(3, 4, 0, 10), MIN);
        assert_eq!(empty, SignedRect::new(3, 4, 0, 0));
        assert!(empty.is_empty());
    }

    #[test]
    fn restore_floating_position_clamps_offscreen_axes_and_no_ops_inside() {
        let ws = Rect::new(10, 2, 80, 20);
        let fp = |x: i32, y: i32, w: u16, h: u16| FloatingPane {
            pane: 1,
            x,
            y,
            w,
            h,
            z: 1,
            minimized: false,
        };
        // 30x10 inside an 80x20 workspace: max relative offsets are (50, 10).
        assert_eq!(
            restore_floating_position(&fp(5, 4, 30, 10), ws, MIN),
            (5, 4)
        );
        assert_eq!(
            restore_floating_position(&fp(0, 0, 30, 10), ws, MIN),
            (0, 0)
        );
        assert_eq!(
            restore_floating_position(&fp(50, 10, 30, 10), ws, MIN),
            (50, 10)
        );
        // Offscreen left/top clamp to zero; offscreen right/bottom clamp to the far edge.
        assert_eq!(
            restore_floating_position(&fp(-10, 4, 30, 10), ws, MIN),
            (0, 4)
        );
        assert_eq!(
            restore_floating_position(&fp(5, -3, 30, 10), ws, MIN),
            (5, 0)
        );
        assert_eq!(
            restore_floating_position(&fp(70, 4, 30, 10), ws, MIN),
            (50, 4)
        );
        assert_eq!(
            restore_floating_position(&fp(5, 25, 30, 10), ws, MIN),
            (5, 10)
        );
        assert_eq!(
            restore_floating_position(&fp(-100, 999, 30, 10), ws, MIN),
            (0, 10)
        );
        // Effective size clamps up to min_outer before computing the maximum offsets.
        assert_eq!(
            restore_floating_position(&fp(60, 20, 5, 2), ws, MIN),
            (58, 13)
        );
        // Empty workspace returns the origin.
        assert_eq!(
            restore_floating_position(&fp(5, 5, 10, 5), Rect::new(0, 0, 0, 0), MIN),
            (0, 0)
        );
    }

    #[test]
    fn floating_is_fully_outside_is_true_only_for_zero_intersection() {
        let ws = Rect::new(10, 2, 80, 20);
        let fp = |x: i32, y: i32| FloatingPane {
            pane: 1,
            x,
            y,
            w: 30,
            h: 10,
            z: 1,
            minimized: false,
        };
        assert!(!floating_is_fully_outside(&fp(5, 4), ws, MIN));
        // Fully past the left edge (no overlap).
        assert!(floating_is_fully_outside(&fp(-31, 4), ws, MIN));
        // Touching the left boundary counts as outside; one cell of overlap does not.
        // Frame x = 10 + fp.x; right = x + 30 = 10 requires fp.x = -30.
        assert!(floating_is_fully_outside(&fp(-30, 4), ws, MIN));
        assert!(!floating_is_fully_outside(&fp(-29, 4), ws, MIN));
        // Right side: workspace right is 90; frame left touching 90 counts as outside.
        assert!(floating_is_fully_outside(&fp(80, 4), ws, MIN));
        assert!(!floating_is_fully_outside(&fp(79, 4), ws, MIN));
        // Aligned flush with the right boundary is still inside.
        assert!(!floating_is_fully_outside(&fp(50, 4), ws, MIN));
        // Top/bottom sides.
        assert!(floating_is_fully_outside(&fp(5, -15), ws, MIN));
        assert!(!floating_is_fully_outside(&fp(5, -9), ws, MIN));
        assert!(floating_is_fully_outside(&fp(5, 20), ws, MIN));
        assert!(!floating_is_fully_outside(&fp(5, 19), ws, MIN));
        // Empty workspace never reports fully outside.
        assert!(!floating_is_fully_outside(
            &fp(100, 100),
            Rect::new(0, 0, 0, 0),
            MIN
        ));
    }

    #[test]
    fn pointer_at_workspace_edge_uses_one_cell_band_including_outside() {
        let ws = Rect::new(10, 5, 20, 10);
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(10, 10),
            Edge::Left
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(0, 10),
            Edge::Left
        ));
        assert!(!pointer_at_workspace_edge(
            ws,
            SignedPos::new(11, 10),
            Edge::Left
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(29, 10),
            Edge::Right
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(500, 10),
            Edge::Right
        ));
        assert!(!pointer_at_workspace_edge(
            ws,
            SignedPos::new(28, 10),
            Edge::Right
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 5),
            Edge::Top
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 0),
            Edge::Top
        ));
        assert!(!pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 6),
            Edge::Top
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 14),
            Edge::Bottom
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 99),
            Edge::Bottom
        ));
        assert!(!pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, 13),
            Edge::Bottom
        ));
        // Negative/outside positions still match the edge on their side.
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(-1, 10),
            Edge::Left
        ));
        assert!(pointer_at_workspace_edge(
            ws,
            SignedPos::new(20, -1),
            Edge::Top
        ));
        assert!(!pointer_at_workspace_edge(
            Rect::new(0, 0, 0, 0),
            SignedPos::new(0, 0),
            Edge::Left
        ));
    }

    #[test]
    fn pane_drop_edges_use_aspect_normalized_quadrants_and_center_default() {
        let wide = Rect::new(0, 0, 20, 10);
        // Upper-left area: left primary, top secondary.
        assert_eq!(
            pane_drop_edges(wide, SignedPos::new(2, 2)),
            [Edge::Left, Edge::Top]
        );
        // Lower-right area: right primary, bottom secondary.
        assert_eq!(
            pane_drop_edges(wide, SignedPos::new(18, 7)),
            [Edge::Right, Edge::Bottom]
        );
        // Top-center area: top primary, right secondary.
        assert_eq!(
            pane_drop_edges(wide, SignedPos::new(10, 1)),
            [Edge::Top, Edge::Right]
        );
        // Bottom-center-left area: bottom primary, left secondary.
        assert_eq!(
            pane_drop_edges(wide, SignedPos::new(9, 8)),
            [Edge::Bottom, Edge::Left]
        );
        // Aspect ratio normalization: a wide pane's top edge wins near the top center, while a
        // very wide point near the right edge switches to right; a tall pane mirrors this.
        let very_wide = Rect::new(0, 0, 40, 10);
        assert_eq!(
            pane_drop_edges(very_wide, SignedPos::new(30, 1)),
            [Edge::Top, Edge::Right]
        );
        assert_eq!(
            pane_drop_edges(very_wide, SignedPos::new(38, 1)),
            [Edge::Right, Edge::Top]
        );
        let tall = Rect::new(0, 0, 10, 40);
        assert_eq!(
            pane_drop_edges(tall, SignedPos::new(1, 19)),
            [Edge::Left, Edge::Top]
        );
        // Exact center of an odd-sized pane defaults to Left then Top.
        let odd = Rect::new(0, 0, 5, 5);
        assert_eq!(
            pane_drop_edges(odd, SignedPos::new(2, 2)),
            [Edge::Left, Edge::Top]
        );
        assert_eq!(
            pane_drop_edges(Rect::new(0, 0, 0, 0), SignedPos::new(0, 0)),
            [Edge::Left, Edge::Top]
        );
    }

    #[test]
    fn resolve_dock_pane_target_switches_side_with_interior_pointer() {
        let ws = Rect::new(0, 0, 100, 30);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Strictly interior pointer over the only pane resolves a PaneEdge by pointer quadrant.
        let mid = resolve_dock(&root, ws, MIN, SignedPos::new(40, 15), &tiled)
            .expect("pointer over the pane targets it");
        assert_eq!(
            mid.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Left
            }
        );

        // Interior pointers near each side select Left, Top, Bottom and Right.
        let left = resolve_dock(&root, ws, MIN, SignedPos::new(1, 15), &tiled)
            .expect("left side resolves left");
        assert_eq!(
            left.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Left
            }
        );
        let top = resolve_dock(&root, ws, MIN, SignedPos::new(50, 1), &tiled)
            .expect("top-center resolves top");
        assert_eq!(
            top.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Top
            }
        );
        let bottom = resolve_dock(&root, ws, MIN, SignedPos::new(50, 28), &tiled)
            .expect("bottom-center resolves bottom");
        assert_eq!(
            bottom.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Bottom
            }
        );
        let right = resolve_dock(&root, ws, MIN, SignedPos::new(98, 15), &tiled)
            .expect("right side resolves right");
        assert_eq!(
            right.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Right
            }
        );
        assert_eq!(
            top.preview,
            dock_preview_at_pane(&root, ws, MIN, 1, Edge::Top).expect("top preview")
        );
    }

    #[test]
    fn resolve_dock_pane_sides_ignore_frame_proximity() {
        let ws = Rect::new(0, 0, 50, 30);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // All four aspect-normalized interior pointer quadrants resolve without any frame.
        for (pointer, edge) in [
            (SignedPos::new(5, 5), Edge::Left),
            (SignedPos::new(45, 5), Edge::Right),
            (SignedPos::new(5, 25), Edge::Left),
            (SignedPos::new(45, 25), Edge::Right),
        ] {
            let resolved = resolve_dock(&root, ws, MIN, pointer, &tiled).unwrap_or_else(|| {
                panic!("quadrant pointer ({}, {}) resolves", pointer.x, pointer.y)
            });
            assert_eq!(
                resolved.placement,
                DockPlacement::PaneEdge { pane: 1, edge }
            );
        }
        let cases = [
            (
                SignedPos::new(5, 15),
                Edge::Left,
                Rect::new(0, 0, 25, 30),
                Rect::new(25, 0, 25, 30),
            ),
            (
                SignedPos::new(25, 3),
                Edge::Top,
                Rect::new(0, 0, 50, 15),
                Rect::new(0, 15, 50, 15),
            ),
            (
                SignedPos::new(45, 15),
                Edge::Right,
                Rect::new(25, 0, 25, 30),
                Rect::new(0, 0, 25, 30),
            ),
            (
                SignedPos::new(25, 27),
                Edge::Bottom,
                Rect::new(0, 15, 50, 15),
                Rect::new(0, 0, 50, 15),
            ),
        ];
        for (pointer, edge, rect, existing) in cases {
            let resolved = resolve_dock(&root, ws, MIN, pointer, &tiled)
                .unwrap_or_else(|| panic!("{edge:?} side resolves regardless of frame position"));
            assert_eq!(
                resolved.placement,
                DockPlacement::PaneEdge { pane: 1, edge }
            );
            assert_eq!(
                resolved.preview,
                DockPreviewLayout {
                    rect,
                    panes: vec![preview_pane_layout(1, existing)],
                }
            );
            assert_eq!(
                resolved.preview,
                dock_preview_at_pane(&root, ws, MIN, 1, edge).expect("simulated preview")
            );
        }
    }

    #[test]
    fn resolve_dock_pane_split_restores_two_by_two_slot_and_matches_ops() {
        let ws = Rect::new(0, 0, 100, 30);
        let right_column = SplitNode::Split {
            axis: Axis::Vertical,
            ratio: RATIO_EVEN,
            first: Box::new(SplitNode::leaf(2)),
            second: Box::new(SplitNode::leaf(4)),
        };
        let remaining = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: RATIO_EVEN,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(right_column),
        };
        let tiled = tiled_pairs(&remaining, ws, MIN);
        assert_eq!(
            tiled,
            vec![
                (1, Rect::new(0, 0, 50, 30)),
                (2, Rect::new(50, 0, 50, 15)),
                (4, Rect::new(50, 15, 50, 15)),
            ]
        );

        // Upper area of the remaining full-height column previews Top of pane 1.
        let top =
            resolve_dock(&remaining, ws, MIN, SignedPos::new(10, 5), &tiled).expect("top preview");
        assert_eq!(
            top.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Top
            }
        );
        assert_eq!(top.preview.rect, Rect::new(0, 0, 50, 15));

        // Lower area of the same pane previews Bottom.
        let bottom = resolve_dock(&remaining, ws, MIN, SignedPos::new(10, 25), &tiled)
            .expect("bottom preview");
        assert_eq!(
            bottom.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Bottom
            }
        );
        assert_eq!(bottom.preview.rect, Rect::new(0, 15, 50, 15));

        // Applying the real pane-relative tile-back produces exactly the previewed layout.
        let mut tab = crate::model::Tab {
            id: 1,
            title: None,
            root: remaining,
            floating: vec![crate::model::FloatingPane {
                pane: 3,
                x: 0,
                y: 20,
                w: 30,
                h: 10,
                z: 1,
                minimized: false,
            }],
            panes: std::collections::BTreeMap::new(),
            active_pane: Some(3),
        };
        assert!(crate::model::ops::tile_back_at_pane(
            &mut tab,
            3,
            1,
            Edge::Bottom
        ));
        assert!(tab.floating.is_empty());
        assert_eq!(tab.active_pane, Some(3));
        let actual = tiled_layout(&tab.root, ws, MIN);
        assert_eq!(
            actual.iter().map(|pane| pane.pane).collect::<Vec<_>>(),
            vec![1, 3, 2, 4]
        );
        assert_eq!(
            actual
                .iter()
                .find(|pane| pane.pane == 3)
                .map(|pane| pane.outer),
            Some(bottom.preview.rect)
        );
        let expected_existing: Vec<PaneLayout> =
            actual.into_iter().filter(|pane| pane.pane != 3).collect();
        assert_eq!(bottom.preview.panes, expected_existing);
    }

    #[test]
    fn resolve_dock_falls_back_to_secondary_edge_on_min_size_failure() {
        let ws = Rect::new(0, 0, 60, 30);
        let root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: RATIO_EVEN,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let tiled = tiled_pairs(&root, ws, MIN);
        assert_eq!(
            tiled,
            vec![(1, Rect::new(0, 0, 30, 30)), (2, Rect::new(30, 0, 30, 30)),]
        );
        // Pointer over the upper-left of the narrow left pane: primary Left needs 44 columns of
        // minimum width in the 60-column workspace, so the resulting halves shrink to 15 (below
        // MIN width 22); the eligible secondary Top splits the pane vertically and stays valid.
        let resolved = resolve_dock(&root, ws, MIN, SignedPos::new(2, 2), &tiled)
            .expect("secondary top is valid");
        assert_eq!(
            resolved.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Top
            }
        );
        assert_eq!(resolved.preview.rect, Rect::new(0, 0, 30, 15));
        assert_eq!(
            resolved.preview.panes,
            vec![
                preview_pane_layout(1, Rect::new(0, 15, 30, 15)),
                preview_pane_layout(2, Rect::new(30, 0, 30, 30)),
            ]
        );
    }

    fn preview_pane_layout(pane: PaneId, outer: Rect) -> PaneLayout {
        PaneLayout {
            pane,
            outer,
            content: outer.shrink(1),
            frame: None,
            floating: false,
            z: 0,
            buttons: None,
        }
    }

    #[test]
    fn resolve_dock_invalid_pane_splits_fall_back_or_return_none() {
        let ws = Rect::new(0, 0, 40, 12);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Pointer away from workspace bands: primary Left (20-wide halves) and secondary Top
        // (6-high halves) are both below the effective minimum, so no docking is offered.
        assert_eq!(
            resolve_dock(&root, ws, MIN, SignedPos::new(5, 2), &tiled),
            None
        );
        // Pointer at the workspace corner is still in the left/top band, so the workspace-edge
        // fallback succeeds (permissive, no min-size rejection).
        let fallback =
            resolve_dock(&root, ws, MIN, SignedPos::new(0, 0), &tiled).expect("workspace fallback");
        assert_eq!(fallback.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        assert_eq!(
            fallback.preview,
            dock_preview_layout(&root, ws, MIN, Edge::Left).expect("workspace preview")
        );
    }

    #[test]
    fn resolve_dock_workspace_edge_band_beats_pane_split() {
        let ws = Rect::new(0, 0, 60, 30);
        let root = SplitNode::Split {
            axis: Axis::Horizontal,
            ratio: RATIO_EVEN,
            first: Box::new(SplitNode::leaf(1)),
            second: Box::new(SplitNode::leaf(2)),
        };
        let tiled = tiled_pairs(&root, ws, MIN);
        assert_eq!(
            tiled,
            vec![(1, Rect::new(0, 0, 30, 30)), (2, Rect::new(30, 0, 30, 30)),]
        );
        // Pointer in the left outer band over pane 1: the workspace edge wins before any pane
        // split is considered, even where a pane-relative split would be valid.
        let resolved = resolve_dock(&root, ws, MIN, SignedPos::new(0, 5), &tiled)
            .expect("workspace edge wins over the pane target");
        assert_eq!(resolved.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        assert_eq!(
            resolved.preview,
            dock_preview_layout(&root, ws, MIN, Edge::Left).expect("workspace preview")
        );
        assert_eq!(resolved.preview.rect, Rect::new(0, 0, 30, 30));
        // A strictly interior pointer just past the band still resolves the pane split.
        let pane = resolve_dock(&root, ws, MIN, SignedPos::new(1, 5), &tiled)
            .expect("interior pointer resolves the pane split");
        assert_eq!(
            pane.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Top
            }
        );
    }

    #[test]
    fn resolve_dock_workspace_edge_band_ignores_frame_proximity() {
        // Small workspace whose pane splits are all below the minimum size, so only the
        // permissive workspace-edge fallback can apply.
        let ws = Rect::new(0, 0, 40, 12);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Pointer in the left band resolves the workspace edge regardless of the floating frame.
        let resolved = resolve_dock(&root, ws, MIN, SignedPos::new(0, 5), &tiled)
            .expect("left band falls back to the left workspace edge");
        assert_eq!(resolved.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        assert_eq!(
            resolved.preview,
            dock_preview_layout(&root, ws, MIN, Edge::Left).expect("workspace preview")
        );
        // Pointer in the workspace interior away from every band still offers no dock.
        assert_eq!(
            resolve_dock(&root, ws, MIN, SignedPos::new(20, 6), &tiled),
            None
        );
    }

    #[test]
    fn resolve_dock_workspace_edges_sort_by_pointer_distance_then_fixed_order() {
        let ws = Rect::new(10, 10, 20, 10);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Both top and left are in the outer band; the pointer row is exactly on the top boundary
        // (distance 0) while the left boundary is one cell away (distance 1).
        let top =
            resolve_dock(&root, ws, MIN, SignedPos::new(9, 10), &tiled).expect("top is nearer");
        assert_eq!(top.placement, DockPlacement::WorkspaceEdge(Edge::Top));
        // Mirrored: left is on the boundary and top is one cell away.
        let left =
            resolve_dock(&root, ws, MIN, SignedPos::new(10, 9), &tiled).expect("left is nearer");
        assert_eq!(left.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        // Equal distance tie resolves by the fixed Left, Right, Top, Bottom order.
        let tie =
            resolve_dock(&root, ws, MIN, SignedPos::new(9, 9), &tiled).expect("tie picks left");
        assert_eq!(tie.placement, DockPlacement::WorkspaceEdge(Edge::Left));
    }

    #[test]
    fn resolve_dock_workspace_edge_preview_matches_dock_preview_layout() {
        let ws = Rect::new(20, 2, 80, 27);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Pointer outside the workspace on the left side.
        let resolved = resolve_dock(&root, ws, MIN, SignedPos::new(19, 10), &tiled)
            .expect("left workspace edge");
        assert_eq!(resolved.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        assert_eq!(
            Some(&resolved.preview),
            dock_preview_layout(&root, ws, MIN, Edge::Left).as_ref()
        );
        assert_eq!(resolved.preview.rect, Rect::new(20, 2, 40, 27));
    }

    #[test]
    fn resolve_dock_handles_empty_root_and_empty_workspace() {
        let ws = Rect::new(0, 0, 40, 12);
        let resolved = resolve_dock(&SplitNode::Empty, ws, MIN, SignedPos::new(0, 5), &[])
            .expect("workspace edge still previews with an empty root");
        assert_eq!(resolved.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        assert_eq!(resolved.preview.rect, ws);
        assert!(resolved.preview.panes.is_empty());
        let right = resolve_dock(&SplitNode::Empty, ws, MIN, SignedPos::new(39, 5), &[])
            .expect("right workspace edge with an empty root");
        assert_eq!(right.placement, DockPlacement::WorkspaceEdge(Edge::Right));
        assert_eq!(right.preview.rect, ws);
        assert!(right.preview.panes.is_empty());
        assert_eq!(
            resolve_dock(
                &SplitNode::Empty,
                Rect::new(0, 0, 0, 0),
                MIN,
                SignedPos::new(0, 0),
                &[]
            ),
            None
        );
    }

    #[test]
    fn resolve_dock_right_edge_reachable_at_last_workspace_column_over_tiled_pane() {
        let ws = Rect::new(0, 0, 100, 30);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Last workspace column is inside the right outer band even over the tiled pane.
        let resolved = resolve_dock(&root, ws, MIN, SignedPos::new(99, 15), &tiled)
            .expect("right workspace edge");
        assert_eq!(
            resolved.placement,
            DockPlacement::WorkspaceEdge(Edge::Right)
        );
        assert_eq!(
            resolved.preview,
            dock_preview_layout(&root, ws, MIN, Edge::Right).expect("right preview")
        );
        assert_eq!(resolved.preview.rect, Rect::new(50, 0, 50, 30));
    }

    #[test]
    fn resolve_dock_signed_outside_and_wrapped_wire_pointers_select_workspace_edges() {
        let ws = Rect::new(10, 2, 80, 20);
        let root = SplitNode::leaf(1);
        let tiled = tiled_pairs(&root, ws, MIN);
        // Wrapped negative wire coordinates map to the left/top workspace edges.
        let left = resolve_dock(&root, ws, MIN, SignedPos::from_wire(65535, 10), &tiled)
            .expect("wrapped negative column selects left edge");
        assert_eq!(left.placement, DockPlacement::WorkspaceEdge(Edge::Left));
        let top = resolve_dock(&root, ws, MIN, SignedPos::from_wire(20, 65535), &tiled)
            .expect("wrapped negative row selects top edge");
        assert_eq!(top.placement, DockPlacement::WorkspaceEdge(Edge::Top));
        // Explicit negative coordinates outside the workspace select the nearest side.
        let outside_left = resolve_dock(&root, ws, MIN, SignedPos::new(-5, 10), &tiled)
            .expect("outside left selects left edge");
        assert_eq!(
            outside_left.placement,
            DockPlacement::WorkspaceEdge(Edge::Left)
        );
        let outside_top = resolve_dock(&root, ws, MIN, SignedPos::new(20, -5), &tiled)
            .expect("outside top selects top edge");
        assert_eq!(
            outside_top.placement,
            DockPlacement::WorkspaceEdge(Edge::Top)
        );
        // Outside right/bottom coordinates select their edges.
        let outside_right = resolve_dock(&root, ws, MIN, SignedPos::new(200, 10), &tiled)
            .expect("outside right selects right edge");
        assert_eq!(
            outside_right.placement,
            DockPlacement::WorkspaceEdge(Edge::Right)
        );
        let outside_bottom = resolve_dock(&root, ws, MIN, SignedPos::new(20, 200), &tiled)
            .expect("outside bottom selects bottom edge");
        assert_eq!(
            outside_bottom.placement,
            DockPlacement::WorkspaceEdge(Edge::Bottom)
        );
        // Strictly interior pointer selects the pane split.
        let interior = resolve_dock(&root, ws, MIN, SignedPos::new(20, 12), &tiled)
            .expect("interior pointer selects pane split");
        assert_eq!(
            interior.placement,
            DockPlacement::PaneEdge {
                pane: 1,
                edge: Edge::Left
            }
        );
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
