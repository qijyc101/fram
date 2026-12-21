//! Scrollbar geometry and rendering for scrollable lists and terminal scrollback.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use crate::theme::dim_color;

/// Glyph drawn along the scrollbar track (a half block matching the thumb width).
pub const SCROLLBAR_TRACK_GLYPH: &str = "▐";
/// Glyph drawn on the movable scrollbar thumb (the same half block, in the border color).
pub const SCROLLBAR_THUMB_GLYPH: &str = "▐";

/// Derives track and thumb styles from a surface border color: the full track is a dimmed
/// border tone and the thumb uses the border color itself.
pub fn scrollbar_styles(border_color: Color, background: Color) -> (Style, Style) {
    (
        Style::default().fg(dim_color(border_color)).bg(background),
        Style::default().fg(border_color).bg(background),
    )
}

/// Computes the `(start, len)` of the scrollbar thumb inside a track of `track_len` cells.
///
/// Returns `None` when there is nothing to scroll (`total <= visible`, `visible == 0` or an
/// empty track). The thumb is always at least one cell long and, when the track has room, at
/// least one cell shorter than the track so its position visibly changes while scrolling.
pub fn scrollbar_thumb(
    track_len: u16,
    total: usize,
    visible: usize,
    offset: usize,
) -> Option<(u16, u16)> {
    if track_len == 0 || visible == 0 || total <= visible {
        return None;
    }
    let max_scroll = total - visible;
    let track = usize::from(track_len);
    let raw_len = track.saturating_mul(visible).saturating_add(total / 2) / total;
    let mut len = raw_len.max(1).min(track);
    if track > 1 {
        len = len.min(track - 1);
    }
    let len = u16::try_from(len).unwrap_or(track_len).clamp(1, track_len);
    let max_pos = track_len.saturating_sub(len);
    let offset = offset.min(max_scroll);
    let position = if max_scroll == 0 || max_pos == 0 {
        0
    } else {
        let numerator = u128::try_from(offset)
            .unwrap_or(u128::MAX)
            .saturating_mul(u128::from(max_pos))
            .saturating_add(u128::try_from(max_scroll).unwrap_or(u128::MAX) / 2);
        u16::try_from(numerator / u128::try_from(max_scroll).unwrap_or(1))
            .unwrap_or(max_pos)
            .min(max_pos)
    };
    Some((position, len))
}

/// Maps a pointer row inside a scrollbar track into the scroll offset from the top and the grab
/// offset inside the thumb.
///
/// Clicking the thumb keeps the grab point under the pointer; clicking the bare track recentres
/// the thumb on the pointer so a single click jumps to that scroll position.
pub fn scrollbar_drag_offset(
    track_len: u16,
    total: usize,
    visible: usize,
    offset: usize,
    row: u16,
) -> Option<(usize, u16)> {
    let (start, len) = scrollbar_thumb(track_len, total, visible, offset)?;
    let row = row.min(track_len.saturating_sub(1));
    let grab = if row >= start && row < start.saturating_add(len) {
        row - start
    } else {
        len / 2
    };
    let new_offset = scrollbar_drag_update(track_len, total, visible, len, grab, row)?;
    Some((new_offset, grab))
}

/// Maps a pointer row while dragging a thumb of `thumb_len` cells held at `grab` into a scroll
/// offset from the top, clamped to the scroll range.
pub fn scrollbar_drag_update(
    track_len: u16,
    total: usize,
    visible: usize,
    thumb_len: u16,
    grab: u16,
    row: u16,
) -> Option<usize> {
    if track_len == 0 || visible == 0 || total <= visible || thumb_len == 0 {
        return None;
    }
    let max_scroll = total - visible;
    let max_pos = track_len.saturating_sub(thumb_len);
    if max_pos == 0 {
        return Some(0);
    }
    let row = row.min(track_len.saturating_sub(1));
    let start = usize::from(row.saturating_sub(grab).min(max_pos));
    let numerator = u128::try_from(start)
        .unwrap_or(u128::MAX)
        .saturating_mul(u128::try_from(max_scroll).unwrap_or(u128::MAX))
        .saturating_add(u128::from(max_pos / 2));
    let divisor = u128::from(max_pos);
    let offset = usize::try_from(numerator / divisor).unwrap_or(usize::MAX);
    Some(offset.min(max_scroll))
}

/// Draws a vertical scrollbar (track + thumb) into the one-column `track` rectangle.
pub fn draw_vertical_scrollbar(
    buf: &mut Buffer,
    track: Rect,
    total: usize,
    visible: usize,
    offset: usize,
    track_style: Style,
    thumb_style: Style,
) {
    if track.width == 0 || track.height == 0 {
        return;
    }
    for row in 0..track.height {
        let y = track.y.saturating_add(row);
        if let Some(cell) = buf.cell_mut((track.x, y)) {
            cell.set_symbol(SCROLLBAR_TRACK_GLYPH);
            cell.set_style(track_style);
        }
    }
    draw_vertical_scrollbar_thumb(buf, track, total, visible, offset, thumb_style);
}

