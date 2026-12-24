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

/// A cell rectangle with signed screen coordinates.
///
/// Used for floating pane frames that may extend outside the workspace or screen: `(x, y)` is the
/// signed top-left cell and `w`/`h` the unsigned size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SignedRect {
    pub x: i32,
    pub y: i32,
    pub w: u16,
    pub h: u16,
}

impl SignedRect {
    pub const fn new(x: i32, y: i32, w: u16, h: u16) -> SignedRect {
        SignedRect { x, y, w, h }
    }

    /// Column just past the right edge.
    pub fn right(&self) -> i32 {
        self.x.saturating_add(i32::from(self.w))
    }

    /// Row just past the bottom edge.
    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(i32::from(self.h))
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn contains(&self, pos: SignedPos) -> bool {
        !self.is_empty()
            && pos.x >= self.x
            && pos.x < self.right()
            && pos.y >= self.y
            && pos.y < self.bottom()
    }

    pub fn from_rect(rect: Rect) -> Self {
        SignedRect {
            x: i32::from(rect.x),
            y: i32::from(rect.y),
            w: rect.w,
            h: rect.h,
        }
    }

    /// Shrinks the rectangle by `n` cells on every side. Returns a zero-sized rectangle anchored
    /// toward the right/bottom edge when the result would be empty.
    pub fn shrink(&self, n: u16) -> SignedRect {
        let amount = n.saturating_mul(2);
        if self.w <= amount || self.h <= amount {
            let n = i32::from(n);
            return SignedRect::new(
                self.x.saturating_add(n).min(self.right()),
                self.y.saturating_add(n).min(self.bottom()),
                0,
                0,
            );
        }
        SignedRect::new(
            self.x.saturating_add(i32::from(n)),
            self.y.saturating_add(i32::from(n)),
            self.w - amount,
            self.h - amount,
        )
    }

    /// Intersection with an unsigned screen/workspace rectangle, clipped to `bounds`.
    pub fn intersection_rect(&self, bounds: Rect) -> Option<Rect> {
        let x = self.x.max(i32::from(bounds.x));
        let y = self.y.max(i32::from(bounds.y));
        let right = self.right().min(i32::from(bounds.right()));
        let bottom = self.bottom().min(i32::from(bounds.bottom()));
        if x >= right || y >= bottom {
            return None;
        }
        Some(Rect::new(
            u16::try_from(x).ok()?,
            u16::try_from(y).ok()?,
            u16::try_from(right - x).ok()?,
            u16::try_from(bottom - y).ok()?,
        ))
    }

    pub fn intersects_rect(&self, bounds: Rect) -> bool {
        self.intersection_rect(bounds).is_some()
    }

    /// Converts to an unsigned [`Rect`] when the origin and size fit on screen.
    pub fn to_rect_checked(&self) -> Option<Rect> {
        Some(Rect::new(
            u16::try_from(self.x).ok()?,
            u16::try_from(self.y).ok()?,
            self.w,
            self.h,
        ))
    }
}

/// A signed screen cell position (may be negative or outside the workspace).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SignedPos {
    pub x: i32,
    pub y: i32,
}

/// Largest wire coordinate interpreted as a positive signed value; higher values are wrapped
/// two's-complement negatives (for example Windows mouse events map `-1` to `65535`).
const WIRE_SIGNED_MAX: u16 = i16::MAX as u16;
/// Width of a two's-complement `i16` wire coordinate range.
const WIRE_SIGNED_RANGE: i32 = 1 << 16;

