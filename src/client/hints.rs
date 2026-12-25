//! Contextual key-hint bar content: which shortcuts are shown for the focused UI area.

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;

/// Glyph appended/prepended when one hint-line page has more hints to navigate to.
pub const HINT_ELLIPSIS: &str = "…";
/// Cells reserved at each end of a page for the ellipsis navigation indicator.
const HINT_INDICATOR_WIDTH: usize = 2;
/// Cells occupied by the `" · "` separator between two hints.
const HINT_SEPARATOR_WIDTH: usize = 3;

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
    /// Plain modal dialog (new workspace / rename / startup command).
    Dialog,
    /// Confirmation dialog asking before an irreversible close/remove.
    Confirm,
    /// Settings screen with no dropdown open.
    Settings,
    /// Settings screen with a select dropdown open.
    SettingsDropdown,
    /// Full help dialog.
    Help,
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

/// Cells reserved at the right edge of the help body for its scrollbar gutter.
pub const HELP_SCROLLBAR_GUTTER: usize = 1;
/// Number of horizontal tabs in the help dialog.
pub const HELP_TAB_COUNT: usize = 7;
/// Localization keys of the horizontal help tabs in display order.
pub const HELP_TAB_KEYS: [&str; HELP_TAB_COUNT] = [
    "help.tab.general",
    "help.tab.workspaces",
    "help.tab.tabs",
    "help.tab.panes",
    "help.tab.mouse",
    "help.tab.dialogs",
    "help.tab.menus",
];

/// One group of the full help dialog: an explanatory paragraph plus shortcuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSection {
    pub title: String,
    pub paragraphs: Vec<String>,
    pub hints: Vec<Hint>,
}

/// One horizontal tab of the help dialog with its own sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpTab {
    pub title: String,
    pub sections: Vec<HelpSection>,
}

/// One rendered row of the help dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpRow {
    Section(String),
    Text(String),
    Item(Hint),
    Spacer,
}

/// Localized titles of the horizontal help tabs.
pub fn help_tab_titles(lang: Lang) -> Vec<String> {
    HELP_TAB_KEYS
        .iter()
        .map(|key| i18n::t(lang, key).to_string())
        .collect()
}

