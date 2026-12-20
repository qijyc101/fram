//! Integer screen rectangles used by the layout snapshot and hit-testing.

use serde::{Deserialize, Serialize};

use crate::model::Pos;

/// A cell rectangle: `(x, y)` is the top-left cell, `w`/`h` the size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    /// Column just past the right edge.
    pub fn right(&self) -> u16 {
        self.x.saturating_add(self.w)
    }

    /// Row just past the bottom edge.
    pub fn bottom(&self) -> u16 {
        self.y.saturating_add(self.h)
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn contains(&self, col: u16, row: u16) -> bool {
        !self.is_empty()
            && col >= self.x
            && col < self.right()
            && row >= self.y
            && row < self.bottom()
    }

    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        if x < r && y < b {
            Some(Rect::new(x, y, r - x, b - y))
        } else {
            None
        }
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.intersection(other).is_some()
    }

    /// Shrinks the rectangle by `n` cells on every side. Returns a zero-sized rectangle when
    /// the result would be empty.
    pub fn shrink(&self, n: u16) -> Rect {
        let amount = n.saturating_mul(2);
        if self.w <= amount || self.h <= amount {
            return Rect::new(
                self.x.saturating_add(n).min(self.right()),
                self.y.saturating_add(n).min(self.bottom()),
                0,
                0,
            );
        }
        Rect::new(
            self.x.saturating_add(n),
            self.y.saturating_add(n),
            self.w - amount,
            self.h - amount,
        )
    }

    /// Center cell of the rectangle: `x + w / 2`, `y + h / 2`.
    ///
    /// For odd sizes this is the exact middle cell; for even sizes it is the lower-right of the
    /// two middle cells.
    pub fn center(&self) -> Pos {
        Pos {
            x: self.x.saturating_add(self.w / 2),
            y: self.y.saturating_add(self.h / 2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_geometry() {
        let r = Rect::new(2, 3, 10, 4);
        assert_eq!(r.right(), 12);
        assert_eq!(r.bottom(), 7);
        assert!(!r.is_empty());
        assert!(Rect::new(0, 0, 0, 5).is_empty());
        assert_eq!(r.center(), Pos { x: 7, y: 5 });
        // Odd sizes land on the exact middle cell.
        assert_eq!(Rect::new(2, 3, 9, 5).center(), Pos { x: 6, y: 5 });
    }

    #[test]
    fn contains_checks_bounds() {
        let r = Rect::new(2, 3, 4, 2);
        assert!(r.contains(2, 3));
        assert!(r.contains(5, 4));
        assert!(!r.contains(6, 3));
        assert!(!r.contains(2, 5));
        assert!(!r.contains(1, 3));
        assert!(!Rect::new(2, 3, 0, 2).contains(2, 3));
    }

    #[test]
    fn intersection_and_intersects() {
        let a = Rect::new(0, 0, 5, 5);
        let b = Rect::new(3, 2, 5, 5);
        assert_eq!(a.intersection(&b), Some(Rect::new(3, 2, 2, 3)));
        assert!(a.intersects(&b));
        assert_eq!(a.intersection(&Rect::new(5, 0, 2, 2)), None);
        assert!(!a.intersects(&Rect::new(5, 0, 2, 2)));
        assert_eq!(a.intersection(&Rect::new(0, 0, 0, 0)), None);
    }

    #[test]
    fn shrink_keeps_center_and_zeroes_tiny_rects() {
        let r = Rect::new(1, 1, 10, 6);
        assert_eq!(r.shrink(1), Rect::new(2, 2, 8, 4));
        assert_eq!(r.shrink(0), r);
        assert_eq!(Rect::new(0, 0, 2, 2).shrink(1), Rect::new(1, 1, 0, 0));
        assert!(Rect::new(0, 0, 2, 5).shrink(1).is_empty());
        assert!(Rect::new(0, 0, 1, 1).shrink(1).is_empty());
    }
}