/// Draws only the scrollbar thumb into the one-column `track` rectangle, leaving the track
/// whatever is already underneath (used on pane borders).
pub fn draw_vertical_scrollbar_thumb(
    buf: &mut Buffer,
    track: Rect,
    total: usize,
    visible: usize,
    offset: usize,
    thumb_style: Style,
) {
    if track.width == 0 || track.height == 0 {
        return;
    }
    let Some((start, len)) = scrollbar_thumb(track.height, total, visible, offset) else {
        return;
    };
    for row in 0..len {
        let y = track.y.saturating_add(start).saturating_add(row);
        if let Some(cell) = buf.cell_mut((track.x, y)) {
            cell.set_symbol(SCROLLBAR_THUMB_GLYPH);
            cell.set_style(thumb_style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_thumb_is_absent_when_content_fits() {
        assert_eq!(scrollbar_thumb(0, 10, 5, 0), None);
        assert_eq!(scrollbar_thumb(10, 5, 5, 0), None);
        assert_eq!(scrollbar_thumb(10, 5, 0, 0), None);
    }

    #[test]
    fn scrollbar_thumb_moves_from_top_to_bottom_with_offset() {
        let top = scrollbar_thumb(10, 20, 10, 0).expect("thumb");
        let middle = scrollbar_thumb(10, 20, 10, 5).expect("thumb");
        let bottom = scrollbar_thumb(10, 20, 10, 10).expect("thumb");
        assert_eq!(top.0, 0);
        assert_eq!(bottom.0 + bottom.1, 10);
        assert!(top.0 < middle.0 && middle.0 < bottom.0);
        assert_eq!(top.1, 5);
        assert_eq!(top.1, bottom.1);

        // Offsets beyond the range clamp to the bottom; one-line tracks keep a one-cell thumb.
        assert_eq!(scrollbar_thumb(10, 20, 10, 999), Some(bottom));
        assert_eq!(scrollbar_thumb(1, 20, 10, 5), Some((0, 1)));
    }

    #[test]
    fn scrollbar_thumb_never_swallows_the_whole_track() {
        for (track_len, total, visible) in [(5, 6, 5), (10, 101, 100), (3, 4, 3)] {
            let (start, len) = scrollbar_thumb(track_len, total, visible, 0).expect("thumb");
            assert!(len >= 1);
            assert!(
                len < track_len,
                "track {track_len} total {total} visible {visible}"
            );
            assert!(start + len <= track_len);
        }
    }

    #[test]
    fn draws_track_and_thumb_into_buffer() {
        let area = Rect::new(0, 0, 3, 6);
        let mut buf = Buffer::empty(area);
        let track = Rect::new(2, 0, 1, 6);
        draw_vertical_scrollbar(
            &mut buf,
            track,
            12,
            6,
            3,
            Style::default(),
            Style::default(),
        );
        let column: String = (0..6).map(|y| buf[(2, y)].symbol().to_string()).collect();
        assert_eq!(column, "▐▐▐▐▐▐");
        assert_eq!(buf[(0, 0)].symbol(), " ");
        // The thumb is distinguishable from the track by its style, not by a different glyph.
        let (track_style, thumb_style) = (
            Style::default().fg(Color::DarkGray),
            Style::default().fg(Color::Gray),
        );
        let mut styled = Buffer::empty(area);
        draw_vertical_scrollbar(&mut styled, track, 12, 6, 3, track_style, thumb_style);
        assert_eq!(styled[(2, 0)].fg, Color::DarkGray);
        assert_eq!(styled[(2, 1)].fg, Color::DarkGray);
        assert_eq!(styled[(2, 2)].fg, Color::Gray);
        assert_eq!(styled[(2, 4)].fg, Color::Gray);
        assert_eq!(styled[(2, 5)].fg, Color::DarkGray);

        let mut thumb_only = Buffer::empty(area);
        draw_vertical_scrollbar_thumb(
            &mut thumb_only,
            Rect::new(1, 0, 1, 6),
            12,
            6,
            0,
            Style::default(),
        );
        let column: String = (0..6)
            .map(|y| thumb_only[(1, y)].symbol().to_string())
            .collect();
        assert_eq!(column, "▐▐▐   ");
    }

    #[test]
    fn scrollbar_drag_maps_pointer_rows_to_offsets_and_grab() {
        // Track 10, total 20, visible 10 -> 5-cell thumb, scroll range 0..=10.
        assert_eq!(scrollbar_thumb(10, 20, 10, 0), Some((0, 5)));
        // Pressing the thumb keeps the grab point; dragging moves the offset.
        assert_eq!(scrollbar_drag_offset(10, 20, 10, 0, 2), Some((0, 2)));
        assert_eq!(scrollbar_drag_update(10, 20, 10, 5, 2, 9), Some(10));
        assert_eq!(scrollbar_drag_update(10, 20, 10, 5, 2, 1), Some(0));
        // Pressing the bare track recentres the thumb under the pointer.
        assert_eq!(scrollbar_drag_offset(10, 20, 10, 0, 8), Some((10, 2)));
        assert_eq!(scrollbar_drag_offset(10, 20, 10, 10, 0), Some((0, 2)));
        // A middle track click maps proportionally (clicking the bare track centres the thumb).
        assert_eq!(scrollbar_drag_offset(10, 20, 10, 0, 5), Some((6, 2)));
        // Fitting content or an empty track has no draggable thumb.
        assert_eq!(scrollbar_drag_offset(10, 5, 5, 0, 2), None);
        assert_eq!(scrollbar_drag_update(0, 20, 10, 1, 0, 2), None);
    }

    #[test]
    fn styles_use_dimmed_track_and_border_colored_thumb() {
        let border = Color::Rgb(0xE5, 0xE5, 0xE5);
        let background = Color::Reset;
        let (track, thumb) = scrollbar_styles(border, background);
        assert_eq!(track.fg, Some(dim_color(border)));
        assert_eq!(track.bg, Some(background));
        assert_eq!(thumb.fg, Some(border));
        assert_eq!(thumb.bg, Some(background));
        assert_ne!(track.fg, thumb.fg);
    }
}
