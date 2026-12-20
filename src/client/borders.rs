//! Box/frame corner and edge glyphs for the selected [`BorderStyle`].

use crate::config::BorderStyle;

/// Glyphs used to draw every boxed surface (panes, dialogs, menus, popups, toasts, tabs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderGlyphs {
    pub top_left: &'static str,
    pub top_right: &'static str,
    pub bottom_left: &'static str,
    pub bottom_right: &'static str,
    pub horizontal: &'static str,
    pub vertical: &'static str,
}

/// Rounded corners (`╭ ╮ ╰ ╯ ─ │`).
pub const ROUNDED_GLYPHS: BorderGlyphs = BorderGlyphs {
    top_left: "╭",
    top_right: "╮",
    bottom_left: "╰",
    bottom_right: "╯",
    horizontal: "─",
    vertical: "│",
};

/// Square corners (`┌ ┐ └ ┘ ─ │`).
pub const SQUARE_GLYPHS: BorderGlyphs = BorderGlyphs {
    top_left: "┌",
    top_right: "┐",
    bottom_left: "└",
    bottom_right: "┘",
    horizontal: "─",
    vertical: "│",
};

/// Glyphs for `style`.
pub const fn glyphs(style: BorderStyle) -> BorderGlyphs {
    match style {
        BorderStyle::Rounded => ROUNDED_GLYPHS,
        BorderStyle::Square => SQUARE_GLYPHS,
    }
}
