//! Client-side context menus: contents, sizing and keyboard/mouse selection helpers.

use ratatui::layout::Rect;

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;
use crate::model::{Axis, Dir, PaneId, Pos, TabId, WorkspaceId};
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
    /// Close the client; with Control held also stop the server.
    Exit,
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
    /// Currently focused pane (tiled or floating), matching the target of prefix actions.
    pub focused_pane: Option<PaneId>,
    /// Focused pane when it is a tiled pane; used by the empty-workspace split actions.
    pub focused_tiled: Option<PaneId>,
    /// Nicely formatted configured prefix key (for example `Ctrl+b`).
    pub prefix_display: String,
    /// At least one pane targeted by the restart action has a saved command.
    pub has_startup_command: bool,
    /// Pane (tiled or floating) currently zoomed to fill the workspace, if any.
    pub zoomed_pane: Option<PaneId>,
    /// The pane menu's target can toggle zoom (its tab has more than one pane and it is visible).
    pub zoom_available: bool,
    /// Target floating pane is currently minimized (its menu offers Restore instead of Minimize).
    pub floating_minimized: bool,
    /// Control is currently held, switching modifier actions to their alternative labels.
    pub control_held: bool,
    /// The tab menu target has a tab to its left in the active workspace.
    pub tab_can_move_left: bool,
    /// The tab menu target has a tab to its right in the active workspace.
    pub tab_can_move_right: bool,
    /// The sidebar workspace menu target has a workspace above it.
    pub workspace_can_move_up: bool,
    /// The sidebar workspace menu target has a workspace below it.
    pub workspace_can_move_down: bool,
    /// The sidebar workspace menu target currently has at least one running session.
    pub workspace_has_running_sessions: bool,
}

impl Default for MenuContext {
    fn default() -> Self {
        MenuContext {
            focused_pane: None,
            focused_tiled: None,
            prefix_display: crate::input::prefix_display(super::app::DEFAULT_PREFIX),
            has_startup_command: false,
            zoomed_pane: None,
            zoom_available: false,
            floating_minimized: false,
            control_held: false,
            tab_can_move_left: false,
            tab_can_move_right: false,
            workspace_can_move_up: false,
            workspace_can_move_down: false,
            workspace_has_running_sessions: false,
        }
    }
}

