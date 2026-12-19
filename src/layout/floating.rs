//! Floating pane geometry helpers (used by floating panes in M3 and tested now).

use super::rect::Rect;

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
    let step = u16::try_from(index.saturating_mul(2)).unwrap_or(u16::MAX);
    let dx = step.min(max_dx);
    let dy = step.min(max_dy);
    Rect::new(
        bounds.x.saturating_add(dx),
        bounds.y.saturating_add(dy),
        w,
        h,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
