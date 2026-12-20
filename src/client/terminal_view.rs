//! Renders a pane [`ViewportState`] into a ratatui [`Buffer`].

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::config::CursorStyle;
use crate::protocol::{
    ATTR_BOLD, ATTR_DIM, ATTR_ITALIC, ATTR_REVERSE, ATTR_STRIKE, ATTR_UNDERLINE, CellWire,
    CursorShapeView, DEFAULT_COLOR,
};

use super::app::ViewportState;

/// Converts a `0x00RRGGBB` value into a ratatui color.
pub fn rgb_color(value: u32) -> Color {
    Color::Rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

/// Converts a wire color into a ratatui color; [`DEFAULT_COLOR`] stays transparent.
pub fn wire_color(value: u32) -> Color {
    if value == DEFAULT_COLOR {
        Color::Reset
    } else {
        rgb_color(value)
    }
}

/// Builds the ratatui style of a wire cell.
pub fn cell_style(cell: &CellWire) -> Style {
    let mut modifiers = Modifier::empty();
    let attrs = cell.3;
    if attrs & ATTR_BOLD != 0 {
        modifiers |= Modifier::BOLD;
    }
    if attrs & ATTR_ITALIC != 0 {
        modifiers |= Modifier::ITALIC;
    }
    if attrs & ATTR_UNDERLINE != 0 {
        modifiers |= Modifier::UNDERLINED;
    }
    if attrs & ATTR_DIM != 0 {
        modifiers |= Modifier::DIM;
    }
    if attrs & ATTR_STRIKE != 0 {
        modifiers |= Modifier::CROSSED_OUT;
    }
    if attrs & ATTR_REVERSE != 0 {
        modifiers |= Modifier::REVERSED;
    }
    Style::default()
        .fg(wire_color(cell.1))
        .bg(wire_color(cell.2))
        .add_modifier(modifiers)
}

/// One-cell glyph used for the beam cursor (wide enough to see on a transparent background).
pub const BEAM_CURSOR_GLYPH: &str = "▏";

/// How the terminal cursor should be drawn for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorRender {
    /// Configured cursor shape.
    pub style: CursorStyle,
    /// Derived theme color used for the beam cursor glyph.
    pub color: Color,
    /// Blink phase: when `false` the cursor is temporarily hidden.
    pub blink_on: bool,
}

/// Renders the visible cells and (when `focused`) the cursor of `vp` into `area`.
///
/// The viewport is clipped to `area`. Cells with an empty symbol are the continuation halves of
/// wide characters (or leading spacers): their style is applied without touching the symbol.
/// The displayed cursor shape follows [`CursorRender::style`] and is skipped while blinking off
/// or when the app hides the cursor.
pub fn render_viewport(
    buf: &mut Buffer,
    area: Rect,
    vp: &ViewportState,
    focused: bool,
    cursor: CursorRender,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let rows = vp.rows.min(area.height);
    let cols = vp.cols.min(area.width);

    for r in 0..rows {
        let Some(line) = vp.lines.get(r as usize) else {
            continue;
        };
        for c in 0..cols {
            let Some(cell) = line.get(c as usize) else {
                continue;
            };
            let x = area.x + c;
            let y = area.y + r;
            let style = cell_style(cell);

            if cell.0.is_empty() {
                // Spacer / wide-char continuation: keep the symbol governed by the leading cell.
                if let Some(target) = buf.cell_mut((x, y)) {
                    target.set_style(style);
                }
                continue;
            }

            let width = UnicodeWidthStr::width(cell.0.as_str());
            if width >= 2 {
                if c + 1 < cols {
                    buf.set_stringn(x, y, cell.0.as_str(), 2, style);
                    if let Some(continuation) = buf.cell_mut((x + 1, y)) {
                        continuation.set_style(style);
                    }
                } else {
                    // A wide character cannot be split at the right edge; draw a blank instead.
                    buf.set_stringn(x, y, " ", 1, style);
                }
            } else if width == 1 {
                buf.set_stringn(x, y, cell.0.as_str(), 1, style);
            } else {
                buf.set_stringn(x, y, " ", 1, style);
            }
        }
    }

    if focused && cursor.blink_on && vp.cursor.visible && vp.display_offset == 0 {
        draw_cursor(buf, area, vp, cursor);
    }
}