/// Builds the localized title and entries of the menu for `kind`.
pub fn build_menu(kind: &MenuKind, lang: Lang, ctx: &MenuContext) -> (String, Vec<MenuEntry>) {
    let prefix = &ctx.prefix_display;
    let binding = |key: &str| Some(format!("{prefix} {key}"));
    let pane_binding = |key: &str, pane: PaneId| {
        (ctx.focused_pane == Some(pane)).then(|| format!("{prefix} {key}"))
    };
    let unfocused_binding = |key: &str| {
        ctx.focused_pane
            .is_none()
            .then(|| format!("{prefix} {key}"))
    };
    let item = |key: &'static str, hint: Option<String>, action: MenuAction| {
        MenuEntry::Item(MenuItem {
            label: i18n::t(lang, key).to_string(),
            hint,
            action,
            enabled: true,
        })
    };
    let enabled_item = |key: &'static str, action: MenuAction, enabled: bool| {
        MenuEntry::Item(MenuItem {
            label: i18n::t(lang, key).to_string(),
            hint: None,
            action,
            enabled,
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
    let control_hint = || Some(i18n::t(lang, "menu.control_click_hint").to_string());
    let restart_hint = || {
        ctx.has_startup_command
            .then(|| i18n::t(lang, "menu.control_click_hint").to_string())
    };
    let exit = || {
        MenuEntry::Item(MenuItem {
            label: i18n::t(
                lang,
                if ctx.control_held {
                    "menu.exit_stop_server"
                } else {
                    "menu.exit"
                },
            )
            .to_string(),
            hint: control_hint(),
            action: MenuAction::Exit,
            enabled: true,
        })
    };
    let separator = || MenuEntry::Separator;

    let pane_actions = |pane: &PaneId| {
        [
            item(
                if ctx.zoomed_pane == Some(*pane) {
                    "menu.pane.unzoom"
                } else {
                    "menu.pane.zoom"
                },
                if ctx.zoomed_pane == Some(*pane) || ctx.zoom_available {
                    pane_binding("z", *pane)
                } else {
                    None
                },
                MenuAction::Command(Command::ZoomPane { pane: *pane }),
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
                if ctx.control_held {
                    "menu.pane.restart_shell_without_command"
                } else {
                    "menu.pane.restart_shell"
                },
                restart_hint(),
                MenuAction::Command(Command::RestartPane {
                    pane: *pane,
                    skip_startup: false,
                }),
            ),
            item(
                "menu.pane.close",
                pane_binding("x", *pane),
                MenuAction::Command(Command::ClosePane { pane: *pane }),
            ),
            separator(),
            settings(),
            exit(),
        ]
    };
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
        MenuKind::PaneBorder { pane } => {
            let mut entries = vec![
                item(
                    "menu.pane.split_right",
                    pane_binding("%", *pane),
                    MenuAction::Command(Command::SplitPane {
                        pane: Some(*pane),
                        axis: Axis::Horizontal,
                        cwd: None,
                    }),
                ),
                item(
                    "menu.pane.split_down",
                    pane_binding("\"", *pane),
                    MenuAction::Command(Command::SplitPane {
                        pane: Some(*pane),
                        axis: Axis::Vertical,
                        cwd: None,
                    }),
                ),
                separator(),
                item(
                    "menu.pane.make_floating",
                    pane_binding("f", *pane),
                    MenuAction::Command(Command::MakeFloating {
                        pane: *pane,
                        at: None,
                    }),
                ),
            ];
            entries.extend(pane_actions(pane));
            entries
        }
        MenuKind::FloatingPane { pane } => {
            let mut entries = vec![
                item(
                    "menu.pane.tile_back",
                    pane_binding("f", *pane),
                    MenuAction::Command(Command::TileBack {
                        pane: *pane,
                        zone: None,
                    }),
                ),
                item(
                    if ctx.floating_minimized {
                        "menu.pane.restore"
                    } else {
                        "menu.pane.minimize"
                    },
                    pane_binding("m", *pane),
                    MenuAction::Command(Command::SetFloatingMinimized {
                        pane: *pane,
                        minimized: !ctx.floating_minimized,
                    }),
                ),
            ];
            entries.extend(pane_actions(pane));
            entries
        }
        MenuKind::Tab { tab } => vec![
            item(
                "menu.tab.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenameTab(*tab)),
            ),
            enabled_item(
                "menu.tab.move_left",
                MenuAction::Command(Command::MoveTab {
                    tab: *tab,
                    dir: Dir::Left,
                }),
                ctx.tab_can_move_left,
            ),
            enabled_item(
                "menu.tab.move_right",
                MenuAction::Command(Command::MoveTab {
                    tab: *tab,
                    dir: Dir::Right,
                }),
                ctx.tab_can_move_right,
            ),
            item(
                if ctx.control_held {
                    "menu.tab.restart_all_without_command"
                } else {
                    "menu.tab.restart_all"
                },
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
            exit(),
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
                unfocused_binding("f"),
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: None,
                    cwd: None,
                }),
            ),
            separator(),
            settings(),
            exit(),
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
                unfocused_binding("f"),
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: Some(*at),
                    cwd: None,
                }),
            ),
            separator(),
            settings(),
            exit(),
        ],
        MenuKind::SidebarEmpty => vec![
            item(
                "menu.sidebar.add",
                binding("w"),
                MenuAction::OpenDialog(DialogKind::NewWorkspace),
            ),
            separator(),
            settings(),
            exit(),
        ],
        MenuKind::SidebarWorkspace { workspace } => vec![
            item(
                "menu.sidebar.rename",
                None,
                MenuAction::OpenDialog(DialogKind::RenameWorkspace(*workspace)),
            ),
            enabled_item(
                "menu.sidebar.move_up",
                MenuAction::Command(Command::MoveWorkspace {
                    workspace: *workspace,
                    dir: Dir::Up,
                }),
                ctx.workspace_can_move_up,
            ),
            enabled_item(
                "menu.sidebar.move_down",
                MenuAction::Command(Command::MoveWorkspace {
                    workspace: *workspace,
                    dir: Dir::Down,
                }),
                ctx.workspace_can_move_down,
            ),
            enabled_item(
                "menu.sidebar.stop_sessions",
                MenuAction::Command(Command::StopWorkspaceSessions {
                    workspace: *workspace,
                }),
                ctx.workspace_has_running_sessions,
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
            exit(),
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
            focused_pane: Some(5),
            focused_tiled: Some(5),
            has_startup_command: true,
            zoomed_pane: None,
            zoom_available: true,
            floating_minimized: false,
            control_held: false,
            tab_can_move_left: true,
            tab_can_move_right: true,
            workspace_can_move_up: true,
            workspace_can_move_down: true,
            workspace_has_running_sessions: true,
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

    fn has_trailing_app_items(entries: &[MenuEntry]) -> bool {
        let Some(settings) = entries.len().checked_sub(2).and_then(|i| entries.get(i)) else {
            return false;
        };
        let Some(exit) = entries.last() else {
            return false;
        };
        matches!(
            settings,
            MenuEntry::Item(item) if item.action == MenuAction::OpenSettings
                && item.label == i18n::t(Lang::En, "menu.settings")
                && item.hint.as_deref() == Some("Ctrl+b s")
                && item.enabled
        ) && matches!(
            exit,
            MenuEntry::Item(item) if item.action == MenuAction::Exit
                && item.label == i18n::t(Lang::En, "menu.exit")
                && item.hint.as_deref() == Some("Ctrl+Click")
                && item.enabled
        )
    }

    #[test]
    fn both_pane_menus_share_actions_including_control_labels_and_bindings() {
        for control_held in [false, true] {
            for focused_pane in [None, Some(7)] {
                let context = MenuContext {
                    control_held,
                    focused_pane,
                    has_startup_command: true,
                    ..ctx()
                };
                let (_, tiled) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &context);
                let (_, floating) =
                    build_menu(&MenuKind::FloatingPane { pane: 7 }, Lang::En, &context);
                assert_eq!(&tiled[4..], &floating[2..]);
                let restart = tiled[8].as_item().unwrap();
                let key = if control_held {
                    "menu.pane.restart_shell_without_command"
                } else {
                    "menu.pane.restart_shell"
                };
                assert_eq!(restart.label, i18n::t(Lang::En, key));
                assert!(restart.enabled);
                assert_eq!(
                    restart.action,
                    MenuAction::Command(Command::RestartPane {
                        pane: 7,
                        skip_startup: false
                    })
                );
            }
        }
    }

    #[test]
    fn pane_menu_has_grouped_items_shortcuts_and_settings() {
        let focused = MenuContext {
            focused_pane: Some(7),
            focused_tiled: Some(7),
            ..ctx()
        };
        let (title, entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &focused);
        assert_eq!(title, "Pane");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Split right"),
                Some("Split down"),
                None,
                Some("Make floating"),
                Some("Zoom pane"),
                None,
                Some("Rename…"),
                Some("Set startup command…"),
                Some("Restart shell"),
                Some("Close pane"),
                None,
                Some("Settings"),
                Some("Exit"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b %"),
                Some("Ctrl+b \""),
                None,
                Some("Ctrl+b f"),
                Some("Ctrl+b z"),
                None,
                None,
                None,
                Some("Ctrl+Click"),
                Some("Ctrl+b x"),
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
        assert!(has_trailing_app_items(&entries));
        let actions: Vec<&MenuAction> = entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .map(|item| &item.action)
            .collect();
        assert_eq!(actions.len(), 10);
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
            &MenuAction::Command(Command::ZoomPane { pane: 7 })
        );
        assert_eq!(
            actions[4],
            &MenuAction::OpenDialog(DialogKind::RenamePane(7))
        );
        assert_eq!(
            actions[5],
            &MenuAction::OpenDialog(DialogKind::StartupCommand(7))
        );
        assert_eq!(
            actions[6],
            &MenuAction::Command(Command::RestartPane {
                pane: 7,
                skip_startup: false
            })
        );
        assert_eq!(
            actions[7],
            &MenuAction::Command(Command::ClosePane { pane: 7 })
        );
        assert_eq!(actions[8], &MenuAction::OpenSettings);
        assert_eq!(actions[9], &MenuAction::Exit);
        // The restart hint is localized along with the action.
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(items[3].label, i18n::t(Lang::En, "menu.pane.zoom"));
        assert_eq!(
            items[5].label,
            i18n::t(Lang::En, "menu.pane.set_startup_command")
        );
        assert_eq!(items[6].label, i18n::t(Lang::En, "menu.pane.restart_shell"));
        assert_eq!(items[5].hint, None);
        assert_eq!(items[6].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(items[9].label, "Exit");
        assert_eq!(items[9].hint.as_deref(), Some("Ctrl+Click"));
        let (_, ru_entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::Ru, &focused);
        let ru_items: Vec<&MenuItem> = ru_entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(ru_items[3].label, "Зумировать панель");
        assert_eq!(ru_items[5].label, "Задать команду запуска…");
        assert_eq!(ru_items[6].label, "Перезапустить оболочку");
        assert_eq!(ru_items[5].hint, None);
        assert_eq!(ru_items[6].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(ru_items[9].label, "Выйти");
        assert_eq!(ru_items[5].action, items[5].action);
        assert_eq!(ru_items[6].action, items[6].action);

        // A zoomed pane's menu swaps in the unzoom action.
        let zoomed = MenuContext {
            zoomed_pane: Some(7),
            ..focused.clone()
        };
        let (_, zoomed_entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &zoomed);
        let zoomed_items: Vec<&MenuItem> = zoomed_entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .collect();
        assert_eq!(zoomed_items[3].label, "Unzoom pane");
        assert_eq!(
            zoomed_items[3].action,
            MenuAction::Command(Command::ZoomPane { pane: 7 })
        );

        // Holding Control changes the restart and exit labels without changing actions/order.
        let held = MenuContext {
            control_held: true,
            ..focused.clone()
        };
        let (_, held_entries) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &held);
        let held_items: Vec<&MenuItem> =
            held_entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(held_items[6].label, "Restart shell without command");
        assert_eq!(held_items[6].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(held_items[9].label, "Exit and stop server");
        assert_eq!(held_items[9].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(held_items[6].action, items[6].action);
        assert_eq!(held_items[9].action, MenuAction::Exit);
        let (_, held_ru) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::Ru, &held);
        let held_ru_items: Vec<&MenuItem> = held_ru.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(held_ru_items[6].label, "Перезапустить оболочку без команды");
        assert_eq!(held_ru_items[9].label, "Выйти и остановить сервер");

        // A single-pane tab cannot zoom, so its focused pane menu omits the zoom shortcut hint.
        let no_zoom = MenuContext {
            zoom_available: false,
            ..focused.clone()
        };
        let (_, no_zoom_entries) =
            build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &no_zoom);
        assert_eq!(hints(&no_zoom_entries)[4], None);

        // A menu opened for an unfocused pane must not advertise pane shortcuts that would act
        // on the focused pane instead. Settings and modifier hints remain valid.
        let (_, unfocused) = build_menu(&MenuKind::PaneBorder { pane: 7 }, Lang::En, &ctx());
        assert_eq!(
            hints(&unfocused),
            vec![
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("Ctrl+Click"),
                None,
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
    }

    #[test]
    fn floating_pane_menu_is_grouped_and_localized() {
        let focused = MenuContext {
            focused_pane: Some(4),
            focused_tiled: None,
            ..ctx()
        };
        let (title, entries) = build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::En, &focused);
        assert_eq!(title, "Floating pane");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Tile back"),
                Some("Minimize"),
                Some("Zoom pane"),
                None,
                Some("Rename…"),
                Some("Set startup command…"),
                Some("Restart shell"),
                Some("Close pane"),
                None,
                Some("Settings"),
                Some("Exit"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b f"),
                Some("Ctrl+b m"),
                Some("Ctrl+b z"),
                None,
                None,
                None,
                Some("Ctrl+Click"),
                Some("Ctrl+b x"),
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
        assert!(has_trailing_app_items(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::SetFloatingMinimized {
                pane: 4,
                minimized: true
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::ZoomPane { pane: 4 })
        );
        assert_eq!(
            items[4].action,
            MenuAction::OpenDialog(DialogKind::StartupCommand(4))
        );
        assert_eq!(
            items[5].action,
            MenuAction::Command(Command::RestartPane {
                pane: 4,
                skip_startup: false
            })
        );
        assert_eq!(items[4].hint, None);
        assert_eq!(items[5].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(items[8].label, "Exit");

        // A zoomed floating pane swaps in the unzoom action.
        let zoomed = MenuContext {
            zoomed_pane: Some(4),
            ..focused.clone()
        };
        let (_, zoomed_entries) =
            build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::En, &zoomed);
        let zoomed_items: Vec<&MenuItem> = zoomed_entries
            .iter()
            .filter_map(MenuEntry::as_item)
            .collect();
        assert_eq!(zoomed_items[2].label, "Unzoom pane");
        assert_eq!(
            zoomed_items[2].action,
            MenuAction::Command(Command::ZoomPane { pane: 4 })
        );

        // A minimized floating pane cannot zoom, so its menu omits the zoom shortcut hint.
        let no_zoom = MenuContext {
            zoom_available: false,
            ..focused.clone()
        };
        let (_, no_zoom_entries) =
            build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::En, &no_zoom);
        assert_eq!(hints(&no_zoom_entries)[2], None);

        let (ru_title, ru) = build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::Ru, &focused);
        assert_eq!(ru_title, "Плавающая панель");
        let en_items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        let ru_items: Vec<&MenuItem> = ru.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(en_items.len(), ru_items.len());
        for (en_item, ru_item) in en_items.iter().zip(ru_items.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
            assert_eq!(en_item.hint, ru_item.hint);
        }
        assert_eq!(ru_items[0].label, "Вернуть в тайлинг");
        assert_eq!(ru_items[1].label, "Свернуть");
        assert_eq!(ru_items[2].label, "Зумировать панель");
        assert_eq!(ru_items[4].label, "Задать команду запуска…");
        assert_eq!(ru_items[5].label, "Перезапустить оболочку");
        assert_eq!(ru_items[6].label, "Закрыть панель");

        // A minimized floating pane's menu offers Restore instead of Minimize.
        let minimized = MenuContext {
            floating_minimized: true,
            ..ctx()
        };
        let (_, restored) = build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::En, &minimized);
        let restored_items: Vec<&MenuItem> =
            restored.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(restored_items[1].label, "Restore");
        assert_eq!(restored_items[1].hint, None);
        assert_eq!(restored_items[2].label, "Zoom pane");
        // A minimized chip opened without focusing its pane hides shortcuts that target the
        // focused pane (`prefix f` tiles the focused floating pane, not this chip).
        assert_eq!(restored_items[0].hint, None);
        assert_eq!(restored_items[2].hint, None);
        assert_eq!(restored_items[6].hint, None);
        assert_eq!(restored_items[7].hint.as_deref(), Some("Ctrl+b s"));
        assert_eq!(restored_items[8].hint.as_deref(), Some("Ctrl+Click"));
        assert_eq!(
            restored_items[1].action,
            MenuAction::Command(Command::SetFloatingMinimized {
                pane: 4,
                minimized: false
            })
        );
        let (_, ru_restored) =
            build_menu(&MenuKind::FloatingPane { pane: 4 }, Lang::Ru, &minimized);
        let ru_restored_items: Vec<&MenuItem> =
            ru_restored.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(ru_restored_items[1].label, "Восстановить");
        assert_eq!(ru_restored_items[1].hint, None);
        assert_eq!(ru_restored_items[2].label, "Зумировать панель");

        // A focused minimized floating pane advertises `prefix m` on Restore as well.
        let focused_minimized = MenuContext {
            focused_pane: Some(4),
            floating_minimized: true,
            ..ctx()
        };
        let (_, focused_restored) = build_menu(
            &MenuKind::FloatingPane { pane: 4 },
            Lang::En,
            &focused_minimized,
        );
        let focused_restored_items: Vec<&MenuItem> = focused_restored
            .iter()
            .filter_map(MenuEntry::as_item)
            .collect();
        assert_eq!(focused_restored_items[1].label, "Restore");
        assert_eq!(focused_restored_items[1].hint.as_deref(), Some("Ctrl+b m"));
        assert_eq!(
            focused_restored_items[1].action,
            MenuAction::Command(Command::SetFloatingMinimized {
                pane: 4,
                minimized: false
            })
        );
        let (_, ru_focused_restored) = build_menu(
            &MenuKind::FloatingPane { pane: 4 },
            Lang::Ru,
            &focused_minimized,
        );
        let ru_focused_items: Vec<&MenuItem> = ru_focused_restored
            .iter()
            .filter_map(MenuEntry::as_item)
            .collect();
        assert_eq!(ru_focused_items[1].label, "Восстановить");
        assert_eq!(ru_focused_items[1].hint.as_deref(), Some("Ctrl+b m"));
    }

    #[test]
    fn tab_and_tabs_menus_have_titles_separators_and_settings() {
        let (title, entries) = build_menu(&MenuKind::Tab { tab: 9 }, Lang::En, &ctx());
        assert_eq!(title, "Tab");
        assert_eq!(
            item_keys(&entries),
            vec![
                Some("Rename tab…"),
                Some("Move left"),
                Some("Move right"),
                Some("Restart all"),
                Some("Close tab"),
                None,
                Some("Settings"),
                Some("Exit"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                None,
                None,
                None,
                Some("Ctrl+Click"),
                None,
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
        assert!(has_trailing_app_items(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::OpenDialog(DialogKind::RenameTab(9))
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::MoveTab {
                tab: 9,
                dir: Dir::Left
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::MoveTab {
                tab: 9,
                dir: Dir::Right
            })
        );
        assert!(items[1].enabled && items[2].enabled);
        assert_eq!(
            items[3].action,
            MenuAction::Command(Command::RestartTab {
                tab: 9,
                skip_startup: false
            })
        );
        assert_eq!(
            items[4].action,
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
                    Some("Settings"),
                    Some("Exit"),
                ]
            );
            assert_eq!(
                hints(&entries),
                vec![
                    Some("Ctrl+b c"),
                    None,
                    None,
                    Some("Ctrl+b s"),
                    Some("Ctrl+Click"),
                ]
            );
            assert!(has_trailing_app_items(&entries));

            // New floating pane is `prefix f` only while no pane is focused; otherwise the
            // prefix toggles the focused pane itself.
            let unfocused = MenuContext {
                focused_pane: None,
                focused_tiled: None,
                ..ctx()
            };
            let (_, entries) = build_menu(&kind, Lang::En, &unfocused);
            assert_eq!(hints(&entries)[1], Some("Ctrl+b f"));
        }
        let (ru_title, ru) = build_menu(&MenuKind::Tab { tab: 1 }, Lang::Ru, &ctx());
        assert_eq!(ru_title, "Вкладка");
        assert_eq!(i18n::t(Lang::Ru, "menu.tabs.new_tab"), "Новая вкладка");
        assert_eq!(item_keys(&ru)[1], Some("Переместить влево"));
        assert_eq!(item_keys(&ru)[2], Some("Переместить вправо"));
        assert_eq!(item_keys(&ru)[3], Some("Перезапустить все"));
        assert_eq!(item_keys(&ru)[6], Some("Настройки"));
        assert_eq!(item_keys(&ru)[7], Some("Выйти"));
        let held = MenuContext {
            control_held: true,
            ..ctx()
        };
        let (_, held) = build_menu(&MenuKind::Tab { tab: 9 }, Lang::En, &held);
        assert_eq!(item_keys(&held)[3], Some("Restart all without command"));
        assert_eq!(item_keys(&held)[7], Some("Exit and stop server"));
    }

    #[test]
    fn move_items_disable_at_boundaries_without_changing_actions() {
        let kind = MenuKind::Tab { tab: 9 };
        let boundary = MenuContext {
            tab_can_move_left: false,
            tab_can_move_right: false,
            ..ctx()
        };
        let (title, entries) = build_menu(&kind, Lang::En, &boundary);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert!(!items[1].enabled && !items[2].enabled);
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::MoveTab {
                tab: 9,
                dir: Dir::Left
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::MoveTab {
                tab: 9,
                dir: Dir::Right
            })
        );
        let mut menu = MenuState::new(kind, title, entries, Rect::new(0, 0, 30, 10));
        assert_eq!(menu.selected, 0);
        assert!(menu.entry_action(1).is_none());
        assert!(menu.entry_action(2).is_none());
        menu.hover = Some(1);
        assert!(menu.activate_selected().is_none());
        menu.hover = None;
        menu.move_selection(1);
        assert_eq!(menu.selected, 3, "disabled move items are skipped");
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);

        let first = MenuContext {
            tab_can_move_left: false,
            tab_can_move_right: true,
            ..ctx()
        };
        let (_, entries) = build_menu(&kind, Lang::En, &first);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert!(!items[1].enabled && items[2].enabled);

        let workspace_kind = MenuKind::SidebarWorkspace { workspace: 4 };
        let boundary = MenuContext {
            workspace_can_move_up: false,
            workspace_can_move_down: false,
            ..ctx()
        };
        let (title, entries) = build_menu(&workspace_kind, Lang::En, &boundary);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert!(!items[1].enabled && !items[2].enabled);
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::MoveWorkspace {
                workspace: 4,
                dir: Dir::Up
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::MoveWorkspace {
                workspace: 4,
                dir: Dir::Down
            })
        );
        let mut menu = MenuState::new(workspace_kind, title, entries, Rect::new(0, 0, 30, 10));
        assert!(menu.entry_action(1).is_none());
        assert!(menu.entry_action(2).is_none());
        menu.move_selection(1);
        assert_eq!(menu.selected, 3, "disabled move items are skipped");

        let last = MenuContext {
            workspace_can_move_up: true,
            workspace_can_move_down: false,
            ..ctx()
        };
        let (_, entries) = build_menu(&workspace_kind, Lang::En, &last);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert!(items[1].enabled && !items[2].enabled);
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
                Some("Exit"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                Some("Ctrl+b %"),
                Some("Ctrl+b \""),
                None,
                None,
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
        assert!(has_trailing_app_items(&entries));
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
        // With no focused pane, `prefix f` creates a new floating pane just like this menu item.
        assert_eq!(
            unfocused.1[3]
                .as_item()
                .and_then(|item| item.hint.as_deref()),
            Some("Ctrl+b f")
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
            vec![Some("Add workspace…"), None, Some("Settings"), Some("Exit")]
        );
        assert_eq!(
            hints(&entries),
            vec![Some("Ctrl+b w"), None, Some("Ctrl+b s"), Some("Ctrl+Click"),]
        );
        assert!(has_trailing_app_items(&entries));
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
                Some("Move up"),
                Some("Move down"),
                Some("Stop all sessions"),
                Some("Remove workspace"),
                None,
                Some("Settings"),
                Some("Exit"),
            ]
        );
        assert_eq!(
            hints(&entries),
            vec![
                None,
                None,
                None,
                None,
                None,
                None,
                Some("Ctrl+b s"),
                Some("Ctrl+Click"),
            ]
        );
        let (menu_w, menu_h) = menu_size(&title, &entries);
        assert!(menu_w <= 80 && menu_h <= 24, "menu must fit 80x24");
        assert!(has_trailing_app_items(&entries));
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        assert_eq!(
            items[0].action,
            MenuAction::OpenDialog(DialogKind::RenameWorkspace(4))
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::MoveWorkspace {
                workspace: 4,
                dir: Dir::Up
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::MoveWorkspace {
                workspace: 4,
                dir: Dir::Down
            })
        );
        assert!(items[1].enabled && items[2].enabled);
        assert_eq!(
            items[3].action,
            MenuAction::Command(Command::StopWorkspaceSessions { workspace: 4 })
        );
        assert!(items[3].enabled);
        assert_eq!(
            items[4].action,
            MenuAction::Command(Command::RemoveWorkspace { workspace: 4 })
        );

        let (ru_title, ru) = build_menu(
            &MenuKind::SidebarWorkspace { workspace: 4 },
            Lang::Ru,
            &ctx(),
        );
        assert_eq!(ru_title, "Воркспейс");
        assert_eq!(item_keys(&ru)[1], Some("Переместить вверх"));
        assert_eq!(item_keys(&ru)[2], Some("Переместить вниз"));
        assert_eq!(item_keys(&ru)[3], Some("Остановить все сессии"));
        assert_eq!(item_keys(&ru)[4], Some("Удалить воркспейс"));
    }

    #[test]
    fn workspace_menu_stop_sessions_item_tracks_running_state() {
        let kind = MenuKind::SidebarWorkspace { workspace: 4 };
        let idle = MenuContext {
            workspace_has_running_sessions: false,
            ..ctx()
        };
        let (title, entries) = build_menu(&kind, Lang::En, &idle);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        let stop_index = items
            .iter()
            .position(|item| {
                item.action == MenuAction::Command(Command::StopWorkspaceSessions { workspace: 4 })
            })
            .expect("stop sessions item");
        assert_eq!(stop_index, 3);
        let stop = items[stop_index];
        assert_eq!(stop.label, "Stop all sessions");
        assert_eq!(stop.hint, None);
        assert!(!stop.enabled);
        let mut menu = MenuState::new(kind, title, entries, Rect::new(0, 0, 30, 12));
        assert!(menu.entry_action(stop_index).is_none());
        menu.move_selection(1);
        menu.move_selection(1);
        assert_eq!(menu.selected, 2);
        menu.move_selection(1);
        assert_eq!(
            menu.selected, 4,
            "disabled stop item is skipped like disabled move items"
        );

        let running = MenuContext {
            workspace_has_running_sessions: true,
            ..ctx()
        };
        let (title, entries) = build_menu(&kind, Lang::En, &running);
        let items: Vec<&MenuItem> = entries.iter().filter_map(MenuEntry::as_item).collect();
        let stop_index = items
            .iter()
            .position(|item| {
                item.action == MenuAction::Command(Command::StopWorkspaceSessions { workspace: 4 })
            })
            .expect("stop sessions item");
        let stop = items[stop_index];
        assert_eq!(stop.label, "Stop all sessions");
        assert_eq!(stop.hint, None);
        assert!(stop.enabled);
        let menu = MenuState::new(kind, title, entries, Rect::new(0, 0, 30, 12));
        assert_eq!(
            menu.entry_action(stop_index),
            Some(MenuAction::Command(Command::StopWorkspaceSessions {
                workspace: 4
            }))
        );

        let (_, ru_entries) = build_menu(&kind, Lang::Ru, &running);
        let ru_items: Vec<&MenuItem> = ru_entries.iter().filter_map(MenuEntry::as_item).collect();
        let ru_stop = ru_items[stop_index];
        assert_eq!(ru_stop.label, "Остановить все сессии");
        assert_eq!(ru_stop.hint, None);
        assert_eq!(
            ru_stop.action,
            MenuAction::Command(Command::StopWorkspaceSessions { workspace: 4 })
        );
        assert!(ru_stop.enabled);
    }

    #[test]
    fn menus_are_localized_and_hints_use_the_configured_prefix() {
        let custom = MenuContext {
            focused_pane: Some(3),
            focused_tiled: Some(3),
            prefix_display: "Alt+Space".to_string(),
            has_startup_command: true,
            zoom_available: true,
            ..MenuContext::default()
        };
        let (_, entries) = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &custom);
        assert_eq!(hints(&entries)[0], Some("Alt+Space %"));
        assert_eq!(hints(&entries)[3], Some("Alt+Space f"));
        assert_eq!(hints(&entries)[4], Some("Alt+Space z"));

        let en = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &ctx());
        let ru = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::Ru, &ctx());
        assert_eq!(en.0, "Pane");
        assert_eq!(ru.0, "Панель");
        let en_items: Vec<&MenuItem> = en.1.iter().filter_map(MenuEntry::as_item).collect();
        let ru_items: Vec<&MenuItem> = ru.1.iter().filter_map(MenuEntry::as_item).collect();
        for (en_item, ru_item) in en_items.iter().zip(ru_items.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
            assert_eq!(en_item.hint, ru_item.hint);
        }
        assert_eq!(ru_items[2].label, "Сделать плавающей");
        assert_eq!(ru_items[3].label, "Зумировать панель");
        assert_eq!(ru_items[5].label, "Задать команду запуска…");
        assert_eq!(ru_items[6].label, "Перезапустить оболочку");
        assert_eq!(ru_items[5].action, en_items[5].action);
        assert_eq!(ru_items[6].action, en_items[6].action);
        assert_eq!(
            ru.1.last()
                .and_then(MenuEntry::as_item)
                .map(|i| i.label.as_str()),
            Some("Выйти")
        );
        assert_eq!(
            ru.1.iter()
                .filter_map(MenuEntry::as_item)
                .nth(ru_items.len() - 2)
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
        // "Ctrl+b f" (8) + 2 padding + 2 borders = 27 wide; 13 entries (10 items + 3 separators)
        // + 2 = 15 high when no startup command is configured.
        let focused = MenuContext {
            focused_pane: Some(3),
            focused_tiled: Some(3),
            zoom_available: true,
            ..MenuContext::default()
        };
        let (title, entries) = build_menu(&MenuKind::PaneBorder { pane: 3 }, Lang::En, &focused);
        let (w, h) = menu_size(&title, &entries);
        assert_eq!(entries.len(), 13);
        assert_eq!(h, 15);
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
            action: MenuAction::Exit,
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
            Rect::new(10, 5, 25, 15),
        );
        // Border: x 10..35, y 5..20; interior x 11..34, y 6..19.
        assert_eq!(menu.item_at(11, 6), Some(0));
        assert_eq!(menu.item_at(33, 6), Some(0));
        assert_eq!(menu.item_at(11, 7), Some(1));
        // Row 8 is the first semantic separator; rows 11 and 16 are the others.
        assert_eq!(menu.item_at(11, 8), None);
        assert_eq!(menu.item_at(11, 9), Some(3));
        assert_eq!(menu.item_at(11, 10), Some(4));
        assert_eq!(menu.item_at(11, 11), None);
        assert_eq!(menu.item_at(11, 12), Some(6));
        assert_eq!(menu.item_at(11, 13), Some(7));
        assert_eq!(menu.item_at(11, 14), Some(8));
        assert_eq!(menu.item_at(11, 15), Some(9));
        assert_eq!(menu.item_at(11, 16), None);
        assert_eq!(menu.item_at(11, 17), Some(11));
        assert_eq!(menu.item_at(11, 18), Some(12));
        // Border cells and beyond the last entry are not items.
        assert_eq!(menu.item_at(10, 6), None);
        assert_eq!(menu.item_at(34, 6), None);
        assert_eq!(menu.item_at(11, 5), None);
        assert_eq!(menu.item_at(11, 19), None);
        assert!(!menu.is_inside(9, 6));
        assert!(!menu.is_inside(35, 6));
        assert!(!menu.is_inside(10, 4));
        assert!(!menu.is_inside(10, 20));
        assert!(menu.is_inside(10, 5));
        assert!(menu.is_inside(34, 18));
        assert_eq!(menu.item_rect(0), Rect::new(11, 6, 23, 1));
        assert_eq!(menu.item_rect(12), Rect::new(11, 18, 23, 1));
    }

    #[test]
    fn navigation_and_activation_skip_separators_and_disabled_items() {
        let entries = vec![
            MenuEntry::Item(MenuItem {
                label: "one".to_string(),
                hint: None,
                action: MenuAction::Exit,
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
        assert_eq!(menu.activate_selected(), Some(MenuAction::Exit));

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
                action: MenuAction::Exit,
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
