//! User configuration (`~/.config/fram/config.toml`).
//!
//! The full configuration schema is defined in M0, loading and sanitizing live from the start,
//! and the settings screen plus comment-preserving saves arrive in M2.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::input::parse_chord;
use crate::paths::{backup_path, write_atomic};

pub const DEFAULT_PREFIX: &str = "C-b";
pub const DEFAULT_TEXT_COLOR: &str = "white";
pub const DEFAULT_BORDER_COLOR: &str = "gray";
pub const DEFAULT_ACCENT_COLOR: &str = "cyan";

pub const MIN_PANE_WIDTH_RANGE: (u16, u16) = (4, 200);
pub const MIN_PANE_HEIGHT_RANGE: (u16, u16) = (2, 100);
pub const SIDEBAR_WIDTH_RANGE: (u16, u16) = (8, 80);
pub const FLOATING_SIZE_RANGE: (u16, u16) = (1, u16::MAX);

pub const DEFAULT_MIN_PANE_WIDTH: u16 = 20;
pub const DEFAULT_MIN_PANE_HEIGHT: u16 = 5;
pub const DEFAULT_SIDEBAR_WIDTH: u16 = 24;

/// Interface language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Ru,
}

impl Lang {
    pub const fn as_str(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ru => "ru",
        }
    }
}

/// Shape component of the cursor style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
}

/// Cursor style (shape plus static/blinking behavior) chosen in the settings.
///
/// Serialized names are `block`, `block_blink`, `underline`, `underline_blink`, `beam` and
/// `beam_blink`; the old static names (`block`, `underline`, `beam`) stay valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    #[default]
    Block,
    BlockBlink,
    Underline,
    UnderlineBlink,
    Beam,
    BeamBlink,
}

impl CursorStyle {
    /// All styles in settings display order: static then blinking for each shape.
    pub const ALL: [CursorStyle; 6] = [
        CursorStyle::Block,
        CursorStyle::BlockBlink,
        CursorStyle::Underline,
        CursorStyle::UnderlineBlink,
        CursorStyle::Beam,
        CursorStyle::BeamBlink,
    ];

    /// Shape drawn for this style.
    pub const fn shape(self) -> CursorShape {
        match self {
            CursorStyle::Block | CursorStyle::BlockBlink => CursorShape::Block,
            CursorStyle::Underline | CursorStyle::UnderlineBlink => CursorShape::Underline,
            CursorStyle::Beam | CursorStyle::BeamBlink => CursorShape::Beam,
        }
    }

    /// Whether the style blinks between visible and hidden phases.
    pub const fn blinks(self) -> bool {
        matches!(
            self,
            CursorStyle::BlockBlink | CursorStyle::UnderlineBlink | CursorStyle::BeamBlink
        )
    }

    /// Canonical serialized name used in `config.toml`.
    pub const fn as_str(self) -> &'static str {
        match self {
            CursorStyle::Block => "block",
            CursorStyle::BlockBlink => "block_blink",
            CursorStyle::Underline => "underline",
            CursorStyle::UnderlineBlink => "underline_blink",
            CursorStyle::Beam => "beam",
            CursorStyle::BeamBlink => "beam_blink",
        }
    }
}

/// Shape of box/frame corners across the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BorderStyle {
    #[default]
    Rounded,
    Square,
}

impl BorderStyle {
    /// Canonical serialized name used in `config.toml`.
    pub const fn as_str(self) -> &'static str {
        match self {
            BorderStyle::Rounded => "rounded",
            BorderStyle::Square => "square",
        }
    }
}

/// What happens to the server when the client closes or detaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OnClose {
    /// Keep the server (and the shells) running.
    #[default]
    Detach,
    /// Stop the server as well.
    Quit,
}

