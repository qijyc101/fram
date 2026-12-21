//! Client-side context menus: contents, sizing and keyboard/mouse selection helpers.

use ratatui::layout::Rect;

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;
use crate::model::{Axis, PaneId, Pos, TabId, WorkspaceId};
use crate::protocol::Command;

/// Minimum horizontal gap between a label and its right-aligned shortcut hint.
pub const LABEL_HINT_GAP: usize = 2;

/// Dialog opened from a menu item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    NewWorkspace,
    RenameWorkspace(WorkspaceId),
    RenameTab(TabId),
    RenamePane(PaneId),
    StartupCommand(PaneId),
}

/// What activating a menu item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    Command(Command),
    OpenDialog(DialogKind),
    OpenSettings,
    Detach,
}

/// Context a menu was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    PaneBorder { pane: PaneId },
    FloatingPane { pane: PaneId },
    Tab { tab: TabId },
    TabsAdd,
    TabBarEmpty,
    WorkspaceEmpty { at: Pos },
    SidebarEmpty,
    SidebarWorkspace { workspace: WorkspaceId },
}

/// One actionable row of a context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    pub hint: Option<String>,
    pub action: MenuAction,
    pub enabled: bool,
}

/// One row of a context menu: either an item or a semantic group separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

impl MenuEntry {
    /// Returns the item when this entry is not a separator.
    pub fn as_item(&self) -> Option<&MenuItem> {
        match self {
            MenuEntry::Item(item) => Some(item),
            MenuEntry::Separator => None,
        }
    }

    fn is_enabled_item(&self) -> bool {
        match self {
            MenuEntry::Item(item) => item.enabled,
            MenuEntry::Separator => false,
        }
    }
}

/// Extra application state needed to build menu items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuContext {
    /// Focused pane when it is a tiled pane; used by the empty-workspace split actions.
    pub focused_tiled: Option<PaneId>,
    /// Nicely formatted configured prefix key (for example `Ctrl+b`).
    pub prefix_display: String,
    /// At least one pane targeted by the restart action has a saved command.
    pub has_startup_command: bool,
}

impl Default for MenuContext {
    fn default() -> Self {
        MenuContext {
            focused_tiled: None,
            prefix_display: crate::input::prefix_display(super::app::DEFAULT_PREFIX),
            has_startup_command: false,
        }
    }
}

