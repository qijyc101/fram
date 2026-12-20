//! Contextual key-hint bar content: which shortcuts are shown for the focused UI area.

use crate::config::Lang;
use crate::i18n;

/// Client-side area that received the last mouse interaction (used when no pane is focused).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusArea {
    Pane,
    Sidebar,
    TabBar,
    #[default]
    Workspace,
}

/// Context that selects the shortcut list shown in the bottom hint bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintContext {
    /// Plain modal dialog (new workspace / rename).
    Dialog,
    /// Settings screen with no dropdown open.
    Settings,
    /// Settings screen with a select dropdown open.
    SettingsDropdown,
    Menu,
    Pane,
    Sidebar,
    TabBar,
    Workspace,
}

/// One shortcut hint: the key chord (already formatted) and its localized label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    pub keys: String,
    pub text: String,
}

fn hint(keys: impl Into<String>, key: &'static str, lang: Lang) -> Hint {
    Hint {
        keys: keys.into(),
        text: i18n::t(lang, key).to_string(),
    }
}

/// Returns the ordered hint list for `ctx` in `lang`, using `prefix_display` for the prefix key.
pub fn hints_for(ctx: HintContext, lang: Lang, prefix_display: &str) -> Vec<Hint> {
    let p = prefix_display;
    match ctx {
        HintContext::Pane => vec![
            hint(format!("{p} c"), "hint.pane.new_tab", lang),
            hint(format!("{p} %"), "hint.pane.split_right", lang),
            hint(format!("{p} \""), "hint.pane.split_down", lang),
            hint(format!("{p} f"), "hint.pane.float", lang),
            hint(format!("{p} x"), "hint.pane.close", lang),
            hint(format!("{p} ←↑↓→"), "hint.pane.focus", lang),
            hint(format!("{p} [ ]"), "hint.pane.switch_tab", lang),
            hint(format!("{p} d"), "hint.pane.detach", lang),
            hint("F2", "hint.pane.settings", lang),
        ],
        HintContext::Sidebar => vec![
            hint(format!("{p} w"), "hint.sidebar.new_workspace", lang),
            hint(
                i18n::t(lang, "hint.mouse.right_click"),
                "hint.sidebar.actions",
                lang,
            ),
            hint(
                i18n::t(lang, "hint.mouse.drag"),
                "hint.sidebar.resize",
                lang,
            ),
            hint(format!("{p} c"), "hint.sidebar.new_tab", lang),
            hint("F2", "hint.sidebar.settings", lang),
        ],
        HintContext::TabBar => vec![
            hint(format!("{p} c"), "hint.tabbar.new_tab", lang),
            hint(format!("{p} f"), "hint.tabbar.new_floating", lang),
            hint(format!("{p} [ ]"), "hint.tabbar.switch", lang),
            hint("1–9", "hint.tabbar.select", lang),
            hint(
                i18n::t(lang, "hint.mouse.middle_click"),
                "hint.tabbar.close",
                lang,
            ),
            hint("F2", "hint.tabbar.settings", lang),
        ],
        HintContext::Workspace => vec![
            hint(format!("{p} c"), "hint.workspace.new_tab", lang),
            hint(format!("{p} w"), "hint.workspace.new_workspace", lang),
            hint(
                i18n::t(lang, "hint.mouse.right_click"),
                "hint.workspace.right_click",
                lang,
            ),
            hint("F2", "hint.workspace.settings", lang),
        ],
        HintContext::Dialog => vec![
            hint("Tab/↑↓", "hint.dialog.field", lang),
            hint("Enter", "hint.dialog.save", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
        HintContext::Settings => vec![
            hint("Tab/↑↓", "hint.dialog.field", lang),
            hint("Space", "hint.dialog.open_list", lang),
            hint("Enter", "hint.dialog.save", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
        HintContext::SettingsDropdown => vec![
            hint("↑↓", "hint.dropdown.choose", lang),
            hint("Enter", "hint.dropdown.confirm", lang),
            hint("Esc", "hint.dropdown.close", lang),
        ],
        HintContext::Menu => vec![
            hint("↑↓", "hint.menu.select", lang),
            hint("Enter", "hint.menu.run", lang),
            hint("Esc", "hint.menu.close", lang),
        ],
    }
}

/// Formats hints into a single plain-text line (`" key label · key label "`).
pub fn format_hint_line(hints: &[Hint]) -> String {
    let parts: Vec<String> = hints
        .iter()
        .map(|hint| format!("{} {}", hint.keys, hint.text))
        .collect();
    format!(" {} ", parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(hints: &[Hint]) -> Vec<&str> {
        hints.iter().map(|hint| hint.keys.as_str()).collect()
    }

    #[test]
    fn every_context_is_localized_and_uses_the_prefix() {
        let contexts = [
            HintContext::Dialog,
            HintContext::Settings,
            HintContext::SettingsDropdown,
            HintContext::Menu,
            HintContext::Pane,
            HintContext::Sidebar,
            HintContext::TabBar,
            HintContext::Workspace,
        ];
        for ctx in contexts {
            let en = hints_for(ctx, Lang::En, "Ctrl+b");
            let ru = hints_for(ctx, Lang::Ru, "Alt+Space");
            assert!(!en.is_empty(), "{ctx:?}");
            assert_eq!(en.len(), ru.len(), "{ctx:?}");
            for (en_hint, ru_hint) in en.iter().zip(ru.iter()) {
                assert_ne!(en_hint.text, ru_hint.text, "{ctx:?}");
                assert!(!en_hint.text.is_empty());
                if en_hint.keys.starts_with("Ctrl+b") {
                    assert!(ru_hint.keys.starts_with("Alt+Space"), "{ctx:?}");
                }
            }
        }
    }

    #[test]
    fn pane_hints_cover_document_shortcuts() {
        let hints = hints_for(HintContext::Pane, Lang::En, "Ctrl+b");
        assert_eq!(
            keys(&hints),
            vec![
                "Ctrl+b c",
                "Ctrl+b %",
                "Ctrl+b \"",
                "Ctrl+b f",
                "Ctrl+b x",
                "Ctrl+b ←↑↓→",
                "Ctrl+b [ ]",
                "Ctrl+b d",
                "F2",
            ]
        );
    }

    #[test]
    fn settings_and_dropdown_hints_list_their_keys() {
        let settings = hints_for(HintContext::Settings, Lang::En, "Ctrl+b");
        assert_eq!(keys(&settings), vec!["Tab/↑↓", "Space", "Enter", "Esc"]);
        let labels: Vec<&str> = settings.iter().map(|hint| hint.text.as_str()).collect();
        assert_eq!(labels, vec!["Field", "Open list", "Save / OK", "Cancel"]);

        let dropdown = hints_for(HintContext::SettingsDropdown, Lang::En, "Ctrl+b");
        assert_eq!(keys(&dropdown), vec!["↑↓", "Enter", "Esc"]);
        let labels: Vec<&str> = dropdown.iter().map(|hint| hint.text.as_str()).collect();
        assert_eq!(labels, vec!["Choose", "Confirm", "Close"]);

        let plain = hints_for(HintContext::Dialog, Lang::En, "Ctrl+b");
        assert_eq!(keys(&plain), vec!["Tab/↑↓", "Enter", "Esc"]);
    }

    #[test]
    fn format_hint_line_joins_with_separators() {
        let hints = hints_for(HintContext::Dialog, Lang::En, "Ctrl+b");
        let line = format_hint_line(&hints);
        assert!(line.starts_with(' '));
        assert!(line.ends_with(' '));
        assert!(line.contains(" · "));
        assert!(line.contains("Enter"));
        assert!(line.contains("Esc"));
        assert_eq!(format_hint_line(&[]), "  ");
    }
}
