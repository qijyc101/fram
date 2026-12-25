//! Color parsing and the derived TUI theme.
//!
//! Supported color values are the classic 16 xterm color names (case-insensitive) and `#rrggbb`
//! hex literals. The returned [`RgbColor`] is converted to a ratatui color by the theme and does
//! not depend on ratatui itself.
//!
//! The interface is built from exactly three user-configurable base colors: **text**, **border**
//! and **accent**. Every other token is derived deterministically from those bases (dimmed text,
//! border-derived hover steps, ...), so the UI never introduces unrelated hues.
//! All background tokens are transparent ([`Color::Reset`]) so the user's terminal background
//! shows through; tabs and dialogs are outlined with borders instead of filled backgrounds.

use ratatui::style::Color;

use crate::config::{BorderStyle, Config};
use crate::terminal::extract::{ANSI16, xterm_256};

/// An sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    /// Packs the color into `0x00RRGGBB`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Scales every channel by `num / den`, clamping to `0..=255`.
    const fn scale(self, num: u32, den: u32) -> RgbColor {
        RgbColor {
            r: scale_channel(self.r, num, den),
            g: scale_channel(self.g, num, den),
            b: scale_channel(self.b, num, den),
        }
    }

    /// Blends `num / den` of `other` into `self` per channel.
    const fn mix(self, other: RgbColor, num: i32, den: i32) -> RgbColor {
        RgbColor {
            r: mix_channel(self.r, other.r, num, den),
            g: mix_channel(self.g, other.g, num, den),
            b: mix_channel(self.b, other.b, num, den),
        }
    }
}

const fn scale_channel(value: u8, num: u32, den: u32) -> u8 {
    if den == 0 {
        return value;
    }
    let scaled = (value as u32 * num + den / 2) / den;
    if scaled > 255 { 255 } else { scaled as u8 }
}

const fn mix_channel(a: u8, b: u8, num: i32, den: i32) -> u8 {
    if den == 0 {
        return a;
    }
    let value = a as i32 + ((b as i32 - a as i32) * num) / den;
    if value < 0 {
        0
    } else if value > 255 {
        255
    } else {
        value as u8
    }
}

/// Canonical palette color names accepted by [`parse_color`], in xterm order.
///
/// The settings screen offers these colors in its color dropdowns. Selecting a palette entry
/// stores its canonical lowercase name.
pub const COLOR_PALETTE: &[&str] = &[
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "gray",
    "darkgray",
    "lightred",
    "lightgreen",
    "lightyellow",
    "lightblue",
    "lightmagenta",
    "lightcyan",
    "white",
];

/// Returns the canonical palette name for `s` when it is one of [`COLOR_PALETTE`].
///
/// Matching is trimmed and case-insensitive; aliases such as `grey` are not canonical entries.
pub fn canonical_color_name(s: &str) -> Option<&'static str> {
    let lower = s.trim().to_ascii_lowercase();
    COLOR_PALETTE
        .iter()
        .copied()
        .find(|name| *name == lower.as_str())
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

