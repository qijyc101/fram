//! Context-menu placement: never over pane content when any free position exists.

use crate::model::Pos;

use super::rect::Rect;

fn intersects_any(rect: &Rect, forbidden: &[Rect]) -> bool {
    forbidden.iter().any(|other| rect.intersects(other))
}

fn manhattan_to(anchor: Pos, rect: Rect) -> u32 {
    let dx = if anchor.x < rect.x {
        u32::from(rect.x - anchor.x)
    } else if anchor.x >= rect.right() {
        u32::from(anchor.x - rect.right() + 1)
    } else {
        0
    };
    let dy = if anchor.y < rect.y {
        u32::from(rect.y - anchor.y)
    } else if anchor.y >= rect.bottom() {
        u32::from(anchor.y - rect.bottom() + 1)
    } else {
        0
    };
    dx + dy
}

/// Places a menu of `size` cells near `anchor` inside `screen`, avoiding `forbidden` rects
/// (pane content areas).
///
/// Natural placements around the anchor are tried first, preferring below and right; near a
/// screen edge the side flips (left of or above the anchor) before a clamped position is used.
/// If every natural candidate hits a forbidden rectangle, every screen position is scanned in
/// order of Manhattan distance from the anchor, and the closest non-intersecting one wins.
/// Only when no position avoids `forbidden` at all does it fall back to the first candidate.
pub fn place_menu(anchor: Pos, size: (u16, u16), screen: Rect, forbidden: &[Rect]) -> Rect {
    if screen.is_empty() {
        return Rect::new(screen.x, screen.y, 0, 0);
    }
    let w = size.0.min(screen.w);
    let h = size.1.min(screen.h);
    if w == 0 || h == 0 {
        return Rect::new(screen.x, screen.y, w, h);
    }

    let max_x = screen.right().saturating_sub(w);
    let max_y = screen.bottom().saturating_sub(h);
    let place = |x: u16, y: u16| -> Rect {
        Rect::new(
            x.clamp(screen.x, max_x.max(screen.x)),
            y.clamp(screen.y, max_y.max(screen.y)),
            w,
            h,
        )
    };

    let right_x = anchor.x.saturating_add(1);
    let left_x = anchor.x.saturating_sub(w);
    let below_y = anchor.y.saturating_add(1);
    let above_y = anchor.y.saturating_sub(h);
    let fits_right = right_x >= screen.x && right_x.saturating_add(w) <= screen.right();
    let fits_left =
        left_x < anchor.x && left_x >= screen.x && left_x.saturating_add(w) <= screen.right();
    let fits_below = below_y >= screen.y && below_y.saturating_add(h) <= screen.bottom();
    let fits_above =
        above_y < anchor.y && above_y >= screen.y && above_y.saturating_add(h) <= screen.bottom();

    let xs = if fits_right {
        [right_x, left_x]
    } else if fits_left {
        [left_x, right_x]
    } else {
        [right_x, left_x]
    };
    let ys = if fits_below {
        [below_y, above_y]
    } else if fits_above {
        [above_y, below_y]
    } else {
        [below_y, above_y]
    };

    // Prefer an unclamped side (flipping at screen edges); fall back to clamped positions.
    let candidates = [
        place(xs[0], ys[0]),
        place(xs[0], ys[1]),
        place(xs[1], ys[0]),
        place(xs[1], ys[1]),
    ];

    for candidate in candidates {
        if !intersects_any(&candidate, forbidden) {
            return candidate;
        }
    }

    let mut positions: Vec<(u32, u16, u16)> = Vec::new();
    for y in screen.y..=max_y.max(screen.y) {
        if y > max_y {
            break;
        }
        for x in screen.x..=max_x.max(screen.x) {
            if x > max_x {
                break;
            }
            let rect = Rect::new(x, y, w, h);
            if intersects_any(&rect, forbidden) {
                continue;
            }
            positions.push((manhattan_to(anchor, rect), y, x));
        }
    }
    positions.sort_unstable();
    if let Some(&(_, y, x)) = positions.first() {
        return Rect::new(x, y, w, h);
    }

    candidates[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_right_below_when_space_is_free() {
        let screen = Rect::new(0, 0, 80, 24);
        let rect = place_menu(Pos { x: 10, y: 5 }, (20, 6), screen, &[]);
        assert_eq!(rect, Rect::new(11, 6, 20, 6));
    }

    #[test]
    fn flips_left_and_above_near_screen_edges() {
        let screen = Rect::new(0, 0, 80, 24);
        // Near right edge: left-below wins.
        let rect = place_menu(Pos { x: 70, y: 5 }, (20, 6), screen, &[]);
        assert_eq!(rect, Rect::new(50, 6, 20, 6));
        // Near bottom and right: left-above wins.
        let rect = place_menu(Pos { x: 70, y: 22 }, (20, 6), screen, &[]);
        assert_eq!(rect, Rect::new(50, 16, 20, 6));
    }

    #[test]
    fn clamps_menu_to_screen() {
        let screen = Rect::new(2, 3, 12, 8);
        let rect = place_menu(Pos { x: 10, y: 9 }, (40, 40), screen, &[]);
        assert_eq!(rect, screen);
        let rect = place_menu(Pos { x: 0, y: 0 }, (10, 4), screen, &[]);
        assert_eq!(rect, Rect::new(2, 3, 10, 4));
        assert!(rect.x >= screen.x && rect.right() <= screen.right());
        assert!(rect.y >= screen.y && rect.bottom() <= screen.bottom());
    }

    #[test]
    fn narrow_screen_never_overflows() {
        for width in 1..=20u16 {
            let screen = Rect::new(0, 0, width, 5);
            let rect = place_menu(Pos { x: width / 2, y: 2 }, (30, 10), screen, &[]);
            assert_eq!(rect, Rect::new(0, 0, width, 5));
        }
    }

    #[test]
    fn avoids_pane_content_by_flipping_above() {
        // Fully tiled workspace: two panes side by side with 1-cell borders.
        let screen = Rect::new(0, 0, 40, 21);
        let forbidden = [Rect::new(1, 2, 18, 18), Rect::new(21, 2, 18, 18)];
        // Anchor on the top border of the left pane; menu 8x2 cannot fit below without
        // covering content, but fits above on row 0 (tab bar).
        let rect = place_menu(Pos { x: 0, y: 1 }, (8, 2), screen, &forbidden);
        assert_eq!(rect, Rect::new(1, 0, 8, 2));
        assert!(forbidden.iter().all(|f| !rect.intersects(f)));
    }

    #[test]
    fn finds_free_divider_column_when_candidates_fail() {
        let screen = Rect::new(0, 0, 30, 12);
        let forbidden = [Rect::new(0, 0, 14, 12), Rect::new(16, 0, 14, 12)];
        let rect = place_menu(Pos { x: 5, y: 5 }, (2, 12), screen, &forbidden);
        assert_eq!(rect, Rect::new(14, 0, 2, 12));
        assert!(forbidden.iter().all(|f| !rect.intersects(f)));
    }

    #[test]
    fn avoids_floating_pane_content() {
        let screen = Rect::new(0, 0, 60, 20);
        let forbidden = [
            Rect::new(1, 1, 18, 10),
            Rect::new(20, 1, 28, 10),
            Rect::new(25, 2, 14, 5),
        ];
        let anchor = Pos { x: 20, y: 3 };
        let rect = place_menu(anchor, (12, 5), screen, &forbidden);
        assert!(
            forbidden.iter().all(|f| !rect.intersects(f)),
            "menu {rect:?} overlaps content"
        );
        assert_eq!(rect, Rect::new(9, 11, 12, 5));
        assert!(rect.x >= screen.x && rect.right() <= screen.right());
        assert!(rect.y >= screen.y && rect.bottom() <= screen.bottom());
    }

    #[test]
    fn chooses_closest_valid_position_by_manhattan_distance() {
        let screen = Rect::new(0, 0, 40, 14);
        // Pane content covers everything except the last two rows.
        let forbidden = [Rect::new(0, 0, 40, 12)];
        let rect = place_menu(Pos { x: 10, y: 10 }, (10, 2), screen, &forbidden);
        assert_eq!(rect, Rect::new(1, 12, 10, 2));
        assert!(forbidden.iter().all(|f| !rect.intersects(f)));
    }

    #[test]
    fn falls_back_to_first_clamped_candidate_when_no_space_exists() {
        let screen = Rect::new(0, 0, 20, 10);
        // Content covers the whole screen.
        let forbidden = [Rect::new(0, 0, 20, 10)];
        let rect = place_menu(Pos { x: 2, y: 2 }, (8, 4), screen, &forbidden);
        assert_eq!(rect, Rect::new(3, 3, 8, 4));
        assert!(rect.x >= screen.x && rect.right() <= screen.right());
        assert!(rect.y >= screen.y && rect.bottom() <= screen.bottom());
    }

    #[test]
    fn empty_screen_returns_empty_rect() {
        let screen = Rect::new(0, 0, 0, 0);
        assert_eq!(
            place_menu(Pos { x: 0, y: 0 }, (5, 5), screen, &[]),
            Rect::new(0, 0, 0, 0)
        );
    }
}