/// Builds the localized title and entries of the menu for `kind`.
pub fn build_menu(kind: &MenuKind, lang: Lang, ctx: &MenuContext) -> (String, Vec<MenuEntry>) {
    let prefix = &ctx.prefix_display;
    let binding = |key: &str| Some(format!("{prefix} {key}"));
    let item = |key: &'static str, hint: Option<String>, action: MenuAction| {
        MenuEntry::Item(MenuItem {
            label: i18n::t(lang, key).to_string(),
            hint,
            action,
            enabled: true,
        })
    };
    let settings = || {
        MenuEntry::Item(MenuItem {
            label: i18n::t(lang, "menu.settings").to_string(),
            hint: binding("s"),
            action: MenuAction::OpenSettings,
            enabled: true,
        })
    };
    let restart_hint = || {
        ctx.has_startup_command
            .then(|| i18n::t(lang, "menu.restart_hint").to_string())
    };
    let separator = || MenuEntry::Separator;

    let title_key = match kind {
        MenuKind::PaneBorder { .. } => "menu.title.pane",
        MenuKind::FloatingPane { .. } => "menu.title.floating",
        MenuKind::Tab { .. } => "menu.title.tab",
        MenuKind::TabsAdd | MenuKind::TabBarEmpty => "menu.title.tabs",
        MenuKind::WorkspaceEmpty { .. } => "menu.title.workspace",
        MenuKind::SidebarEmpty => "menu.title.workspaces",
        MenuKind::SidebarWorkspace { .. } => "menu.title.workspace_item",
    };
    let title = i18n::t(lang, title_key).to_string();

    let entries = match kind {
        MenuKind::PaneBorder { pane } => vec![
            item(
                "menu.pane.split_right",
                binding("%"),
                MenuAction::Command(Command::SplitPane {
                    pane: Some(*pane),
                    axis: Axis::Horizontal,
                    cwd: None,
                }),
            ),
            item(
                "menu.pane.split_down",
                binding("\""),
                MenuAction::Command(Command::SplitPane {
                    pane: Some(*pane),
                    axis: Axis::Vertical,
                    cwd: None,
                }),
            ),
            separator(),
            item(
                "menu.pane.make_floating",
                binding("f"),
                MenuAction::Command(Command::MakeFloating {
                    pane: *pane,
                    at: None,
                }),
            ),
            separator(),
            item(
                "menu.pane.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenamePane(*pane)),
            ),
            item(
                "menu.pane.set_startup_command",
                None,
                MenuAction::OpenDialog(DialogKind::StartupCommand(*pane)),
            ),
            item(
                "menu.pane.restart_shell",
                restart_hint(),
                MenuAction::Command(Command::RestartPane {
                    pane: *pane,
                    skip_startup: false,
                }),
            ),
            item(
                "menu.pane.close",
                binding("x"),
                MenuAction::Command(Command::ClosePane { pane: *pane }),
            ),
            separator(),
            settings(),
        ],
        MenuKind::FloatingPane { pane } => vec![
            item(
                "menu.pane.tile_back",
                binding("f"),
                MenuAction::Command(Command::TileBack {
                    pane: *pane,
                    zone: None,
                }),
            ),
            separator(),
            item(
                "menu.pane.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenamePane(*pane)),
            ),
            item(
                "menu.pane.set_startup_command",
                None,
                MenuAction::OpenDialog(DialogKind::StartupCommand(*pane)),
            ),
            item(
                "menu.pane.restart_shell",
                restart_hint(),
                MenuAction::Command(Command::RestartPane {
                    pane: *pane,
                    skip_startup: false,
                }),
            ),
            item(
                "menu.pane.close",
                binding("x"),
                MenuAction::Command(Command::ClosePane { pane: *pane }),
            ),
            separator(),
            settings(),
        ],
        MenuKind::Tab { tab } => vec![
            item(
                "menu.tab.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenameTab(*tab)),
            ),
            item(
                "menu.tab.restart_all",
                restart_hint(),
                MenuAction::Command(Command::RestartTab {
                    tab: *tab,
                    skip_startup: false,
                }),
            ),
            item(
                "menu.tab.close",
                None,
                MenuAction::Command(Command::CloseTab { tab: *tab }),
            ),
            separator(),
            settings(),
        ],
        MenuKind::TabsAdd | MenuKind::TabBarEmpty => vec![
            item(
                "menu.tabs.new_tab",
                binding("c"),
                MenuAction::Command(Command::NewTab {
                    workspace: None,
                    cwd: None,
                }),
            ),
            item(
                "menu.tabs.new_floating",
                binding("f"),
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: None,
                    cwd: None,
                }),
            ),
            separator(),
            settings(),
        ],
        MenuKind::WorkspaceEmpty { at } => vec![
            item(
                "menu.empty.new_split_right",
                binding("%"),
                MenuAction::Command(Command::SplitPane {
                    pane: ctx.focused_tiled,
                    axis: Axis::Horizontal,
                    cwd: None,
                }),
            ),
            item(
                "menu.empty.new_split_down",
                binding("\""),
                MenuAction::Command(Command::SplitPane {
                    pane: ctx.focused_tiled,
                    axis: Axis::Vertical,
                    cwd: None,
                }),
            ),
            separator(),
            item(
                "menu.empty.new_floating",
                binding("f"),
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: Some(*at),
                    cwd: None,
                }),
            ),
            separator(),
            settings(),
        ],
        MenuKind::SidebarEmpty => vec![
            item(
                "menu.sidebar.add",
                binding("w"),
                MenuAction::OpenDialog(DialogKind::NewWorkspace),
            ),
            separator(),
            settings(),
        ],
        MenuKind::SidebarWorkspace { workspace } => vec![
            item(
                "menu.sidebar.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenameWorkspace(*workspace)),
            ),
            item(
                "menu.sidebar.remove",
                None,
                MenuAction::Command(Command::RemoveWorkspace {
                    workspace: *workspace,
                }),
            ),
            separator(),
            settings(),
        ],
    };

    (title, entries)
}