fn rgb_from_u32(value: u32) -> RgbColor {
    RgbColor {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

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

/// Converts a parsed sRGB color into a ratatui color.
pub const fn rgb_color(color: RgbColor) -> Color {
    Color::Rgb(color.r, color.g, color.b)
}

/// Numerator of the subtle border-hover brightness lift (`23 / 20` = 1.15x).
const HOVER_LIGHTEN_NUM: u32 = 23;
/// Denominator of the subtle border-hover brightness lift (`23 / 20` = 1.15x).
const HOVER_LIGHTEN_DEN: u32 = 20;
/// White target used when a bright channel is already clamped (e.g. pure green).
const LIGHTEN_TARGET_RGB: RgbColor = RgbColor {
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
/// Fallback white blend fraction (`1 / 4`) for colors whose scaled channels already clamped.
const HOVER_FALLBACK_MIX_NUM: i32 = 1;
const HOVER_FALLBACK_MIX_DEN: i32 = 4;

/// Number of brightness steps in the running-workspace sidebar indicator pulse.
pub const WORKSPACE_INDICATOR_PULSE_LEVELS: usize = 9;
/// Highest zero-based index in the indicator pulse brightness ramp.
const INDICATOR_PULSE_MAX_INDEX: i32 = WORKSPACE_INDICATOR_PULSE_LEVELS as i32 - 1;
/// Channel-sum threshold at or below which an accent counts as dark and is lightened toward white.
const INDICATOR_DARK_ACCENT_MAX_SUM: u32 = (0xFF + 0xFF + 0xFF) / 2;
/// Numerator added per pulse ramp step (`3 / 32` of the accent-to-target span).
const INDICATOR_PULSE_STEP_NUM: i32 = 3;
/// Denominator of the pulse brightness fractions (`i * 3 / 32`, up to `24 / 32` = 3/4).
const INDICATOR_PULSE_STEP_DEN: i32 = 32;
/// Target mixed into bright accents to build darker indicator pulse steps.
const INDICATOR_DARKEN_TARGET: RgbColor = RgbColor { r: 0, g: 0, b: 0 };
/// Brightness fraction of the hovered help tab fill relative to the accent base (`3 / 4`).
const HELP_TAB_HOVER_NUM: u32 = 3;
const HELP_TAB_HOVER_DEN: u32 = 4;
/// Dark foreground used on a bright accent help tab fill.
const HELP_TAB_DARK_FG_RGB: RgbColor = RgbColor { r: 0, g: 0, b: 0 };

/// Numerator of the inactive running indicator brightness factor (`7 / 10` = 70%).
const INDICATOR_INACTIVE_BRIGHTNESS_NUM: u32 = 7;
/// Denominator of the inactive running indicator brightness factor.
const INDICATOR_INACTIVE_BRIGHTNESS_DEN: u32 = 10;

const fn rgb_channel_sum(color: RgbColor) -> u32 {
    color.r as u32 + color.g as u32 + color.b as u32
}

/// Builds the indicator pulse steps from the accent base, strictly increasing in brightness.
///
/// Dark accents are mixed toward white (`i * 3 / 32`) and bright accents toward black
/// (`(8 - i) * 3 / 32`) so the ramp stays monotonic for every base color.
const fn indicator_pulse_steps(accent: RgbColor) -> [RgbColor; WORKSPACE_INDICATOR_PULSE_LEVELS] {
    let dark = rgb_channel_sum(accent) <= INDICATOR_DARK_ACCENT_MAX_SUM;
    let mut steps = [accent; WORKSPACE_INDICATOR_PULSE_LEVELS];
    let mut index = 0;
    while index < WORKSPACE_INDICATOR_PULSE_LEVELS {
        let level = index as i32;
        steps[index] = if dark {
            accent.mix(
                LIGHTEN_TARGET_RGB,
                level * INDICATOR_PULSE_STEP_NUM,
                INDICATOR_PULSE_STEP_DEN,
            )
        } else {
            accent.mix(
                INDICATOR_DARKEN_TARGET,
                (INDICATOR_PULSE_MAX_INDEX - level) * INDICATOR_PULSE_STEP_NUM,
                INDICATOR_PULSE_STEP_DEN,
            )
        };
        index += 1;
    }
    steps
}

const fn indicator_pulse_colors(
    steps: [RgbColor; WORKSPACE_INDICATOR_PULSE_LEVELS],
) -> [Color; WORKSPACE_INDICATOR_PULSE_LEVELS] {
    let mut colors = [Color::Reset; WORKSPACE_INDICATOR_PULSE_LEVELS];
    let mut index = 0;
    while index < WORKSPACE_INDICATOR_PULSE_LEVELS {
        colors[index] = rgb_color(steps[index]);
        index += 1;
    }
    colors
}

/// Builds the 70%-brightness inactive running ramp from the active pulse steps.
const fn indicator_inactive_pulse_colors(
    steps: [RgbColor; WORKSPACE_INDICATOR_PULSE_LEVELS],
) -> [Color; WORKSPACE_INDICATOR_PULSE_LEVELS] {
    let mut colors = [Color::Reset; WORKSPACE_INDICATOR_PULSE_LEVELS];
    let mut index = 0;
    while index < WORKSPACE_INDICATOR_PULSE_LEVELS {
        colors[index] = rgb_color(steps[index].scale(
            INDICATOR_INACTIVE_BRIGHTNESS_NUM,
            INDICATOR_INACTIVE_BRIGHTNESS_DEN,
        ));
        index += 1;
    }
    colors
}

/// Lightens a color for a hover state by a small brightness step, preserving its hue.
///
/// If scaling would clamp every channel back to the same value (for example pure `#00ff00` or
/// black), it blends a small fraction toward white instead so the hover state is still visibly
/// lighter.
const fn lighten_for_hover(color: RgbColor) -> RgbColor {
    let scaled = color.scale(HOVER_LIGHTEN_NUM, HOVER_LIGHTEN_DEN);
    if scaled.r == color.r && scaled.g == color.g && scaled.b == color.b {
        color.mix(
            LIGHTEN_TARGET_RGB,
            HOVER_FALLBACK_MIX_NUM,
            HOVER_FALLBACK_MIX_DEN,
        )
    } else {
        scaled
    }
}

/// Numerator of the uniform modal-backdrop dimming factor (`MODAL_DIM_NUM / MODAL_DIM_DEN`).
pub const MODAL_DIM_NUM: u32 = 1;
/// Denominator of the uniform modal-backdrop dimming factor (`MODAL_DIM_NUM / MODAL_DIM_DEN`).
pub const MODAL_DIM_DEN: u32 = 2;

/// Scales a color toward black by the modal-backdrop factor, preserving hue.
pub const fn dim_rgb(color: RgbColor) -> RgbColor {
    color.scale(MODAL_DIM_NUM, MODAL_DIM_DEN)
}

fn ansi_palette_index(color: Color) -> Option<usize> {
    match color {
        Color::Black => Some(0),
        Color::Red => Some(1),
        Color::Green => Some(2),
        Color::Yellow => Some(3),
        Color::Blue => Some(4),
        Color::Magenta => Some(5),
        Color::Cyan => Some(6),
        Color::Gray => Some(7),
        Color::DarkGray => Some(8),
        Color::LightRed => Some(9),
        Color::LightGreen => Some(10),
        Color::LightYellow => Some(11),
        Color::LightBlue => Some(12),
        Color::LightMagenta => Some(13),
        Color::LightCyan => Some(14),
        Color::White => Some(15),
        _ => None,
    }
}

/// Dims a color for the modal backdrop: explicit RGB, ANSI names and indexed colors are scaled
/// toward black (preserving hue, returning an explicit RGB value); `Color::Reset` stays
/// transparent so the user's terminal background shows through.
pub fn dim_color(color: Color) -> Color {
    let rgb = match color {
        Color::Reset => return Color::Reset,
        Color::Rgb(r, g, b) => RgbColor { r, g, b },
        Color::Indexed(index) => rgb_from_u32(xterm_256(index)),
        named => match ansi_palette_index(named) {
            Some(index) => rgb_from_u32(ANSI16[index]),
            None => return named,
        },
    };
    rgb_color(dim_rgb(rgb))
}

/// Default base colors matching the default configuration strings.
pub const DEFAULT_TEXT_RGB: RgbColor = RgbColor {
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};
pub const DEFAULT_BORDER_RGB: RgbColor = RgbColor {
    r: 0xE5,
    g: 0xE5,
    b: 0xE5,
};
pub const DEFAULT_ACCENT_RGB: RgbColor = RgbColor {
    r: 0x00,
    g: 0xCD,
    b: 0xCD,
};

/// The three base colors from which every theme token is derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub text: RgbColor,
    pub border: RgbColor,
    pub accent: RgbColor,
}

impl ThemeColors {
    /// The built-in default bases: white text, gray borders, cyan accent.
    pub const DEFAULT: ThemeColors = ThemeColors {
        text: DEFAULT_TEXT_RGB,
        border: DEFAULT_BORDER_RGB,
        accent: DEFAULT_ACCENT_RGB,
    };
}

/// All color tokens used by the TUI.
///
/// Every token is computed from the three base colors ([`Theme::text`], [`Theme::border`] and
/// [`Theme::accent`]) by [`Theme::from_colors`]; all background tokens are [`Color::Reset`]
/// (transparent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Global screen background (transparent).
    pub background: Color,
    /// Base text color.
    pub text: Color,
    /// Base border color (menus, dialogs, inactive tabs and inactive panes).
    pub border: Color,
    /// Base accent color (focused pane, active tab, selection).
    pub accent: Color,
    /// Focused pane border.
    pub border_focused: Color,
    /// Hovered focused pane border (accent lightened by a small brightness step).
    pub border_focused_hover: Color,
    /// Unfocused pane border (the configured base border color).
    pub border_unfocused: Color,
    /// Hovered inactive pane border (border base lightened by a small brightness step).
    pub border_hover: Color,
    /// Persistent active-drag highlight for dividers, resize edges, pane titles and the sidebar
    /// resize handle.
    pub border_drag_hover: Color,
    /// Corner shape used by every boxed surface (panes, dialogs, menus, popups, toasts, tabs).
    pub border_style: BorderStyle,
    /// Default body text.
    pub text_dim: Color,
    /// Disabled / very dim text.
    pub text_disabled: Color,
    /// Accent text.
    pub text_accent: Color,
    /// Error text (derived from the accent).
    pub text_error: Color,
    /// Terminal cursor glyph color for the beam cursor (the base text color).
    pub cursor: Color,

    /// Sidebar normal workspace name.
    pub sidebar_fg: Color,
    /// Sidebar workspace path.
    pub sidebar_dim: Color,
    /// Sidebar active workspace name.
    pub sidebar_active_fg: Color,
    /// Sidebar active workspace background (transparent).
    pub sidebar_active_bg: Color,
    /// Sidebar frame border.
    pub sidebar_border: Color,
    /// Sidebar expand/collapse arrow.
    pub sidebar_toggle_fg: Color,
    /// Hovered sidebar expand/collapse arrow.
    pub sidebar_toggle_hover_fg: Color,
    /// Static dim gray dot for a workspace with no live sessions.
    pub sidebar_indicator_idle: Color,
    /// Nine brightness steps for the active running workspace; index 0 dimmest, 8 brightest.
    pub sidebar_indicator_pulse: [Color; WORKSPACE_INDICATOR_PULSE_LEVELS],
    /// Nine brightness steps for an inactive running workspace (70% of the active pulse);
    /// index 0 dimmest, 8 brightest.
    pub sidebar_indicator_inactive_pulse: [Color; WORKSPACE_INDICATOR_PULSE_LEVELS],

    /// Active tab title.
    pub tab_active_fg: Color,
    /// Active tab outline border.
    pub tab_active_border: Color,
    /// Inactive tab title.
    pub tab_inactive_fg: Color,
    /// Inactive tab outline border.
    pub tab_inactive_border: Color,
    /// Hovered inactive tab title.
    pub tab_hover_fg: Color,
    /// Hovered inactive tab outline border.
    pub tab_hover_border: Color,
    /// Hovered active tab title.
    pub tab_active_hover_fg: Color,
    /// Hovered active tab outline border.
    pub tab_active_hover_border: Color,
    /// Tab close glyph.
    pub tab_close_fg: Color,
    /// Hovered tab close glyph.
    pub tab_close_hover_fg: Color,
    /// Add-tab button glyph.
    pub tab_add_fg: Color,
    /// Hovered add-tab glyph.
    pub tab_add_hover_fg: Color,

    /// Menu item label.
    pub menu_fg: Color,
    /// Menu title embedded in the top border.
    pub menu_title: Color,
    /// Menu outline border.
    pub menu_border: Color,
    /// Menu separator line.
    pub menu_separator: Color,
    /// Right-aligned shortcut hint (dimmed relative to the item label).
    pub menu_hint: Color,
    /// Disabled menu item.
    pub menu_disabled: Color,
    /// Highlighted menu item or hovered settings row text.
    pub menu_selected_fg: Color,
    /// Highlighted menu item or hovered settings row background (transparent).
    pub menu_selected_bg: Color,

    /// Dialog body text.
    pub dialog_fg: Color,
    /// Dialog labels and hints.
    pub dialog_dim: Color,
    /// Dialog error text.
    pub dialog_error: Color,
    /// Dialog outline border.
    pub dialog_border: Color,
    /// Dialog title on the top border.
    pub dialog_title: Color,
    /// Inactive form field text.
    pub dialog_field_fg: Color,
    /// Active form field text.
    pub dialog_field_active_fg: Color,
    /// Form field background (transparent).
    pub dialog_field_bg: Color,
    /// Active form field background (transparent).
    pub dialog_field_active_bg: Color,
    /// Secondary dialog button text.
    pub dialog_button_fg: Color,
    /// Primary dialog button text.
    pub dialog_button_primary_fg: Color,
    /// Dialog button background (transparent).
    pub dialog_button_bg: Color,
    /// Hovered dialog button text.
    pub dialog_button_hover_fg: Color,

    /// Dropdown option text.
    pub select_fg: Color,
    /// Currently selected dropdown option text.
    pub select_selected_fg: Color,
    /// Highlighted (keyboard or hover) dropdown option text.
    pub select_hover_fg: Color,
    /// Dropdown popup outline border.
    pub select_border: Color,
    /// Dropdown popup background (transparent).
    pub select_bg: Color,

    /// Active help tab fill (accent base).
    pub help_tab_active_bg: Color,
    /// Text on a filled active or hovered help tab (contrasting with the fill).
    pub help_tab_active_fg: Color,
    /// Hovered help tab fill (the accent dimmed below the active fill).
    pub help_tab_hover_bg: Color,
    /// Inactive help tab text.
    pub help_tab_fg: Color,

    /// Dashed outline of the docking preview frame (accent mixed toward the text base).
    pub dock_preview_border: Color,

    /// Hint bar labels.
    pub hint_bar_fg: Color,
    /// Hint bar key chords (base text color, not accent).
    pub hint_bar_key_fg: Color,
    /// Hint bar separator dots.
    pub hint_bar_sep_fg: Color,

    /// Info toast text.
    pub toast_fg: Color,
    /// Warning toast text.
    pub toast_warn_fg: Color,
    /// Error toast text.
    pub toast_error_fg: Color,
    /// Toast background (transparent).
    pub toast_bg: Color,
}

impl Theme {
    /// Derives every token deterministically from the three base colors.
    pub const fn from_colors(colors: ThemeColors) -> Theme {
        let text_rgb = colors.text;
        let border_rgb = colors.border;
        let accent_rgb = colors.accent;
        let text = rgb_color(text_rgb);
        let border = rgb_color(border_rgb);
        let accent = rgb_color(accent_rgb);
        // Text group: dimmed text for secondary labels, dimmer for disabled states.
        let text_dim_rgb = text_rgb.scale(11, 20);
        let text_dim = rgb_color(text_dim_rgb);
        let text_disabled = rgb_color(text_rgb.scale(7, 20));
        let text_hover = rgb_color(text_dim_rgb.mix(text_rgb, 1, 2));
        // Accent steps: one brighter tint toward text and one softer tint.
        let accent_bright = rgb_color(accent_rgb.mix(text_rgb, 1, 4));
        let accent_soft = rgb_color(accent_rgb.mix(text_rgb, 1, 2));
        // Help tabs: an accent-filled active tab with a contrasting label, a dimmer accent fill
        // on hover, and plain dim text on inactive tabs.
        let help_tab_active_bg = accent;
        let help_tab_active_fg = if rgb_channel_sum(accent_rgb) > INDICATOR_DARK_ACCENT_MAX_SUM {
            rgb_color(HELP_TAB_DARK_FG_RGB)
        } else {
            text
        };
        let help_tab_hover_bg = rgb_color(accent_rgb.scale(HELP_TAB_HOVER_NUM, HELP_TAB_HOVER_DEN));
        let help_tab_fg = text_dim;
        // Border group: active borders are accent, inactive pane borders use the configured base
        // border color, and hovering a border lightens that same color by a small brightness step
        // (focused: accent -> border_focused_hover, inactive: border -> border_hover). UI chrome
        // borders use the base border color slightly tinted toward the accent on hover.
        let border_focused_hover = rgb_color(lighten_for_hover(accent_rgb));
        let border_hover = rgb_color(lighten_for_hover(border_rgb));
        let border_subtle = rgb_color(border_rgb.mix(accent_rgb, 1, 2));
        // Sidebar workspace indicator: neutral dim idle dot and accent brightness ramps for
        // running workspaces (active full brightness, inactive at 70% brightness).
        let pulse_steps = indicator_pulse_steps(accent_rgb);
        let sidebar_indicator_pulse = indicator_pulse_colors(pulse_steps);
        let sidebar_indicator_inactive_pulse = indicator_inactive_pulse_colors(pulse_steps);
        let transparent = Color::Reset;
        Theme {
            background: transparent,
            text,
            border,
            accent,
            border_focused: accent,
            border_focused_hover,
            border_unfocused: border,
            border_hover,
            border_drag_hover: accent_bright,
            border_style: BorderStyle::Rounded,
            text_dim,
            text_disabled,
            text_accent: accent,
            text_error: accent_bright,
            cursor: text,
            sidebar_fg: text,
            sidebar_dim: text_dim,
            sidebar_active_fg: accent,
            sidebar_active_bg: transparent,
            sidebar_border: border,
            sidebar_toggle_fg: accent,
            sidebar_toggle_hover_fg: accent_bright,
            sidebar_indicator_idle: text_disabled,
            sidebar_indicator_pulse,
            sidebar_indicator_inactive_pulse,
            tab_active_fg: accent,
            tab_active_border: accent,
            tab_inactive_fg: text_dim,
            tab_inactive_border: border,
            tab_hover_fg: text_hover,
            tab_hover_border: border_subtle,
            tab_active_hover_fg: accent_bright,
            tab_active_hover_border: accent_bright,
            tab_close_fg: text_dim,
            tab_close_hover_fg: accent,
            tab_add_fg: text_dim,
            tab_add_hover_fg: accent,
            menu_fg: text,
            menu_title: accent,
            menu_border: border,
            menu_separator: border,
            menu_hint: rgb_color(text_rgb.scale(3, 4)),
            menu_disabled: text_disabled,
            menu_selected_fg: accent_bright,
            menu_selected_bg: transparent,
            dialog_fg: text,
            dialog_dim: text_dim,
            dialog_error: accent_bright,
            dialog_border: border,
            dialog_title: accent,
            dialog_field_fg: text,
            dialog_field_active_fg: text,
            dialog_field_bg: transparent,
            dialog_field_active_bg: transparent,
            dialog_button_fg: text_dim,
            dialog_button_primary_fg: accent,
            dialog_button_bg: transparent,
            dialog_button_hover_fg: accent_bright,
            select_fg: text,
            select_selected_fg: accent,
            select_hover_fg: accent_soft,
            select_border: border,
            select_bg: transparent,
            help_tab_active_bg,
            help_tab_active_fg,
            help_tab_hover_bg,
            help_tab_fg,
            dock_preview_border: accent_soft,
            hint_bar_fg: text_dim,
            hint_bar_key_fg: text,
            hint_bar_sep_fg: text_disabled,
            toast_fg: text,
            toast_warn_fg: accent_soft,
            toast_error_fg: accent_bright,
            toast_bg: transparent,
        }
    }

    /// Returns the sidebar workspace indicator color.
    ///
    /// Non-running workspaces use the static dim gray dot. Running workspaces use the pulse
    /// brightness step with `pulse_level` clamped into `0..=WORKSPACE_INDICATOR_PULSE_LEVELS - 1`:
    /// the active workspace uses the full-brightness ramp, inactive running workspaces use the
    /// 70%-brightness ramp.
    pub fn workspace_indicator(&self, active: bool, running: bool, pulse_level: u8) -> Color {
        if !running {
            return self.sidebar_indicator_idle;
        }
        let max_level = WORKSPACE_INDICATOR_PULSE_LEVELS.saturating_sub(1);
        let index = usize::from(pulse_level).min(max_level);
        if active {
            self.sidebar_indicator_pulse[index]
        } else {
            self.sidebar_indicator_inactive_pulse[index]
        }
    }

    /// Builds the live theme from the three configured base colors.
    ///
    /// Invalid values log a warning and fall back to the default base color.
    pub fn from_config(config: &Config) -> Theme {
        let text = parse_base_color(&config.text_color, "text_color", DEFAULT_TEXT_RGB);
        let border = parse_base_color(&config.border_color, "border_color", DEFAULT_BORDER_RGB);
        let accent = parse_base_color(&config.accent_color, "accent_color", DEFAULT_ACCENT_RGB);
        let mut theme = Theme::from_colors(ThemeColors {
            text,
            border,
            accent,
        });
        theme.border_style = config.border_style;
        theme
    }
}

fn parse_base_color(value: &str, field: &'static str, fallback: RgbColor) -> RgbColor {
    match parse_color(value) {
        Some(rgb) => rgb,
        None => {
            tracing::warn!(
                color = value,
                field,
                "invalid theme color; using default base color"
            );
            fallback
        }
    }
}

/// The single built-in default theme, derived from the default base colors.
pub const DEFAULT_THEME: Theme = Theme::from_colors(ThemeColors::DEFAULT);

/// All built-in themes (exactly one at the moment).
pub const BUILTIN_THEMES: &[(&str, Theme)] = &[("default", DEFAULT_THEME)];

/// Looks up a built-in theme by name.
pub fn builtin_theme(name: &str) -> Option<&'static Theme> {
    BUILTIN_THEMES
        .iter()
        .find(|(theme_name, _)| *theme_name == name)
        .map(|(_, theme)| theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BorderStyle, Config};

    fn colors(text: &str, border: &str, accent: &str) -> ThemeColors {
        ThemeColors {
            text: parse_color(text).expect("valid text color"),
            border: parse_color(border).expect("valid border color"),
            accent: parse_color(accent).expect("valid accent color"),
        }
    }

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

    #[test]
    fn builtin_theme_lookup_has_one_default() {
        assert_eq!(BUILTIN_THEMES.len(), 1);
        assert_eq!(builtin_theme("default"), Some(&DEFAULT_THEME));
        assert_eq!(builtin_theme("missing"), None);
        assert_eq!(DEFAULT_THEME, Theme::from_colors(ThemeColors::DEFAULT));
    }

    #[test]
    fn default_theme_backgrounds_are_transparent() {
        let t = &DEFAULT_THEME;
        assert_eq!(t.background, Color::Reset);
        assert_eq!(t.sidebar_active_bg, Color::Reset);
        assert_eq!(t.menu_selected_bg, Color::Reset);
        assert_eq!(t.dialog_field_bg, Color::Reset);
        assert_eq!(t.dialog_field_active_bg, Color::Reset);
        assert_eq!(t.dialog_button_bg, Color::Reset);
        assert_eq!(t.select_bg, Color::Reset);
        assert_eq!(t.toast_bg, Color::Reset);
        assert_eq!(t.menu_separator, t.menu_border);
    }

    #[test]
    fn tokens_are_derived_from_the_three_base_colors() {
        let default_theme = Theme::from_colors(ThemeColors::DEFAULT);
        // Base tokens reflect the configured bases exactly.
        assert_eq!(default_theme.text, rgb_color(DEFAULT_TEXT_RGB));
        assert_eq!(default_theme.border, rgb_color(DEFAULT_BORDER_RGB));
        assert_eq!(default_theme.accent, rgb_color(DEFAULT_ACCENT_RGB));
        // Hint/text-dim is dimmer than the text base.
        let sum = |c: Color| match c {
            Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
            _ => 0,
        };
        assert!(sum(default_theme.text_dim) < sum(default_theme.text));
        assert!(sum(default_theme.text_disabled) < sum(default_theme.text_dim));
        // Active borders and selection follow the accent; inactive pane borders use the base
        // border color and shortcut key chords use the base text color.
        assert_eq!(default_theme.border_focused, default_theme.accent);
        assert_eq!(default_theme.tab_active_border, default_theme.accent);
        assert_eq!(
            default_theme.menu_selected_fg,
            rgb_color(DEFAULT_ACCENT_RGB.mix(DEFAULT_TEXT_RGB, 1, 4)),
            "highlighted rows use a brighter accent step"
        );
        assert_ne!(default_theme.menu_selected_fg, default_theme.accent);
        assert_eq!(default_theme.cursor, default_theme.text);
        assert_eq!(default_theme.hint_bar_key_fg, default_theme.text);
        // Menu shortcut hints are slightly dimmer than the main item text.
        assert_eq!(
            default_theme.menu_hint,
            rgb_color(DEFAULT_TEXT_RGB.scale(3, 4))
        );
        assert_ne!(default_theme.menu_hint, default_theme.text);
        assert!(sum(default_theme.text_dim) < sum(default_theme.menu_hint));
        assert!(sum(default_theme.menu_hint) < sum(default_theme.text));
        assert_eq!(default_theme.border_unfocused, default_theme.border);
        assert_ne!(default_theme.border_unfocused, default_theme.accent);
        assert_ne!(default_theme.border_hover, default_theme.border_unfocused);
        assert!(sum(default_theme.border_unfocused) < sum(default_theme.border_hover));
        assert_ne!(
            default_theme.border_focused_hover,
            default_theme.border_focused
        );
        assert!(
            sum(default_theme.border_focused) < sum(default_theme.border_focused_hover),
            "focused border hover lightens the accent"
        );
        assert_eq!(default_theme.border_style, BorderStyle::Rounded);
        assert_ne!(default_theme.tab_close_fg, default_theme.tab_close_hover_fg);
        // The add-tab button is neutral by default (same as the close glyph) and accent on hover.
        assert_eq!(default_theme.tab_add_fg, default_theme.tab_close_fg);
        assert_eq!(default_theme.tab_add_fg, default_theme.text_dim);
        assert_ne!(default_theme.tab_add_fg, default_theme.accent);
        assert_eq!(default_theme.tab_add_hover_fg, default_theme.accent);
        // UI chrome borders (menus, dialogs, select popups) use the border base.
        assert_eq!(default_theme.menu_border, default_theme.border);
        assert_eq!(default_theme.dialog_border, default_theme.border);
        assert_eq!(default_theme.select_border, default_theme.border);
        assert_eq!(
            default_theme.dock_preview_border,
            default_theme.select_hover_fg
        );
        assert_ne!(default_theme.dock_preview_border, default_theme.accent);

        // Changing a base changes the derived tokens in the matching group only.
        let changed_text = Theme::from_colors(colors("#ff0000", "gray", "cyan"));
        assert_ne!(changed_text.text_dim, default_theme.text_dim);
        assert_ne!(changed_text.menu_hint, default_theme.menu_hint);
        assert_ne!(changed_text.cursor, default_theme.cursor);
        assert_eq!(changed_text.border_focused, default_theme.border_focused);
        assert_eq!(changed_text.menu_border, default_theme.menu_border);

        let changed_border = Theme::from_colors(colors("white", "#ff0000", "cyan"));
        assert_ne!(changed_border.menu_border, default_theme.menu_border);
        assert_ne!(
            changed_border.border_unfocused,
            default_theme.border_unfocused
        );
        assert_ne!(changed_border.border_hover, default_theme.border_hover);
        assert_eq!(
            changed_border.border_unfocused, changed_border.border,
            "inactive pane borders follow the configured border color"
        );
        assert_eq!(changed_border.border_focused, default_theme.border_focused);
        assert_eq!(
            changed_border.border_focused_hover, default_theme.border_focused_hover,
            "inactive border changes never touch the focused border hover"
        );

        let changed_accent = Theme::from_colors(colors("white", "gray", "#00ff00"));
        assert_ne!(changed_accent.border_focused, default_theme.border_focused);
        assert_ne!(
            changed_accent.menu_selected_fg,
            default_theme.menu_selected_fg
        );
        assert_ne!(changed_accent.tab_active_fg, default_theme.tab_active_fg);
        assert_ne!(
            changed_accent.dock_preview_border, default_theme.dock_preview_border,
            "dock preview outline follows the accent"
        );
        assert_eq!(
            changed_accent.cursor, default_theme.cursor,
            "cursor color follows the text base, not the accent"
        );
        assert_eq!(changed_accent.menu_border, default_theme.menu_border);
        assert_eq!(changed_accent.text_dim, default_theme.text_dim);
        // Key chords and inactive pane borders are not accent-derived.
        assert_eq!(
            changed_accent.hint_bar_key_fg,
            default_theme.hint_bar_key_fg
        );
        assert_eq!(changed_accent.menu_hint, default_theme.menu_hint);
        assert_eq!(
            changed_accent.border_unfocused,
            default_theme.border_unfocused
        );
        assert_eq!(changed_accent.border_hover, default_theme.border_hover);
        assert_ne!(
            changed_accent.border_focused_hover,
            default_theme.border_focused_hover
        );
        assert!(
            sum(changed_accent.border_focused) < sum(changed_accent.border_focused_hover),
            "focused hover follows the accent"
        );
        assert_ne!(
            changed_accent.border_hover, changed_accent.accent,
            "inactive hover never follows the accent"
        );
    }

    #[test]
    fn workspace_indicator_tokens_follow_theme_bases() {
        let brightness = |color: Color| match color {
            Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
            _ => 0,
        };

        // Idle dot matches the dim neutral text-disabled token.
        let default_theme = DEFAULT_THEME;
        assert_eq!(
            default_theme.sidebar_indicator_idle,
            default_theme.text_disabled
        );
        assert_eq!(
            default_theme.sidebar_indicator_idle,
            Color::Rgb(89, 89, 89),
            "idle dot is a neutral gray derived from the text base"
        );

        // Nine pulse steps for both ramps, strictly increasing in brightness for the default
        // accent and for arbitrary custom accents (including extremes).
        assert_eq!(WORKSPACE_INDICATOR_PULSE_LEVELS, 9);
        assert_eq!(
            INDICATOR_INACTIVE_BRIGHTNESS_NUM * 10,
            INDICATOR_INACTIVE_BRIGHTNESS_DEN * 7,
            "inactive running indicators use 70% brightness"
        );
        for accent in [
            "#00cdcd", "#ff8800", "#00ff00", "#112233", "#ffffff", "#000000",
        ] {
            let theme = Theme::from_colors(colors("white", "gray", accent));
            let pulse = theme.sidebar_indicator_pulse;
            let inactive = theme.sidebar_indicator_inactive_pulse;
            assert_eq!(pulse.len(), WORKSPACE_INDICATOR_PULSE_LEVELS);
            assert_eq!(inactive.len(), WORKSPACE_INDICATOR_PULSE_LEVELS);
            for pair in pulse.windows(2) {
                assert!(
                    brightness(pair[0]) < brightness(pair[1]),
                    "active pulse steps for {accent} must strictly increase: {pulse:?}"
                );
            }
            for pair in inactive.windows(2) {
                assert!(
                    brightness(pair[0]) < brightness(pair[1]),
                    "inactive pulse steps for {accent} must strictly increase: {inactive:?}"
                );
            }
            // Inactive steps are the active steps scaled by 7/10 per channel from the accent.
            let accent_rgb = parse_color(accent).expect("accent");
            let steps = indicator_pulse_steps(accent_rgb);
            for index in 0..WORKSPACE_INDICATOR_PULSE_LEVELS {
                let scaled = steps[index].scale(
                    INDICATOR_INACTIVE_BRIGHTNESS_NUM,
                    INDICATOR_INACTIVE_BRIGHTNESS_DEN,
                );
                assert_eq!(
                    inactive[index],
                    rgb_color(scaled),
                    "inactive step {index} for {accent}"
                );
                assert_eq!(
                    pulse[index],
                    rgb_color(steps[index]),
                    "active step {index} for {accent}"
                );
            }
        }

        // Default accent: every inactive step is dimmer than the active step at the same level.
        for index in 0..WORKSPACE_INDICATOR_PULSE_LEVELS {
            let active_step = default_theme.sidebar_indicator_pulse[index];
            let inactive_step = default_theme.sidebar_indicator_inactive_pulse[index];
            assert_ne!(inactive_step, active_step);
            assert!(brightness(inactive_step) < brightness(active_step));
            let expected = match active_step {
                Color::Rgb(r, g, b) => rgb_color(RgbColor { r, g, b }.scale(
                    INDICATOR_INACTIVE_BRIGHTNESS_NUM,
                    INDICATOR_INACTIVE_BRIGHTNESS_DEN,
                )),
                _ => active_step,
            };
            assert_eq!(inactive_step, expected);
        }

        // Changing the accent changes both pulse ramps but not the neutral idle dot.
        let changed_accent = Theme::from_colors(colors("white", "gray", "#ff8800"));
        assert_ne!(
            changed_accent.sidebar_indicator_pulse,
            default_theme.sidebar_indicator_pulse
        );
        assert_ne!(
            changed_accent.sidebar_indicator_inactive_pulse,
            default_theme.sidebar_indicator_inactive_pulse
        );
        assert_eq!(
            changed_accent.sidebar_indicator_idle,
            default_theme.sidebar_indicator_idle
        );
        assert_eq!(
            changed_accent.sidebar_indicator_idle,
            changed_accent.text_disabled
        );

        // Changing the text base changes the idle dot but not either pulse ramp.
        let changed_text = Theme::from_colors(colors("#ff0000", "gray", "cyan"));
        assert_ne!(
            changed_text.sidebar_indicator_idle,
            default_theme.sidebar_indicator_idle
        );
        assert_eq!(
            changed_text.sidebar_indicator_pulse,
            default_theme.sidebar_indicator_pulse
        );
        assert_eq!(
            changed_text.sidebar_indicator_inactive_pulse,
            default_theme.sidebar_indicator_inactive_pulse
        );

        // Runtime selection matrix: non-running workspaces are idle regardless of active state;
        // running workspaces use the active ramp when active and the 70%-brightness inactive
        // ramp otherwise, with `pulse_level` clamped to the last index.
        let max_level = WORKSPACE_INDICATOR_PULSE_LEVELS - 1;
        for level in [0u8, 4, 8, WORKSPACE_INDICATOR_PULSE_LEVELS as u8, u8::MAX] {
            assert_eq!(
                default_theme.workspace_indicator(true, false, level),
                default_theme.sidebar_indicator_idle
            );
            assert_eq!(
                default_theme.workspace_indicator(false, false, level),
                default_theme.sidebar_indicator_idle
            );
            let index = usize::from(level).min(max_level);
            assert_eq!(
                default_theme.workspace_indicator(false, true, level),
                default_theme.sidebar_indicator_inactive_pulse[index]
            );
            assert_eq!(
                default_theme.workspace_indicator(true, true, level),
                default_theme.sidebar_indicator_pulse[index]
            );
            assert_ne!(
                default_theme.workspace_indicator(false, true, level),
                default_theme.workspace_indicator(true, true, level)
            );
        }
        for (level, expected) in default_theme.sidebar_indicator_pulse.iter().enumerate() {
            assert_eq!(
                default_theme.workspace_indicator(true, true, level as u8),
                *expected
            );
        }
        for (level, expected) in default_theme
            .sidebar_indicator_inactive_pulse
            .iter()
            .enumerate()
        {
            assert_eq!(
                default_theme.workspace_indicator(false, true, level as u8),
                *expected
            );
        }
    }

    #[test]
    fn dim_color_scales_explicit_and_named_colors_and_keeps_reset() {
        assert_eq!(dim_color(Color::Reset), Color::Reset);
        assert_eq!(dim_color(Color::Rgb(200, 100, 50)), Color::Rgb(100, 50, 25));
        // ANSI names map through the 16-color palette, then scale.
        assert_eq!(
            dim_color(Color::Red),
            Color::Rgb(103, 0, 0),
            "0xCD scaled by 1/2 rounds to 103"
        );
        assert_eq!(dim_color(Color::White), Color::Rgb(128, 128, 128));
        // Indexed colors outside the first 16 are approximated from xterm-256.
        assert_eq!(dim_color(Color::Indexed(0)), Color::Rgb(0, 0, 0));
        assert_eq!(
            dim_color(Color::Indexed(196)),
            dim_color(Color::Rgb(255, 0, 0))
        );
        assert_eq!(
            MODAL_DIM_NUM * 2,
            MODAL_DIM_DEN,
            "the backdrop dims explicit colors to half brightness"
        );
    }

    #[test]
    fn palette_lists_canonical_color_names() {
        assert_eq!(COLOR_PALETTE.len(), 16);
        for name in COLOR_PALETTE {
            assert_eq!(canonical_color_name(name), Some(*name));
            assert_eq!(canonical_color_name(&name.to_uppercase()), Some(*name));
            assert!(parse_color(name).is_some(), "{name}");
        }
        assert_eq!(canonical_color_name("  Cyan "), Some("cyan"));
        assert_eq!(canonical_color_name("grey"), None);
        assert_eq!(canonical_color_name("#ff8800"), None);
    }

    #[test]
    fn from_config_uses_three_bases_and_falls_back_on_invalid_values() {
        let config = Config {
            text_color: "#123456".to_string(),
            border_color: "lightblue".to_string(),
            accent_color: "red".to_string(),
            ..Config::default()
        };
        let theme = Theme::from_config(&config);
        assert_eq!(theme.text, Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(theme.border, Color::Rgb(0x5C, 0x5C, 0xFF));
        assert_eq!(theme.accent, Color::Rgb(0xCD, 0x00, 0x00));
        assert_eq!(theme.border_focused, Color::Rgb(0xCD, 0x00, 0x00));
        assert_eq!(theme.border_unfocused, Color::Rgb(0x5C, 0x5C, 0xFF));
        assert_eq!(theme.tab_active_border, Color::Rgb(0xCD, 0x00, 0x00));
        assert_eq!(theme.menu_border, Color::Rgb(0x5C, 0x5C, 0xFF));
        assert_eq!(theme.border_focused_hover, Color::Rgb(0xEC, 0x00, 0x00));
        assert_eq!(theme.border_hover, Color::Rgb(0x6A, 0x6A, 0xFF));

        let square = Theme::from_config(&Config {
            border_style: BorderStyle::Square,
            ..Config::default()
        });
        assert_eq!(square.border_style, BorderStyle::Square);
        assert_eq!(square.text, DEFAULT_THEME.text);

        let invalid = Config {
            text_color: "neon".to_string(),
            border_color: String::new(),
            accent_color: "rgb(1,2,3)".to_string(),
            ..Config::default()
        };
        let fallback = Theme::from_config(&invalid);
        assert_eq!(fallback, DEFAULT_THEME);
    }
}
