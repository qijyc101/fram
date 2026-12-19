//! Settings screen form: editable fields, validation and conversion to [`Config`].
//!
//! The field order is fixed and shared by rendering, keyboard navigation and mouse hit-testing:
//! 0 language, 1 default shell, 2 prefix, 3 min pane width, 4 min pane height, 5 sidebar width,
//! 6 show paths, 7 active border, 8 inactive border, 9 on close.

use crate::config::{
    Config, Lang, MIN_PANE_HEIGHT_RANGE, MIN_PANE_WIDTH_RANGE, OnClose, SIDEBAR_WIDTH_RANGE,
    is_valid_color,
};
use crate::i18n;
use crate::input::parse_chord;

use super::dialogs::TextInput;

/// Number of fields on the settings screen.
pub const FIELD_COUNT: usize = 10;
/// Field index of the interface language toggle.
pub const FIELD_LANGUAGE: usize = 0;
/// Field index of the default shell text input.
pub const FIELD_DEFAULT_SHELL: usize = 1;
/// Field index of the prefix chord text input.
pub const FIELD_PREFIX: usize = 2;
/// Field index of the minimum pane width input.
pub const FIELD_MIN_PANE_WIDTH: usize = 3;
/// Field index of the minimum pane height input.
pub const FIELD_MIN_PANE_HEIGHT: usize = 4;
/// Field index of the sidebar width input.
pub const FIELD_SIDEBAR_WIDTH: usize = 5;
/// Field index of the show-paths toggle.
pub const FIELD_SHOW_PATHS: usize = 6;
/// Field index of the active border color input.
pub const FIELD_ACTIVE_BORDER: usize = 7;
/// Field index of the inactive border color input.
pub const FIELD_INACTIVE_BORDER: usize = 8;
/// Field index of the on-close toggle.
pub const FIELD_ON_CLOSE: usize = 9;

/// Localized label key of every field in fixed order.
pub const FIELD_LABEL_KEYS: [&str; FIELD_COUNT] = [
    "settings.language",
    "settings.default_shell",
    "settings.prefix",
    "settings.min_pane_width",
    "settings.min_pane_height",
    "settings.sidebar_width",
    "settings.show_paths",
    "settings.active_border",
    "settings.inactive_border",
    "settings.on_close",
];

/// Label key of `field` or a safe fallback for out-of-range indices.
pub fn label_key(field: usize) -> &'static str {
    FIELD_LABEL_KEYS
        .get(field)
        .copied()
        .unwrap_or("settings.title")
}

