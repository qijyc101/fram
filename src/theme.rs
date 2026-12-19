//! Color parsing shared by the configuration sanitizer and the TUI theme.
//!
//! Supported color values are the classic 16 xterm color names (case-insensitive) and `#rrggbb`
//! hex literals. The returned [`RgbColor`] is converted to a ratatui color by the client and does
//! not depend on ratatui itself.

use crate::terminal::extract::ANSI16;

/// An sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    /// Packs the color into `0x00RRGGBB`.
    pub fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

/// Named colors and their ANSI palette index in [`ANSI16`].
const NAMED_COLORS: &[(&str, usize)] = &[
    ("black", 0),
    ("red", 1),
    ("green", 2),
    ("yellow", 3),
    ("blue", 4),
    ("magenta", 5),
    ("cyan", 6),
    ("gray", 7),
    ("grey", 7),
    ("darkgray", 8),
    ("darkgrey", 8),
    ("lightred", 9),
    ("lightgreen", 10),
    ("lightyellow", 11),
    ("lightblue", 12),
    ("lightmagenta", 13),
    ("lightcyan", 14),
    ("white", 15),
];

/// Parses a color name (`cyan`, `darkgray`, `lightblue`, ...) or a `#rrggbb` hex literal.
///
/// Input is trimmed and compared case-insensitively. Returns `None` for anything else
/// (including the empty string, `reset`, named CSS colors and short `#rgb` literals).
pub fn parse_color(s: &str) -> Option<RgbColor> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some((_, index)) = NAMED_COLORS.iter().find(|(name, _)| *name == lower) {
        return Some(rgb_from_u32(ANSI16[*index]));
    }

    let hex = trimmed.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(RgbColor { r, g, b })
}

fn rgb_from_u32(value: u32) -> RgbColor {
    RgbColor {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_colors_case_insensitively() {
        assert_eq!(
            parse_color("cyan"),
            Some(RgbColor {
                r: 0,
                g: 205,
                b: 205
            })
        );
        assert_eq!(
            parse_color("DarkGrey"),
            Some(RgbColor {
                r: 127,
                g: 127,
                b: 127
            })
        );
        assert_eq!(
            parse_color("lightblue"),
            Some(RgbColor {
                r: 92,
                g: 92,
                b: 255
            })
        );
    }

    #[test]
    fn trims_whitespace() {
        assert_eq!(parse_color("  cyan \t"), parse_color("cyan"));
        assert_eq!(parse_color(" #ff00aa "), parse_color("#ff00aa"));
    }

    #[test]
    fn parses_hex_literals() {
        assert_eq!(
            parse_color("#ff00aa"),
            Some(RgbColor {
                r: 0xff,
                g: 0x00,
                b: 0xaa
            })
        );
        assert_eq!(parse_color("#000000"), Some(RgbColor { r: 0, g: 0, b: 0 }));
        assert_eq!(
            parse_color("#A1B2C3"),
            Some(RgbColor {
                r: 0xa1,
                g: 0xb2,
                b: 0xc3
            })
        );
        assert_eq!(parse_color("#00cdcd"), parse_color("cyan"));
    }

    #[test]
    fn rejects_unknown_values() {
        for bad in [
            "",
            "   ",
            "reset",
            "#fff",
            "#gggggg",
            "#1234567",
            "neon",
            "rgb(1,2,3)",
            "ff00aa",
            "light gray",
        ] {
            assert_eq!(parse_color(bad), None, "{bad:?} should not parse");
        }
    }

    #[test]
    fn packs_into_u32() {
        let color = RgbColor {
            r: 0x12,
            g: 0x34,
            b: 0x56,
        };
        assert_eq!(color.to_u32(), 0x0012_3456);
    }
}