/// Application configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub language: Lang,
    /// Shell program; an empty string means the platform default shell.
    pub default_shell: String,
    /// Prefix key chord, for example `C-b`.
    pub prefix: String,
    pub min_pane_width: u16,
    pub min_pane_height: u16,
    pub sidebar_width: u16,
    /// Standard floating pane outer width in cells applied when creating a floating pane or
    /// detaching a tiled pane; `None` keeps the default/current width.
    #[serde(default)]
    pub floating_width: Option<u16>,
    /// Standard floating pane outer height in cells applied when creating a floating pane or
    /// detaching a tiled pane; `None` keeps the default/current height.
    #[serde(default)]
    pub floating_height: Option<u16>,
    pub show_paths: bool,
    /// When enabled, moving the pointer over a pane focuses it.
    pub auto_focus: bool,
    /// When enabled, shortcut chords typed with a non-Latin keyboard layout are translated to
    /// their Latin-layout equivalents (for example `Ctrl+ч` becomes `Ctrl+x`).
    #[serde(default)]
    pub translate_hotkeys: bool,
    pub text_color: String,
    pub border_color: String,
    pub accent_color: String,
    pub on_close: OnClose,
    pub cursor_style: CursorStyle,
    pub border_style: BorderStyle,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: Lang::En,
            default_shell: String::new(),
            prefix: DEFAULT_PREFIX.to_string(),
            min_pane_width: DEFAULT_MIN_PANE_WIDTH,
            min_pane_height: DEFAULT_MIN_PANE_HEIGHT,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            floating_width: None,
            floating_height: None,
            show_paths: true,
            auto_focus: false,
            translate_hotkeys: false,
            text_color: DEFAULT_TEXT_COLOR.to_string(),
            border_color: DEFAULT_BORDER_COLOR.to_string(),
            accent_color: DEFAULT_ACCENT_COLOR.to_string(),
            on_close: OnClose::Detach,
            cursor_style: CursorStyle::Block,
            border_style: BorderStyle::Rounded,
        }
    }
}