/// Full help content grouped into horizontal tabs.
pub fn help_tabs(lang: Lang, prefix_display: &str) -> Vec<HelpTab> {
    let p = prefix_display;
    let section =
        |key: &'static str, paragraph_keys: &[&'static str], hints: Vec<Hint>| HelpSection {
            title: i18n::t(lang, key).to_string(),
            paragraphs: paragraph_keys
                .iter()
                .map(|paragraph| i18n::t(lang, paragraph).to_string())
                .collect(),
            hints,
        };
    let general = section(
        "help.section.general",
        &["help.guide.general"],
        vec![
            hint(p, "settings.prefix", lang),
            hint(format!("{p} {p}"), "hint.help.prefix_literal", lang),
            hint(format!("{p} Esc"), "hint.help.prefix_cancel", lang),
            hint(format!("{p} s"), "hint.pane.settings", lang),
            hint(format!("{p} d"), "hint.pane.detach", lang),
        ],
    );
    let workspaces = section(
        "help.section.workspaces",
        &["help.guide.workspaces"],
        vec![hint(format!("{p} w"), "hint.workspace.new_workspace", lang)],
    );
    let tabs = section(
        "help.section.tabs",
        &["help.guide.tabs"],
        vec![
            hint(format!("{p} c"), "hint.tabbar.new_tab", lang),
            hint(format!("{p} [ ]"), "hint.tabbar.switch", lang),
            hint(format!("{p} 1–9"), "hint.tabbar.select", lang),
        ],
    );
    let panes = section(
        "help.section.panes",
        &["help.guide.panes"],
        vec![
            hint(format!("{p} %"), "hint.pane.split_right", lang),
            hint(format!("{p} \""), "hint.pane.split_down", lang),
            hint(format!("{p} ←↑↓→"), "hint.pane.focus", lang),
            hint(format!("{p} f"), "hint.pane.float", lang),
            hint(format!("{p} m"), "hint.pane.minimize", lang),
            hint(format!("{p} z"), "hint.pane.zoom", lang),
            hint(format!("{p} x"), "hint.pane.close", lang),
        ],
    );
    let floating = section(
        "help.section.floating",
        &["help.guide.floating"],
        vec![
            hint(format!("{p} f"), "hint.pane.float", lang),
            hint(format!("{p} m"), "hint.pane.minimize", lang),
        ],
    );
    let mouse = section("help.section.mouse", &["help.guide.mouse"], Vec::new());
    let dialogs = section(
        "help.section.dialogs",
        &["help.guide.dialogs"],
        vec![
            hint("Tab/↑↓", "hint.dialog.field", lang),
            hint("Space", "hint.dialog.open_list", lang),
            hint("Enter", "hint.dialog.save", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
    );
    let menus = section(
        "help.section.menus",
        &["help.guide.menus"],
        vec![
            hint("↑↓", "hint.menu.select", lang),
            hint("Enter", "hint.menu.run", lang),
            hint("Esc", "hint.menu.close", lang),
        ],
    );
    let sections = [
        vec![general],
        vec![workspaces],
        vec![tabs],
        vec![panes, floating],
        vec![mouse],
        vec![dialogs],
        vec![menus],
    ];
    help_tab_titles(lang)
        .into_iter()
        .zip(sections)
        .map(|(title, sections)| HelpTab { title, sections })
        .collect()
}

/// Flattens all sections of the help dialog (used by tests and for localized checks).
pub fn help_sections(lang: Lang, prefix_display: &str) -> Vec<HelpSection> {
    help_tabs(lang, prefix_display)
        .into_iter()
        .flat_map(|tab| tab.sections)
        .collect()
}

/// Flattens `sections` into help dialog rows wrapped to `width` display cells.
///
/// Paragraphs start at the left edge (no indentation); section headings get a blank line below
/// them and two blank rows separate multiple sections inside one tab. Shortcut rows are
/// indented by the renderer.
pub fn help_rows(sections: &[HelpSection], width: usize) -> Vec<HelpRow> {
    use super::dialogs::wrap_words;

    let width = width.max(1);
    let mut rows = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        if index > 0 {
            rows.push(HelpRow::Spacer);
            rows.push(HelpRow::Spacer);
        }
        rows.push(HelpRow::Section(section.title.clone()));
        if !section.paragraphs.is_empty() {
            rows.push(HelpRow::Spacer);
        }
        for paragraph in &section.paragraphs {
            for line in wrap_words(paragraph, width) {
                rows.push(HelpRow::Text(line));
            }
        }
        if !section.paragraphs.is_empty() && !section.hints.is_empty() {
            rows.push(HelpRow::Spacer);
        }
        for item in &section.hints {
            rows.push(HelpRow::Item(item.clone()));
        }
    }
    rows
}

/// Width used to wrap help text inside a body of `body_width` cells, reserving the scrollbar
/// gutter on the right when there is room.
pub fn help_wrap_width(body_width: usize) -> usize {
    if body_width > HELP_SCROLLBAR_GUTTER {
        body_width - HELP_SCROLLBAR_GUTTER
    } else {
        body_width.max(1)
    }
}

/// Complete help rows for one help tab in a body of `body_width` cells.
pub fn help_rows_for_tab(
    lang: Lang,
    prefix_display: &str,
    tab: usize,
    body_width: usize,
) -> Vec<HelpRow> {
    let tabs = help_tabs(lang, prefix_display);
    let Some(tab) = tabs.get(tab) else {
        return Vec::new();
    };
    help_rows(&tab.sections, help_wrap_width(body_width))
}

