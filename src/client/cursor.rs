//! Shared cursor rendering for terminal viewports and dialog text inputs.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::config::{CursorShape, CursorStyle};

/// One-cell glyph used for the beam cursor (wide enough to see on a transparent background).
pub const BEAM_CURSOR_GLYPH: &str = "▏";

/// How a cursor should be drawn for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorRender {
    /// Configured cursor style (shape plus static/blinking behavior).
    pub style: CursorStyle,
    /// Derived theme color used for the beam cursor glyph.
    pub color: Color,
    /// Blink phase: when `false` blinking cursors are temporarily hidden.
    pub blink_on: bool,
}

impl CursorRender {
    /// Whether the cursor is visible for the current blink phase.
    ///
    /// Static styles are always visible and ignore the blink phase; blinking styles are visible
    /// only while `blink_on` is true.
    pub const fn is_visible(self) -> bool {
        !self.style.blinks() || self.blink_on
    }
}

/// Paints the cursor onto the existing cell at `(x, y)` using its configured shape.
///
/// Block reverses the cell, underline underlines it and beam replaces its symbol with
/// [`BEAM_CURSOR_GLYPH`] in the cursor color. Returns `false` when the blink phase hides the
/// cursor or the cell lies outside the buffer.
pub fn paint_cursor(buf: &mut Buffer, x: u16, y: u16, cursor: CursorRender) -> bool {
    if !cursor.is_visible() {
        return false;
    }
    let Some(cell) = buf.cell_mut((x, y)) else {
        return false;
    };
    match cursor.style.shape() {
        CursorShape::Block => {
            // Reverse the cell instead of swapping colors so the cursor is visible even when the
            // terminal default colors are transparent.
            cell.modifier |= Modifier::REVERSED;
        }
        CursorShape::Underline => {
            cell.modifier |= Modifier::UNDERLINED;
        }
        CursorShape::Beam => {
            cell.set_symbol(BEAM_CURSOR_GLYPH);
            cell.set_fg(cursor.color);
            cell.modifier.remove(Modifier::REVERSED);
            cell.modifier.remove(Modifier::UNDERLINED);
        }
    }
    true
}

/// Paints a cursor shape preview for `style` onto the already-styled preview cell at `(x, y)`.
///
/// Static styles are always rendered visible; blinking styles honor `blink_on` so the preview
/// toggles on and off with the same cadence as the real cursor, leaving the base preview cell
/// untouched while the blink phase hides the cursor.
pub fn paint_cursor_preview(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    style: CursorStyle,
    color: Color,
    blink_on: bool,
) -> bool {
    paint_cursor(
        buf,
        x,
        y,
        CursorRender {
            style,
            color,
            blink_on,
        },
    )
}