impl Config {
    /// Loads the configuration.
    ///
    /// A missing file yields the defaults without a warning. Read or parse errors yield the
    /// defaults plus a warning string. Sanitization warnings of a successfully parsed file are
    /// joined into the warning as well.
    pub fn load(path: &Path) -> (Config, Option<String>) {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return (Config::default(), None);
            }
            Err(e) => {
                return (
                    Config::default(),
                    Some(format!("failed to read config {}: {e}", path.display())),
                );
            }
        };

        match Self::parse_and_sanitize(&text) {
            Ok((config, warnings)) => {
                let warning = if warnings.is_empty() {
                    None
                } else {
                    Some(format!(
                        "config {}: {}",
                        path.display(),
                        warnings.join("; ")
                    ))
                };
                (config, warning)
            }
            Err(e) => (
                Config::default(),
                Some(format!("failed to parse config {}: {e}", path.display())),
            ),
        }
    }

    /// Parses and sanitizes a TOML document.
    pub fn from_toml_str(text: &str) -> Result<Config, String> {
        Self::parse_and_sanitize(text).map(|(config, _)| config)
    }

    /// Clamps out-of-range values and resets invalid ones to defaults.
    ///
    /// Returns human readable warnings (English for now) describing every correction.
    pub fn sanitize(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();

        self.min_pane_width = clamp_with_warning(
            "min_pane_width",
            self.min_pane_width,
            MIN_PANE_WIDTH_RANGE,
            &mut warnings,
        );
        self.min_pane_height = clamp_with_warning(
            "min_pane_height",
            self.min_pane_height,
            MIN_PANE_HEIGHT_RANGE,
            &mut warnings,
        );
        self.sidebar_width = clamp_with_warning(
            "sidebar_width",
            self.sidebar_width,
            SIDEBAR_WIDTH_RANGE,
            &mut warnings,
        );
        // A zero standard size disables that axis just like omitting the key.
        self.floating_width = self.floating_width.filter(|width| *width > 0);
        self.floating_height = self.floating_height.filter(|height| *height > 0);

        if parse_chord(&self.prefix).is_none() {
            warnings.push(format!(
                "invalid prefix {:?}; using default {DEFAULT_PREFIX:?}",
                self.prefix
            ));
            self.prefix = DEFAULT_PREFIX.to_string();
        }

        sanitize_color(
            "text_color",
            &mut self.text_color,
            DEFAULT_TEXT_COLOR,
            &mut warnings,
        );
        sanitize_color(
            "border_color",
            &mut self.border_color,
            DEFAULT_BORDER_COLOR,
            &mut warnings,
        );
        sanitize_color(
            "accent_color",
            &mut self.accent_color,
            DEFAULT_ACCENT_COLOR,
            &mut warnings,
        );

        let trimmed = self.default_shell.trim();
        if self.default_shell.chars().any(char::is_control) {
            warnings.push(
                "default_shell contains a control character; using the platform default shell"
                    .to_string(),
            );
            self.default_shell.clear();
        } else if trimmed.is_empty() {
            if !self.default_shell.is_empty() {
                warnings
                    .push("default_shell is blank; using the platform default shell".to_string());
            }
            self.default_shell.clear();
        } else if trimmed.len() != self.default_shell.len() {
            self.default_shell = trimmed.to_string();
        }

        warnings
    }

    fn parse_and_sanitize(text: &str) -> Result<(Config, Vec<String>), String> {
        let mut config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        let warnings = config.sanitize();
        Ok((config, warnings))
    }

    /// Writes every known key to `path` while preserving comments, key order and unknown keys.
    ///
    /// The file is parsed with `toml_edit`; if it does not exist or is not valid TOML, the
    /// commented [`CONFIG_TEMPLATE`] is used as the starting document (a warning is logged and
    /// the call still succeeds). An unreadable or invalid existing file is first backed up on a
    /// best-effort basis to `<name>.bak`. Existing values keep their surrounding inline comments;
    /// keys missing from the document are appended with the current value. The write itself is
    /// atomic: the rendered document goes to `<name>.tmp` in the same directory, is synced, and
    /// renamed over `path`.
    pub fn save_preserving(&self, path: &Path) -> Result<(), String> {
        let mut document = match fs::read_to_string(path) {
            Ok(text) => match parse_document_preserving(&text) {
                Ok(document) => document,
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "existing config is not valid TOML; rewriting from the template"
                    );
                    backup_config_file(path);
                    parse_document_preserving(CONFIG_TEMPLATE)
                        .map_err(|e| format!("failed to parse the built-in config template: {e}"))?
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                parse_document_preserving(CONFIG_TEMPLATE)
                    .map_err(|e| format!("failed to parse the built-in config template: {e}"))?
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "failed to read existing config; rewriting from the template"
                );
                backup_config_file(path);
                parse_document_preserving(CONFIG_TEMPLATE)
                    .map_err(|e| format!("failed to parse the built-in config template: {e}"))?
            }
        };

        // Comments in a document without (or after its) keys live in the document's trailing
        // decor. They become the leading prefix of the first appended key so that they stay
        // above the values (or above the appended keys); if every key already exists, the
        // trailing text is restored unchanged.
        let original_trailing = document.trailing().as_str().unwrap_or_default().to_string();
        let mut deferred_prefix =
            (!original_trailing.is_empty()).then(|| leading_prefix(&original_trailing));
        document.set_trailing("");

        set_document_value(
            &mut document,
            "language",
            toml_edit::Value::from(self.language.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "default_shell",
            toml_edit::Value::from(self.default_shell.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "prefix",
            toml_edit::Value::from(self.prefix.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "min_pane_width",
            toml_edit::Value::from(i64::from(self.min_pane_width)),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "min_pane_height",
            toml_edit::Value::from(i64::from(self.min_pane_height)),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "sidebar_width",
            toml_edit::Value::from(i64::from(self.sidebar_width)),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "floating_width",
            toml_edit::Value::from(i64::from(self.floating_width.unwrap_or(0))),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "floating_height",
            toml_edit::Value::from(i64::from(self.floating_height.unwrap_or(0))),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "show_paths",
            toml_edit::Value::from(self.show_paths),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "auto_focus",
            toml_edit::Value::from(self.auto_focus),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "translate_hotkeys",
            toml_edit::Value::from(self.translate_hotkeys),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "text_color",
            toml_edit::Value::from(self.text_color.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "border_color",
            toml_edit::Value::from(self.border_color.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "accent_color",
            toml_edit::Value::from(self.accent_color.as_str()),
            &mut deferred_prefix,
        );
        let on_close = match self.on_close {
            OnClose::Detach => "detach",
            OnClose::Quit => "quit",
        };
        set_document_value(
            &mut document,
            "on_close",
            toml_edit::Value::from(on_close),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "cursor_style",
            toml_edit::Value::from(self.cursor_style.as_str()),
            &mut deferred_prefix,
        );
        set_document_value(
            &mut document,
            "border_style",
            toml_edit::Value::from(self.border_style.as_str()),
            &mut deferred_prefix,
        );

        if deferred_prefix.is_some() {
            // No key was appended: keep the original trailing comments untouched.
            document.set_trailing(original_trailing);
        }

        let rendered = document.to_string();
        write_atomic(path, rendered.as_bytes())
            .map_err(|error| format!("failed to write config {}: {error}", path.display()))
    }
}

/// Best-effort backup of an invalid or unreadable config before replacing it with the template.
///
/// Prefers an atomic rename (which replaces an older `.bak`); falls back to copy + remove when
/// rename fails. Backup failures are logged and do not prevent the rewrite.
fn backup_config_file(path: &Path) {
    let backup = backup_path(path);
    match fs::rename(path, &backup) {
        Ok(()) => {
            tracing::warn!(
                path = %path.display(),
                backup = %backup.display(),
                "backed up unusable config file"
            );
        }
        Err(rename_error) => match fs::copy(path, &backup) {
            Ok(_) => {
                if let Err(error) = fs::remove_file(path) {
                    tracing::debug!(
                        path = %path.display(),
                        error = %error,
                        "failed to remove backed-up config file"
                    );
                }
                tracing::warn!(
                    path = %path.display(),
                    backup = %backup.display(),
                    "backed up unusable config file"
                );
            }
            Err(copy_error) => {
                tracing::warn!(
                    path = %path.display(),
                    backup = %backup.display(),
                    error = %rename_error,
                    copy_error = %copy_error,
                    "failed to back up unusable config file; replacing it anyway"
                );
            }
        },
    }
}

/// Prefix placed before an appended key that follows comment text: keeps a blank line between
/// the comments and the key.
fn leading_prefix(trailing: &str) -> String {
    if trailing.is_empty() {
        return "\n".to_string();
    }
    if trailing.ends_with("\n\n") {
        trailing.to_string()
    } else if trailing.ends_with('\n') {
        format!("{trailing}\n")
    } else {
        format!("{trailing}\n\n")
    }
}

/// Sets `key` to `value` in `document`, keeping the existing key's position and decorations
/// (leading comments) and the existing value's decorations (inline comments) when present.
///
/// Missing keys are appended at the end of the root table; the first appended key consumes
/// `deferred_prefix` (previously trailing comments) when present, later ones get a blank line.
fn set_document_value(
    document: &mut toml_edit::DocumentMut,
    key: &str,
    mut value: toml_edit::Value,
    deferred_prefix: &mut Option<String>,
) {
    let old_decor = document
        .get(key)
        .and_then(|item| item.as_value())
        .map(|existing| existing.decor().clone());
    match old_decor {
        Some(decor) => {
            *value.decor_mut() = decor;
            // Replace only the value: `Table::insert` would reformat the key and drop its
            // leading comments.
            if let Some(item) = document.get_mut(key) {
                *item = toml_edit::Item::Value(value);
            }
        }
        None => {
            let prefix = deferred_prefix.take().unwrap_or_else(|| "\n".to_string());
            let decorated =
                toml_edit::Key::new(key).with_leaf_decor(toml_edit::Decor::new(prefix, " "));
            document.insert_formatted(&decorated, toml_edit::Item::Value(value));
        }
    }
}

/// Parses a TOML document while keeping comments and formatting intact.
///
/// This is the parsing step of the comment-preserving config writer added in M2.
pub fn parse_document_preserving(text: &str) -> Result<toml_edit::DocumentMut, String> {
    text.parse::<toml_edit::DocumentMut>()
        .map_err(|e| e.to_string())
}

fn clamp_with_warning(
    name: &str,
    value: u16,
    (min, max): (u16, u16),
    warnings: &mut Vec<String>,
) -> u16 {
    if value < min {
        warnings.push(format!("{name} = {value} is below {min}; clamped to {min}"));
        min
    } else if value > max {
        warnings.push(format!("{name} = {value} is above {max}; clamped to {max}"));
        max
    } else {
        value
    }
}

fn sanitize_color(name: &str, value: &mut String, default: &str, warnings: &mut Vec<String>) {
    if is_valid_color(value) {
        return;
    }
    warnings.push(format!(
        "invalid color {value:?} for {name}; using {default:?}"
    ));
    *value = default.to_string();
}

/// Returns `true` if `value` is a color name supported by the UI or a `#RRGGBB` hex color.
///
/// Leading or trailing whitespace is rejected (the config file value must be exact).
pub fn is_valid_color(value: &str) -> bool {
    value.trim() == value && crate::theme::parse_color(value).is_some()
}

/// Commented TOML template containing every configuration key.
pub const CONFIG_TEMPLATE: &str = r##"# fram configuration
# All keys are optional; missing keys fall back to the defaults shown below.

# Interface language: "en" or "ru"
# language = "en"

# Default shell program. An empty string uses the platform default shell.
# default_shell = ""

# Prefix key chord, for example "C-b" (Ctrl+b), "C-a", "A-Space".
# prefix = "C-b"

# Minimum size of a terminal pane (in cells).
# min_pane_width = 20
# min_pane_height = 5

# Width of the workspaces sidebar (in cells).
# sidebar_width = 24

# Standard floating pane size (in cells) used when creating new floating panes and when a
# tiled pane is detached into floating by dragging its title bar. Each axis is optional and
# clamped to the minimum pane size and workspace; omit/comment out or set to 0 to disable.
# floating_width = 60
# floating_height = 20

# Show workspace paths in the sidebar.
# show_paths = true

# Focus panes on mouse hover; when disabled, clicks focus panes.
# auto_focus = false

# Translate shortcut chords typed in a non-Latin keyboard layout to Latin equivalents:
# for example Ctrl+ч (Russian layout) is sent as Ctrl+x.
# translate_hotkeys = false

# Base UI colors (color name or "#RRGGBB"). Every other token is derived from these three:
# text (text, hint labels and shortcut key chords), border (menus, dialogs, inactive tabs
# and inactive pane borders) and accent (focused pane, active tab, selection, errors).
# text_color = "white"
# border_color = "gray"
# accent_color = "cyan"

# What happens when the client closes: "detach" keeps the server running, "quit" stops it.
# on_close = "detach"

# Cursor style: "block", "block_blink", "underline", "underline_blink", "beam" or "beam_blink".
# cursor_style = "block"

# Border corners: "rounded" or "square".
# border_style = "rounded"
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_specification() {
        let config = Config::default();

        assert_eq!(config.language, Lang::En);
        assert_eq!(config.default_shell, "");
        assert_eq!(config.prefix, "C-b");
        assert_eq!(config.min_pane_width, 20);
        assert_eq!(config.min_pane_height, 5);
        assert_eq!(config.sidebar_width, 24);
        assert_eq!(config.floating_width, None);
        assert_eq!(config.floating_height, None);
        assert!(config.show_paths);
        assert!(!config.auto_focus);
        assert!(!config.translate_hotkeys);
        assert_eq!(config.text_color, "white");
        assert_eq!(config.border_color, "gray");
        assert_eq!(config.accent_color, "cyan");
        assert_eq!(config.on_close, OnClose::Detach);
        assert_eq!(config.cursor_style, CursorStyle::Block);
        assert_eq!(config.border_style, BorderStyle::Rounded);
        assert_eq!(Lang::En.as_str(), "en");
        assert_eq!(Lang::Ru.as_str(), "ru");
    }

    #[test]
    fn empty_document_yields_defaults_without_warnings() {
        let mut config = Config::from_toml_str("").expect("empty TOML is valid");

        assert_eq!(config, Config::default());
        assert!(config.sanitize().is_empty());
    }

    #[test]
    fn partial_document_keeps_defaults_for_missing_keys() {
        let config = Config::from_toml_str(
            r#"
            language = "ru"
            prefix = "C-a"
            show_paths = false
            on_close = "quit"
            "#,
        )
        .expect("partial TOML is valid");

        assert_eq!(config.language, Lang::Ru);
        assert_eq!(config.prefix, "C-a");
        assert!(!config.show_paths);
        assert_eq!(config.on_close, OnClose::Quit);
        assert_eq!(config.min_pane_width, 20);
        assert_eq!(config.accent_color, "cyan");
    }

    #[test]
    fn old_border_keys_are_ignored_gracefully() {
        let config = Config::from_toml_str(
            r#"
            active_border = "red"
            inactive_border = "blue"
            accent_color = "green"
            "#,
        )
        .expect("legacy keys are ignored");
        assert_eq!(config.accent_color, "green");
        assert_eq!(config.text_color, "white");
        assert_eq!(config.border_color, "gray");
    }

    #[test]
    fn parse_error_is_reported() {
        let result = Config::from_toml_str("language = [");

        assert!(result.is_err());
    }

    #[test]
    fn sanitize_clamps_ranges() {
        let mut config = Config {
            min_pane_width: 1,
            min_pane_height: 1000,
            sidebar_width: 2,
            ..Config::default()
        };

        let warnings = config.sanitize();

        assert_eq!(config.min_pane_width, 4);
        assert_eq!(config.min_pane_height, 100);
        assert_eq!(config.sidebar_width, 8);
        assert_eq!(warnings.len(), 3);
        assert!(warnings.iter().any(|w| w.contains("min_pane_width")));
        assert!(warnings.iter().any(|w| w.contains("min_pane_height")));
        assert!(warnings.iter().any(|w| w.contains("sidebar_width")));
    }

    #[test]
    fn sanitize_resets_invalid_prefix_and_colors() {
        let mut config = Config {
            prefix: "not-a-chord-".to_string(),
            text_color: "neon".to_string(),
            border_color: String::new(),
            accent_color: "rgb(1,2,3)".to_string(),
            ..Config::default()
        };

        let warnings = config.sanitize();

        assert_eq!(config.prefix, "C-b");
        assert_eq!(config.text_color, "white");
        assert_eq!(config.border_color, "gray");
        assert_eq!(config.accent_color, "cyan");
        assert_eq!(warnings.len(), 4);
    }

    #[test]
    fn sanitize_handles_default_shell_edge_cases() {
        let mut empty = Config::default();
        assert!(empty.sanitize().is_empty());
        assert_eq!(empty.default_shell, "");

        let mut blank = Config {
            default_shell: "   ".to_string(),
            ..Config::default()
        };
        let warnings = blank.sanitize();
        assert_eq!(blank.default_shell, "");
        assert_eq!(warnings.len(), 1);

        let mut padded = Config {
            default_shell: " /bin/bash ".to_string(),
            ..Config::default()
        };
        assert!(padded.sanitize().is_empty());
        assert_eq!(padded.default_shell, "/bin/bash");

        let mut nul = Config {
            default_shell: "/bin/sh\0".to_string(),
            ..Config::default()
        };
        let warnings = nul.sanitize();
        assert_eq!(nul.default_shell, "");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("control character"));
    }

    #[test]
    fn sanitize_rejects_control_characters_in_default_shell() {
        for shell in ["/bin/sh\n", "/bin/sh\t", "/bin/\rsh", "\t\n"] {
            let mut config = Config {
                default_shell: shell.to_string(),
                ..Config::default()
            };

            let warnings = config.sanitize();

            assert_eq!(config.default_shell, "", "shell {shell:?} must be cleared");
            assert_eq!(warnings.len(), 1);
            assert!(
                warnings[0].contains("control character"),
                "unexpected warning: {}",
                warnings[0]
            );
        }
    }

    #[test]
    fn valid_colors_are_accepted() {
        for color in ["cyan", "darkgray", "LightBlue", "#ff00aa", "#000000"] {
            assert!(is_valid_color(color), "{color} should be valid");
        }
        for color in ["", " cyan", "#fff", "#gggggg", "neon", "rgb(1,2,3)"] {
            assert!(!is_valid_color(color), "{color} should be invalid");
        }
    }

    #[test]
    fn load_missing_file_returns_defaults_without_warning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (config, warning) = Config::load(&dir.path().join("missing.toml"));

        assert_eq!(config, Config::default());
        assert!(warning.is_none());
    }

    #[test]
    fn load_invalid_file_returns_defaults_with_warning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        assert!(fs::write(&path, "language = ???").is_ok());

        let (config, warning) = Config::load(&path);

        assert_eq!(config, Config::default());
        assert!(warning.is_some());
    }

    #[test]
    fn load_sanitizes_and_collects_warnings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        assert!(fs::write(&path, "min_pane_width = 1\nprefix = \"C-a\"\n").is_ok());

        let (config, warning) = Config::load(&path);

        assert_eq!(config.min_pane_width, 4);
        assert_eq!(config.prefix, "C-a");
        assert!(warning.is_some_and(|w| w.contains("min_pane_width")));
    }

    #[test]
    fn template_lists_every_key() {
        let keys = [
            "language",
            "default_shell",
            "prefix",
            "min_pane_width",
            "min_pane_height",
            "sidebar_width",
            "floating_width",
            "floating_height",
            "show_paths",
            "auto_focus",
            "translate_hotkeys",
            "text_color",
            "border_color",
            "accent_color",
            "on_close",
            "cursor_style",
            "border_style",
        ];

        for key in keys {
            assert!(
                CONFIG_TEMPLATE.contains(&format!("# {key} = ")),
                "template is missing key {key}"
            );
        }

        let config = Config::from_toml_str(CONFIG_TEMPLATE).expect("template parses");
        assert_eq!(config, Config::default());

        let document = parse_document_preserving(CONFIG_TEMPLATE).expect("template is valid TOML");
        assert!(document.to_string().contains("# fram configuration"));
    }

    fn sample_config() -> Config {
        Config {
            language: Lang::Ru,
            default_shell: "/bin/bash".to_string(),
            prefix: "C-a".to_string(),
            min_pane_width: 26,
            min_pane_height: 7,
            sidebar_width: 32,
            floating_width: Some(60),
            floating_height: Some(20),
            show_paths: false,
            auto_focus: true,
            translate_hotkeys: true,
            text_color: "#ff8800".to_string(),
            border_color: "blue".to_string(),
            accent_color: "magenta".to_string(),
            on_close: OnClose::Quit,
            cursor_style: CursorStyle::BeamBlink,
            border_style: BorderStyle::Square,
        }
    }

    fn assert_document_has_values(text: &str, config: &Config) {
        let document = parse_document_preserving(text).expect("saved config is valid TOML");
        assert_eq!(document["language"].as_str(), Some("ru"));
        assert_eq!(document["default_shell"].as_str(), Some("/bin/bash"));
        assert_eq!(document["prefix"].as_str(), Some("C-a"));
        assert_eq!(document["min_pane_width"].as_integer(), Some(26));
        assert_eq!(document["min_pane_height"].as_integer(), Some(7));
        assert_eq!(document["sidebar_width"].as_integer(), Some(32));
        assert_eq!(document["floating_width"].as_integer(), Some(60));
        assert_eq!(document["floating_height"].as_integer(), Some(20));
        assert_eq!(document["show_paths"].as_bool(), Some(false));
        assert_eq!(document["auto_focus"].as_bool(), Some(true));
        assert_eq!(document["translate_hotkeys"].as_bool(), Some(true));
        assert_eq!(document["text_color"].as_str(), Some("#ff8800"));
        assert_eq!(document["border_color"].as_str(), Some("blue"));
        assert_eq!(document["accent_color"].as_str(), Some("magenta"));
        assert_eq!(document["on_close"].as_str(), Some("quit"));
        assert_eq!(document["cursor_style"].as_str(), Some("beam_blink"));
        assert_eq!(document["border_style"].as_str(), Some("square"));
        assert_eq!(Config::from_toml_str(text).expect("parses"), *config);
    }

    #[test]
    fn save_preserving_over_template_keeps_comments_and_updates_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        fs::write(&path, CONFIG_TEMPLATE).expect("write template");
        let config = sample_config();

        config.save_preserving(&path).expect("save config");
        let text = fs::read_to_string(&path).expect("read config");

        assert!(text.contains("# fram configuration"));
        assert!(text.contains("# Interface language: \"en\" or \"ru\""));
        assert!(text.contains("# Prefix key chord, for example"));
        assert!(text.contains("# Base UI colors"));
        assert!(text.contains("# What happens when the client closes"));
        assert_document_has_values(&text, &config);
        assert_eq!(Config::load(&path), (config, None));
    }

    #[test]
    fn save_preserving_creates_missing_file_from_template() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");
        let config = sample_config();

        config.save_preserving(&path).expect("save config");
        let text = fs::read_to_string(&path).expect("read config");

        assert!(text.contains("# fram configuration"));
        assert!(text.contains("# Default shell program"));
        assert_document_has_values(&text, &config);
        assert_eq!(
            Config::load(&path),
            (config, None),
            "sanitized saved values load back cleanly"
        );
    }

    #[test]
    fn save_preserving_keeps_inline_comments_order_and_unknown_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let original = "\
# top header comment
prefix = \"C-x\" # keep prefix comment