/// Number of rows one help tab occupies at `body_width` cells.
pub fn help_row_count(lang: Lang, tab: usize, body_width: usize) -> usize {
    help_rows_for_tab(lang, "", tab, body_width).len()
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
            hint(format!("{p} m"), "hint.pane.minimize", lang),
            hint(format!("{p} z"), "hint.pane.zoom", lang),
            hint(format!("{p} x"), "hint.pane.close", lang),
            hint(format!("{p} ←↑↓→"), "hint.pane.focus", lang),
            hint(format!("{p} [ ]"), "hint.pane.switch_tab", lang),
            hint(format!("{p} d"), "hint.pane.detach", lang),
            hint(format!("{p} s"), "hint.pane.settings", lang),
        ],
        HintContext::Sidebar => vec![
            hint(format!("{p} w"), "hint.sidebar.new_workspace", lang),
            hint(format!("{p} c"), "hint.sidebar.new_tab", lang),
            hint(format!("{p} s"), "hint.sidebar.settings", lang),
        ],
        HintContext::TabBar => vec![
            hint(format!("{p} c"), "hint.tabbar.new_tab", lang),
            hint(format!("{p} f"), "hint.tabbar.new_floating", lang),
            hint(format!("{p} [ ]"), "hint.tabbar.switch", lang),
            hint("1–9", "hint.tabbar.select", lang),
            hint(format!("{p} s"), "hint.tabbar.settings", lang),
        ],
        HintContext::Workspace => vec![
            hint(format!("{p} c"), "hint.workspace.new_tab", lang),
            hint(format!("{p} w"), "hint.workspace.new_workspace", lang),
            hint(format!("{p} s"), "hint.workspace.settings", lang),
        ],
        HintContext::Dialog => vec![
            hint("Tab/↑↓", "hint.dialog.field", lang),
            hint("Enter", "hint.dialog.save", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
        HintContext::Confirm => vec![
            hint("←/→", "hint.confirm.choose", lang),
            hint("Enter", "hint.confirm.confirm", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
        HintContext::Settings => vec![
            hint("Tab/↑↓", "hint.dialog.field", lang),
            hint("Space", "hint.settings.list", lang),
            hint("Enter", "hint.settings.save", lang),
            hint("Esc", "hint.dialog.cancel", lang),
        ],
        HintContext::SettingsDropdown => vec![
            hint("↑↓", "hint.dropdown.choose", lang),
            hint("Enter", "hint.dropdown.confirm", lang),
            hint("Esc", "hint.dropdown.close", lang),
        ],
        HintContext::Help => vec![
            hint("↑/↓", "hint.help.scroll", lang),
            hint("Tab", "hint.help.tabs", lang),
            hint("Esc", "hint.help.close", lang),
        ],
        HintContext::Menu => vec![
            hint("↑↓", "hint.menu.select", lang),
            hint("Enter", "hint.menu.run", lang),
            hint("Esc", "hint.menu.close", lang),
        ],
    }
}

/// One page of hints that fits the available hint-line width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HintPage {
    /// First hint index shown on this page.
    pub start: usize,
    /// One past the last hint index shown on this page.
    pub end: usize,
    /// A leading `…` navigates to the previous page.
    pub leading_more: bool,
    /// A trailing `…` navigates to the next page.
    pub trailing_more: bool,
}

/// Direction requested by clicking an ellipsis or scrolling the hint line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintNav {
    Prev,
    Next,
}

fn hint_width(hint: &Hint) -> usize {
    display_width(&hint.keys)
        .saturating_add(1)
        .saturating_add(display_width(&hint.text))
}

/// Total width of one hint including its key, separating space and label.
pub fn hint_span_width(hints: &[Hint]) -> usize {
    let mut width = 0usize;
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            width = width.saturating_add(HINT_SEPARATOR_WIDTH);
        }
        width = width.saturating_add(hint_width(hint));
    }
    width
}

/// Splits `hints` into pages that fit `width` display cells.
///
/// A page that has more hints before or after it displays a two-cell ellipsis indicator at the
/// corresponding edge. Every page contains at least one hint so navigation always progresses even
/// on very narrow lines.
pub fn hint_pages(hints: &[Hint], width: usize) -> Vec<HintPage> {
    if hints.is_empty() || width == 0 {
        return Vec::new();
    }
    let mut pages = Vec::new();
    let mut start = 0usize;
    while start < hints.len() {
        let leading_more = start > 0;
        let leading = if leading_more {
            HINT_INDICATOR_WIDTH
        } else {
            0
        };
        let remaining = hint_span_width(&hints[start..]);
        if leading.saturating_add(remaining) <= width {
            pages.push(HintPage {
                start,
                end: hints.len(),
                leading_more,
                trailing_more: false,
            });
            break;
        }
        let budget = width.saturating_sub(leading.saturating_add(HINT_INDICATOR_WIDTH));
        let mut end = start;
        let mut used = 0usize;
        while end < hints.len() {
            let needed = if end == start {
                hint_width(&hints[end])
            } else {
                HINT_SEPARATOR_WIDTH.saturating_add(hint_width(&hints[end]))
            };
            if used.saturating_add(needed) > budget {
                break;
            }
            used = used.saturating_add(needed);
            end += 1;
        }
        if end == start {
            end = start + 1;
        }
        pages.push(HintPage {
            start,
            end,
            leading_more,
            trailing_more: true,
        });
        start = end;
    }
    pages
}

