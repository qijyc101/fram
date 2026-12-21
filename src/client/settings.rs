//! Settings screen form: editable fields, validation and conversion to [`Config`].
//!
//! Fields are grouped logically and their fixed order is shared by rendering, keyboard navigation
//! and mouse hit-testing:
//! - General: 0 language, 1 default shell, 2 prefix, 3 on close
//! - Layout: 4 min pane width, 5 min pane height, 6 sidebar width, 7 floating width,
//!   8 floating height, 9 show paths, 10 auto-focus, 11 translate hotkeys
//! - Appearance: 12 text color, 13 border color, 14 accent color, 15 cursor style, 16 border
//!   style

use std::num::{IntErrorKind, ParseIntError};
use std::time::{Duration, Instant};

use crate::config::{
    BorderStyle, Config, CursorStyle, FLOATING_SIZE_RANGE, Lang, MIN_PANE_HEIGHT_RANGE,
    MIN_PANE_WIDTH_RANGE, OnClose, SIDEBAR_WIDTH_RANGE, is_valid_color,
};
use crate::i18n;
use crate::input::parse_chord;
use crate::theme::{COLOR_PALETTE, canonical_color_name, parse_color, rgb_color};

use super::dialogs::TextInput;

/// Number of fields on the settings screen.
pub const FIELD_COUNT: usize = 17;
/// Field index of the interface language select.
pub const FIELD_LANGUAGE: usize = 0;
/// Field index of the default shell text input.
pub const FIELD_DEFAULT_SHELL: usize = 1;
/// Field index of the prefix chord text input.
pub const FIELD_PREFIX: usize = 2;
/// Field index of the on-close select.
pub const FIELD_ON_CLOSE: usize = 3;
/// Field index of the minimum pane width input.
pub const FIELD_MIN_PANE_WIDTH: usize = 4;
/// Field index of the minimum pane height input.
pub const FIELD_MIN_PANE_HEIGHT: usize = 5;
/// Field index of the sidebar width input.
pub const FIELD_SIDEBAR_WIDTH: usize = 6;
/// Field index of the optional floating-width input.
pub const FIELD_FLOATING_WIDTH: usize = 7;
/// Field index of the optional floating-height input.
pub const FIELD_FLOATING_HEIGHT: usize = 8;
/// Field index of the show-paths select.
pub const FIELD_SHOW_PATHS: usize = 9;
/// Field index of the auto-focus select.
pub const FIELD_AUTO_FOCUS: usize = 10;
/// Field index of the shortcut-layout translation select.
pub const FIELD_TRANSLATE_HOTKEYS: usize = 11;
/// Field index of the text color select.
pub const FIELD_TEXT_COLOR: usize = 12;
/// Field index of the border color select.
pub const FIELD_BORDER_COLOR: usize = 13;
/// Field index of the accent color select.
pub const FIELD_ACCENT_COLOR: usize = 14;
/// Field index of the cursor-style select.
pub const FIELD_CURSOR_STYLE: usize = 15;
/// Field index of the border-style select.
pub const FIELD_BORDER_STYLE: usize = 16;

/// Field indices that start a new logical group (and get a blank separator row above them).
pub const FIELD_GROUP_STARTS: &[usize] = &[FIELD_MIN_PANE_WIDTH, FIELD_TEXT_COLOR];

/// Localized label key of every field in fixed order.
pub const FIELD_LABEL_KEYS: [&str; FIELD_COUNT] = [
    "settings.language",
    "settings.default_shell",
    "settings.prefix",
    "settings.on_close",
    "settings.min_pane_width",
    "settings.min_pane_height",
    "settings.sidebar_width",
    "settings.floating_width",
    "settings.floating_height",
    "settings.show_paths",
    "settings.auto_focus",
    "settings.translate_hotkeys",
    "settings.text_color",
    "settings.border_color",
    "settings.accent_color",
    "settings.cursor_style",
    "settings.border_style",
];

/// Localization key of the tooltip description for a settings field.
pub fn description_key(field: usize) -> &'static str {
    match field {
        FIELD_LANGUAGE => "settings.desc.language",
        FIELD_DEFAULT_SHELL => "settings.desc.default_shell",
        FIELD_PREFIX => "settings.desc.prefix",
        FIELD_ON_CLOSE => "settings.desc.on_close",
        FIELD_MIN_PANE_WIDTH => "settings.desc.min_pane_width",
        FIELD_MIN_PANE_HEIGHT => "settings.desc.min_pane_height",
        FIELD_SIDEBAR_WIDTH => "settings.desc.sidebar_width",
        FIELD_FLOATING_WIDTH => "settings.desc.floating_width",
        FIELD_FLOATING_HEIGHT => "settings.desc.floating_height",
        FIELD_SHOW_PATHS => "settings.desc.show_paths",
        FIELD_AUTO_FOCUS => "settings.desc.auto_focus",
        FIELD_TRANSLATE_HOTKEYS => "settings.desc.translate_hotkeys",
        FIELD_TEXT_COLOR => "settings.desc.text_color",
        FIELD_BORDER_COLOR => "settings.desc.border_color",
        FIELD_ACCENT_COLOR => "settings.desc.accent_color",
        FIELD_CURSOR_STYLE => "settings.desc.cursor_style",
        FIELD_BORDER_STYLE => "settings.desc.border_style",
        _ => "settings.desc.unknown",
    }
}

/// Localized label key of `field` or a safe fallback for out-of-range indices.
pub fn label_key(field: usize) -> &'static str {
    FIELD_LABEL_KEYS
        .get(field)
        .copied()
        .unwrap_or("settings.title")
}

/// Returns `true` when `field` starts a new logical settings group.
pub fn starts_group(field: usize) -> bool {
    FIELD_GROUP_STARTS.contains(&field)
}

/// Localization key of a canonical palette color name.
pub fn color_label_key(name: &str) -> &'static str {
    match name {
        "black" => "settings.color_black",
        "red" => "settings.color_red",
        "green" => "settings.color_green",
        "yellow" => "settings.color_yellow",
        "blue" => "settings.color_blue",
        "magenta" => "settings.color_magenta",
        "cyan" => "settings.color_cyan",
        "gray" => "settings.color_gray",
        "darkgray" => "settings.color_darkgray",
        "lightred" => "settings.color_lightred",
        "lightgreen" => "settings.color_lightgreen",
        "lightyellow" => "settings.color_lightyellow",
        "lightblue" => "settings.color_lightblue",
        "lightmagenta" => "settings.color_lightmagenta",
        "lightcyan" => "settings.color_lightcyan",
        "white" => "settings.color_white",
        _ => "settings.title",
    }
}

/// Localized display text of a color value (palette name or raw custom value).
pub fn color_display_label(raw: &str, lang: Lang) -> String {
    match canonical_color_name(raw) {
        Some(name) => i18n::t(lang, color_label_key(name)).to_string(),
        None => raw.to_string(),
    }
}

/// Localization key of a cursor-style option label.
pub fn cursor_label_key(style: CursorStyle) -> &'static str {
    match style {
        CursorStyle::Block => "settings.value_cursor_block",
        CursorStyle::BlockBlink => "settings.value_cursor_block_blink",
        CursorStyle::Underline => "settings.value_cursor_underline",
        CursorStyle::UnderlineBlink => "settings.value_cursor_underline_blink",
        CursorStyle::Beam => "settings.value_cursor_beam",
        CursorStyle::BeamBlink => "settings.value_cursor_beam_blink",
    }
}

