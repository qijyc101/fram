//! User configuration (`~/.config/fram/config.toml`).
//!
//! The full configuration schema is already defined in M0 even though only loading is used;
//! the settings screen and comment-preserving saves arrive in M2.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::input::parse_chord;

pub const DEFAULT_PREFIX: &str = "C-b";
pub const DEFAULT_ACTIVE_BORDER: &str = "cyan";
pub const DEFAULT_INACTIVE_BORDER: &str = "darkgray";

pub const MIN_PANE_WIDTH_RANGE: (u16, u16) = (4, 200);
pub const MIN_PANE_HEIGHT_RANGE: (u16, u16) = (2, 100);
pub const SIDEBAR_WIDTH_RANGE: (u16, u16) = (8, 80);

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
    pub show_paths: bool,
    pub active_border: String,
    pub inactive_border: String,
    pub on_close: OnClose,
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
            show_paths: true,
            active_border: DEFAULT_ACTIVE_BORDER.to_string(),
            inactive_border: DEFAULT_INACTIVE_BORDER.to_string(),
            on_close: OnClose::Detach,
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

        if parse_chord(&self.prefix).is_none() {
            warnings.push(format!(
                "invalid prefix {:?}; using default {DEFAULT_PREFIX:?}",
                self.prefix
            ));
            self.prefix = DEFAULT_PREFIX.to_string();
        }

        sanitize_color(
            "active_border",
            &mut self.active_border,
            DEFAULT_ACTIVE_BORDER,
            &mut warnings,
        );
        sanitize_color(
            "inactive_border",
            &mut self.inactive_border,
            DEFAULT_INACTIVE_BORDER,
            &mut warnings,
        );

        let trimmed = self.default_shell.trim();
        if trimmed.is_empty() {
            if !self.default_shell.is_empty() {
                warnings
                    .push("default_shell is blank; using the platform default shell".to_string());
            }
            self.default_shell.clear();
        } else if self.default_shell.contains('\0') {
            warnings.push(
                "default_shell contains a NUL byte; using the platform default shell".to_string(),
            );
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
pub fn is_valid_color(value: &str) -> bool {
    const NAMED: &[&str] = &[
        "reset",
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "gray",
        "grey",
        "darkgray",
        "darkgrey",
        "lightred",
        "lightgreen",
        "lightyellow",
        "lightblue",
        "lightmagenta",
        "lightcyan",
        "white",
    ];

    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed != value {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();
    if NAMED.contains(&lower.as_str()) {
        return true;
    }

    let Some(hex) = trimmed.strip_prefix('#') else {
        return false;
    };

    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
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

# Show workspace paths in the sidebar.
# show_paths = true

# Border colors of the focused and unfocused panes (color name or "#RRGGBB").
# active_border = "cyan"
# inactive_border = "darkgray"

# What happens when the client closes: "detach" keeps the server running, "quit" stops it.
# on_close = "detach"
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
        assert!(config.show_paths);
        assert_eq!(config.active_border, "cyan");
        assert_eq!(config.inactive_border, "darkgray");
        assert_eq!(config.on_close, OnClose::Detach);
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
        assert_eq!(config.active_border, "cyan");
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
            active_border: "neon".to_string(),
            inactive_border: String::new(),
            ..Config::default()
        };

        let warnings = config.sanitize();

        assert_eq!(config.prefix, "C-b");
        assert_eq!(config.active_border, "cyan");
        assert_eq!(config.inactive_border, "darkgray");
        assert_eq!(warnings.len(), 3);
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
            "show_paths",
            "active_border",
            "inactive_border",
            "on_close",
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

    #[test]
    fn config_serde_roundtrip() {
        let config = Config {
            language: Lang::Ru,
            default_shell: "/bin/zsh".to_string(),
            prefix: "A-Space".to_string(),
            min_pane_width: 30,
            min_pane_height: 8,
            sidebar_width: 32,
            show_paths: false,
            active_border: "#ff8800".to_string(),
            inactive_border: "darkgray".to_string(),
            on_close: OnClose::Quit,
        };
        let json = serde_json::to_string(&config).expect("serialize");
        let parsed: Config = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed, config);
    }
}
