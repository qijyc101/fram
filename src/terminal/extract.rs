//! Extraction of renderable cells, cursor and modes from an alacritty [`Term`].
//!
//! All functions here are pure with respect to the terminal (except that damage extraction
//! consumes `Term::damage`/`reset_damage`), so they can be unit-tested without a PTY.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Term, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::{Color as VteColor, CursorShape, NamedColor, Rgb};

use super::PaneRuntime;
use crate::model::PaneId;
use crate::protocol::{
    ATTR_BOLD, ATTR_DIM, ATTR_ITALIC, ATTR_REVERSE, ATTR_STRIKE, ATTR_UNDERLINE, CellWire,
    CursorShapeView, CursorView, DEFAULT_COLOR, DeltaBody, LineUpdate, LineView, MouseReporting,
    PaneDelta, PaneModes,
};

/// Fallback foreground RGB used only for explicit palette/default queries (OSC color replies).
pub const DEFAULT_FG: u32 = 0x00D4_D4D4;
/// Fallback background RGB used only for explicit palette/default queries (OSC color replies).
pub const DEFAULT_BG: u32 = 0x001C_1C1C;
/// Fallback cursor RGB used only for explicit palette/default queries (OSC color replies).
pub const DEFAULT_CURSOR: u32 = 0x00D4_D4D4;

/// Standard 16 ANSI colors (xterm palette).
pub const ANSI16: [u32; 16] = [
    0x000000, 0xCD0000, 0x00CD00, 0xCDCD00, 0x0000EE, 0xCD00CD, 0x00CDCD, 0xE5E5E5, 0x7F7F7F,
    0xFF0000, 0x00FF00, 0xFFFF00, 0x5C5CFF, 0xFF00FF, 0x00FFFF, 0xFFFFFF,
];

const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
const GRAY_RAMP_START: u8 = 232;
const GRAY_RAMP_BASE: u8 = 8;
const GRAY_RAMP_STEP: u8 = 10;