/// Localization key of a border-style option label.
pub fn border_style_label_key(style: BorderStyle) -> &'static str {
    match style {
        BorderStyle::Rounded => "settings.value_border_rounded",
        BorderStyle::Square => "settings.value_border_square",
    }
}

/// Ordered border-style dropdown options.
const BORDER_STYLE_OPTIONS: [BorderStyle; 2] = [BorderStyle::Rounded, BorderStyle::Square];

/// Text shown in an optional floating-size input when the axis is disabled.
fn optional_size_text(value: Option<u16>) -> String {
    value.map(|number| number.to_string()).unwrap_or_default()
}

/// Numeric range of a field when it is one of the numeric settings.
pub fn field_range(field: usize) -> Option<(u16, u16)> {
    match field {
        FIELD_MIN_PANE_WIDTH => Some(MIN_PANE_WIDTH_RANGE),
        FIELD_MIN_PANE_HEIGHT => Some(MIN_PANE_HEIGHT_RANGE),
        FIELD_SIDEBAR_WIDTH => Some(SIDEBAR_WIDTH_RANGE),
        FIELD_FLOATING_WIDTH | FIELD_FLOATING_HEIGHT => Some(FLOATING_SIZE_RANGE),
        _ => None,
    }
}

/// One editable value of the settings form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsValue {
    Language(Lang),
    Text(TextInput),
    Bool(bool),
    OnClose(OnClose),
    Cursor(CursorStyle),
    /// Theme base color: either a canonical palette name or a custom raw value (for example
    /// hex).
    Color(String),
    BorderStyle(BorderStyle),
}

impl SettingsValue {
    /// Whether this field is a dropdown select instead of a text input.
    pub fn is_select(&self) -> bool {
        !matches!(self, SettingsValue::Text(_))
    }

    /// Localized display text of the currently selected value; `None` for text fields.
    pub fn display_label(&self, lang: Lang) -> Option<String> {
        match self {
            SettingsValue::Language(value) => {
                let key = match value {
                    Lang::En => "settings.value_en",
                    Lang::Ru => "settings.value_ru",
                };
                Some(i18n::t(lang, key).to_string())
            }
            SettingsValue::Bool(value) => {
                let key = if *value {
                    "settings.value_yes"
                } else {
                    "settings.value_no"
                };
                Some(i18n::t(lang, key).to_string())
            }
            SettingsValue::OnClose(value) => {
                let key = match value {
                    OnClose::Detach => "settings.value_detach",
                    OnClose::Quit => "settings.value_quit",
                };
                Some(i18n::t(lang, key).to_string())
            }
            SettingsValue::Cursor(value) => {
                Some(i18n::t(lang, cursor_label_key(*value)).to_string())
            }
            SettingsValue::Color(raw) => Some(color_display_label(raw, lang)),
            SettingsValue::BorderStyle(value) => {
                Some(i18n::t(lang, border_style_label_key(*value)).to_string())
            }
            SettingsValue::Text(_) => None,
        }
    }

    /// Index of the currently selected dropdown option.
    pub fn option_index(&self) -> usize {
        match self {
            SettingsValue::Language(Lang::En) => 0,
            SettingsValue::Language(Lang::Ru) => 1,
            SettingsValue::Bool(true) => 0,
            SettingsValue::Bool(false) => 1,
            SettingsValue::OnClose(OnClose::Detach) => 0,
            SettingsValue::OnClose(OnClose::Quit) => 1,
            SettingsValue::Cursor(style) => CursorStyle::ALL
                .iter()
                .position(|candidate| candidate == style)
                .unwrap_or(0),
            SettingsValue::BorderStyle(style) => BORDER_STYLE_OPTIONS
                .iter()
                .position(|candidate| candidate == style)
                .unwrap_or(0),
            SettingsValue::Color(raw) => match canonical_color_name(raw) {
                Some(name) => COLOR_PALETTE
                    .iter()
                    .position(|candidate| *candidate == name)
                    .unwrap_or(0),
                None => COLOR_PALETTE.len(),
            },
            SettingsValue::Text(_) => 0,
        }
    }

    /// Localized labels of every dropdown option in display order.
    pub fn option_labels(&self, lang: Lang) -> Vec<String> {
        match self {
            SettingsValue::Language(_) => vec![
                i18n::t(lang, "settings.value_en").to_string(),
                i18n::t(lang, "settings.value_ru").to_string(),
            ],
            SettingsValue::Bool(_) => vec![
                i18n::t(lang, "settings.value_yes").to_string(),
                i18n::t(lang, "settings.value_no").to_string(),
            ],
            SettingsValue::OnClose(_) => vec![
                i18n::t(lang, "settings.value_detach").to_string(),
                i18n::t(lang, "settings.value_quit").to_string(),
            ],
            SettingsValue::Cursor(_) => CursorStyle::ALL
                .iter()
                .map(|style| i18n::t(lang, cursor_label_key(*style)).to_string())
                .collect(),
            SettingsValue::BorderStyle(_) => BORDER_STYLE_OPTIONS
                .iter()
                .map(|style| i18n::t(lang, border_style_label_key(*style)).to_string())
                .collect(),
            SettingsValue::Color(raw) => {
                let mut labels: Vec<String> = COLOR_PALETTE
                    .iter()
                    .map(|name| i18n::t(lang, color_label_key(name)).to_string())
                    .collect();
                if canonical_color_name(raw).is_none() {
                    labels.push(raw.clone());
                }
                labels
            }
            SettingsValue::Text(_) => Vec::new(),
        }
    }

    /// Whether this select shows color swatches (true only for the three base-color fields).
    pub fn has_color_swatches(&self) -> bool {
        matches!(self, SettingsValue::Color(_))
    }

    /// Whether this select shows cursor shape previews (true only for the cursor-style field).
    pub fn has_cursor_preview(&self) -> bool {
        matches!(self, SettingsValue::Cursor(_))
    }

    /// Whether this select reserves a preview cell before its label (color swatch or cursor).
    pub fn has_preview(&self) -> bool {
        self.has_color_swatches() || self.has_cursor_preview()
    }

    /// Cursor style of the cursor-style field, used for the closed select preview.
    pub fn cursor_style(&self) -> Option<CursorStyle> {
        match self {
            SettingsValue::Cursor(style) => Some(*style),
            _ => None,
        }
    }

    /// Cursor style of dropdown option `index` for the cursor-style field (preview per option).
    pub fn option_cursor_style(&self, index: usize) -> Option<CursorStyle> {
        match self {
            SettingsValue::Cursor(_) => CursorStyle::ALL.get(index).copied(),
            _ => None,
        }
    }

    /// Display swatch color of the current value, parsed from its palette name or hex value.
    pub fn swatch(&self) -> Option<ratatui::style::Color> {
        match self {
            SettingsValue::Color(raw) => parse_color(raw).map(rgb_color),
            _ => None,
        }
    }