/// Numeric range of a field when it is one of the numeric settings.
pub fn field_range(field: usize) -> Option<(u16, u16)> {
    match field {
        FIELD_MIN_PANE_WIDTH => Some(MIN_PANE_WIDTH_RANGE),
        FIELD_MIN_PANE_HEIGHT => Some(MIN_PANE_HEIGHT_RANGE),
        FIELD_SIDEBAR_WIDTH => Some(SIDEBAR_WIDTH_RANGE),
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
}

impl SettingsValue {
    /// Whether this field is a two-valued toggle instead of a text input.
    pub fn is_toggle(&self) -> bool {
        !matches!(self, SettingsValue::Text(_))
    }

    /// Cycles a toggle field to its other value. No-op for text fields.
    pub fn toggle(&mut self) {
        match self {
            SettingsValue::Language(lang) => {
                *lang = match lang {
                    Lang::En => Lang::Ru,
                    Lang::Ru => Lang::En,
                };
            }
            SettingsValue::Bool(value) => *value = !*value,
            SettingsValue::OnClose(on_close) => {
                *on_close = match on_close {
                    OnClose::Detach => OnClose::Quit,
                    OnClose::Quit => OnClose::Detach,
                };
            }
            SettingsValue::Text(_) => {}
        }
    }

    /// Localized display text of a toggle value; `None` for text fields.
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
            SettingsValue::Text(_) => None,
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

/// Editable settings screen state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsForm {
    pub fields: Vec<SettingsValue>,
    pub active_field: usize,
    /// Field index and localized message of the last failed save attempt.
    pub error: Option<(usize, String)>,
}

impl SettingsForm {
    /// Builds the form from the currently active configuration.
    pub fn from_config(config: &Config) -> SettingsForm {
        let fields = vec![
            SettingsValue::Language(config.language),
            SettingsValue::Text(TextInput::new(config.default_shell.clone())),
            SettingsValue::Text(TextInput::new(config.prefix.clone())),
            SettingsValue::Text(TextInput::new(config.min_pane_width.to_string())),
            SettingsValue::Text(TextInput::new(config.min_pane_height.to_string())),
            SettingsValue::Text(TextInput::new(config.sidebar_width.to_string())),
            SettingsValue::Bool(config.show_paths),
            SettingsValue::Text(TextInput::new(config.active_border.clone())),
            SettingsValue::Text(TextInput::new(config.inactive_border.clone())),
            SettingsValue::OnClose(config.on_close),
        ];
        SettingsForm {
            fields,
            active_field: FIELD_LANGUAGE,
            error: None,
        }
    }

    /// Moves the active field by `delta`, wrapping around the ten fields.
    pub fn move_field(&mut self, delta: isize) {
        let count = self.fields.len().max(1) as isize;
        let current = (self.active_field as isize).rem_euclid(count);
        self.active_field = (current + delta).rem_euclid(count) as usize;
        if self.active_field >= self.fields.len() {
            self.active_field = 0;
        }
    }

    /// The mutable value of the active field, if the form is well-formed.
    pub fn active_value_mut(&mut self) -> Option<&mut SettingsValue> {
        self.fields.get_mut(self.active_field)
    }

    /// The text input of the active field, or `None` when a toggle is active.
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

    /// Toggles a toggle field; returns `false` for text fields or bad indices.
    pub fn toggle_field(&mut self, field: usize) -> bool {
        match self.fields.get_mut(field) {
            Some(value) if value.is_toggle() => {
                value.toggle();
                true
            }
            _ => false,
        }
    }

    /// Toggles the active field when it is a toggle; returns `true` when it changed.
    pub fn toggle_active(&mut self) -> bool {
        let active = self.active_field;
        self.toggle_field(active)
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
        let parsed = raw.parse::<u16>().map_err(|_| SettingsError {
            field,
            key: "settings.error_number",
        })?;
        if parsed < range.0 || parsed > range.1 {
            return Err(SettingsError {
                field,
                key: "settings.error_range",
            });
        }
        Ok(parsed)
    }

    fn color(&self, field: usize) -> Result<String, SettingsError> {
        let raw = self.text_value(field)?;
        if raw.is_empty() || !is_valid_color(&raw) {
            return Err(SettingsError {
                field,
                key: "settings.error_color",
            });
        }
        Ok(raw)
    }

    /// Validates the fields and builds a [`Config`] ready to send to the server.
    ///
    /// All values are validated against the same constraints [`Config::sanitize`] enforces, so
    /// a successful conversion is already sanitized.
    pub fn to_config(&self) -> Result<Config, SettingsError> {
        let language = match self.fields.first() {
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

        let min_pane_width = self.number_in_range(FIELD_MIN_PANE_WIDTH, MIN_PANE_WIDTH_RANGE)?;
        let min_pane_height = self.number_in_range(FIELD_MIN_PANE_HEIGHT, MIN_PANE_HEIGHT_RANGE)?;
        let sidebar_width = self.number_in_range(FIELD_SIDEBAR_WIDTH, SIDEBAR_WIDTH_RANGE)?;

        let show_paths = match self.fields.get(FIELD_SHOW_PATHS) {
            Some(SettingsValue::Bool(value)) => *value,
            _ => true,
        };

        let active_border = self.color(FIELD_ACTIVE_BORDER)?;
        let inactive_border = self.color(FIELD_INACTIVE_BORDER)?;

        let on_close = match self.fields.get(FIELD_ON_CLOSE) {
            Some(SettingsValue::OnClose(value)) => *value,
            _ => OnClose::Detach,
        };

        Ok(Config {
            language,
            default_shell,
            prefix,
            min_pane_width,
            min_pane_height,
            sidebar_width,
            show_paths,
            active_border,
            inactive_border,
            on_close,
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
            show_paths: false,
            active_border: "#ff8800".to_string(),
            inactive_border: "blue".to_string(),
            on_close: OnClose::Quit,
        };
        let form = SettingsForm::from_config(&config);
        assert_eq!(form.to_config(), Ok(config.clone()));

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
        padded.text_mut(FIELD_ACTIVE_BORDER).expect("color").clear();
        padded
            .text_mut(FIELD_ACTIVE_BORDER)
            .expect("color")
            .insert_str(" lightblue ");
        let built = padded.to_config().expect("trimmed values are valid");
        assert_eq!(built.default_shell, "");
        assert_eq!(built.prefix, "C-a");
        assert_eq!(built.active_border, "lightblue");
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
        for field in [FIELD_ACTIVE_BORDER, FIELD_INACTIVE_BORDER] {
            for bad in ["neon", "", "#fff", "#gggggg", " light gray"] {
                let form = form_with_text(field, bad);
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
            (FIELD_SIDEBAR_WIDTH, "99999999999999999999"),
        ] {
            let form = form_with_text(field, bad);
            let error = form.to_config().expect_err("invalid number");
            assert_eq!(error.field, field, "value {bad:?}");
            assert_eq!(error.key, "settings.error_number");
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
    fn toggles_cycle_between_values() {
        let mut form = SettingsForm::from_config(&Config::default());
        assert_eq!(
            form.fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::En)
        );
        assert!(form.toggle_field(FIELD_LANGUAGE));
        assert_eq!(
            form.fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::Ru)
        );
        assert!(form.toggle_field(FIELD_LANGUAGE));
        assert_eq!(
            form.fields[FIELD_LANGUAGE],
            SettingsValue::Language(Lang::En)
        );
        assert!(form.toggle_field(FIELD_SHOW_PATHS));
        assert_eq!(form.fields[FIELD_SHOW_PATHS], SettingsValue::Bool(false));
        assert!(form.toggle_field(FIELD_ON_CLOSE));
        assert_eq!(
            form.fields[FIELD_ON_CLOSE],
            SettingsValue::OnClose(OnClose::Quit)
        );
        assert!(
            !form.toggle_field(FIELD_PREFIX),
            "text fields do not toggle"
        );
    }

    #[test]
    fn move_field_wraps_and_tracks_active_value() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.move_field(-1);
        assert_eq!(form.active_field, FIELD_ON_CLOSE);
        form.move_field(1);
        assert_eq!(form.active_field, FIELD_LANGUAGE);
        for _ in 0..FIELD_COUNT {
            form.move_field(1);
        }
        assert_eq!(form.active_field, FIELD_LANGUAGE);
        form.active_value_mut().expect("active value");
        assert!(form.active_text_mut().is_none(), "language is a toggle");
        form.active_field = FIELD_PREFIX;
        assert!(form.active_text_mut().is_some());
        assert!(!form.toggle_active());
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
    fn toggle_display_labels_are_localized() {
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
    }
}