/// Size of the menu box: widest title or item (with padding, gap and hint) plus borders,
/// entry count (including separators) plus top and bottom borders.
pub fn menu_size(title: &str, entries: &[MenuEntry]) -> (u16, u16) {
    let mut content_width = display_width(title).saturating_add(4);
    for entry in entries {
        if let MenuEntry::Item(item) = entry {
            let mut width = 2usize.saturating_add(display_width(&item.label));
            if let Some(hint) = &item.hint {
                width = width
                    .saturating_add(LABEL_HINT_GAP)
                    .saturating_add(display_width(hint));
            }
            content_width = content_width.max(width);
        }
    }
    let width = u16::try_from(content_width.saturating_add(2)).unwrap_or(u16::MAX);
    let height = entries
        .len()
        .saturating_add(2)
        .try_into()
        .unwrap_or(u16::MAX);
    (width, height)
}

/// An open context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuState {
    pub kind: MenuKind,
    pub title: String,
    pub entries: Vec<MenuEntry>,
    pub rect: Rect,
    /// Entry index of the keyboard-selected row.
    pub selected: usize,
    /// Entry index under the mouse pointer, if any.
    pub hover: Option<usize>,
}

impl MenuState {
    pub fn new(kind: MenuKind, title: String, entries: Vec<MenuEntry>, rect: Rect) -> MenuState {
        let selected = entries
            .iter()
            .position(MenuEntry::is_enabled_item)
            .unwrap_or(0);
        MenuState {
            kind,
            title,
            entries,
            rect,
            selected,
            hover: None,
        }
    }

    /// Entry index of the highlighted row (hover wins over keyboard selection).
    pub fn highlighted_entry(&self) -> usize {
        self.hover.unwrap_or(self.selected)
    }

    /// Interior rectangle of entry `entry_index` (one row high, inside the borders).
    pub fn item_rect(&self, entry_index: usize) -> Rect {
        Rect::new(
            self.rect.x.saturating_add(1),
            self.rect
                .y
                .saturating_add(1)
                .saturating_add(entry_index as u16),
            self.rect.width.saturating_sub(2),
            1,
        )
    }

    /// Returns `true` when `(col, row)` lies anywhere inside the menu box (borders included).
    pub fn is_inside(&self, col: u16, row: u16) -> bool {
        self.rect.width > 0
            && self.rect.height > 0
            && col >= self.rect.x
            && col < self.rect.x.saturating_add(self.rect.width)
            && row >= self.rect.y
            && row < self.rect.y.saturating_add(self.rect.height)
    }

    /// Returns the entry index under `(col, row)` when it is an item row inside the interior.
    /// Separator rows, borders and padding return `None`.
    pub fn item_at(&self, col: u16, row: u16) -> Option<usize> {
        if self.rect.width < 3 || self.rect.height < 3 {
            return None;
        }
        let left = self.rect.x.saturating_add(1);
        let right = self
            .rect
            .x
            .saturating_add(self.rect.width)
            .saturating_sub(1);
        let top = self.rect.y.saturating_add(1);
        let bottom = self
            .rect
            .y
            .saturating_add(self.rect.height)
            .saturating_sub(1);
        if col < left || col >= right || row < top || row >= bottom {
            return None;
        }
        let index = usize::from(row - top);
        match self.entries.get(index) {
            Some(MenuEntry::Item(_)) => Some(index),
            _ => None,
        }
    }