    /// Raw color string of dropdown option `index` for color fields: a canonical palette name,
    /// or the custom raw value when it is the extra last option.
    pub fn option_raw_color(&self, index: usize) -> Option<&str> {
        match self {
            SettingsValue::Color(raw) => {
                if let Some(name) = COLOR_PALETTE.get(index) {
                    Some(*name)
                } else if index == COLOR_PALETTE.len() && canonical_color_name(raw).is_none() {
                    Some(raw.as_str())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Display swatch color of dropdown option `index`, or `None` for non-color selects.
    pub fn option_swatch(&self, index: usize) -> Option<ratatui::style::Color> {
        self.option_raw_color(index)
            .and_then(parse_color)
            .map(rgb_color)
    }

    /// Selects the dropdown option at `index`; returns `false` for invalid indices or text fields.
    pub fn select_option(&mut self, index: usize) -> bool {
        match self {
            SettingsValue::Language(lang) => match index {
                0 => {
                    *lang = Lang::En;
                    true
                }
                1 => {
                    *lang = Lang::Ru;
                    true
                }
                _ => false,
            },
            SettingsValue::Bool(value) => match index {
                0 => {
                    *value = true;
                    true
                }
                1 => {
                    *value = false;
                    true
                }
                _ => false,
            },
            SettingsValue::OnClose(on_close) => match index {
                0 => {
                    *on_close = OnClose::Detach;
                    true
                }
                1 => {
                    *on_close = OnClose::Quit;
                    true
                }
                _ => false,
            },
            SettingsValue::Cursor(style) => match CursorStyle::ALL.get(index) {
                Some(selected) => {
                    *style = *selected;
                    true
                }
                None => false,
            },
            SettingsValue::BorderStyle(style) => match BORDER_STYLE_OPTIONS.get(index) {
                Some(selected) => {
                    *style = *selected;
                    true
                }
                None => false,
            },
            SettingsValue::Color(raw) => {
                if let Some(name) = COLOR_PALETTE.get(index) {
                    *raw = (*name).to_string();
                    return true;
                }
                index == COLOR_PALETTE.len() && canonical_color_name(raw).is_none()
            }
            SettingsValue::Text(_) => false,
        }
    }
}

/// Validation failure of [`SettingsForm::to_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsError {
    /// Field index that holds the invalid value.
    pub field: usize,
    /// Localization key describing the problem.
    pub key: &'static str,
}

/// Classifies a failed `u16` parse: overflowing numeric fields report a range error with bounds,
/// while non-numeric input stays a number error.
fn number_parse_error(field: usize, error: &ParseIntError) -> SettingsError {
    let key = if matches!(error.kind(), IntErrorKind::PosOverflow) && field_range(field).is_some() {
        "settings.error_range"
    } else {
        "settings.error_number"
    };
    SettingsError { field, key }
}

/// Localized validation message for display on the settings screen.
pub fn error_message(lang: Lang, error: &SettingsError) -> String {
    let text = i18n::t(lang, error.key);
    if error.key == "settings.error_range"
        && let Some((min, max)) = field_range(error.field)
    {
        return format!("{text} ({min}..={max})");
    }
    text.to_string()
}

/// Delay before a hovered settings row shows its description tooltip.
pub const TOOLTIP_HOVER_DELAY: Duration = Duration::from_millis(250);

/// Editable settings screen state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsForm {
    pub fields: Vec<SettingsValue>,
    pub active_field: usize,
    /// Field index and localized message of the last failed save attempt.
    pub error: Option<(usize, String)>,
    /// Index of the field whose dropdown is currently open.
    pub open_select: Option<usize>,
    /// Highlighted option inside the open dropdown.
    pub highlighted_option: usize,
    /// Settings row currently under the mouse pointer.
    pub hovered_field: Option<usize>,
    /// Deadline at which the currently hovered row's tooltip becomes visible.
    hover_ready_at: Option<Instant>,
    /// Whether the delayed mouse-hover tooltip is currently visible.
    hover_tooltip: bool,
    /// Whether the keyboard-invoked (`?`) tooltip is visible for the active field.
    keyboard_tooltip: bool,
}

impl SettingsForm {
    /// Builds the form from the currently active configuration.
    pub fn from_config(config: &Config) -> SettingsForm {
        let fields = vec![
            SettingsValue::Language(config.language),
            SettingsValue::Text(TextInput::new(config.default_shell.clone())),
            SettingsValue::Text(TextInput::new(config.prefix.clone())),
            SettingsValue::OnClose(config.on_close),
            SettingsValue::Text(TextInput::new(config.min_pane_width.to_string())),
            SettingsValue::Text(TextInput::new(config.min_pane_height.to_string())),
            SettingsValue::Text(TextInput::new(config.sidebar_width.to_string())),
            SettingsValue::Text(TextInput::new(optional_size_text(config.floating_width))),
            SettingsValue::Text(TextInput::new(optional_size_text(config.floating_height))),
            SettingsValue::Bool(config.show_paths),
            SettingsValue::Bool(config.auto_focus),
            SettingsValue::Bool(config.translate_hotkeys),
            SettingsValue::Color(config.text_color.clone()),
            SettingsValue::Color(config.border_color.clone()),
            SettingsValue::Color(config.accent_color.clone()),
            SettingsValue::Cursor(config.cursor_style),
            SettingsValue::BorderStyle(config.border_style),
        ];
        SettingsForm {
            fields,
            active_field: FIELD_LANGUAGE,
            ..SettingsForm::default()
        }
    }

    /// Updates the row under the mouse pointer, starting the hover delay for a newly hovered
    /// row and hiding any currently shown hover tooltip. Returns whether the visible tooltip
    /// changed.
    pub fn set_hovered_field(
        &mut self,
        field: Option<usize>,
        field_count: usize,
        now: Instant,
    ) -> bool {
        let field = field.filter(|index| *index < field_count);
        if field == self.hovered_field {
            return false;
        }
        self.hovered_field = field;
        self.hover_ready_at = field.map(|_| now + TOOLTIP_HOVER_DELAY);
        let mut changed = self.hover_tooltip;
        self.hover_tooltip = false;
        // Hovering a different row takes over from a keyboard-invoked tooltip: discard the old
        // tooltip immediately so it neither lingers nor returns after the hover ends.
        if field.is_some() && self.keyboard_tooltip && field != Some(self.active_field) {
            self.keyboard_tooltip = false;
            changed = true;
        }
        changed
    }

    /// Promotes the pending hover tooltip once its delay elapsed. Returns whether the tooltip
    /// became visible.
    pub fn tick_tooltip(&mut self, now: Instant) -> bool {
        if self.hover_tooltip {
            return false;
        }
        let Some(ready_at) = self.hover_ready_at else {
            return false;
        };
        if self.hovered_field.is_none() || now < ready_at {
            return false;
        }
        self.hover_ready_at = None;
        self.hover_tooltip = true;
        self.keyboard_tooltip = false;
        true
    }

    /// Deadline at which a pending hover tooltip should be shown, if any.
    pub fn tooltip_deadline(&self) -> Option<Instant> {
        if self.hover_tooltip {
            None
        } else {
            self.hover_ready_at
        }
    }

    /// Toggles the keyboard-invoked tooltip for the active field. Returns whether it changed.
    pub fn toggle_keyboard_tooltip(&mut self) -> bool {
        self.keyboard_tooltip = !self.keyboard_tooltip;
        true
    }

    /// Hides the keyboard-invoked tooltip. Returns whether it changed.
    pub fn hide_keyboard_tooltip(&mut self) -> bool {
        let changed = self.keyboard_tooltip;
        self.keyboard_tooltip = false;
        changed
    }

    /// Field whose description tooltip should be shown: the shown mouse-hover row when present,
    /// else the active field while the keyboard-invoked tooltip is enabled.
    pub fn tooltip_field(&self) -> Option<usize> {
        if self.hover_tooltip
            && let Some(field) = self
                .hovered_field
                .filter(|field| *field < self.fields.len())
        {
            return Some(field);
        }
        if self.keyboard_tooltip && self.active_field < self.fields.len() {
            return Some(self.active_field);
        }
        None
    }

    /// Clears any mouse hover state, hiding the hover tooltip and cancelling its pending delay.
    pub fn clear_hover(&mut self) -> bool {
        let had_hover =
            self.hovered_field.is_some() || self.hover_ready_at.is_some() || self.hover_tooltip;
        self.hovered_field = None;
        self.hover_ready_at = None;
        self.hover_tooltip = false;
        had_hover
    }

    /// Moves the active field by `delta`, wrapping around the field count and closing any dropdown.
    pub fn move_field(&mut self, delta: isize) {
        self.keyboard_tooltip = false;
        let count = self.fields.len().max(1) as isize;
        let current = (self.active_field as isize).rem_euclid(count);
        self.active_field = (current + delta).rem_euclid(count) as usize;
        if self.active_field >= self.fields.len() {
            self.active_field = 0;
        }
        self.close_select();
    }

    /// The mutable value of the active field, if the form is well-formed.
    pub fn active_value_mut(&mut self) -> Option<&mut SettingsValue> {
        self.fields.get_mut(self.active_field)
    }

    /// The text input of the active field, or `None` when a select is active.
    pub fn active_text_mut(&mut self) -> Option<&mut TextInput> {
        match self.fields.get_mut(self.active_field) {
            Some(SettingsValue::Text(input)) => Some(input),
            _ => None,
        }
    }

    /// The text input at `field`, if that field is a text field.
    pub fn text_mut(&mut self, field: usize) -> Option<&mut TextInput> {
        match self.fields.get_mut(field) {
            Some(SettingsValue::Text(input)) => Some(input),
            _ => None,
        }
    }

    /// The immutable text input at `field`, if that field is a text field.
    pub fn text(&self, field: usize) -> Option<&TextInput> {
        match self.fields.get(field) {
            Some(SettingsValue::Text(input)) => Some(input),
            _ => None,
        }
    }

    /// Whether the active field is a dropdown select.
    pub fn active_is_select(&self) -> bool {
        self.fields
            .get(self.active_field)
            .is_some_and(SettingsValue::is_select)
    }

    /// Whether the active field is an editable text input (and therefore draws a text cursor).
    pub fn active_is_text(&self) -> bool {
        matches!(
            self.fields.get(self.active_field),
            Some(SettingsValue::Text(_))
        )
    }

    /// Opens the dropdown of the active select field, highlighting its current option.
    ///
    /// Returns `false` for text fields or bad indices.
    pub fn open_active_select(&mut self) -> bool {
        let Some(value) = self.fields.get(self.active_field) else {
            return false;
        };
        if !value.is_select() {
            return false;
        }
        self.open_select = Some(self.active_field);
        self.highlighted_option = value.option_index();
        true
    }

    /// Closes any open dropdown and resets its highlight.
    pub fn close_select(&mut self) {
        self.open_select = None;
        self.highlighted_option = 0;
    }

    /// Number of options in the open dropdown, or `None` when no dropdown is open.
    pub fn open_select_option_count(&self) -> Option<usize> {
        let field = self.open_select?;
        self.fields
            .get(field)
            .map(|value| value.option_labels(Lang::En).len())
    }

    /// Moves the dropdown highlight by `delta`, wrapping around `option_count`.
    pub fn move_highlight(&mut self, delta: isize, option_count: usize) {
        if option_count == 0 {
            self.highlighted_option = 0;
            return;
        }
        let count = option_count as isize;
        let current = (self.highlighted_option.min(option_count - 1)) as isize;
        self.highlighted_option = (current + delta).rem_euclid(count) as usize;
    }

    /// Commits the highlighted option of the open dropdown and closes it.
    pub fn commit_highlight(&mut self) -> bool {
        let Some(field) = self.open_select else {
            return false;
        };
        let option = self.highlighted_option;
        let applied = match self.fields.get_mut(field) {
            Some(value) => value.select_option(option),
            None => false,
        };
        self.close_select();
        applied
    }

    /// Clears the validation error (called whenever the user edits a field).
    pub fn clear_error(&mut self) {
        self.error = None;
    }

    fn text_value(&self, field: usize) -> Result<String, SettingsError> {
        match self.fields.get(field) {
            Some(SettingsValue::Text(input)) => Ok(input.value.trim().to_string()),
            _ => Err(SettingsError {
                field,
                key: "settings.error_number",
            }),
        }
    }

    fn number_in_range(&self, field: usize, range: (u16, u16)) -> Result<u16, SettingsError> {
        let raw = self.text_value(field)?;
        let parsed = raw
            .parse::<u16>()
            .map_err(|error| number_parse_error(field, &error))?;
        if parsed < range.0 || parsed > range.1 {
            return Err(SettingsError {
                field,
                key: "settings.error_range",
            });
        }
        Ok(parsed)
    }

    /// Parses an optional positive-u16 field. Blank values and `0` mean disabled (`None`);
    /// non-numeric or negative values report the number error, overflowing values the range error.
    fn optional_size(&self, field: usize) -> Result<Option<u16>, SettingsError> {
        let raw = self.text_value(field)?;
        if raw.is_empty() || raw == "0" {
            return Ok(None);
        }
        let parsed = raw
            .parse::<u16>()
            .map_err(|error| number_parse_error(field, &error))?;
        if parsed == 0 {
            return Ok(None);
        }
        Ok(Some(parsed))
    }

    fn color(&self, field: usize) -> Result<String, SettingsError> {
        let Some(SettingsValue::Color(raw)) = self.fields.get(field) else {
            return Err(SettingsError {
                field,
                key: "settings.error_color",
            });
        };
        let value = raw.trim().to_string();
        if value.is_empty() || !is_valid_color(&value) {
            return Err(SettingsError {
                field,
                key: "settings.error_color",
            });
        }
        Ok(value)
    }

    /// Validates the fields and builds a [`Config`] ready to send to the server.
    ///
    /// All values are validated against the same constraints [`Config::sanitize`] enforces, so
    /// a successful conversion is already sanitized.
    pub fn to_config(&self) -> Result<Config, SettingsError> {
        let language = match self.fields.get(FIELD_LANGUAGE) {
            Some(SettingsValue::Language(lang)) => *lang,
            _ => Lang::default(),
        };

        let default_shell = self.text_value(FIELD_DEFAULT_SHELL)?;
        if default_shell.chars().any(char::is_control) {
            return Err(SettingsError {
                field: FIELD_DEFAULT_SHELL,
                key: "settings.error_shell",
            });
        }

        let prefix = self.text_value(FIELD_PREFIX)?;
        if parse_chord(&prefix).is_none() {
            return Err(SettingsError {
                field: FIELD_PREFIX,
                key: "settings.error_prefix",
            });
        }

        let on_close = match self.fields.get(FIELD_ON_CLOSE) {
            Some(SettingsValue::OnClose(value)) => *value,
            _ => OnClose::Detach,
        };

        let min_pane_width = self.number_in_range(FIELD_MIN_PANE_WIDTH, MIN_PANE_WIDTH_RANGE)?;
        let min_pane_height = self.number_in_range(FIELD_MIN_PANE_HEIGHT, MIN_PANE_HEIGHT_RANGE)?;
        let sidebar_width = self.number_in_range(FIELD_SIDEBAR_WIDTH, SIDEBAR_WIDTH_RANGE)?;
        let floating_width = self.optional_size(FIELD_FLOATING_WIDTH)?;
        let floating_height = self.optional_size(FIELD_FLOATING_HEIGHT)?;

        let show_paths = match self.fields.get(FIELD_SHOW_PATHS) {
            Some(SettingsValue::Bool(value)) => *value,
            _ => true,
        };
        let auto_focus = match self.fields.get(FIELD_AUTO_FOCUS) {
            Some(SettingsValue::Bool(value)) => *value,
            _ => false,
        };
        let translate_hotkeys = match self.fields.get(FIELD_TRANSLATE_HOTKEYS) {
            Some(SettingsValue::Bool(value)) => *value,
            _ => false,
        };

        let text_color = self.color(FIELD_TEXT_COLOR)?;
        let border_color = self.color(FIELD_BORDER_COLOR)?;
        let accent_color = self.color(FIELD_ACCENT_COLOR)?;

        let cursor_style = match self.fields.get(FIELD_CURSOR_STYLE) {
            Some(SettingsValue::Cursor(value)) => *value,
            _ => CursorStyle::Block,
        };
        let border_style = match self.fields.get(FIELD_BORDER_STYLE) {
            Some(SettingsValue::BorderStyle(value)) => *value,
            _ => BorderStyle::Rounded,
        };

        Ok(Config {
            language,
            default_shell,
            prefix,
            min_pane_width,
            min_pane_height,
            sidebar_width,
            floating_width,
            floating_height,
            show_paths,
            auto_focus,
            translate_hotkeys,
            text_color,
            border_color,
            accent_color,
            on_close,
            cursor_style,
            border_style,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form_with_text(field: usize, value: &str) -> SettingsForm {
        let mut form = SettingsForm::from_config(&Config::default());
        let input = form.text_mut(field).expect("text field");
        input.clear();
        input.insert_str(value);
        form
    }

    #[test]
    fn default_config_roundtrips_without_errors() {
        let config = Config::default();
        let form = SettingsForm::from_config(&config);

        assert_eq!(form.fields.len(), FIELD_COUNT);
        assert_eq!(form.active_field, FIELD_LANGUAGE);
        assert!(form.error.is_none());
        assert!(form.open_select.is_none());
        assert_eq!(form.to_config(), Ok(config));
    }

    #[test]
    fn custom_config_roundtrips_and_trims_text() {
        let config = Config {
            language: Lang::Ru,
            default_shell: "/bin/sh".to_string(),
            prefix: "C-a".to_string(),
            min_pane_width: 30,
            min_pane_height: 8,
            sidebar_width: 40,
            floating_width: Some(55),
            floating_height: Some(18),
            show_paths: false,
            auto_focus: true,
            translate_hotkeys: true,
            text_color: "#ff8800".to_string(),
            border_color: "blue".to_string(),
            accent_color: "magenta".to_string(),
            on_close: OnClose::Quit,
            cursor_style: CursorStyle::Beam,
            border_style: BorderStyle::Square,
        };
        let form = SettingsForm::from_config(&config);
        assert_eq!(form.to_config(), Ok(config.clone()));

        // A custom hex color is preserved across open/save with no changes.
        let custom = form.fields[FIELD_TEXT_COLOR].clone();
        assert_eq!(custom.display_label(Lang::En).as_deref(), Some("#ff8800"));
        let mut reopened = form.clone();
        reopened.active_field = FIELD_TEXT_COLOR;
        assert!(reopened.open_active_select());
        assert_eq!(reopened.highlighted_option, COLOR_PALETTE.len());
        assert!(reopened.commit_highlight(), "custom option stays selected");
        assert_eq!(reopened.to_config().expect("valid").text_color, "#ff8800");

        let mut padded = SettingsForm::from_config(&Config::default());
        padded
            .text_mut(FIELD_DEFAULT_SHELL)
            .expect("shell")
            .insert_str("  ");
        padded.text_mut(FIELD_PREFIX).expect("prefix").clear();
        padded
            .text_mut(FIELD_PREFIX)
            .expect("prefix")
            .insert_str(" C-a ");
        let built = padded.to_config().expect("trimmed values are valid");
        assert_eq!(built.default_shell, "");
        assert_eq!(built.prefix, "C-a");
    }

    #[test]
    fn custom_color_option_keeps_raw_value_and_palette_choice_stores_canonical_name() {
        let mut form = SettingsForm::from_config(&Config {
            text_color: " #FF8800 ".to_string(),
            ..Config::default()
        });
        // Custom color is the last extra option after the 16 palette entries.
        assert_eq!(
            form.fields[FIELD_TEXT_COLOR].option_labels(Lang::En).len(),
            COLOR_PALETTE.len() + 1
        );
        assert_eq!(
            form.fields[FIELD_TEXT_COLOR]
                .option_labels(Lang::En)
                .last()
                .map(String::as_str),
            Some(" #FF8800 ")
        );
        form.active_field = FIELD_TEXT_COLOR;
        assert!(form.open_active_select());
        assert_eq!(form.highlighted_option, COLOR_PALETTE.len());
        // Selecting a palette entry stores its canonical lowercase name.
        let blue_index = COLOR_PALETTE
            .iter()
            .position(|name| *name == "blue")
            .expect("blue");
        form.highlighted_option = blue_index;
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_TEXT_COLOR],
            SettingsValue::Color("blue".to_string())
        );
        assert!(form.open_select.is_none());
    }

    #[test]
    fn select_options_are_localized_for_every_select_field() {
        let form = SettingsForm::from_config(&Config::default());
        assert_eq!(form.fields.len(), FIELD_COUNT);
        for (field, value) in form.fields.iter().enumerate() {
            if !value.is_select() {
                assert!(value.option_labels(Lang::En).is_empty());
                continue;
            }
            let en = value.option_labels(Lang::En);
            let ru = value.option_labels(Lang::Ru);
            assert!(!en.is_empty(), "field {field}");
            assert_eq!(en.len(), ru.len(), "field {field}");
            assert!(
                value.option_index() < en.len(),
                "current index inside options for field {field}"
            );
            assert_eq!(
                value.display_label(Lang::En).as_deref(),
                Some(en[value.option_index()].as_str())
            );
            // Localized labels differ between languages, except language self-names
            // ("English"/"Русский" are intentionally shown in both languages).
            for (en_label, ru_label) in en.iter().zip(ru.iter()) {
                if field == FIELD_LANGUAGE {
                    continue;
                }
                assert_ne!(en_label, ru_label, "field {field}: {en_label}");
            }
        }
        // Palette color labels are localized, not raw English names.
        let cyan = i18n::t(Lang::Ru, color_label_key("cyan"));
        assert_ne!(cyan, "cyan");
        let labels = SettingsValue::Color("cyan".to_string()).option_labels(Lang::Ru);
        assert!(labels.iter().any(|label| label == cyan));
    }

    #[test]
    fn every_field_has_a_localized_description() {
        for field in 0..FIELD_COUNT {
            let key = description_key(field);
            let en = i18n::t(Lang::En, key);
            let ru = i18n::t(Lang::Ru, key);
            assert_ne!(en, key, "field {field} EN description missing");
            assert_ne!(ru, key, "field {field} RU description missing");
            assert_ne!(en, ru, "field {field} descriptions must be localized");
            assert!(!en.trim().is_empty() && !ru.trim().is_empty());
        }
        assert_eq!(description_key(FIELD_COUNT), "settings.desc.unknown");
    }

    #[test]
    fn invalid_prefix_is_reported_on_its_field() {
        let form = form_with_text(FIELD_PREFIX, "not-a-chord-");
        let error = form.to_config().expect_err("invalid prefix");

        assert_eq!(
            error,
            SettingsError {
                field: FIELD_PREFIX,
                key: "settings.error_prefix"
            }
        );
        assert_eq!(
            error_message(Lang::En, &error),
            i18n::t(Lang::En, "settings.error_prefix")
        );
        assert_ne!(
            error_message(Lang::En, &error),
            error_message(Lang::Ru, &error)
        );
    }

    #[test]
    fn invalid_colors_are_reported_on_their_fields() {
        for field in [FIELD_TEXT_COLOR, FIELD_BORDER_COLOR, FIELD_ACCENT_COLOR] {
            for bad in ["neon", "", "#fff", "#gggggg", " light gray"] {
                let mut form = SettingsForm::from_config(&Config::default());
                if let Some(SettingsValue::Color(raw)) = form.fields.get_mut(field) {
                    *raw = bad.to_string();
                }
                let error = form.to_config().expect_err("invalid color");
                assert_eq!(error.field, field, "field {field} value {bad:?}");
                assert_eq!(error.key, "settings.error_color");
            }
        }
    }

    #[test]
    fn non_numeric_values_report_number_error() {
        for (field, bad) in [
            (FIELD_MIN_PANE_WIDTH, "abc"),
            (FIELD_MIN_PANE_WIDTH, ""),
            (FIELD_MIN_PANE_WIDTH, "-4"),
            (FIELD_MIN_PANE_WIDTH, "4.5"),
            (FIELD_MIN_PANE_HEIGHT, "x"),
        ] {
            let form = form_with_text(field, bad);
            let error = form.to_config().expect_err("invalid number");
            assert_eq!(error.field, field, "value {bad:?}");
            assert_eq!(error.key, "settings.error_number");
        }
    }

    #[test]
    fn overflow_values_report_range_error_with_bounds() {
        for (field, value, range) in [
            (FIELD_MIN_PANE_WIDTH, "65536", MIN_PANE_WIDTH_RANGE),
            (FIELD_MIN_PANE_HEIGHT, "65536", MIN_PANE_HEIGHT_RANGE),
            (
                FIELD_SIDEBAR_WIDTH,
                "99999999999999999999",
                SIDEBAR_WIDTH_RANGE,
            ),
        ] {
            let form = form_with_text(field, value);
            let error = form.to_config().expect_err("overflowing value");
            assert_eq!(error.field, field);
            assert_eq!(error.key, "settings.error_range");
            let message = error_message(Lang::En, &error);
            assert!(
                message.contains(&format!("{}..={}", range.0, range.1)),
                "message must include bounds: {message:?}"
            );
        }
    }

    #[test]
    fn out_of_range_numbers_report_range_error_with_bounds() {
        for (field, value, range) in [
            (FIELD_MIN_PANE_WIDTH, "3", MIN_PANE_WIDTH_RANGE),
            (FIELD_MIN_PANE_WIDTH, "201", MIN_PANE_WIDTH_RANGE),
            (FIELD_MIN_PANE_HEIGHT, "1", MIN_PANE_HEIGHT_RANGE),
            (FIELD_MIN_PANE_HEIGHT, "101", MIN_PANE_HEIGHT_RANGE),
            (FIELD_SIDEBAR_WIDTH, "7", SIDEBAR_WIDTH_RANGE),
            (FIELD_SIDEBAR_WIDTH, "81", SIDEBAR_WIDTH_RANGE),
        ] {
            let form = form_with_text(field, value);
            let error = form.to_config().expect_err("out of range");
            assert_eq!(error.field, field);
            assert_eq!(error.key, "settings.error_range");
            let message = error_message(Lang::En, &error);
            assert!(
                message.contains(&format!("{}..={}", range.0, range.1)),
                "message must include bounds: {message:?}"
            );
        }
        // Boundary values are accepted.
        let form = form_with_text(FIELD_MIN_PANE_WIDTH, "4");
        assert!(form.to_config().is_ok());
        let form = form_with_text(FIELD_SIDEBAR_WIDTH, "80");
        assert!(form.to_config().is_ok());
    }

    #[test]
    fn selects_commit_every_value_and_reject_text_fields() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_LANGUAGE;
        assert!(form.open_active_select());
        assert_eq!(form.open_select, Some(FIELD_LANGUAGE));
        assert_eq!(form.highlighted_option, 0);
        form.move_highlight(1, 2);
        assert_eq!(form.highlighted_option, 1);
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::Ru)
        );
        assert!(form.open_select.is_none());

        form.active_field = FIELD_SHOW_PATHS;
        assert!(form.open_active_select());
        form.move_highlight(1, 2);
        assert!(form.commit_highlight());
        assert_eq!(form.fields[FIELD_SHOW_PATHS], SettingsValue::Bool(false));

        form.active_field = FIELD_ON_CLOSE;
        assert!(form.open_active_select());
        form.move_highlight(1, 2);
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_ON_CLOSE],
            SettingsValue::OnClose(OnClose::Quit)
        );

        // Cursor style selects every one of the six static/blinking options in order.
        form.active_field = FIELD_CURSOR_STYLE;
        assert!(form.open_active_select());
        assert_eq!(form.highlighted_option, 0);
        for expected in CursorStyle::ALL.into_iter().cycle().skip(1).take(6) {
            form.move_highlight(1, 6);
            assert!(form.commit_highlight());
            assert_eq!(
                form.fields[FIELD_CURSOR_STYLE],
                SettingsValue::Cursor(expected)
            );
            assert!(form.open_active_select());
        }

        // Border style switches between rounded and square.
        form.active_field = FIELD_BORDER_STYLE;
        assert!(form.open_active_select());
        assert_eq!(form.highlighted_option, 0);
        form.move_highlight(1, 2);
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_BORDER_STYLE],
            SettingsValue::BorderStyle(BorderStyle::Square)
        );
        assert!(form.open_active_select());
        form.move_highlight(1, 2);
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_BORDER_STYLE],
            SettingsValue::BorderStyle(BorderStyle::Rounded)
        );

        // Text fields never open a dropdown.
        form.active_field = FIELD_PREFIX;
        assert!(!form.open_active_select());
        assert!(!form.commit_highlight());
        assert!(!form.fields[FIELD_DEFAULT_SHELL].select_option(0));
    }

    #[test]
    fn cursor_style_field_exposes_six_options_and_preview_metadata() {
        let mut cursor = SettingsValue::Cursor(CursorStyle::BlockBlink);
        assert!(cursor.has_cursor_preview());
        assert!(cursor.has_preview());
        assert!(!cursor.has_color_swatches());
        assert_eq!(cursor.cursor_style(), Some(CursorStyle::BlockBlink));
        assert_eq!(cursor.option_index(), 1);
        assert_eq!(
            cursor.display_label(Lang::En).as_deref(),
            Some("Block (blinking)")
        );
        let en = cursor.option_labels(Lang::En);
        let ru = cursor.option_labels(Lang::Ru);
        assert_eq!(en.len(), 6);
        assert_eq!(en.len(), ru.len());
        assert_eq!(
            en,
            vec![
                "Block",
                "Block (blinking)",
                "Underline",
                "Underline (blinking)",
                "Beam",
                "Beam (blinking)",
            ]
        );
        for (index, style) in CursorStyle::ALL.iter().enumerate() {
            let mut value = SettingsValue::Cursor(CursorStyle::Block);
            assert!(value.select_option(index));
            assert_eq!(value.cursor_style(), Some(*style));
            assert_eq!(value.option_index(), index);
        }
        assert!(!cursor.clone().select_option(6));
        assert!(!cursor.select_option(usize::MAX));

        let color = SettingsValue::Color("cyan".to_string());
        assert!(color.has_preview());
        assert!(color.has_color_swatches());
        assert!(!color.has_cursor_preview());
        assert_eq!(color.cursor_style(), None);
        let language = SettingsValue::Language(Lang::En);
        assert!(!language.has_preview());
    }

    #[test]
    fn color_swatches_resolve_palette_and_custom_values() {
        let white = SettingsValue::Color("white".to_string());
        assert!(white.has_color_swatches());
        assert_eq!(
            white.swatch(),
            Some(crate::theme::rgb_color(
                crate::theme::parse_color("white").expect("white")
            ))
        );
        assert_eq!(
            white.option_swatch(15),
            Some(ratatui::style::Color::Rgb(255, 255, 255))
        );
        let custom = SettingsValue::Color("#ff8800".to_string());
        assert_eq!(
            custom.swatch(),
            Some(ratatui::style::Color::Rgb(0xff, 0x88, 0x00))
        );
        assert_eq!(
            custom.option_raw_color(COLOR_PALETTE.len()),
            Some("#ff8800")
        );
        assert_eq!(
            custom.option_swatch(COLOR_PALETTE.len()),
            Some(ratatui::style::Color::Rgb(0xff, 0x88, 0x00))
        );
        assert_eq!(custom.option_swatch(COLOR_PALETTE.len() + 1), None);
        // Non-color selects never draw swatches.
        let language = SettingsValue::Language(Lang::En);
        assert!(!language.has_color_swatches());
        assert_eq!(language.swatch(), None);
        assert_eq!(language.option_swatch(0), None);
    }

    #[test]
    fn auto_focus_field_defaults_off_and_roundtrips() {
        let mut form = SettingsForm::from_config(&Config::default());
        assert_eq!(form.fields[FIELD_AUTO_FOCUS], SettingsValue::Bool(false));
        assert!(!form.to_config().expect("default").auto_focus);

        form.active_field = FIELD_AUTO_FOCUS;
        assert!(form.open_active_select());
        assert_eq!(form.highlighted_option, 1, "No is the default");
        form.highlighted_option = 0;
        assert!(form.commit_highlight());
        assert_eq!(form.fields[FIELD_AUTO_FOCUS], SettingsValue::Bool(true));
        assert!(form.to_config().expect("enabled").auto_focus);

        let configured = Config {
            auto_focus: true,
            ..Config::default()
        };
        let form = SettingsForm::from_config(&configured);
        assert_eq!(form.fields[FIELD_AUTO_FOCUS], SettingsValue::Bool(true));
        assert_eq!(form.to_config(), Ok(configured));
    }

    #[test]
    fn translate_hotkeys_field_defaults_off_and_roundtrips() {
        let mut form = SettingsForm::from_config(&Config::default());
        assert_eq!(
            form.fields[FIELD_TRANSLATE_HOTKEYS],
            SettingsValue::Bool(false)
        );
        assert!(!form.to_config().expect("default").translate_hotkeys);

        form.active_field = FIELD_TRANSLATE_HOTKEYS;
        assert!(form.open_active_select());
        form.highlighted_option = 0;
        assert!(form.commit_highlight());
        assert_eq!(
            form.fields[FIELD_TRANSLATE_HOTKEYS],
            SettingsValue::Bool(true)
        );
        assert!(form.to_config().expect("enabled").translate_hotkeys);

        let configured = Config {
            translate_hotkeys: true,
            ..Config::default()
        };
        let form = SettingsForm::from_config(&configured);
        assert_eq!(
            form.fields[FIELD_TRANSLATE_HOTKEYS],
            SettingsValue::Bool(true)
        );
        assert_eq!(form.to_config(), Ok(configured));
    }

    #[test]
    fn floating_size_fields_are_optional_positive_numbers() {
        // Unset axes render empty inputs and round-trip to None.
        let form = SettingsForm::from_config(&Config::default());
        assert_eq!(
            form.text(FIELD_FLOATING_WIDTH)
                .expect("floating width")
                .value,
            ""
        );
        assert_eq!(
            form.text(FIELD_FLOATING_HEIGHT)
                .expect("floating height")
                .value,
            ""
        );
        let built = form.to_config().expect("empty optional fields are valid");
        assert_eq!(built.floating_width, None);
        assert_eq!(built.floating_height, None);

        // Configured sizes render their decimal value and round-trip.
        let configured = Config {
            floating_width: Some(60),
            floating_height: Some(1),
            ..Config::default()
        };
        let form = SettingsForm::from_config(&configured);
        assert_eq!(
            form.text(FIELD_FLOATING_WIDTH)
                .expect("floating width")
                .value,
            "60"
        );
        assert_eq!(
            form.text(FIELD_FLOATING_HEIGHT)
                .expect("floating height")
                .value,
            "1"
        );
        assert_eq!(form.to_config(), Ok(configured));

        // Blank, whitespace-only and zero values disable the axis.
        for (field, raw) in [
            (FIELD_FLOATING_WIDTH, ""),
            (FIELD_FLOATING_WIDTH, "   "),
            (FIELD_FLOATING_WIDTH, "0"),
            (FIELD_FLOATING_WIDTH, " 0 "),
            (FIELD_FLOATING_WIDTH, "00"),
            (FIELD_FLOATING_HEIGHT, ""),
            (FIELD_FLOATING_HEIGHT, "0"),
        ] {
            let form = form_with_text(field, raw);
            let config = form.to_config().expect("disabled axis is valid");
            assert_eq!(config.floating_width, None, "field {field} raw {raw:?}");
            assert_eq!(config.floating_height, None, "field {field} raw {raw:?}");
        }

        // Positive values up to u16::MAX are accepted independently per axis.
        let form = form_with_text(FIELD_FLOATING_WIDTH, "65535");
        assert_eq!(
            form.to_config().expect("max u16").floating_width,
            Some(u16::MAX)
        );
        let form = form_with_text(FIELD_FLOATING_HEIGHT, " 42 ");
        assert_eq!(form.to_config().expect("trimmed").floating_height, Some(42));
        let mut form = SettingsForm::from_config(&Config::default());
        form.text_mut(FIELD_FLOATING_WIDTH)
            .expect("floating width")
            .insert_str("48");
        form.text_mut(FIELD_FLOATING_HEIGHT)
            .expect("floating height")
            .insert_str("12");
        let config = form.to_config().expect("both axes");
        assert_eq!(config.floating_width, Some(48));
        assert_eq!(config.floating_height, Some(12));

        // Non-numeric, negative and fractional values report the number error on the offending
        // field.
        for (field, bad) in [
            (FIELD_FLOATING_WIDTH, "abc"),
            (FIELD_FLOATING_WIDTH, "-5"),
            (FIELD_FLOATING_WIDTH, "4.5"),
            (FIELD_FLOATING_HEIGHT, "wide"),
            (FIELD_FLOATING_HEIGHT, "-1"),
        ] {
            let form = form_with_text(field, bad);
            let error = form.to_config().expect_err("invalid floating size");
            assert_eq!(
                error,
                SettingsError {
                    field,
                    key: "settings.error_number"
                },
                "value {bad:?}"
            );
        }

        // Overflowing values are above the u16 range, so they report the range error with bounds.
        for (field, bad) in [
            (FIELD_FLOATING_WIDTH, "65536"),
            (FIELD_FLOATING_WIDTH, "99999999999999999999"),
            (FIELD_FLOATING_HEIGHT, "65536"),
        ] {
            let form = form_with_text(field, bad);
            let error = form.to_config().expect_err("overflowing floating size");
            assert_eq!(
                error,
                SettingsError {
                    field,
                    key: "settings.error_range"
                },
                "value {bad:?}"
            );
            let message = error_message(Lang::En, &error);
            assert!(
                message.contains(&format!(
                    "{}..={}",
                    FLOATING_SIZE_RANGE.0, FLOATING_SIZE_RANGE.1
                )),
                "message must include bounds: {message:?}"
            );
        }
    }

    #[test]
    fn floating_size_placeholders_and_field_range_metadata() {
        for field in [FIELD_FLOATING_WIDTH, FIELD_FLOATING_HEIGHT] {
            assert_eq!(field_range(field), Some(FLOATING_SIZE_RANGE));
        }
        assert_eq!(field_range(FIELD_SHOW_PATHS), None);
        assert_eq!(i18n::t(Lang::En, "settings.floating_unset"), "off");
        assert_ne!(
            i18n::t(Lang::En, "settings.floating_unset"),
            i18n::t(Lang::Ru, "settings.floating_unset")
        );
        assert_ne!(
            i18n::t(Lang::En, "settings.floating_width"),
            i18n::t(Lang::Ru, "settings.floating_width")
        );
        assert_ne!(
            i18n::t(Lang::En, "settings.floating_height"),
            i18n::t(Lang::Ru, "settings.floating_height")
        );
        assert!(!starts_group(FIELD_FLOATING_WIDTH));
        assert!(!starts_group(FIELD_FLOATING_HEIGHT));
        assert!(!starts_group(FIELD_SHOW_PATHS));
    }

    #[test]
    fn move_field_wraps_and_closes_open_dropdown() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.move_field(-1);
        assert_eq!(form.active_field, FIELD_BORDER_STYLE);
        form.move_field(1);
        assert_eq!(form.active_field, FIELD_LANGUAGE);
        for _ in 0..FIELD_COUNT {
            form.move_field(1);
        }
        assert_eq!(form.active_field, FIELD_LANGUAGE);
        form.active_value_mut().expect("active value");
        assert!(form.active_text_mut().is_none(), "language is a select");
        form.active_field = FIELD_PREFIX;
        assert!(form.active_text_mut().is_some());

        form.active_field = FIELD_LANGUAGE;
        assert!(form.open_active_select());
        form.move_field(1);
        assert_eq!(form.active_field, FIELD_DEFAULT_SHELL);
        assert!(form.open_select.is_none());
        assert_eq!(form.highlighted_option, 0);
    }

    #[test]
    fn control_characters_in_manual_shell_field_are_rejected() {
        let mut form = SettingsForm::from_config(&Config::default());
        if let Some(SettingsValue::Text(input)) = form.fields.get_mut(FIELD_DEFAULT_SHELL) {
            input.value = "/bin/sh\0evil".to_string();
            input.cursor = input.value.len();
        }
        let error = form.to_config().expect_err("control char in shell");
        assert_eq!(error.field, FIELD_DEFAULT_SHELL);
        assert_eq!(error.key, "settings.error_shell");
    }

    #[test]
    fn select_display_labels_are_localized() {
        let label = |value: SettingsValue, lang: Lang| value.display_label(lang);
        assert_eq!(
            label(SettingsValue::Language(Lang::En), Lang::Ru).as_deref(),
            Some(i18n::t(Lang::Ru, "settings.value_en"))
        );
        assert_eq!(
            label(SettingsValue::Language(Lang::Ru), Lang::En).as_deref(),
            Some("Русский")
        );
        assert_eq!(
            label(SettingsValue::Bool(true), Lang::En).as_deref(),
            Some("Yes")
        );
        assert_eq!(
            label(SettingsValue::Bool(false), Lang::Ru).as_deref(),
            Some("Нет")
        );
        assert_eq!(
            label(SettingsValue::OnClose(OnClose::Quit), Lang::En).as_deref(),
            Some("Quit server")
        );
        assert_eq!(
            label(SettingsValue::OnClose(OnClose::Detach), Lang::Ru).as_deref(),
            Some("Отсоединить")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::Block), Lang::En).as_deref(),
            Some("Block")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::Underline), Lang::Ru).as_deref(),
            Some("Подчёркивание")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::Beam), Lang::En).as_deref(),
            Some("Beam")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::BlockBlink), Lang::En).as_deref(),
            Some("Block (blinking)")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::UnderlineBlink), Lang::Ru).as_deref(),
            Some("Мигающее подчёркивание")
        );
        assert_eq!(
            label(SettingsValue::Cursor(CursorStyle::BeamBlink), Lang::Ru).as_deref(),
            Some("Мигающая линия")
        );
        assert_eq!(
            label(SettingsValue::BorderStyle(BorderStyle::Rounded), Lang::En).as_deref(),
            Some("Rounded")
        );
        assert_eq!(
            label(SettingsValue::BorderStyle(BorderStyle::Square), Lang::Ru).as_deref(),
            Some("Прямые")
        );
        assert_eq!(
            label(SettingsValue::Color("cyan".to_string()), Lang::En).as_deref(),
            Some("Cyan")
        );
        assert_eq!(
            label(SettingsValue::Color("cyan".to_string()), Lang::Ru).as_deref(),
            Some("Голубой")
        );
        assert_eq!(
            label(SettingsValue::Color("#ff8800".to_string()), Lang::En).as_deref(),
            Some("#ff8800")
        );
        assert_eq!(
            label(SettingsValue::Text(TextInput::new("x")), Lang::En),
            None
        );
    }

    #[test]
    fn labels_cover_every_field_in_both_languages() {
        assert_eq!(FIELD_LABEL_KEYS.len(), FIELD_COUNT);
        for field in 0..FIELD_COUNT {
            let key = label_key(field);
            assert_ne!(i18n::t(Lang::En, key), i18n::t(Lang::Ru, key), "{key}");
            assert_ne!(i18n::t(Lang::En, key), key, "missing translation for {key}");
        }
        for name in COLOR_PALETTE {
            let key = color_label_key(name);
            assert_ne!(i18n::t(Lang::En, key), i18n::t(Lang::Ru, key), "{key}");
            assert_ne!(i18n::t(Lang::En, key), key, "missing translation for {key}");
        }
        assert!(starts_group(FIELD_MIN_PANE_WIDTH));
        assert!(starts_group(FIELD_TEXT_COLOR));
        assert!(!starts_group(FIELD_LANGUAGE));
        assert!(!starts_group(FIELD_CURSOR_STYLE));
    }
}