/// Packs an [`Rgb`] into `0x00RRGGBB`.
pub fn rgb_to_u32(rgb: Rgb) -> u32 {
    ((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | (rgb.b as u32)
}

/// Unpacks `0x00RRGGBB` into [`Rgb`].
pub fn rgb_from_u32(color: u32) -> Rgb {
    Rgb {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

/// Resolves an xterm-256 palette index into `0x00RRGGBB`.
pub fn xterm_256(index: u8) -> u32 {
    match index {
        0..=15 => ANSI16[index as usize],
        16..=231 => {
            let offset = (index - 16) as usize;
            let r = CUBE_LEVELS[offset / 36];
            let g = CUBE_LEVELS[(offset / 6) % 6];
            let b = CUBE_LEVELS[offset % 6];
            rgb_to_u32(Rgb { r, g, b })
        }
        GRAY_RAMP_START..=255 => {
            let value = GRAY_RAMP_BASE
                .saturating_add((index - GRAY_RAMP_START).saturating_mul(GRAY_RAMP_STEP));
            rgb_to_u32(Rgb {
                r: value,
                g: value,
                b: value,
            })
        }
    }
}

/// Resolves an indexed color, preferring the terminal's configured palette overrides.
pub fn resolve_indexed(index: u8, colors: &Colors) -> u32 {
    match colors[index as usize] {
        Some(rgb) => rgb_to_u32(rgb),
        None => xterm_256(index),
    }
}

/// Resolves a named color, preferring the terminal's configured palette overrides.
///
/// The terminal default foreground/background/cursor without an explicit palette override
/// resolve to [`DEFAULT_COLOR`] (transparent), so the client shows the user's terminal background.
pub fn resolve_named(named: NamedColor, colors: &Colors) -> u32 {
    if let Some(rgb) = colors[named] {
        return rgb_to_u32(rgb);
    }
    match named {
        NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
            DEFAULT_COLOR
        }
        NamedColor::Background => DEFAULT_COLOR,
        NamedColor::Cursor => DEFAULT_COLOR,
        NamedColor::DimBlack => ANSI16[0],
        NamedColor::DimRed => ANSI16[1],
        NamedColor::DimGreen => ANSI16[2],
        NamedColor::DimYellow => ANSI16[3],
        NamedColor::DimBlue => ANSI16[4],
        NamedColor::DimMagenta => ANSI16[5],
        NamedColor::DimCyan => ANSI16[6],
        NamedColor::DimWhite => ANSI16[7],
        other => ANSI16[(other as usize) & 0x0f],
    }
}

/// Resolves any VTE color into `0x00RRGGBB`.
pub fn resolve_color(color: VteColor, colors: &Colors) -> u32 {
    match color {
        VteColor::Spec(rgb) => rgb_to_u32(rgb),
        VteColor::Indexed(index) => resolve_indexed(index, colors),
        VteColor::Named(named) => resolve_named(named, colors),
    }
}

/// Converts an alacritty cell into its wire representation.
pub fn cell_to_wire(cell: &Cell, colors: &Colors) -> CellWire {
    cell_to_wire_selected(cell, colors, false)
}

/// Converts an alacritty cell into its wire representation.
///
/// Reverse video is carried as the [`ATTR_REVERSE`] modifier instead of swapping colors, so
/// inverse cells and selections stay visible even when the default colors are transparent.
/// Selecting a cell toggles the reverse flag (`INVERSE XOR selected`).
pub fn cell_to_wire_selected(cell: &Cell, colors: &Colors, selected: bool) -> CellWire {
    let flags = cell.flags;
    let fg = resolve_color(cell.fg, colors);
    let bg = resolve_color(cell.bg, colors);

    let symbol = if flags.contains(Flags::HIDDEN) {
        " ".to_string()
    } else if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
        String::new()
    } else {
        let base = if cell.c == '\0' || cell.c.is_control() {
            ' '
        } else {
            cell.c
        };
        let mut symbol = String::new();
        symbol.push(base);
        if let Some(zerowidth) = cell.zerowidth() {
            for ch in zerowidth {
                if !ch.is_control() {
                    symbol.push(*ch);
                }
            }
        }
        symbol
    };

    let mut attrs = 0u8;
    if flags.contains(Flags::BOLD) {
        attrs |= ATTR_BOLD;
    }
    if flags.contains(Flags::ITALIC) {
        attrs |= ATTR_ITALIC;
    }
    if flags.intersects(Flags::ALL_UNDERLINES) {
        attrs |= ATTR_UNDERLINE;
    }
    if flags.contains(Flags::DIM) {
        attrs |= ATTR_DIM;
    }
    if flags.contains(Flags::STRIKEOUT) {
        attrs |= ATTR_STRIKE;
    }
    if flags.contains(Flags::INVERSE) ^ selected {
        attrs |= ATTR_REVERSE;
    }

    CellWire(symbol, fg, bg, attrs)
}

/// Converts alacritty terminal mode flags into [`PaneModes`].
pub fn modes_from_flags(mode: TermMode) -> PaneModes {
    let mouse_reporting = if mode.contains(TermMode::MOUSE_MOTION) {
        MouseReporting::Motion
    } else if mode.contains(TermMode::MOUSE_DRAG) {
        MouseReporting::Drag
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        MouseReporting::Click
    } else {
        MouseReporting::Off
    };

    PaneModes {
        mouse_reporting,
        mouse_sgr: mode.contains(TermMode::SGR_MOUSE),
        mouse_utf8: mode.contains(TermMode::UTF8_MOUSE),
        alt_screen: mode.contains(TermMode::ALT_SCREEN),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        app_cursor: mode.contains(TermMode::APP_CURSOR),
        alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        focus_events: mode.contains(TermMode::FOCUS_IN_OUT),
    }
}

fn cursor_shape_view(shape: CursorShape) -> CursorShapeView {
    match shape {
        CursorShape::Block | CursorShape::HollowBlock => CursorShapeView::Block,
        CursorShape::Underline => CursorShapeView::Underline,
        CursorShape::Beam => CursorShapeView::Beam,
        CursorShape::Hidden => CursorShapeView::Hidden,
    }
}

/// Extracts the cursor and modes of the terminal viewport.
pub fn cursor_and_modes<T: EventListener>(
    term: &Term<T>,
    cols: u16,
    rows: u16,
    display_offset: u32,
) -> (CursorView, PaneModes) {
    let content = term.renderable_content();
    let shape = cursor_shape_view(content.cursor.shape);
    let row_i = content.cursor.point.line.0 + display_offset as i32;
    let col_i = content.cursor.point.column.0 as i32;
    let in_bounds = row_i >= 0 && row_i < i32::from(rows) && col_i >= 0 && col_i < i32::from(cols);
    let visible = content.mode.contains(TermMode::SHOW_CURSOR)
        && content.cursor.shape != CursorShape::Hidden
        && display_offset == 0
        && in_bounds;

    let row = if row_i >= 0 {
        (row_i as u16).min(rows.saturating_sub(1))
    } else {
        0
    };
    let col = if col_i >= 0 {
        (col_i as u16).min(cols.saturating_sub(1))
    } else {
        0
    };

    let cursor = CursorView {
        row,
        col,
        visible,
        shape,
    };
    let modes = modes_from_flags(content.mode);
    (cursor, modes)
}

/// A single blank wire cell with transparent (default) colors.
pub fn blank_wire_cell() -> CellWire {
    CellWire(" ".to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0)
}

/// A row of `cols` blank cells.
pub fn blank_line(cols: u16) -> LineView {
    LineView {
        cells: (0..cols).map(|_| blank_wire_cell()).collect(),
    }
}

/// Returns the active selection range of `term`, if any.
pub fn selection_range<T: EventListener>(term: &Term<T>) -> Option<SelectionRange> {
    term.selection
        .as_ref()
        .and_then(|selection| selection.to_range(term))
}

/// Extracts one viewport row. `row` is relative to the displayed viewport.
///
/// The result always has exactly `cols` cells; lines or columns that fall outside the grid are
/// filled with blank cells so that a transient size mismatch can never panic. Cells inside the
/// active selection have their foreground and background swapped.
pub fn extract_row<T: EventListener>(
    term: &Term<T>,
    row: u16,
    cols: u16,
    display_offset: u32,
) -> LineView {
    let grid = term.grid();
    let line_index = i32::from(row) - display_offset as i32;
    let top = -(grid.history_size() as i32);
    let bottom = grid.screen_lines() as i32;
    let target_cols = cols as usize;
    if line_index < top || line_index >= bottom {
        return blank_line(cols);
    }

    let colors = term.colors();
    let selection = selection_range(term);
    let grid_row = &grid[Line(line_index)];
    let available = grid_row.len().min(target_cols);
    let mut cells = Vec::with_capacity(target_cols);
    for col in 0..available {
        let cell = &grid_row[Column(col)];
        let selected = selection.as_ref().is_some_and(|range| {
            let point = Point::new(Line(line_index), Column(col));
            range.contains(point)
                || (cell.flags.contains(Flags::WIDE_CHAR)
                    && range.contains(Point::new(Line(line_index), Column(col + 1))))
                || (cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && range.contains(Point::new(Line(line_index), Column(col - 1))))
        });
        cells.push(cell_to_wire_selected(cell, colors, selected));
    }
    while cells.len() < target_cols {
        cells.push(blank_wire_cell());
    }
    LineView { cells }
}

/// Extracts the full viewport.
pub fn full_lines<T: EventListener>(
    term: &Term<T>,
    cols: u16,
    rows: u16,
    display_offset: u32,
) -> Vec<LineView> {
    (0..rows)
        .map(|row| extract_row(term, row, cols, display_offset))
        .collect()
}

/// Cached values of the last delta emitted for a pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeltaCaches {
    pub sent_rev: u64,
    pub last_cursor: CursorView,
    pub last_modes: PaneModes,
    pub last_offset: u32,
    pub last_selection: bool,
}

/// Builds a full delta and updates the caches; resets terminal damage.
pub fn full_delta_for<T: EventListener>(
    term: &mut Term<T>,
    pane: PaneId,
    size: (u16, u16),
    caches: &mut DeltaCaches,
) -> PaneDelta {
    let (cols, rows) = size;
    let display_offset = term.grid().display_offset() as u32;
    let (cursor, modes) = cursor_and_modes(term, cols, rows, display_offset);
    let lines = full_lines(term, cols, rows, display_offset);
    let selection_active = selection_range(term).is_some();

    caches.sent_rev += 1;
    caches.last_cursor = cursor.clone();
    caches.last_modes = modes.clone();
    caches.last_offset = display_offset;
    caches.last_selection = selection_active;
    term.reset_damage();

    PaneDelta {
        pane,
        rev: caches.sent_rev,
        cols,
        rows,
        body: DeltaBody::Full { lines },
        cursor,
        modes,
        display_offset,
    }
}

/// Builds the next delta for a pane, or `None` if nothing needs to be sent.
///
/// A full delta is produced when `force_full` is set, when the terminal reports full damage, or
/// when the scrollback display offset changed. Otherwise only rows reported by the terminal's
/// damage tracker are extracted; cursor/mode changes without damaged rows produce a partial delta
/// with an empty row list. Damage is reset only when a delta is emitted.
pub fn pending_delta_for<T: EventListener>(
    term: &mut Term<T>,
    pane: PaneId,
    size: (u16, u16),
    caches: &mut DeltaCaches,
    force_full: bool,
) -> Option<PaneDelta> {
    if force_full {
        return Some(full_delta_for(term, pane, size, caches));
    }

    let (cols, rows) = size;
    let display_offset = term.grid().display_offset() as u32;
    let (cursor, modes) = cursor_and_modes(term, cols, rows, display_offset);
    let selection_active = selection_range(term).is_some();

    let mut damaged_rows: Vec<u16> = Vec::new();
    let mut full_damage = false;
    let mut saw_any_damage = false;
    match term.damage() {
        TermDamage::Full => {
            full_damage = true;
            saw_any_damage = true;
        }
        TermDamage::Partial(iter) => {
            let mut damaged = vec![false; usize::from(rows)];
            for bounds in iter {
                saw_any_damage = true;
                if let Some(slot) = damaged.get_mut(bounds.line) {
                    *slot = true;
                }
            }
            damaged_rows = damaged
                .into_iter()
                .enumerate()
                .filter_map(
                    |(row, hit)| {
                        if hit { u16::try_from(row).ok() } else { None }
                    },
                )
                .collect();
        }
    }

    let selection_changed = selection_active != caches.last_selection;
    if full_damage || display_offset != caches.last_offset || selection_changed {
        return Some(full_delta_for(term, pane, size, caches));
    }
    // Damage outside the viewport is unexpected (the iterator filters invisible damage); fall
    // back to a full repaint rather than getting stuck.
    if saw_any_damage && damaged_rows.is_empty() {
        return Some(full_delta_for(term, pane, size, caches));
    }

    let cursor_changed = cursor != caches.last_cursor;
    let modes_changed = modes != caches.last_modes;
    if damaged_rows.is_empty() && !cursor_changed && !modes_changed {
        return None;
    }

    let lines: Vec<LineUpdate> = damaged_rows
        .iter()
        .map(|&row| LineUpdate {
            row,
            line: extract_row(term, row, cols, display_offset),
        })
        .collect();

    caches.sent_rev += 1;
    caches.last_cursor = cursor.clone();
    caches.last_modes = modes.clone();
    caches.last_offset = display_offset;
    caches.last_selection = selection_active;
    term.reset_damage();

    Some(PaneDelta {
        pane,
        rev: caches.sent_rev,
        cols,
        rows,
        body: DeltaBody::Partial { lines },
        cursor,
        modes,
        display_offset,
    })
}

/// Builds a full delta for a running pane (used for snapshots and resync requests).
pub fn full_delta(rt: &mut PaneRuntime) -> PaneDelta {
    let mut caches = DeltaCaches {
        sent_rev: rt.sent_rev,
        last_cursor: rt.last_cursor.clone(),
        last_modes: rt.last_modes.clone(),
        last_offset: rt.last_offset,
        last_selection: rt.last_selection,
    };
    let delta = full_delta_for(&mut rt.term, rt.pane, rt.size, &mut caches);
    rt.sent_rev = caches.sent_rev;
    rt.last_cursor = caches.last_cursor;
    rt.last_modes = caches.last_modes;
    rt.last_offset = caches.last_offset;
    rt.last_selection = caches.last_selection;
    rt.force_full = false;
    delta
}

/// Builds the next delta for a running pane.
pub fn pending_delta(rt: &mut PaneRuntime, force_full: bool) -> Option<PaneDelta> {
    let mut caches = DeltaCaches {
        sent_rev: rt.sent_rev,
        last_cursor: rt.last_cursor.clone(),
        last_modes: rt.last_modes.clone(),
        last_offset: rt.last_offset,
        last_selection: rt.last_selection,
    };
    let delta = pending_delta_for(&mut rt.term, rt.pane, rt.size, &mut caches, force_full)?;
    rt.sent_rev = caches.sent_rev;
    rt.last_cursor = caches.last_cursor;
    rt.last_modes = caches.last_modes;
    rt.last_offset = caches.last_offset;
    rt.last_selection = caches.last_selection;
    if force_full {
        rt.force_full = false;
    }
    Some(delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Scroll;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::vte::ansi::Processor;

    use super::super::PaneSize;

    const TEST_COLS: u16 = 10;
    const TEST_ROWS: u16 = 4;

    fn test_term() -> (Term<VoidListener>, Processor) {
        test_term_sized(TEST_COLS, TEST_ROWS)
    }

    fn test_term_sized(cols: u16, rows: u16) -> (Term<VoidListener>, Processor) {
        let config = TermConfig {
            scrolling_history: 100,
            ..TermConfig::default()
        };
        let term = Term::new(
            config,
            &PaneSize {
                cols: cols as usize,
                rows: rows as usize,
            },
            VoidListener,
        );
        (term, Processor::new())
    }

    fn feed(term: &mut Term<VoidListener>, parser: &mut Processor, bytes: &[u8]) {
        parser.advance(term, bytes);
    }

    fn feed_graphemes(term: &mut Term<VoidListener>, parser: &mut Processor, bytes: &[u8]) {
        crate::terminal::grapheme::advance(term, parser, bytes);
    }

    fn row_text(line: &LineView) -> String {
        line.cells.iter().map(|cell| cell.0.as_str()).collect()
    }

    fn full_line_texts(delta: &PaneDelta) -> Vec<String> {
        match &delta.body {
            DeltaBody::Full { lines } => lines.iter().map(row_text).collect(),
            DeltaBody::Partial { .. } => Vec::new(),
        }
    }

    fn partial_rows(delta: &PaneDelta) -> Vec<(u16, String)> {
        match &delta.body {
            DeltaBody::Partial { lines } => lines
                .iter()
                .map(|update| (update.row, row_text(&update.line)))
                .collect(),
            DeltaBody::Full { .. } => Vec::new(),
        }
    }

    #[test]
    fn palette_tables_match_xterm() {
        assert_eq!(xterm_256(0), 0x000000);
        assert_eq!(xterm_256(1), 0xCD0000);
        assert_eq!(xterm_256(7), 0xE5E5E5);
        assert_eq!(xterm_256(8), 0x7F7F7F);
        assert_eq!(xterm_256(15), 0xFFFFFF);

        assert_eq!(xterm_256(16), 0x000000);
        assert_eq!(xterm_256(21), 0x0000FF);
        assert_eq!(xterm_256(196), 0xFF0000);
        assert_eq!(xterm_256(231), 0xFFFFFF);
        assert_eq!(xterm_256(67), 0x5F87AF);

        assert_eq!(xterm_256(232), 0x080808);
        assert_eq!(xterm_256(255), 0xEEEEEE);
    }

    #[test]
    fn default_colors_are_transparent_and_palette_colors_resolve() {
        let colors = Colors::default();

        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Foreground), &colors),
            DEFAULT_COLOR
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Background), &colors),
            DEFAULT_COLOR
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Cursor), &colors),
            DEFAULT_COLOR
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Red), &colors),
            ANSI16[1]
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::BrightWhite), &colors),
            ANSI16[15]
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::DimGreen), &colors),
            ANSI16[2]
        );
        assert_eq!(resolve_color(VteColor::Indexed(196), &colors), 0xFF0000);
        assert_eq!(
            resolve_color(
                VteColor::Spec(Rgb {
                    r: 0x12,
                    g: 0x34,
                    b: 0x56
                }),
                &colors
            ),
            0x123456
        );
    }

    #[test]
    fn palette_overrides_take_precedence() {
        let mut colors = Colors::default();
        colors[1] = Some(Rgb { r: 1, g: 2, b: 3 });
        colors[NamedColor::Foreground] = Some(Rgb { r: 9, g: 8, b: 7 });
        colors[196] = Some(Rgb {
            r: 10,
            g: 20,
            b: 30,
        });

        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Red), &colors),
            0x010203
        );
        assert_eq!(
            resolve_color(VteColor::Named(NamedColor::Foreground), &colors),
            0x090807
        );
        assert_eq!(resolve_color(VteColor::Indexed(196), &colors), 0x0A141E);
    }

    #[test]
    fn rgb_conversions_roundtrip() {
        let rgb = Rgb {
            r: 0xAB,
            g: 0xCD,
            b: 0xEF,
        };

        assert_eq!(rgb_to_u32(rgb), 0x00ABCDEF);
        assert_eq!(rgb_from_u32(0x00ABCDEF), rgb);
    }

    #[test]
    fn cells_convert_text_and_attributes() {
        let colors = Colors::default();
        let cell = Cell {
            c: 'x',
            fg: VteColor::Indexed(2),
            bg: VteColor::Spec(Rgb {
                r: 0x10,
                g: 0x20,
                b: 0x30,
            }),
            flags: Flags::BOLD | Flags::ITALIC | Flags::UNDERLINE | Flags::DIM | Flags::STRIKEOUT,
            ..Cell::default()
        };

        let wire = cell_to_wire(&cell, &colors);

        assert_eq!(wire.0, "x");
        assert_eq!(wire.1, ANSI16[2]);
        assert_eq!(wire.2, 0x102030);
        assert_eq!(
            wire.3,
            ATTR_BOLD | ATTR_ITALIC | ATTR_UNDERLINE | ATTR_DIM | ATTR_STRIKE
        );
    }

    #[test]
    fn inverse_sets_reverse_attr_and_underline_variants_set_attr() {
        let colors = Colors::default();
        let cell = Cell {
            c: 'q',
            fg: VteColor::Named(NamedColor::Red),
            bg: VteColor::Named(NamedColor::Blue),
            flags: Flags::INVERSE | Flags::UNDERCURL,
            ..Cell::default()
        };

        let wire = cell_to_wire(&cell, &colors);

        assert_eq!(wire.1, ANSI16[1]);
        assert_eq!(wire.2, ANSI16[4]);
        assert_eq!(wire.3, ATTR_UNDERLINE | ATTR_REVERSE);

        for flag in [
            Flags::DOUBLE_UNDERLINE,
            Flags::DOTTED_UNDERLINE,
            Flags::DASHED_UNDERLINE,
        ] {
            let decorated = Cell {
                flags: flag,
                ..Cell::default()
            };
            assert_eq!(cell_to_wire(&decorated, &colors).3, ATTR_UNDERLINE);
        }
    }

    #[test]
    fn special_cells_become_spacers_or_blanks() {
        let colors = Colors::default();

        let spacer = Cell {
            flags: Flags::WIDE_CHAR_SPACER,
            ..Cell::default()
        };
        assert_eq!(cell_to_wire(&spacer, &colors).0, "");

        let leading = Cell {
            flags: Flags::LEADING_WIDE_CHAR_SPACER,
            ..Cell::default()
        };
        assert_eq!(cell_to_wire(&leading, &colors).0, "");

        let hidden = Cell {
            c: 's',
            flags: Flags::HIDDEN,
            ..Cell::default()
        };
        assert_eq!(cell_to_wire(&hidden, &colors).0, " ");

        let nul = Cell {
            c: '\0',
            ..Cell::default()
        };
        assert_eq!(cell_to_wire(&nul, &colors).0, " ");

        let control = Cell {
            c: '\u{7}',
            ..Cell::default()
        };
        assert_eq!(cell_to_wire(&control, &colors).0, " ");
    }

    #[test]
    fn combining_characters_are_appended_to_symbol() {
        let colors = Colors::default();
        let mut cell = Cell {
            c: 'e',
            ..Cell::default()
        };
        cell.push_zerowidth('\u{0301}');

        let wire = cell_to_wire(&cell, &colors);

        assert_eq!(wire.0, "e\u{0301}");
    }

    #[test]
    fn modes_decode_terminal_flags() {
        let modes = modes_from_flags(
            TermMode::APP_CURSOR
                | TermMode::BRACKETED_PASTE
                | TermMode::ALT_SCREEN
                | TermMode::FOCUS_IN_OUT
                | TermMode::SGR_MOUSE
                | TermMode::UTF8_MOUSE
                | TermMode::ALTERNATE_SCROLL
                | TermMode::MOUSE_REPORT_CLICK,
        );

        assert!(modes.app_cursor);
        assert!(modes.bracketed_paste);
        assert!(modes.alt_screen);
        assert!(modes.focus_events);
        assert!(modes.mouse_sgr);
        assert!(modes.mouse_utf8);
        assert!(modes.alternate_scroll);
        assert_eq!(modes.mouse_reporting, MouseReporting::Click);

        assert_eq!(
            modes_from_flags(TermMode::MOUSE_DRAG | TermMode::MOUSE_REPORT_CLICK).mouse_reporting,
            MouseReporting::Drag
        );
        assert_eq!(
            modes_from_flags(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG).mouse_reporting,
            MouseReporting::Motion
        );
        assert_eq!(
            modes_from_flags(TermMode::empty()).mouse_reporting,
            MouseReporting::Off
        );
    }

    #[test]
    fn initial_delta_is_full_and_matches_dimensions() {
        let (mut term, _parser) = test_term();
        let mut caches = DeltaCaches::default();

        let delta = pending_delta_for(&mut term, 3, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial damage is full");

        assert_eq!(delta.pane, 3);
        assert_eq!(delta.rev, 1);
        assert_eq!(delta.cols, TEST_COLS);
        assert_eq!(delta.rows, TEST_ROWS);
        let lines = full_line_texts(&delta);
        assert_eq!(lines.len(), TEST_ROWS as usize);
        for line in &lines {
            assert_eq!(line.chars().count(), TEST_COLS as usize);
        }
        assert!(delta.cursor.visible);
        assert_eq!((delta.cursor.row, delta.cursor.col), (0, 0));
        assert_eq!(delta.cursor.shape, CursorShapeView::Block);
        assert_eq!(delta.display_offset, 0);
    }

    #[test]
    fn written_text_produces_partial_rows() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        feed(&mut term, &mut parser, b"hi");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after output");

        assert_eq!(delta.rev, 2);
        assert!(matches!(delta.body, DeltaBody::Partial { .. }));
        let rows = partial_rows(&delta);
        let (_row, text) = rows
            .iter()
            .find(|(row, _)| *row == 0)
            .expect("row 0 is damaged");
        assert!(text.starts_with("hi"), "unexpected row 0 text: {text:?}");
        assert_eq!((delta.cursor.row, delta.cursor.col), (0, 2));
        if let DeltaBody::Partial { lines } = &delta.body {
            for update in lines {
                assert_eq!(update.line.cells.len(), TEST_COLS as usize);
            }
        }
    }

    #[test]
    fn partial_delta_lists_damaged_rows_once_in_ascending_order() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        // Damage the same rows several times and in non-ascending order.
        feed(&mut term, &mut parser, b"\x1b[4;1Hd\x1b[2;1Hb\x1b[1;1Ha");
        feed(&mut term, &mut parser, b"\x1b[1;1HZ\x1b[4;1He");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after output");

        let rows: Vec<u16> = partial_rows(&delta)
            .into_iter()
            .map(|(row, _)| row)
            .collect();
        assert!(!rows.is_empty());
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(rows.contains(&0));
        assert!(rows.contains(&3));
    }

    #[test]
    fn cursor_movement_and_modes_are_reported() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        feed(&mut term, &mut parser, b"\x1b[2;3H\x1b[?1h");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after cursor move");

        assert_eq!((delta.cursor.row, delta.cursor.col), (1, 2));
        assert!(delta.modes.app_cursor);
        assert_eq!(delta.rev, 2);
        let rows = partial_rows(&delta);
        assert!(
            rows.iter().any(|(row, _)| *row == 1),
            "cursor row should be damaged"
        );
    }

    #[test]
    fn bracketed_paste_and_alt_screen_modes_are_tracked() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        feed(&mut term, &mut parser, b"\x1b[?2004h");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after bracketed paste");
        assert!(delta.modes.bracketed_paste);
        assert!(!delta.modes.alt_screen);

        feed(&mut term, &mut parser, b"\x1b[?1049h\x1b[?1004h");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after alt screen");
        assert!(delta.modes.alt_screen);
        assert!(delta.modes.focus_events);
        assert_eq!(delta.rev, 3);
    }

    #[test]
    fn scroll_display_change_forces_full_delta() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");
        // Produce enough scrollback for scrolling up to be possible.
        for i in 0..20 {
            feed(&mut term, &mut parser, format!("line{i}\r\n").as_bytes());
        }
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false);
        let before = caches.sent_rev;

        term.scroll_display(Scroll::Delta(2));
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after scrolling display");

        assert!(
            matches!(&delta.body, DeltaBody::Full { lines } if lines.len() == TEST_ROWS as usize),
            "scroll change must produce a full delta of the viewport height"
        );
        assert_eq!(delta.display_offset, 2);
        assert_eq!(delta.rev, before + 1);
        assert!(
            !delta.cursor.visible,
            "cursor is hidden while scrolled back"
        );
    }

    #[test]
    fn resize_forces_full_delta_with_new_dimensions() {
        let (mut term, _parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        term.resize(PaneSize { cols: 20, rows: 6 });
        let delta = pending_delta_for(&mut term, 1, (20, 6), &mut caches, false)
            .expect("delta after resize");

        assert!(matches!(delta.body, DeltaBody::Full { .. }));
        assert_eq!((delta.cols, delta.rows), (20, 6));
        let lines = full_line_texts(&delta);
        assert_eq!(lines.len(), 6);
        assert!(lines.iter().all(|line| line.chars().count() == 20));
    }

    #[test]
    fn force_full_produces_full_delta_and_bumps_rev() {
        let (mut term, _parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, true)
            .expect("forced delta");

        assert!(matches!(delta.body, DeltaBody::Full { .. }));
        assert_eq!(delta.rev, 2);
        assert_eq!(full_line_texts(&delta).len(), TEST_ROWS as usize);
    }

    #[test]
    fn synchronized_update_output_is_buffered_until_flushed() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        // Begin synchronized update (DEC 2026), print text, do not end it yet.
        feed(&mut term, &mut parser, b"\x1b[?2026hhello");
        assert!(parser.sync_bytes_count() > 0);
        assert!(parser.sync_timeout().sync_timeout().is_some());

        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("cursor damage delta");
        let rows = partial_rows(&delta);
        assert!(
            rows.iter().all(|(_, text)| !text.starts_with("hello")),
            "buffered text must not be rendered before the sync flush"
        );

        // End synchronized update and apply buffered bytes.
        parser.stop_sync(&mut term);
        assert_eq!(parser.sync_bytes_count(), 0);
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after sync flush");
        let rows = partial_rows(&delta);
        let (_, text) = rows
            .iter()
            .find(|(row, _)| *row == 0)
            .expect("row 0 updated");
        assert!(text.starts_with("hello"), "unexpected row 0: {text:?}");
    }

    #[test]
    fn hidden_cursor_and_beam_shape_are_reflected() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");

        // DECSCUSR 5 = blinking bar (beam); DECTCEM reset hides the cursor.
        feed(&mut term, &mut parser, b"\x1b[5 q\x1b[?25l");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after cursor style change");

        assert!(!delta.cursor.visible);
        assert_eq!(delta.cursor.shape, CursorShapeView::Hidden);

        feed(&mut term, &mut parser, b"\x1b[?25h\x1b[3 q");
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after cursor style change");
        assert!(delta.cursor.visible);
        assert_eq!(delta.cursor.shape, CursorShapeView::Underline);
    }

    #[test]
    fn wide_characters_fill_two_cells() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, true)
            .expect("full delta");

        feed(&mut term, &mut parser, "中a".as_bytes());
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after wide char");
        let rows = partial_rows(&delta);
        let (_, text) = rows
            .iter()
            .find(|(row, _)| *row == 0)
            .expect("row 0 updated");

        assert!(text.starts_with("中"), "unexpected row 0: {text:?}");
        // Row text has cols entries; the spacer contributes an empty string.
        assert_eq!(text.chars().count(), (TEST_COLS as usize) - 1);
    }

    #[test]
    fn supplementary_private_use_icon_is_one_cell() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{F0001}\u{F1AF1}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..3], ["\u{F0001}", "\u{F1AF1}", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 3);
    }

    #[test]
    fn bmp_private_use_icon_is_one_cell() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{E0B0}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..2], ["\u{E0B0}", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 2);
    }

    #[test]
    fn combining_mark_joins_base_cell() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "e\u{0301}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..2], ["e\u{0301}", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 2);
    }

    #[test]
    fn vs16_emoji_occupies_two_cells() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{2764}\u{FE0F}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..3], ["\u{2764}\u{FE0F}", "", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 3);
    }

    #[test]
    fn regional_indicator_flag_occupies_two_cells() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{1F1F7}\u{1F1FA}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..3], ["\u{1F1F7}\u{1F1FA}", "", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 3);

        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{1F1F7}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..2], ["\u{1F1F7}", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 2);
    }

    #[test]
    fn zwj_family_is_single_wide_cell() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(
            &mut term,
            &mut parser,
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}a".as_bytes(),
        );
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(
            &cells[..3],
            ["\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", "", "a"]
        );
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 3);
    }

    #[test]
    fn skin_tone_and_keycap_clusters() {
        for cluster in ["\u{1F44D}\u{1F3FD}", "1\u{FE0F}\u{20E3}"] {
            let (mut term, mut parser) = test_term();
            let input = format!("{cluster}a");
            feed_graphemes(&mut term, &mut parser, input.as_bytes());
            let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
            let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
            assert_eq!(&cells[..3], [cluster, "", "a"], "cluster {cluster:?}");
            let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
            assert_eq!(cursor.col, 3, "cluster {cluster:?}");
        }
    }

    #[test]
    fn kana_combining_mark_is_one_wide_cluster() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{304B}\u{3099}a".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&cells[..3], ["\u{304B}\u{3099}", "", "a"]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!(cursor.col, 3);
    }

    #[test]
    fn wide_cluster_at_row_edge_wraps_like_wide_char() {
        let (mut term, mut parser) = test_term();
        let input = format!("{}\u{2764}\u{FE0F}", "a".repeat(TEST_COLS as usize - 1));
        feed_graphemes(&mut term, &mut parser, input.as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let row0: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&row0[..9], ["a", "a", "a", "a", "a", "a", "a", "a", "a"]);
        assert_eq!(row0[9], "");
        let row1: Vec<&str> = lines[1].cells.iter().map(|cell| cell.0.as_str()).collect();
        assert_eq!(&row1[..2], ["\u{2764}\u{FE0F}", ""]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!((cursor.row, cursor.col), (1, 2));
    }

    #[test]
    fn control_sequences_flush_pending_cluster() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "\u{2764}\x1b[0m\u{FE0F}".as_bytes());
        let lines = full_lines(&term, TEST_COLS, TEST_ROWS, 0);
        let cells: Vec<&str> = lines[0].cells.iter().map(|cell| cell.0.as_str()).collect();
        // The heart is flushed as a narrow cell before SGR; the later VS16 attaches to it.
        assert_eq!(&cells[..2], ["\u{2764}\u{FE0F}", " "]);
        let (cursor, _) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 0);
        assert_eq!((cursor.row, cursor.col), (0, 1));
    }

    fn fed_row_text_sized(cols: u16, input: &str) -> String {
        let (mut term, mut parser) = test_term_sized(cols, TEST_ROWS);
        feed_graphemes(&mut term, &mut parser, input.as_bytes());
        let lines = full_lines(&term, cols, TEST_ROWS, 0);
        row_text(&lines[0])
    }

    #[test]
    fn ascii_brackets_and_cyrillic_interleave_preserved() {
        let all_printable: String = (0x20u8..=0x7e).map(char::from).collect();
        let mut cases = vec![
            "[1]-Статус".to_string(),
            "[Сводка коммита]".to_string(),
            "[[[]]]".to_string(),
            "a[b]c".to_string(),
            "Статус[]".to_string(),
            "[]".repeat(30),
            all_printable,
        ];
        cases.push(format!(
            "{}\u{2764}\u{FE0F}[x]\u{1F1F7}\u{1F1FA}[1]-Статус\u{1F44D}\u{1F3FD}[[[]]]",
            "a".repeat(30)
        ));

        for input in cases {
            let text = fed_row_text_sized(120, &input);
            assert!(
                text.starts_with(&input),
                "input {input:?} was not preserved in {text:?}"
            );
        }

        assert_eq!(
            fed_row_text_sized(120, "[1]-Статус").trim_end(),
            "[1]-Статус"
        );
    }

    #[test]
    fn sgr_interleaved_brackets_are_preserved() {
        let (mut term, mut parser) = test_term_sized(120, TEST_ROWS);
        feed_graphemes(
            &mut term,
            &mut parser,
            "\x1b[31m[\x1b[0mСводка\x1b[36m]\x1b[0m[1]-Статус".as_bytes(),
        );
        let lines = full_lines(&term, 120, TEST_ROWS, 0);
        let text = row_text(&lines[0]);
        assert!(
            text.starts_with("[Сводка][1]-Статус"),
            "unexpected row: {text:?}"
        );
    }

    #[test]
    fn ascii_brackets_survive_chunk_splits() {
        let input = "[1]-Статус[[[]]]a[b]c[]";
        for split in 0..=input.len() {
            if !input.is_char_boundary(split) {
                continue;
            }
            let (mut term, mut parser) = test_term_sized(120, TEST_ROWS);
            feed_graphemes(&mut term, &mut parser, &input.as_bytes()[..split]);
            feed_graphemes(&mut term, &mut parser, &input.as_bytes()[split..]);
            let lines = full_lines(&term, 120, TEST_ROWS, 0);
            let text = row_text(&lines[0]);
            assert!(
                text.starts_with(input),
                "split at {split} lost characters: {text:?}"
            );
        }
    }

    #[test]
    fn extract_row_is_safe_outside_the_grid() {
        let (mut term, mut parser) = test_term();
        feed(&mut term, &mut parser, b"hi");

        // A row beyond the screen height yields a blank row of the requested width.
        let line = extract_row(&term, 50, TEST_COLS, 0);
        assert_eq!(line.cells.len(), TEST_COLS as usize);
        assert_eq!(row_text(&line).trim(), "");

        // Requesting more columns than the grid holds pads blank cells.
        let line = extract_row(&term, 0, TEST_COLS + 4, 0);
        assert_eq!(line.cells.len(), TEST_COLS as usize + 4);
        assert!(row_text(&line).starts_with("hi"));

        // A huge display offset behaves like an empty viewport.
        let line = extract_row(&term, 0, TEST_COLS, 9_999);
        assert_eq!(row_text(&line).trim(), "");
    }

    #[test]
    fn cursor_and_modes_helper_reports_scrollback_offset() {
        let (mut term, mut parser) = test_term();
        for i in 0..20 {
            feed(&mut term, &mut parser, format!("line{i}\r\n").as_bytes());
        }
        term.scroll_display(Scroll::Delta(1));

        let (cursor, _modes) = cursor_and_modes(&term, TEST_COLS, TEST_ROWS, 1);

        assert!(!cursor.visible);
    }

    use alacritty_terminal::index::Side;
    use alacritty_terminal::selection::{Selection, SelectionType};

    fn select_cells(term: &mut Term<VoidListener>, start: (usize, usize), end: (usize, usize)) {
        let start = Point::new(Line(start.0 as i32), Column(start.1));
        let end = Point::new(Line(end.0 as i32), Column(end.1));
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        term.selection = Some(selection);
    }

    #[test]
    fn selection_sets_reverse_attr_and_forces_full_delta() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");
        // TEST_COLS is 10: "hello world" wraps as "hello worl" / "d".
        feed(&mut term, &mut parser, b"hello world");
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false);
        assert!(!caches.last_selection);

        select_cells(&mut term, (0, 0), (0, 4));
        assert_eq!(term.selection_to_string().as_deref(), Some("hello"));
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after setting selection");
        assert!(
            matches!(delta.body, DeltaBody::Full { .. }),
            "selection change forces a full delta"
        );
        let DeltaBody::Full { lines } = &delta.body else {
            unreachable!();
        };
        let row0 = &lines[0].cells;
        assert_eq!(row0[0].0, "h");
        assert_eq!((row0[0].1, row0[0].2), (DEFAULT_COLOR, DEFAULT_COLOR));
        assert_ne!(row0[0].3 & ATTR_REVERSE, 0);
        assert_ne!(row0[4].3 & ATTR_REVERSE, 0);
        // The next cell is outside the selection.
        assert_eq!(row0[5].3 & ATTR_REVERSE, 0);
        assert_eq!((row0[5].1, row0[5].2), (DEFAULT_COLOR, DEFAULT_COLOR));
        // Unselected rows stay untouched.
        assert_eq!(lines[1].cells[0].3 & ATTR_REVERSE, 0);
        assert_eq!(
            (lines[1].cells[0].1, lines[1].cells[0].2),
            (DEFAULT_COLOR, DEFAULT_COLOR)
        );
        assert!(selection_range(&term).is_some());

        // Clearing the selection emits a full delta with the reverse bit cleared.
        term.selection = None;
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("delta after clearing selection");
        assert!(
            matches!(delta.body, DeltaBody::Full { .. }),
            "clearing selection forces a full delta"
        );
        let DeltaBody::Full { lines } = &delta.body else {
            unreachable!();
        };
        assert_eq!(lines[0].cells[0].3 & ATTR_REVERSE, 0);
        assert_eq!(
            (lines[0].cells[0].1, lines[0].cells[0].2),
            (DEFAULT_COLOR, DEFAULT_COLOR)
        );
        assert!(selection_range(&term).is_none());
    }

    #[test]
    fn empty_selection_is_not_treated_as_active() {
        let (mut term, mut parser) = test_term();
        let mut caches = DeltaCaches::default();
        let _ = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false)
            .expect("initial full delta");
        feed(&mut term, &mut parser, b"hello");

        // A selection that was never extended (start anchor equals end anchor with the same
        // side) is empty.
        term.selection = Some(Selection::new(
            SelectionType::Simple,
            Point::new(Line(0), Column(0)),
            Side::Left,
        ));
        assert!(term.selection.is_some());
        assert_eq!(term.selection_to_string(), None);
        assert!(selection_range(&term).is_none());
        let delta = pending_delta_for(&mut term, 1, (TEST_COLS, TEST_ROWS), &mut caches, false);
        assert!(
            delta.is_none_or(|delta| !matches!(delta.body, DeltaBody::Full { .. })),
            "an empty selection must not force a full delta"
        );

        // Extending it turns it into a real selection.
        if let Some(selection) = term.selection.as_mut() {
            selection.update(Point::new(Line(0), Column(0)), Side::Right);
        }
        assert_eq!(term.selection_to_string().as_deref(), Some("h"));
        assert!(selection_range(&term).is_some());
    }

    #[test]
    fn selection_toggles_reverse_and_covers_wide_spacers() {
        let colors = Colors::default();
        let cell = Cell {
            c: 'q',
            fg: VteColor::Named(NamedColor::Red),
            bg: VteColor::Named(NamedColor::Blue),
            flags: Flags::INVERSE,
            ..Cell::default()
        };
        let selected = cell_to_wire_selected(&cell, &colors, true);
        // INVERSE XOR selection clears the reverse flag (normal colors), visible as a highlight.
        assert_eq!((selected.1, selected.2), (ANSI16[1], ANSI16[4]));
        assert_eq!(selected.3 & ATTR_REVERSE, 0);
        let unselected = cell_to_wire_selected(&cell, &colors, false);
        assert_eq!((unselected.1, unselected.2), (ANSI16[1], ANSI16[4]));
        assert_ne!(unselected.3 & ATTR_REVERSE, 0);

        // Selecting the first half of a wide character also highlights its trailing spacer.
        let (mut term, mut parser) = test_term();
        feed(&mut term, &mut parser, "中a".as_bytes());
        select_cells(&mut term, (0, 0), (0, 0));
        let row = extract_row(&term, 0, TEST_COLS, 0);
        assert_eq!(row.cells[0].0, "中");
        assert_eq!(row.cells[1].0, "");
        assert_eq!(
            (row.cells[0].1, row.cells[0].2),
            (DEFAULT_COLOR, DEFAULT_COLOR)
        );
        assert_eq!(
            (row.cells[1].1, row.cells[1].2),
            (DEFAULT_COLOR, DEFAULT_COLOR)
        );
        assert_ne!(row.cells[0].3 & ATTR_REVERSE, 0);
        assert_ne!(row.cells[1].3 & ATTR_REVERSE, 0);
        assert_eq!(row.cells[2].3 & ATTR_REVERSE, 0);
    }

    #[test]
    fn selection_covers_grapheme_cluster_wide_cell() {
        let (mut term, mut parser) = test_term();
        feed_graphemes(&mut term, &mut parser, "a\u{2764}\u{FE0F}b".as_bytes());
        select_cells(&mut term, (0, 1), (0, 1));

        let row = extract_row(&term, 0, TEST_COLS, 0);
        assert_eq!(row.cells[0].0, "a");
        assert_eq!(row.cells[1].0, "\u{2764}\u{FE0F}");
        assert_eq!(row.cells[2].0, "");
        assert_eq!(row.cells[3].0, "b");
        assert_ne!(row.cells[1].3 & ATTR_REVERSE, 0);
        assert_ne!(row.cells[2].3 & ATTR_REVERSE, 0);
        assert_eq!(row.cells[3].3 & ATTR_REVERSE, 0);
    }
}