impl SignedPos {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Normalizes unsigned wire coordinates (columns/rows) to signed positions.
    ///
    /// Values above `i16::MAX` are treated as two's-complement wrapped negatives, so a Windows
    /// mouse column of `65535` maps to `-1`.
    pub fn from_wire(col: u16, row: u16) -> Self {
        let axis = |raw: u16| -> i32 {
            if raw > WIRE_SIGNED_MAX {
                i32::from(raw) - WIRE_SIGNED_RANGE
            } else {
                i32::from(raw)
            }
        };
        Self {
            x: axis(col),
            y: axis(row),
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

    #[test]
    fn signed_rect_geometry_handles_negative_and_positive_origins() {
        let r = SignedRect::new(-5, 2, 30, 10);
        assert_eq!(r.right(), 25);
        assert_eq!(r.bottom(), 12);
        assert!(!r.is_empty());
        assert!(SignedRect::new(-5, 2, 0, 10).is_empty());
        assert!(SignedRect::new(-5, 2, 10, 0).is_empty());
        assert!(r.contains(SignedPos::new(-5, 2)));
        assert!(r.contains(SignedPos::new(24, 11)));
        assert!(!r.contains(SignedPos::new(-6, 2)));
        assert!(!r.contains(SignedPos::new(25, 2)));
        assert!(!r.contains(SignedPos::new(0, 12)));
        assert!(!SignedRect::new(-5, 2, 0, 10).contains(SignedPos::new(-5, 2)));
        // Positive rectangles convert to unsigned rects; negative origins do not.
        assert_eq!(
            SignedRect::new(3, 4, 10, 5).to_rect_checked(),
            Some(Rect::new(3, 4, 10, 5))
        );
        assert_eq!(r.to_rect_checked(), None);
        assert_eq!(SignedRect::new(3, -1, 10, 5).to_rect_checked(), None);
        assert_eq!(
            SignedRect::from_rect(Rect::new(2, 3, 4, 5)),
            SignedRect::new(2, 3, 4, 5)
        );
    }

    #[test]
    fn signed_rect_saturates_and_shrinks_like_unsigned() {
        assert_eq!(
            SignedRect::new(i32::MAX - 1, i32::MIN + 1, 10, 10).right(),
            i32::MAX
        );
        assert_eq!(
            SignedRect::new(i32::MAX - 1, i32::MIN + 1, 10, 10).bottom(),
            i32::MIN + 11
        );
        let r = SignedRect::new(-4, -2, 10, 6);
        assert_eq!(r.shrink(1), SignedRect::new(-3, -1, 8, 4));
        assert_eq!(r.shrink(0), r);
        assert_eq!(
            SignedRect::new(-4, -2, 2, 2).shrink(1),
            SignedRect::new(-3, -1, 0, 0)
        );
        assert!(SignedRect::new(-4, -2, 2, 5).shrink(1).is_empty());
        assert!(SignedRect::new(-4, -2, 1, 1).shrink(1).is_empty());
        // Zero-width rectangles anchor at the original origin.
        assert_eq!(
            SignedRect::new(-5, 3, 0, 4).shrink(1),
            SignedRect::new(-5, 4, 0, 0)
        );
    }

    #[test]
    fn signed_rect_intersection_clips_to_unsigned_bounds() {
        let bounds = Rect::new(10, 2, 80, 20);
        // Partially clipped on the left/top.
        let clipped = SignedRect::new(4, -3, 30, 10);
        assert_eq!(
            clipped.intersection_rect(bounds),
            Some(Rect::new(10, 2, 24, 5))
        );
        assert!(clipped.intersects_rect(bounds));
        // Fully outside on each side.
        assert_eq!(
            SignedRect::new(-50, 2, 10, 10).intersection_rect(bounds),
            None
        );
        assert!(!SignedRect::new(-50, 2, 10, 10).intersects_rect(bounds));
        // Touching the boundary counts as no intersection.
        assert_eq!(
            SignedRect::new(90, 2, 10, 10).intersection_rect(bounds),
            None
        );
        assert_eq!(
            SignedRect::new(10, -10, 10, 10).intersection_rect(bounds),
            None
        );
        assert_eq!(
            SignedRect::new(10, 22, 10, 10).intersection_rect(bounds),
            None
        );
        // Fully inside.
        assert_eq!(
            SignedRect::new(20, 5, 10, 10).intersection_rect(bounds),
            Some(Rect::new(20, 5, 10, 10))
        );
        // Empty bounds never intersect.
        assert_eq!(
            SignedRect::new(0, 0, 10, 10).intersection_rect(Rect::new(0, 0, 0, 10)),
            None
        );
    }

    #[test]
    fn signed_pos_normalizes_wire_coordinates() {
        assert_eq!(SignedPos::from_wire(12, 4), SignedPos::new(12, 4));
        assert_eq!(SignedPos::from_wire(0, 0), SignedPos::new(0, 0));
        assert_eq!(
            SignedPos::from_wire(32767, 32767),
            SignedPos::new(32767, 32767)
        );
        // Wrapped negatives from Windows mouse coordinates.
        assert_eq!(SignedPos::from_wire(65535, 65535), SignedPos::new(-1, -1));
        assert_eq!(
            SignedPos::from_wire(65534, 32768),
            SignedPos::new(-2, -32768)
        );
        assert_eq!(SignedPos::from_wire(65000, 100), SignedPos::new(-536, 100));
    }
}