/// Rendered width of one hint page including its edge ellipsis indicators.
pub fn hint_page_span(hints: &[Hint], page: &HintPage) -> usize {
    let leading = if page.leading_more {
        HINT_INDICATOR_WIDTH
    } else {
        0
    };
    let trailing = if page.trailing_more {
        HINT_INDICATOR_WIDTH
    } else {
        0
    };
    let start = page.start.min(hints.len());
    let end = page.end.min(hints.len()).max(start);
    leading
        .saturating_add(hint_span_width(&hints[start..end]))
        .saturating_add(trailing)
}

/// Returns which navigation action a click at `col` (relative to the hint line) triggers.
///
/// Only the ellipsis indicators are clickable; `centered` mirrors the alignment used when drawing.
pub fn hint_nav_at(
    hints: &[Hint],
    width: usize,
    page: usize,
    col: usize,
    centered: bool,
) -> Option<HintNav> {
    let pages = hint_pages(hints, width);
    let current = pages.get(page)?;
    if col >= width {
        return None;
    }
    let span = hint_page_span(hints, current);
    let shift = if centered {
        width.saturating_sub(span) / 2
    } else {
        0
    };
    let content_end = shift.saturating_add(span).min(width);
    if current.leading_more && col >= shift && col < shift.saturating_add(HINT_INDICATOR_WIDTH) {
        return Some(HintNav::Prev);
    }
    if current.trailing_more
        && col >= content_end.saturating_sub(HINT_INDICATOR_WIDTH)
        && col < content_end
    {
        return Some(HintNav::Next);
    }
    None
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
            HintContext::Confirm,
            HintContext::Settings,
            HintContext::SettingsDropdown,
            HintContext::Help,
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
                "Ctrl+b m",
                "Ctrl+b z",
                "Ctrl+b x",
                "Ctrl+b ←↑↓→",
                "Ctrl+b [ ]",
                "Ctrl+b d",
                "Ctrl+b s",
            ]
        );
        let minimize = hints
            .iter()
            .find(|hint| hint.keys == "Ctrl+b m")
            .expect("minimize hint");
        assert_eq!(minimize.text, "Minimize floating");
        let ru = hints_for(HintContext::Pane, Lang::Ru, "Ctrl+b");
        let ru_minimize = ru
            .iter()
            .find(|hint| hint.keys == "Ctrl+b m")
            .expect("Russian minimize hint");
        assert_eq!(ru_minimize.text, "Свернуть плавающую");
        assert_eq!(ru.len(), hints.len());
    }

    #[test]
    fn settings_and_dropdown_hints_list_their_keys() {
        let settings = hints_for(HintContext::Settings, Lang::En, "Ctrl+b");
        assert_eq!(keys(&settings), vec!["Tab/↑↓", "Space", "Enter", "Esc"]);
        let labels: Vec<&str> = settings.iter().map(|hint| hint.text.as_str()).collect();
        assert_eq!(labels, vec!["Field", "List", "Save", "Cancel"]);

        let dropdown = hints_for(HintContext::SettingsDropdown, Lang::En, "Ctrl+b");
        assert_eq!(keys(&dropdown), vec!["↑↓", "Enter", "Esc"]);
        let labels: Vec<&str> = dropdown.iter().map(|hint| hint.text.as_str()).collect();
        assert_eq!(labels, vec!["Choose", "Confirm", "Close"]);

        let plain = hints_for(HintContext::Dialog, Lang::En, "Ctrl+b");
        assert_eq!(keys(&plain), vec!["Tab/↑↓", "Enter", "Esc"]);

        for (lang, labels) in [
            (Lang::En, vec!["Choose", "Confirm", "Cancel"]),
            (Lang::Ru, vec!["Выбрать", "Подтвердить", "Отмена"]),
        ] {
            let confirm = hints_for(HintContext::Confirm, lang, "Ctrl+b");
            assert_eq!(keys(&confirm), vec!["←/→", "Enter", "Esc"]);
            let confirm_labels: Vec<&str> = confirm.iter().map(|hint| hint.text.as_str()).collect();
            assert_eq!(confirm_labels, labels);
        }
    }

    #[test]
    fn hint_bar_no_longer_advertises_mouse_gestures() {
        for ctx in [
            HintContext::Sidebar,
            HintContext::TabBar,
            HintContext::Workspace,
        ] {
            for lang in [Lang::En, Lang::Ru] {
                let hints = hints_for(ctx, lang, "Ctrl+b");
                let keys: Vec<&str> = hints.iter().map(|hint| hint.keys.as_str()).collect();
                assert!(
                    keys.iter()
                        .all(|keys| keys.starts_with("Ctrl+b") || keys.contains('–')),
                    "{ctx:?} {lang:?} contains mouse hints: {keys:?}"
                );
                for mouse in [
                    "Right-click",
                    "Middle-click",
                    "Drag",
                    "Правый клик",
                    "Средний клик",
                    "Тянуть",
                ] {
                    assert!(
                        hints
                            .iter()
                            .all(|hint| !hint.keys.contains(mouse) && !hint.text.contains(mouse)),
                        "{ctx:?} {lang:?} mentions {mouse}: {hints:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn help_sections_cover_all_shortcuts_and_localize_in_both_languages() {
        for (lang, title) in [(Lang::En, "Help"), (Lang::Ru, "Справка")] {
            assert_eq!(i18n::t(lang, "help.title"), title);
            let sections = help_sections(lang, "Alt+Space");
            let titles: Vec<&str> = sections
                .iter()
                .map(|section| section.title.as_str())
                .collect();
            assert_eq!(titles.len(), 8);
            for title in &titles {
                assert!(!title.trim().is_empty());
                assert_ne!(*title, "help.section.general");
            }
            for section in &sections {
                assert_eq!(section.paragraphs.len(), 1, "{:?}", section.title);
                assert!(!section.paragraphs[0].trim().is_empty());
            }
            let rows = help_rows(&sections, 60);
            assert!(!rows.is_empty());
            for tab in 0..HELP_TAB_COUNT {
                assert_eq!(
                    help_rows_for_tab(lang, "Alt+Space", tab, 61).len(),
                    help_row_count(lang, tab, 61),
                    "tab {tab} row count"
                );
            }
            assert!(rows.iter().any(|row| matches!(row, HelpRow::Text(_))));
            let keys: Vec<String> = sections
                .iter()
                .flat_map(|section| section.hints.iter())
                .map(|hint| hint.keys.clone())
                .collect();
            for expected in [
                "Alt+Space",
                "Alt+Space Alt+Space",
                "Alt+Space Esc",
                "Alt+Space s",
                "Alt+Space d",
                "Alt+Space %",
                "Alt+Space \"",
                "Alt+Space ←↑↓→",
                "Alt+Space f",
                "Alt+Space m",
                "Alt+Space z",
                "Alt+Space x",
                "Alt+Space c",
                "Alt+Space [ ]",
                "Alt+Space 1–9",
                "Alt+Space w",
                "Tab/↑↓",
                "Space",
                "Enter",
                "↑↓",
            ] {
                assert!(
                    keys.iter().any(|key| key == expected),
                    "missing help shortcut {expected:?}: {keys:?}"
                );
            }
            assert!(rows.iter().any(|row| matches!(row, HelpRow::Section(_))));
            assert!(rows.iter().any(|row| matches!(row, HelpRow::Spacer)));
            assert!(rows.iter().any(|row| matches!(row, HelpRow::Item(_))));

            // Horizontal tabs split the guide into localized, non-empty pages.
            let tabs = help_tabs(lang, "Alt+Space");
            assert_eq!(tabs.len(), HELP_TAB_COUNT);
            assert_eq!(help_tab_titles(lang).len(), HELP_TAB_COUNT);
            for tab in &tabs {
                assert!(!tab.title.trim().is_empty());
                assert!(!tab.sections.is_empty(), "tab {:?}", tab.title);
            }
            // Paragraph lines start at the left edge and are separated from headings/shortcuts.
            let first_rows = help_rows_for_tab(lang, "Alt+Space", 0, 72);
            assert!(matches!(first_rows.first(), Some(HelpRow::Section(_))));
            assert!(matches!(first_rows.get(1), Some(HelpRow::Spacer)));
            assert!(first_rows.iter().any(|row| matches!(row, HelpRow::Text(_))));
            assert!(first_rows.iter().all(|row| match row {
                HelpRow::Text(line) => !line.starts_with(' '),
                _ => true,
            }));
        }
        let en = help_tab_titles(Lang::En);
        let ru = help_tab_titles(Lang::Ru);
        assert_eq!(en.len(), ru.len());
        for (en_title, ru_title) in en.iter().zip(ru.iter()) {
            assert_ne!(en_title, ru_title, "tab titles must be localized");
        }
    }

    #[test]
    fn hint_pages_fit_the_width_and_cover_every_hint() {
        let settings = hints_for(HintContext::Settings, Lang::En, "Ctrl+b");
        let pages = hint_pages(&settings, 30);
        assert!(pages.len() > 1, "{pages:?}");
        assert_eq!(pages[0].start, 0);
        assert!(pages[0].trailing_more && !pages[0].leading_more);
        assert!(pages.last().expect("last").leading_more);
        assert_eq!(pages.last().expect("last page").end, settings.len());
        for pair in pages.windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "pages must be contiguous");
        }
        for page in &pages {
            assert!(
                hint_page_span(&settings, page) <= 30,
                "page overflows: {page:?}"
            );
        }

        // A short line fits on one page without any ellipsis.
        let plain = hints_for(HintContext::Dialog, Lang::En, "Ctrl+b");
        let single = hint_pages(&plain, 58);
        assert_eq!(single.len(), 1);
        assert!(!single[0].leading_more && !single[0].trailing_more);

        // Long bottom-bar lists paginate too, without losing any hint.
        let pane = hints_for(HintContext::Pane, Lang::Ru, "Ctrl+b");
        let pane_pages = hint_pages(&pane, 60);
        assert!(pane_pages.len() > 1);
        assert_eq!(pane_pages[0].start, 0);
        assert_eq!(pane_pages.last().expect("last").end, pane.len());
        for pair in pane_pages.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        // Narrow lines still advance one hint per page.
        let tiny = hint_pages(&settings, 4);
        assert_eq!(tiny.len(), settings.len());
    }

    #[test]
    fn hint_nav_at_hits_only_the_edge_ellipsis_indicators() {
        let hints = hints_for(HintContext::Settings, Lang::En, "Ctrl+b");
        // Page 0 centered in 30 cells has its trailing ellipsis at the right end of its span.
        let pages = hint_pages(&hints, 30);
        assert_eq!(pages.len(), 2, "{pages:?}");
        let first = pages[0];
        let span = hint_page_span(&hints, &first);
        let shift = (30 - span) / 2;
        let trailing_start = shift + span - 2;
        assert_eq!(
            hint_nav_at(&hints, 30, 0, trailing_start, true),
            Some(HintNav::Next)
        );
        assert_eq!(
            hint_nav_at(&hints, 30, 0, trailing_start + 1, true),
            Some(HintNav::Next)
        );
        assert_eq!(hint_nav_at(&hints, 30, 0, shift + 1, true), None);

        // Page 1 has a leading ellipsis returning to the previous page.
        let second = pages[1];
        let second_span = hint_page_span(&hints, &second);
        let second_shift = (30 - second_span) / 2;
        assert_eq!(
            hint_nav_at(&hints, 30, 1, second_shift, true),
            Some(HintNav::Prev)
        );
        assert_eq!(hint_nav_at(&hints, 30, 1, second_shift + 2, true), None);
        // Left-aligned bottom-bar pages have their trailing ellipsis at the span end.
        let left_span = hint_page_span(&hints, &first);
        assert_eq!(
            hint_nav_at(&hints, 30, 0, left_span - 1, false),
            Some(HintNav::Next)
        );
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