# sidebar section
sidebar_width = 30 # sidebar note
custom_key = \"keep-me\" # custom inline
language = \"en\" # language note
";
        fs::write(&path, original).expect("write config");
        let config = sample_config();

        config.save_preserving(&path).expect("save config");
        let text = fs::read_to_string(&path).expect("read config");

        assert!(
            text.contains("prefix = \"C-a\" # keep prefix comment"),
            "prefix line lost its comment:\n{text}"
        );
        assert!(
            text.contains("sidebar_width = 32 # sidebar note"),
            "sidebar line lost its comment:\n{text}"
        );
        assert!(
            text.contains("custom_key = \"keep-me\" # custom inline"),
            "unknown key was not preserved:\n{text}"
        );
        assert!(text.contains("# top header comment"));
        assert!(text.contains("# sidebar section"));
        assert!(text.contains("# language note"));
        // Existing keys keep their relative order; missing keys are appended after them.
        let find = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle}"))
        };
        assert!(find("prefix =") < find("sidebar_width ="));
        assert!(find("sidebar_width =") < find("custom_key ="));
        assert!(find("custom_key =") < find("language ="));
        assert!(find("language =") < find("min_pane_width ="));
        assert_document_has_values(&text, &config);
    }

    #[test]
    fn save_preserving_rewrites_invalid_file_from_template() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let broken = "language = [ this is not toml";
        fs::write(&path, broken).expect("write broken config");
        let config = sample_config();

        config
            .save_preserving(&path)
            .expect("invalid file is replaced, not fatal");
        let text = fs::read_to_string(&path).expect("read config");

        assert!(text.contains("# fram configuration"));
        assert_document_has_values(&text, &config);
        assert!(!dir.path().join("config.toml.tmp").exists());
        let backup = dir.path().join("config.toml.bak");
        assert_eq!(
            fs::read_to_string(&backup).expect("invalid config was backed up"),
            broken
        );
    }

    #[test]
    fn save_preserving_backs_up_unreadable_non_utf8_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let raw = [0xff, 0xfe, 0x00, 0x80];
        fs::write(&path, raw).expect("write binary config");
        let config = sample_config();

        config
            .save_preserving(&path)
            .expect("unreadable config is replaced, not fatal");

        let text = fs::read_to_string(&path).expect("read config");
        assert!(text.contains("# fram configuration"));
        assert_document_has_values(&text, &config);
        assert_eq!(
            fs::read(dir.path().join("config.toml.bak")).expect("backup exists"),
            raw
        );
        assert!(!dir.path().join("config.toml.tmp").exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_preserving_writes_private_config_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let config = sample_config();

        config.save_preserving(&path).expect("save config");

        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn save_preserving_roundtrips_through_load_with_sanitized_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let mut config = Config {
            default_shell: "  /bin/sh  ".to_string(),
            min_pane_width: 1,
            min_pane_height: 500,
            sidebar_width: 2,
            prefix: "bogus-".to_string(),
            text_color: "neon".to_string(),
            border_color: String::new(),
            accent_color: "bogus".to_string(),
            ..Config::default()
        };
        assert!(!config.sanitize().is_empty());

        config.save_preserving(&path).expect("save config");
        let (loaded, warning) = Config::load(&path);

        assert_eq!(warning, None);
        assert_eq!(loaded, config);
        assert_eq!(loaded.default_shell, "/bin/sh");
        assert_eq!(loaded.min_pane_width, 4);
    }

    #[test]
    fn floating_size_keys_are_optional_sanitize_zero_and_roundtrip() {
        // Missing keys leave both standard sizes disabled.
        let missing = Config::from_toml_str("language = \"en\"\n").expect("missing keys");
        assert_eq!(missing.floating_width, None);
        assert_eq!(missing.floating_height, None);

        // Each axis is independent.
        let partial = Config::from_toml_str("floating_width = 48\nfloating_height = 0\n")
            .expect("partial sizes");
        assert_eq!(partial.floating_width, Some(48));
        assert_eq!(partial.floating_height, None);

        // Zero disables the axis without a warning; positive values round-trip.
        let mut zero =
            Config::from_toml_str("floating_width = 0\nfloating_height = 14\n").expect("zero size");
        assert!(zero.sanitize().is_empty());
        assert_eq!(zero.floating_width, None);
        assert_eq!(zero.floating_height, Some(14));

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let config = Config {
            floating_width: Some(52),
            floating_height: None,
            ..Config::default()
        };
        config.save_preserving(&path).expect("save");
        let text = fs::read_to_string(&path).expect("read");
        let document = parse_document_preserving(&text).expect("saved TOML");
        assert_eq!(document["floating_width"].as_integer(), Some(52));
        assert_eq!(document["floating_height"].as_integer(), Some(0));
        assert_eq!(Config::load(&path), (config, None));
        // Template documents both keys with a commented example.
        assert!(CONFIG_TEMPLATE.contains("# floating_width = 60"));
        assert!(CONFIG_TEMPLATE.contains("# floating_height = 20"));
    }

    #[test]
    fn cursor_style_accepts_static_legacy_and_blinking_names() {
        let parse = |value: &str| {
            Config::from_toml_str(&format!("cursor_style = {value:?}\n"))
                .expect("valid cursor style")
                .cursor_style
        };
        assert_eq!(parse("block"), CursorStyle::Block);
        assert_eq!(parse("block_blink"), CursorStyle::BlockBlink);
        assert_eq!(parse("underline"), CursorStyle::Underline);
        assert_eq!(parse("underline_blink"), CursorStyle::UnderlineBlink);
        assert_eq!(parse("beam"), CursorStyle::Beam);
        assert_eq!(parse("beam_blink"), CursorStyle::BeamBlink);
        assert!(!CursorStyle::Block.blinks());
        assert!(!CursorStyle::Underline.blinks());
        assert!(!CursorStyle::Beam.blinks());
        assert!(CursorStyle::BlockBlink.blinks());
        assert!(CursorStyle::UnderlineBlink.blinks());
        assert!(CursorStyle::BeamBlink.blinks());
        assert_eq!(CursorStyle::BlockBlink.shape(), CursorShape::Block);
        assert_eq!(CursorStyle::UnderlineBlink.shape(), CursorShape::Underline);
        assert_eq!(CursorStyle::BeamBlink.shape(), CursorShape::Beam);
        for style in CursorStyle::ALL {
            assert_eq!(parse(style.as_str()), style);
        }
    }

    #[test]
    fn border_style_defaults_to_rounded_and_roundtrips() {
        let missing = Config::from_toml_str("").expect("empty config");
        assert_eq!(missing.border_style, BorderStyle::Rounded);
        assert_eq!(
            Config::from_toml_str("border_style = \"square\"")
                .expect("square")
                .border_style,
            BorderStyle::Square
        );
        assert_eq!(BorderStyle::Rounded.as_str(), "rounded");
        assert_eq!(BorderStyle::Square.as_str(), "square");
    }

    #[test]
    fn config_serde_roundtrip() {
        let config = Config {
            language: Lang::Ru,
            default_shell: "/bin/zsh".to_string(),
            prefix: "A-Space".to_string(),
            min_pane_width: 30,
            min_pane_height: 8,
            sidebar_width: 32,
            floating_width: Some(64),
            floating_height: Some(18),
            show_paths: false,
            auto_focus: true,
            translate_hotkeys: false,
            text_color: "#ff8800".to_string(),
            border_color: "darkgray".to_string(),
            accent_color: "lightcyan".to_string(),
            on_close: OnClose::Quit,
            cursor_style: CursorStyle::UnderlineBlink,
            border_style: BorderStyle::Square,
        };
        let json = serde_json::to_string(&config).expect("serialize");
        let parsed: Config = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed, config);
    }
}
