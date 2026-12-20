//! Context-menu placement: opens at the click point, flipping or clamping at screen edges.

use crate::model::Pos;

use super::rect::Rect;

const MENU_EDGE_OFFSET: u16 = 1;

/// Places a menu of `size` cells at `anchor` inside `screen`.
///
/// The menu's top-left corner sits at the click point when it fits. When it would overflow the
/// right or bottom edge, its right/bottom edge is aligned to the click instead, and the result
/// is always clamped fully inside `screen` (with the size itself clamped to the screen).
pub fn place_menu_at(anchor: Pos, size: (u16, u16), screen: Rect) -> Rect {
    if screen.is_empty() {
        return Rect::new(screen.x, screen.y, 0, 0);
    }
    let w = size.0.min(screen.w);
    let h = size.1.min(screen.h);
    if w == 0 || h == 0 {
        return Rect::new(screen.x, screen.y, w, h);
    }

    let max_x = screen.right().saturating_sub(w).max(screen.x);
    let max_y = screen.bottom().saturating_sub(h).max(screen.y);
    let right = u32::from(screen.right());
    let bottom = u32::from(screen.bottom());

    let x = if u32::from(anchor.x) + u32::from(w) <= right {
        anchor.x
    } else {
        anchor.x.saturating_sub(w.saturating_sub(MENU_EDGE_OFFSET))
    };
    let y = if u32::from(anchor.y) + u32::from(h) <= bottom {
        anchor.y
    } else {
        anchor.y.saturating_sub(h.saturating_sub(MENU_EDGE_OFFSET))
    };

    Rect::new(x.clamp(screen.x, max_x), y.clamp(screen.y, max_y), w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_at_the_click_point_when_it_fits() {
        let screen = Rect::new(0, 0, 80, 24);
        let rect = place_menu_at(Pos { x: 10, y: 5 }, (20, 6), screen);
        assert_eq!(rect, Rect::new(10, 5, 20, 6));
    }

    #[test]
    fn all_four_screen_corners_stay_inside_the_screen() {
        let screen = Rect::new(0, 0, 80, 24);
        let size = (20, 6);
        // Top-left: top-left corner at the click.
        let top_left = place_menu_at(Pos { x: 0, y: 0 }, size, screen);
        assert_eq!(top_left, Rect::new(0, 0, 20, 6));
        // Top-right: flips left; right edge aligns with the click cell.
        let top_right = place_menu_at(Pos { x: 79, y: 0 }, size, screen);
        assert_eq!(top_right, Rect::new(60, 0, 20, 6));
        // Bottom-left: flips up; bottom edge aligns with the click cell.
        let bottom_left = place_menu_at(Pos { x: 0, y: 23 }, size, screen);
        assert_eq!(bottom_left, Rect::new(0, 18, 20, 6));
        // Bottom-right: flips both ways.
        let bottom_right = place_menu_at(Pos { x: 79, y: 23 }, size, screen);
        assert_eq!(bottom_right, Rect::new(60, 18, 20, 6));
        for rect in [top_left, top_right, bottom_left, bottom_right] {
            assert!(rect.x >= screen.x && rect.right() <= screen.right());
            assert!(rect.y >= screen.y && rect.bottom() <= screen.bottom());
        }
    }

    #[test]
    fn flips_left_and_up_near_screen_edges() {
        let screen = Rect::new(0, 0, 80, 24);
        // 70 + 20 > 80: flip left so the menu right edge covers the click cell.
        let rect = place_menu_at(Pos { x: 70, y: 5 }, (20, 6), screen);
        assert_eq!(rect, Rect::new(51, 5, 20, 6));
        assert_eq!(rect.right(), 71);
        // 22 + 6 > 24: flip up.
        let rect = place_menu_at(Pos { x: 70, y: 22 }, (20, 6), screen);
        assert_eq!(rect, Rect::new(51, 17, 20, 6));
        assert_eq!(rect.bottom(), 23);
        // Exactly fitting at the edge stays at the click point.
        let rect = place_menu_at(Pos { x: 60, y: 18 }, (20, 6), screen);
        assert_eq!(rect, Rect::new(60, 18, 20, 6));
    }

    #[test]
    fn clamps_menu_to_screen() {
        let screen = Rect::new(2, 3, 12, 8);
        let rect = place_menu_at(Pos { x: 10, y: 9 }, (40, 40), screen);
        assert_eq!(rect, screen);
        let rect = place_menu_at(Pos { x: 0, y: 0 }, (10, 4), screen);
        assert_eq!(rect, Rect::new(2, 3, 10, 4));
        assert!(rect.x >= screen.x && rect.right() <= screen.right());
        assert!(rect.y >= screen.y && rect.bottom() <= screen.bottom());
        // Clicks outside the screen are clamped into it.
        let rect = place_menu_at(Pos { x: 200, y: 200 }, (10, 4), screen);
        assert_eq!(rect, Rect::new(4, 7, 10, 4));
    }

    #[test]
    fn narrow_screen_never_overflows() {
        for width in 1..=20u16 {
            let screen = Rect::new(0, 0, width, 5);
            let rect = place_menu_at(Pos { x: width / 2, y: 2 }, (30, 10), screen);
            assert_eq!(rect, Rect::new(0, 0, width, 5));
        }
    }

    #[test]
    fn oversized_menu_is_clamped_to_screen_size() {
        let screen = Rect::new(1, 1, 10, 4);
        let rect = place_menu_at(Pos { x: 5, y: 3 }, (50, 50), screen);
        assert_eq!(rect, screen);
    }

    #[test]
    fn zero_size_menu_and_empty_screen_are_safe() {
        let screen = Rect::new(0, 0, 80, 24);
        assert_eq!(
            place_menu_at(Pos { x: 5, y: 5 }, (0, 6), screen),
            Rect::new(0, 0, 0, 6)
        );
        assert_eq!(
            place_menu_at(Pos { x: 5, y: 5 }, (20, 0), screen),
            Rect::new(0, 0, 20, 0)
        );
        let empty = Rect::new(0, 0, 0, 0);
        assert_eq!(
            place_menu_at(Pos { x: 0, y: 0 }, (5, 5), empty),
            Rect::new(0, 0, 0, 0)
        );
    }
}