fn draw_cursor(buf: &mut Buffer, area: Rect, vp: &ViewportState, cursor: CursorRender) {
    let r = vp.cursor.row;
    let c = vp.cursor.col;
    if r >= vp.rows || c >= vp.cols || r >= area.height || c >= area.width {
        return;
    }
    if vp.cursor.shape == CursorShapeView::Hidden {
        return;
    }
    let Some(cell) = buf.cell_mut((area.x + c, area.y + r)) else {
        return;
    };
    match cursor.style {
        CursorStyle::Block => {
            // Reverse the cell instead of swapping colors so the cursor is visible even when the
            // terminal default colors are transparent.
            cell.modifier |= Modifier::REVERSED;
        }
        CursorStyle::Underline => {
            cell.modifier |= Modifier::UNDERLINED;
        }
        CursorStyle::Beam => {
            // A narrow vertical bar at the left edge of the cell, drawn in the accent color.
            cell.set_symbol(BEAM_CURSOR_GLYPH);
            cell.set_fg(cursor.color);
            cell.modifier.remove(Modifier::REVERSED);
            cell.modifier.remove(Modifier::UNDERLINED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::app::{ViewportState, blank_cell};
    use crate::protocol::{
        ATTR_BOLD, ATTR_ITALIC, CursorView, DeltaBody, LineView, PaneDelta, PaneModes,
    };

    fn cell(symbol: &str, fg: u32, bg: u32, attrs: u8) -> CellWire {
        CellWire(symbol.to_string(), fg, bg, attrs)
    }

    fn viewport(cols: u16, rows: u16, lines: Vec<Vec<CellWire>>) -> ViewportState {
        ViewportState {
            cols,
            rows,
            lines,
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
            rev: 1,
        }
    }

    fn cursor(style: CursorStyle) -> CursorRender {
        CursorRender {
            style,
            color: crate::theme::DEFAULT_THEME.cursor,
            blink_on: true,
        }
    }

    fn buffer_text(buf: &Buffer, area: Rect) -> Vec<String> {
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(area.x + x, area.y + y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn renders_text_and_styles_into_buffer() {
        let area = Rect::new(0, 0, 6, 2);
        let mut buf = Buffer::empty(area);
        let mut row0: Vec<CellWire> = "hello!"
            .chars()
            .map(|c| cell(&c.to_string(), 0x112233, 0x445566, ATTR_BOLD | ATTR_ITALIC))
            .collect();
        row0.resize(6, blank_cell());
        let vp = viewport(6, 2, vec![row0, vec![blank_cell(); 6]]);

        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));

        assert_eq!(buffer_text(&buf, area), vec!["hello!", "      "]);
        let styled = &buf[(0, 0)];
        assert_eq!(styled.fg, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(styled.bg, Color::Rgb(0x44, 0x55, 0x66));
        assert!(styled.modifier.contains(Modifier::BOLD));
        assert!(styled.modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn wide_characters_occupy_two_columns() {
        let area = Rect::new(0, 0, 5, 1);
        let mut buf = Buffer::empty(area);
        let row = vec![
            cell("中", 0xD4D4D4, 0x1C1C1C, 0),
            cell("", 0xD4D4D4, 0x1C1C1C, 0),
            cell("a", 0xD4D4D4, 0x1C1C1C, 0),
            blank_cell(),
            blank_cell(),
        ];
        let vp = viewport(5, 1, vec![row]);

        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));

        assert_eq!(buf[(0, 0)].symbol(), "中");
        assert_eq!(buf[(2, 0)].symbol(), "a");
    }

    #[test]
    fn wide_character_at_right_edge_becomes_blank() {
        let area = Rect::new(0, 0, 3, 1);
        let mut buf = Buffer::empty(area);
        let row = vec![
            cell("a", 0xD4D4D4, 0x1C1C1C, 0),
            cell("b", 0xD4D4D4, 0x1C1C1C, 0),
            cell("中", 0xFF0000, 0x1C1C1C, 0),
        ];
        let vp = viewport(3, 1, vec![row]);

        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));

        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert_eq!(buf[(1, 0)].symbol(), "b");
        assert_eq!(buf[(2, 0)].symbol(), " ");
        assert_eq!(buf[(2, 0)].fg, Color::Rgb(0xFF, 0, 0));
    }

    #[test]
    fn block_cursor_reverses_when_focused() {
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        let row = vec![
            cell("a", 0xAAAAAA, 0x111111, 0),
            cell("b", 0xBBBBBB, 0x222222, 0),
            blank_cell(),
            blank_cell(),
        ];
        let mut vp = viewport(4, 1, vec![row]);
        vp.cursor = CursorView {
            row: 0,
            col: 1,
            visible: true,
            shape: CursorShapeView::Block,
        };

        render_viewport(&mut buf, area, &vp, true, cursor(CursorStyle::Block));

        let cursor_cell = &buf[(1, 0)];
        assert_eq!(cursor_cell.symbol(), "b");
        assert_eq!(cursor_cell.fg, Color::Rgb(0xBB, 0xBB, 0xBB));
        assert_eq!(cursor_cell.bg, Color::Rgb(0x22, 0x22, 0x22));
        assert!(cursor_cell.modifier.contains(Modifier::REVERSED));

        // Unfocused viewports do not draw the cursor.
        let mut buf = Buffer::empty(area);
        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));
        assert_eq!(buf[(1, 0)].fg, Color::Rgb(0xBB, 0xBB, 0xBB));
        assert_eq!(buf[(1, 0)].bg, Color::Rgb(0x22, 0x22, 0x22));
        assert!(!buf[(1, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn cursor_styles_render_distinct_shapes() {
        let area = Rect::new(0, 0, 3, 1);
        let make_vp = |shape: CursorShapeView| {
            let mut vp = viewport(
                3,
                1,
                vec![vec![
                    cell("a", 0xAAAAAA, 0x111111, 0),
                    blank_cell(),
                    blank_cell(),
                ]],
            );
            vp.cursor = CursorView {
                row: 0,
                col: 0,
                visible: true,
                shape,
            };
            vp
        };

        // Block: reverses the cell, keeps the glyph.
        let mut buf = Buffer::empty(area);
        render_viewport(
            &mut buf,
            area,
            &make_vp(CursorShapeView::Block),
            true,
            cursor(CursorStyle::Block),
        );
        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert!(buf[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(0, 0)].modifier.contains(Modifier::UNDERLINED));

        // Underline: underlines the original glyph, never reversed.
        let mut buf = Buffer::empty(area);
        render_viewport(
            &mut buf,
            area,
            &make_vp(CursorShapeView::Underline),
            true,
            cursor(CursorStyle::Underline),
        );
        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert!(buf[(0, 0)].modifier.contains(Modifier::UNDERLINED));
        assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));

        // Beam: replaces the cell with a one-cell vertical bar in the cursor color.
        let mut buf = Buffer::empty(area);
        render_viewport(
            &mut buf,
            area,
            &make_vp(CursorShapeView::Beam),
            true,
            cursor(CursorStyle::Beam),
        );
        assert_eq!(buf[(0, 0)].symbol(), BEAM_CURSOR_GLYPH);
        assert_eq!(buf[(0, 0)].fg, crate::theme::DEFAULT_THEME.cursor);
        assert!(!buf[(0, 0)].modifier.contains(Modifier::UNDERLINED));
        assert!(!buf[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert_eq!(unicode_width::UnicodeWidthStr::width(BEAM_CURSOR_GLYPH), 1);

        // Block style still overrides an app-requested beam shape.
        let mut buf = Buffer::empty(area);
        render_viewport(
            &mut buf,
            area,
            &make_vp(CursorShapeView::Beam),
            true,
            cursor(CursorStyle::Block),
        );
        assert!(buf[(0, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn blink_off_and_hidden_cursor_draw_nothing() {
        let area = Rect::new(0, 0, 3, 1);
        for style in [
            CursorStyle::Block,
            CursorStyle::Underline,
            CursorStyle::Beam,
        ] {
            let mut vp = viewport(
                3,
                1,
                vec![vec![
                    cell("a", 0xAAAAAA, 0x111111, 0),
                    blank_cell(),
                    blank_cell(),
                ]],
            );
            vp.cursor = CursorView {
                row: 0,
                col: 0,
                visible: true,
                shape: CursorShapeView::Block,
            };
            let mut buf = Buffer::empty(area);
            render_viewport(
                &mut buf,
                area,
                &vp,
                true,
                CursorRender {
                    style,
                    color: crate::theme::DEFAULT_THEME.cursor,
                    blink_on: false,
                },
            );
            assert_eq!(buf[(0, 0)].symbol(), "a");
            assert_eq!(buf[(0, 0)].fg, Color::Rgb(0xAA, 0xAA, 0xAA));
            assert!(buf[(0, 0)].modifier.is_empty());
        }

        // The app-hidden cursor never draws even with blink on.
        let mut vp = viewport(
            3,
            1,
            vec![vec![
                cell("a", 0xAAAAAA, 0x111111, ATTR_BOLD),
                blank_cell(),
                blank_cell(),
            ]],
        );
        vp.cursor = CursorView {
            row: 0,
            col: 0,
            visible: true,
            shape: CursorShapeView::Hidden,
        };
        let mut buf = Buffer::empty(area);
        render_viewport(&mut buf, area, &vp, true, cursor(CursorStyle::Beam));
        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(0xAA, 0xAA, 0xAA));
    }

    #[test]
    fn viewport_is_clipped_to_area_and_renders_at_offset() {
        let area = Rect::new(2, 1, 3, 2);
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 4));
        let lines = vec![
            vec![
                cell("1", 0xD4D4D4, 0x1C1C1C, 0),
                cell("2", 0xD4D4D4, 0x1C1C1C, 0),
                cell("3", 0xD4D4D4, 0x1C1C1C, 0),
                cell("4", 0xD4D4D4, 0x1C1C1C, 0),
            ],
            vec![
                cell("5", 0xD4D4D4, 0x1C1C1C, 0),
                cell("6", 0xD4D4D4, 0x1C1C1C, 0),
                cell("7", 0xD4D4D4, 0x1C1C1C, 0),
                cell("8", 0xD4D4D4, 0x1C1C1C, 0),
            ],
            vec![
                cell("9", 0xD4D4D4, 0x1C1C1C, 0),
                cell("0", 0xD4D4D4, 0x1C1C1C, 0),
                cell("a", 0xD4D4D4, 0x1C1C1C, 0),
                cell("b", 0xD4D4D4, 0x1C1C1C, 0),
            ],
        ];
        let vp = viewport(4, 3, lines);

        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));

        assert_eq!(buf[(2, 1)].symbol(), "1");
        assert_eq!(buf[(4, 1)].symbol(), "3");
        assert_eq!(buf[(2, 2)].symbol(), "5");
        assert_eq!(buf[(4, 2)].symbol(), "7");
        // Outside the area nothing was written.
        assert_eq!(buf[(0, 0)].symbol(), " ");
    }

    #[test]
    fn attrs_map_to_modifiers() {
        let styled = cell_style(&cell(
            "x",
            0,
            0,
            ATTR_BOLD | ATTR_DIM | ATTR_STRIKE | ATTR_UNDERLINE | ATTR_REVERSE,
        ));
        assert!(styled.add_modifier.contains(Modifier::BOLD));
        assert!(styled.add_modifier.contains(Modifier::DIM));
        assert!(styled.add_modifier.contains(Modifier::CROSSED_OUT));
        assert!(styled.add_modifier.contains(Modifier::UNDERLINED));
        assert!(styled.add_modifier.contains(Modifier::REVERSED));
        assert!(!styled.add_modifier.contains(Modifier::ITALIC));

        // The default color sentinel maps to a transparent (Reset) ratatui color.
        let transparent = cell_style(&cell("x", DEFAULT_COLOR, DEFAULT_COLOR, 0));
        assert_eq!(transparent.fg, Some(Color::Reset));
        assert_eq!(transparent.bg, Some(Color::Reset));
    }

    #[test]
    fn partial_delta_can_be_rendered_end_to_end() {
        // Sanity check that ViewportState::apply + render_viewport cooperate.
        let area = Rect::new(0, 0, 4, 1);
        let mut vp = ViewportState::from_full(&PaneDelta {
            pane: 1,
            rev: 1,
            cols: 4,
            rows: 1,
            body: DeltaBody::Full {
                lines: vec![LineView {
                    cells: vec![
                        cell("a", 0, 0, 0),
                        cell("b", 0, 0, 0),
                        cell("c", 0, 0, 0),
                        cell("d", 0, 0, 0),
                    ],
                }],
            },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        })
        .expect("full delta");
        let applied = vp.apply(&PaneDelta {
            pane: 1,
            rev: 2,
            cols: 4,
            rows: 1,
            body: DeltaBody::Partial {
                lines: vec![crate::protocol::LineUpdate {
                    row: 0,
                    line: LineView {
                        cells: vec![
                            cell("w", 0, 0, 0),
                            cell("x", 0, 0, 0),
                            cell("y", 0, 0, 0),
                            cell("z", 0, 0, 0),
                        ],
                    },
                }],
            },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        });
        assert!(applied);

        let mut buf = Buffer::empty(area);
        render_viewport(&mut buf, area, &vp, false, cursor(CursorStyle::Block));

        assert_eq!(buffer_text(&buf, area), vec!["wxyz"]);
    }
}