    /// Action of the enabled item at `entry_index`, if any.
    pub fn entry_action(&self, entry_index: usize) -> Option<MenuAction> {
        match self.entries.get(entry_index) {
            Some(MenuEntry::Item(item)) if item.enabled => Some(item.action.clone()),
            _ => None,
        }
    }

    /// Moves the keyboard selection by `delta` rows, skipping separators and disabled items
    /// without wrapping.
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let mut index = self.selected.min(len - 1) as isize;
        loop {
            let next = index + delta;
            if next < 0 || next >= len as isize {
                break;
            }
            index = next;
            if self.entries[index as usize].is_enabled_item() {
                self.selected = index as usize;
                self.hover = None;
                break;
            }
        }
    }

    /// Activates the hovered/selected item if it is enabled.
    pub fn activate_selected(&self) -> Option<MenuAction> {
        self.entry_action(self.highlighted_entry())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> MenuContext {
        MenuContext {
            focused_tiled: Some(5),
            has_startup_command: true,
            prefix_display: "Ctrl+b".to_string(),
        }
    }

    fn item_keys(entries: &[MenuEntry]) -> Vec<Option<&str>> {
        entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(item) => Some(item.label.as_str()),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    fn hints(entries: &[MenuEntry]) -> Vec<Option<&str>> {
        entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(item) => item.hint.as_deref(),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    fn has_leading_settings(entries: &[MenuEntry]) -> bool {
        entries.last().is_some_and(|entry| {
            matches!(
                entry,
                MenuEntry::Item(item) if item.action == MenuAction::OpenSettings
                    && item.label == i18n::t(Lang::En, "menu.settings")
                    && item.hint.as_deref() == Some("Ctrl+b s")
                    && item.enabled
            )
        })
    }

    #[test]
    fn pane_menu_has_grouped_items_shortcuts_and_settings() {
        let (title, entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &ctx());
        assert_eq!(title, "Pane");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Split right"),
                Some("Split down"),
                None,
                Some("Make floating"),
                None,
                Some("Rename…"),
                Some("Set startup command…"),
                Some("Restart shell"),
                Some("Close pane"),
                None,
                Some("Settings"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b %"),
                Some("Ctrl+b \""),
                None,
                Some("Ctrl+b f"),
                None,
                None,
                None,
                Some("Ctrl/Shift — skip command"),
                Some("Ctrl+b x"),
                None,
                Some("Ctrl+b s"),
            ]
        );
        assert!(has_leading_settings(&entries));
        let actions: Vec<&MenuAction> = entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| &item.action)
            .collect();
        assert_eq!(actions.len(), 8);
        assert_eq!(
            actions[0],
            &MenuAction::Command(Command::SplitPane {
                pane: Some(7),
                axis: Axis::Horizontal,
                cwd: None
            })
        );
        assert_eq!(
            actions[1],
            &MenuAction::Command(Command::SplitPane {
                pane: Some(7),
                axis: Axis::Vertical,
                cwd: None
            })
        );
        assert_eq!(
            actions[2],
            &MenuAction::Command(Command::MakeFloating { pane: 7, at: None })
        );
        assert_eq!(
            actions[3],
            &MenuAction::OpenDialog(DialogKind::RenamePane(7))
        );
        assert_eq!(
            actions[4],
            &MenuAction::OpenDialog(DialogKind::StartupCommand(7))
        );
        assert_eq!(
            actions[5],
            &MenuAction::Command(Command::RestartPane {
                pane: 7,
                skip_startup: false
            })
        );
        assert_eq!(
            actions[6],
            &MenuAction::Command(Command::ClosePane { pane: 7 })
        );
        assert_eq!(actions[7], &MenuAction::OpenSettings);
        // The restart hint is localized along with the action.
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[4].label,
            i18n::t(Lang::En, "menu.pane.set_startup_command")
        );
        assert_eq!(items[5].label, i18n::t(Lang::En, "menu.pane.restart_shell"));
        assert_eq!(items[4].hint, None);
        assert_eq!(items[5].hint.as_deref(), Some("Ctrl/Shift — skip command"));
        let (_, ru_entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::Ru, &ctx());
        let ru_items: Vec<&MenuItem> = ru_entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(ru_items[4].label, "Задать команду запуска…");
        assert_eq!(ru_items[5].label, "Перезапустить оболочку");
        assert_eq!(ru_items[4].hint, None);
        assert_eq!(
            ru_items[5].hint.as_deref(),
            Some("Ctrl/Shift — без команды")
        );
        assert_eq!(ru_items[4].action, items[4].action);
        assert_eq!(ru_items[5].action, items[5].action);
    }

    #[test]
    fn floating_pane_menu_is_grouped_and_localized() {
        let (title, entries) = build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::En, &ctx());
        assert_eq!(title, "Floating pane");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Tile back"),
                None,
                Some("Rename…"),
                Some("Set startup command…"),
                Some("Restart shell"),
                Some("Close pane"),
                None,
                Some("Settings"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b f"),
                None,
                None,
                None,
                Some("Ctrl/Shift — skip command"),
                Some("Ctrl+b x"),
                None,
                Some("Ctrl+b s"),
            ]
        );
        assert!(has_leading_settings(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[2].action,
            MenuAction::OpenDialog(DialogKind::StartupCommand(4))
        );
        assert_eq!(
            items[3].action,
            MenuAction::Command(Command::RestartPane {
                pane: 4,
                skip_startup: false
            })
        );
        assert_eq!(items[2].hint, None);
        assert_eq!(items[3].hint.as_deref(), Some("Ctrl/Shift — skip command"));

        let (ru_title, ru) = build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::Ru, &ctx());
        assert_eq!(ru_title, "Плавающая панель");
        let en_items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        let ru_items: Vec<&MenuItem> = ru.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(en_items.len(), ru_items.len());
        for (en_item, ru_item) in en_items.iter().zip(ru_items.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
            if matches!(
                en_item.action,
                MenuAction::Command(Command::RestartPane { .. })
            ) {
                assert_eq!(ru_item.hint.as_deref(), Some("Ctrl/Shift — без команды"));
            } else {
                assert_eq!(en_item.hint, ru_item.hint);
            }
        }
        assert_eq!(ru_items[0].label, "Вернуть в тайлинг");
        assert_eq!(ru_items[2].label, "Задать команду запуска…");
        assert_eq!(ru_items[3].label, "Перезапустить оболочку");
        assert_eq!(ru_items[4].label, "Закрыть панель");
    }

    #[test]
    fn tab_and_tabs_menus_have_titles_separators_and_settings() {
        let (title, entries) = build_menu(&MenuKind::Tab { tab: 9 }, Lang::En, &ctx());
        assert_eq!(title, "Tab");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Rename tab…"),
                Some("Restart all"),
                Some("Close tab"),
                None,
                Some("Settings")
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                None,
                Some("Ctrl/Shift — skip command"),
                None,
                None,
                Some("Ctrl+b s")
            ]
        );
        assert!(has_leading_settings(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::OpenDialog(DialogKind::RenameTab(9))
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::RestartTab {
                tab: 9,
                skip_startup: false
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::CloseTab { tab: 9 })
        );

        for kind in [MenuKind::TabsAdd, MenuKind::TabBarEmpty] {
            let (title, entries) = build_menu(&kind, Lang::En, &ctx());
            assert_eq!(title, "Tabs");
            assert_eq!(
                item_keys(&entries),
                vec![
                    Some("New tab"),
                    Some("New floating pane"),
                    None,
                    Some("Settings")
                ]
            );
            assert_eq!(
                hints(&entries),
                vec![Some("Ctrl+b c"), Some("Ctrl+b f"), None, Some("Ctrl+b s")]
            );
            assert!(has_leading_settings(&entries));
        }
        let (ru_title, ru) = build_menu(&MenuKind::Tab { tab: 1 }, Lang::Ru, &ctx());
        assert_eq!(ru_title, "Вкладка");
        assert_eq!(i18n::t(Lang::Ru, "menu.tabs.new_tab"), "Новая вкладка");
        assert_eq!(item_keys(&ru)[1], Some("Перезапустить все"));
        assert_eq!(item_keys(&ru)[4], Some("Настройки"));
    }

    #[test]
    fn workspace_empty_menu_targets_focused_tiled_pane() {
        let kind = MenuKind::WorkspaceEmpty {
            at: Pos { x: 1, y: 2 },
        };
        let (title, entries) = build_menu(&kind, Lang::En, &ctx());
        assert_eq!(title, "Workspace");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("New pane: split right"),
                Some("New pane: split down"),
                None,
                Some("New floating pane"),
                None,
                Some("Settings"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b %"),
                Some("Ctrl+b \""),
                None,
                Some("Ctrl+b f"),
                None,
                Some("Ctrl+b s"),
            ]
        );
        assert!(has_leading_settings(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::Command(Command::SplitPane {
                pane: Some(5),
                axis: Axis::Horizontal,
                cwd: None
            })
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::SplitPane {
                pane: Some(5),
                axis: Axis::Vertical,
                cwd: None
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::NewFloating {
                workspace: None,
                at: Some(Pos { x: 1, y: 2 }),
                cwd: None
            })
        );

        let unfocused = build_menu(&kind, Lang::En, &MenuContext::default());
        let items: Vec<&MenuItem> = unfocused.1.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::Command(Command::SplitPane {
                pane: None,
                axis: Axis::Horizontal,
                cwd: None
            })
        );

        let (ru_title, _ru) = build_menu(&kind, Lang::Ru, &ctx());
        assert_eq!(ru_title, "Рабочая область");
        assert_eq!(
            i18n::t(Lang::Ru, "menu.empty.new_floating"),
            "Новая плавающая панель"
        );
    }

    #[test]
    fn sidebar_menus_have_titles_hints_separators_and_settings() {
        let (title, entries) = build_menu(&MenuKind::SidebarEmpty, Lang::En, &ctx());
        assert_eq!(title, "Workspaces");
        assert_eq!(
            item_keys(&entries),
            vec![Some("Add workspace…"), None, Some("Settings")]
        );
        assert_eq!(
            hints(&entries),
            vec![Some("Ctrl+b w"), None, Some("Ctrl+b s")]
        );
        assert!(has_leading_settings(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::OpenDialog(DialogKind::NewWorkspace)
        );

        let (title, entries) = build_menu(
            &MenuKind::SidebarWorkspace { workspace: 4 },
            Lang::En,
            &ctx(),
        );
        assert_eq!(title, "Workspace");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Rename workspace…"),
                Some("Remove workspace"),
                None,
                Some("Settings"),
            ]
        );
        assert_eq!(hints(&entries), vec![None, None, None, Some("Ctrl+b s")]);
        assert!(has_leading_settings(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::OpenDialog(DialogKind::RenameWorkspace(4))
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::RemoveWorkspace { workspace: 4 })
        );
    }

    #[test]
    fn menus_are_localized_and_hints_use_the_configured_prefix() {
        let custom = MenuContext {
            focused_tiled: None,
            prefix_display: "Alt+Space".to_string(),
            has_startup_command: true,
        };
        let (_, entries) = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &custom);
        assert_eq!(hints(&entries)[0], Some("Alt+Space %"));
        assert_eq!(hints(&entries)[3], Some("Alt+Space f"));

        let en = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &ctx());
        let ru = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::Ru, &ctx());
        assert_eq!(en.0, "Pane");
        assert_eq!(ru.0, "Панель");
        let en_items: Vec<&MenuItem> = en.1.iter().filter_map(MenuEntry::as_item).collect();
        let ru_items: Vec<&MenuItem> = ru.1.iter().filter_map(MenuEntry::as_item).collect();
        for (en_item, ru_item) in en_items.iter().zip(ru_items.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
            if matches!(
                en_item.action,
                MenuAction::Command(Command::RestartPane { .. })
            ) {
                assert_eq!(ru_item.hint.as_deref(), Some("Ctrl/Shift — без команды"));
            } else {
                assert_eq!(en_item.hint, ru_item.hint);
            }
        }
        assert_eq!(ru_items[2].label, "Сделать плавающей");
        assert_eq!(ru_items[4].label, "Задать команду запуска…");
        assert_eq!(ru_items[5].label, "Перезапустить оболочку");
        assert_eq!(ru_items[4].action, en_items[4].action);
        assert_eq!(ru_items[5].action, en_items[5].action);
        assert_eq!(
            ru.1.last()
                .and_then(MenuEntry::as_item)
                .map(|i| i.label.as_str()),
            Some("Настройки")
        );

        // Titles for every kind in Russian.
        assert_eq!(
            build_menu(&MenuKind::TabsAdd, Lang::Ru, &ctx()).0,
            "Вкладки"
        );
        assert_eq!(
            build_menu(&MenuKind::SidebarEmpty, Lang::Ru, &ctx()).0,
            "Воркспейсы"
        );
        assert_eq!(
            build_menu(
                &MenuKind::SidebarWorkspace { workspace: 1 },
                Lang::Ru,
                &ctx()
            )
            .0,
            "Воркспейс"
        );
    }

    #[test]
    fn menu_size_accounts_for_title_hints_gap_and_borders() {
        // Pane border menu at prefix Ctrl+b: widest item is "Make floating" (13) + gap 2 +
        // "Ctrl+b f" (8) + 2 padding + 2 borders = 27 wide; 11 entries (8 items + 3 separators)
        // + 2 = 13 high when no startup command is configured.
        let (title, entries) = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::En,
            &MenuContext::default(),
        );
        let (w, h) = menu_size(&title, &entries);
        assert_eq!(entries.len(), 11);
        assert_eq!(h, 13);
        let widest = entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| {
                2 + display_width(&item.label)
                    + item.hint.as_ref().map_or(0, |hint| 2 + display_width(hint))
            })
            .max()
            .unwrap_or(0);
        assert_eq!(
            widest,
            2 + display_width("Make floating") + 2 + display_width("Ctrl+b f")
        );
        assert_eq!(w, u16::try_from(widest + 2).expect("width"));
        assert_eq!(h, entries.len() as u16 + 2);

        // A long title widens the menu: title + 4 content cells + 2 borders.
        let long_title = "An extremely long menu title";
        let (w, _) = menu_size(long_title, &entries);
        assert_eq!(
            w,
            u16::try_from(display_width(long_title) + 4 + 2).expect("width")
        );

        // Wide characters count by display width.
        let wide = vec![MenuEntry::Item(MenuItem {
            label: "日本語".to_string(),
            hint: None,
            action: MenuAction::Detach,
            enabled: true,
        })];
        let (w, h) = menu_size("T", &wide);
        assert_eq!(w, 6 + 2 + 2);
        assert_eq!(h, 3);

        // Empty menu still accounts for its title and borders.
        let (w, h) = menu_size("", &[]);
        assert_eq!((w, h), (6, 2));
    }

    #[test]
    fn item_hit_testing_ignores_separators_borders_and_padding() {
        let (title, entries) = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &ctx());
        let menu = MenuState::new(
            MenuKind::PaneBorder { pane: 3 },
            title,
            entries,
            Rect::new(10, 5, 25, 13),
        );
        // Border: x 10..35, y 5..18; interior x 11..34, y 6..17.
        assert_eq!(menu.item_at(11, 6), Some(0));
        assert_eq!(menu.item_at(33, 6), Some(0));
        assert_eq!(menu.item_at(11, 7), Some(1));
        // Row 8 is the first semantic separator; row 10 and row 15 are the others.
        assert_eq!(menu.item_at(11, 8), None);
        assert_eq!(menu.item_at(11, 9), Some(3));
        assert_eq!(menu.item_at(11, 10), None);
        assert_eq!(menu.item_at(11, 11), Some(5));
        assert_eq!(menu.item_at(11, 12), Some(6));
        assert_eq!(menu.item_at(11, 13), Some(7));
        assert_eq!(menu.item_at(11, 14), Some(8));
        assert_eq!(menu.item_at(11, 15), None);
        assert_eq!(menu.item_at(11, 16), Some(10));
        // Border cells and beyond the last entry are not items.
        assert_eq!(menu.item_at(10, 6), None);
        assert_eq!(menu.item_at(34, 6), None);
        assert_eq!(menu.item_at(11, 5), None);
        assert_eq!(menu.item_at(11, 17), None);
        assert!(!menu.is_inside(9, 6));
        assert!(!menu.is_inside(35, 6));
        assert!(!menu.is_inside(10, 4));
        assert!(!menu.is_inside(10, 18));
        assert!(menu.is_inside(10, 5));
        assert!(menu.is_inside(34, 16));
        assert_eq!(menu.item_rect(0), Rect::new(11, 6, 23, 1));
        assert_eq!(menu.item_rect(10), Rect::new(11, 16, 23, 1));
    }

    #[test]
    fn navigation_and_activation_skip_separators_and_disabled_items() {
        let entries = vec![
            MenuEntry::Item(MenuItem {
                label: "one".to_string(),
                hint: None,
                action: MenuAction::Detach,
                enabled: true,
            }),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem {
                label: "two".to_string(),
                hint: None,
                action: MenuAction::OpenSettings,
                enabled: false,
            }),
            MenuEntry::Item(MenuItem {
                label: "three".to_string(),
                hint: None,
                action: MenuAction::OpenSettings,
                enabled: true,
            }),
        ];
        let mut menu = MenuState::new(
            MenuKind::TabsAdd,
            "T".to_string(),
            entries,
            Rect::new(0, 0, 10, 6),
        );
        assert_eq!(menu.selected, 0);
        assert_eq!(menu.highlighted_entry(), 0);
        assert_eq!(menu.activate_selected(), Some(MenuAction::Detach));

        menu.move_selection(1);
        assert_eq!(menu.selected, 3, "separator and disabled item are skipped");
        // At the end: no wrap.
        menu.move_selection(1);
        assert_eq!(menu.selected, 3);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);

        // Hover wins over the keyboard selection; disabled entries never activate.
        menu.hover = Some(3);
        assert_eq!(menu.highlighted_entry(), 3);
        assert_eq!(menu.activate_selected(), Some(MenuAction::OpenSettings));
        menu.hover = Some(2);
        assert!(menu.activate_selected().is_none());
        menu.hover = Some(1);
        assert!(menu.activate_selected().is_none());
        assert!(menu.entry_action(1).is_none());
        assert!(menu.entry_action(2).is_none());
    }

    #[test]
    fn initial_selection_is_the_first_enabled_item() {
        let entries = vec![
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem {
                label: "disabled".to_string(),
                hint: None,
                action: MenuAction::Detach,
                enabled: false,
            }),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem {
                label: "enabled".to_string(),
                hint: None,
                action: MenuAction::OpenSettings,
                enabled: true,
            }),
        ];
        let menu = MenuState::new(
            MenuKind::Tab { tab: 1 },
            "T".to_string(),
            entries,
            Rect::new(0, 0, 10, 6),
        );
        assert_eq!(menu.selected, 3);
        assert_eq!(menu.activate_selected(), Some(MenuAction::OpenSettings));
    }
}
