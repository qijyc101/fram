//! Client-side context menus: contents, sizing and keyboard/mouse selection helpers.

use ratatui::layout::Rect;

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;
use crate::model::{Axis, PaneId, Pos, TabId, WorkspaceId};
use crate::protocol::Command;

/// Dialog opened from a menu item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    NewWorkspace,
    RenameWorkspace(WorkspaceId),
    RenameTab(TabId),
    RenamePane(PaneId),
}

/// What activating a menu item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    Command(Command),
    OpenDialog(DialogKind),
    /// Reads the OS clipboard and pastes into `pane`.
    Paste {
        pane: PaneId,
    },
    Detach,
}

/// Context a menu was opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    PaneBorder {
        pane: PaneId,
    },
    /// Context menu of the terminal content inside a pane (opened when the event is local:
    /// mouse reporting is off or Alt is held).
    PaneContent {
        pane: PaneId,
    },
    FloatingPane {
        pane: PaneId,
    },
    Tab {
        tab: TabId,
    },
    TabsAdd,
    TabBarEmpty,
    WorkspaceEmpty {
        at: Pos,
    },
    SidebarEmpty,
    SidebarWorkspace {
        workspace: WorkspaceId,
    },
}

/// One row of a context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    pub action: MenuAction,
    pub enabled: bool,
}

/// Extra application state needed to build menu items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuContext {
    /// Focused pane when it is a tiled pane; used by the empty-workspace split actions.
    pub focused_tiled: Option<PaneId>,
    /// Whether the pane of a content menu currently has a non-empty selection.
    pub has_selection: bool,
}

/// Builds the localized items of the menu for `kind`.
pub fn build_menu(kind: &MenuKind, lang: Lang, ctx: &MenuContext) -> Vec<MenuItem> {
    let item = |key: &'static str, action: MenuAction| MenuItem {
        label: i18n::t(lang, key).to_string(),
        action,
        enabled: true,
    };

    match kind {
        MenuKind::PaneBorder { pane } => vec![
            item(
                "menu.pane.split_right",
                MenuAction::Command(Command::SplitPane {
                    pane: Some(*pane),
                    axis: Axis::Horizontal,
                    cwd: None,
                }),
            ),
            item(
                "menu.pane.split_down",
                MenuAction::Command(Command::SplitPane {
                    pane: Some(*pane),
                    axis: Axis::Vertical,
                    cwd: None,
                }),
            ),
            item(
                "menu.pane.make_floating",
                MenuAction::Command(Command::MakeFloating {
                    pane: *pane,
                    at: None,
                }),
            ),
            item(
                "menu.pane.rename",
                MenuAction::OpenDialog(DialogKind::RenamePane(*pane)),
            ),
            item(
                "menu.pane.close",
                MenuAction::Command(Command::ClosePane { pane: *pane }),
            ),
        ],
        MenuKind::PaneContent { pane } => vec![
            MenuItem {
                label: i18n::t(lang, "menu.content.copy").to_string(),
                action: MenuAction::Command(Command::CopySelection { pane: *pane }),
                enabled: ctx.has_selection,
            },
            item("menu.content.paste", MenuAction::Paste { pane: *pane }),
        ],
        MenuKind::FloatingPane { pane } => vec![
            item(
                "menu.pane.tile_back",
                MenuAction::Command(Command::TileBack {
                    pane: *pane,
                    zone: None,
                }),
            ),
            item(
                "menu.pane.rename",
                MenuAction::OpenDialog(DialogKind::RenamePane(*pane)),
            ),
            item(
                "menu.pane.close",
                MenuAction::Command(Command::ClosePane { pane: *pane }),
            ),
        ],
        MenuKind::Tab { tab } => vec![
            item(
                "menu.tab.rename",
                MenuAction::OpenDialog(DialogKind::RenameTab(*tab)),
            ),
            item(
                "menu.tab.close",
                MenuAction::Command(Command::CloseTab { tab: *tab }),
            ),
        ],
        MenuKind::TabsAdd | MenuKind::TabBarEmpty => vec![
            item(
                "menu.tabs.new_tab",
                MenuAction::Command(Command::NewTab {
                    workspace: None,
                    cwd: None,
                }),
            ),
            item(
                "menu.tabs.new_floating",
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: None,
                    cwd: None,
                }),
            ),
        ],
        MenuKind::WorkspaceEmpty { at } => vec![
            item(
                "menu.empty.new_split_right",
                MenuAction::Command(Command::SplitPane {
                    pane: ctx.focused_tiled,
                    axis: Axis::Horizontal,
                    cwd: None,
                }),
            ),
            item(
                "menu.empty.new_split_down",
                MenuAction::Command(Command::SplitPane {
                    pane: ctx.focused_tiled,
                    axis: Axis::Vertical,
                    cwd: None,
                }),
            ),
            item(
                "menu.empty.new_floating",
                MenuAction::Command(Command::NewFloating {
                    workspace: None,
                    at: Some(*at),
                    cwd: None,
                }),
            ),
        ],
        MenuKind::SidebarEmpty => vec![item(
            "menu.sidebar.add",
            MenuAction::OpenDialog(DialogKind::NewWorkspace),
        )],
        MenuKind::SidebarWorkspace { workspace } => vec![
            item(
                "menu.sidebar.rename",
                MenuAction::OpenDialog(DialogKind::RenameWorkspace(*workspace)),
            ),
            item(
                "menu.sidebar.remove",
                MenuAction::Command(Command::RemoveWorkspace {
                    workspace: *workspace,
                }),
            ),
        ],
    }
}

/// Size of the menu box: widest label plus border and padding, item count plus border.
pub fn menu_size(items: &[MenuItem]) -> (u16, u16) {
    let max_label = items
        .iter()
        .map(|item| display_width(&item.label))
        .max()
        .unwrap_or(0);
    let width = u16::try_from(max_label.saturating_add(4))
        .unwrap_or(u16::MAX)
        .max(4);
    let height = items.len().saturating_add(2).try_into().unwrap_or(u16::MAX);
    (width, height)
}

/// An open context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuState {
    pub kind: MenuKind,
    pub items: Vec<MenuItem>,
    pub rect: Rect,
    pub selected: usize,
    pub hover: Option<usize>,
}

impl MenuState {
    pub fn new(kind: MenuKind, items: Vec<MenuItem>, rect: Rect) -> MenuState {
        let selected = items.iter().position(|item| item.enabled).unwrap_or(0);
        MenuState {
            kind,
            items,
            rect,
            selected,
            hover: None,
        }
    }

    /// Index of the highlighted item (hover wins over keyboard selection).
    pub fn highlighted(&self) -> usize {
        self.hover.unwrap_or(self.selected)
    }

    /// Interior rectangle of item `index` (clickable width, one row high).
    pub fn item_rect(&self, index: usize) -> Rect {
        Rect::new(
            self.rect.x.saturating_add(1),
            self.rect.y.saturating_add(1).saturating_add(index as u16),
            self.rect.width.saturating_sub(2),
            1,
        )
    }

    /// Returns the item index under `(col, row)` if the cell is inside the menu's interior.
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
        if index < self.items.len() {
            Some(index)
        } else {
            None
        }
    }

    /// Moves the keyboard selection by `delta` rows, skipping disabled items without wrapping.
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.items.len();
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
            if self.items[index as usize].enabled {
                self.selected = index as usize;
                self.hover = None;
                break;
            }
        }
    }

    /// Activates the hovered/selected item if it is enabled.
    pub fn activate_selected(&self) -> Option<MenuAction> {
        let index = self.highlighted();
        self.items
            .get(index)
            .filter(|item| item.enabled)
            .map(|item| item.action.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_menu() -> MenuState {
        let items = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::En,
            &MenuContext::default(),
        );
        MenuState::new(
            MenuKind::PaneBorder { pane: 3 },
            items,
            Rect::new(10, 5, 20, 7),
        )
    }

    #[test]
    fn pane_menu_has_the_split_floating_rename_and_close_actions() {
        let items = build_menu(
            &MenuKind::PaneBorder { pane: 7 },
            Lang::En,
            &MenuContext::default(),
        );
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].label, "Split right");
        assert_eq!(items[1].label, "Split down");
        assert_eq!(items[2].label, "Make floating");
        assert_eq!(items[3].label, "Rename…");
        assert_eq!(items[4].label, "Close pane");
        assert_eq!(
            items[0].action,
            MenuAction::Command(Command::SplitPane {
                pane: Some(7),
                axis: Axis::Horizontal,
                cwd: None
            })
        );
        assert_eq!(
            items[1].action,
            MenuAction::Command(Command::SplitPane {
                pane: Some(7),
                axis: Axis::Vertical,
                cwd: None
            })
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::MakeFloating { pane: 7, at: None })
        );
        assert_eq!(
            items[3].action,
            MenuAction::OpenDialog(DialogKind::RenamePane(7))
        );
        assert_eq!(
            items[4].action,
            MenuAction::Command(Command::ClosePane { pane: 7 })
        );
        assert!(items.iter().all(|item| item.enabled));
    }

    #[test]
    fn floating_pane_menu_offers_tile_back_rename_and_close() {
        let items = build_menu(
            &MenuKind::FloatingPane { pane: 4 },
            Lang::En,
            &MenuContext::default(),
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].label, "Tile back");
        assert_eq!(items[1].label, "Rename…");
        assert_eq!(items[2].label, "Close pane");
        assert_eq!(
            items[0].action,
            MenuAction::Command(Command::TileBack {
                pane: 4,
                zone: None
            })
        );
        assert_eq!(
            items[1].action,
            MenuAction::OpenDialog(DialogKind::RenamePane(4))
        );
        assert_eq!(
            items[2].action,
            MenuAction::Command(Command::ClosePane { pane: 4 })
        );
        assert!(items.iter().all(|item| item.enabled));
        // Russian labels are all translated.
        let ru = build_menu(
            &MenuKind::FloatingPane { pane: 4 },
            Lang::Ru,
            &MenuContext::default(),
        );
        assert_eq!(ru.len(), 3);
        for (en_item, ru_item) in items.iter().zip(ru.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
        }
        assert_eq!(ru[0].label, "Вернуть в тайлинг");
    }

    #[test]
    fn menus_are_localized() {
        let en = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::En,
            &MenuContext::default(),
        );
        let ru = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::Ru,
            &MenuContext::default(),
        );
        for (en_item, ru_item) in en.iter().zip(ru.iter()) {
            assert_ne!(en_item.label, ru_item.label);
            assert_eq!(en_item.action, ru_item.action);
        }
        let add_en = build_menu(&MenuKind::TabsAdd, Lang::En, &MenuContext::default());
        assert_eq!(add_en.len(), 2);
        assert_eq!(add_en[0].label, "New tab");
        assert_eq!(add_en[1].label, "New floating pane");
        assert_eq!(
            add_en[1].action,
            MenuAction::Command(Command::NewFloating {
                workspace: None,
                at: None,
                cwd: None
            })
        );
        let empty = build_menu(
            &MenuKind::WorkspaceEmpty {
                at: Pos { x: 1, y: 2 },
            },
            Lang::En,
            &MenuContext::default(),
        );
        assert_eq!(empty.len(), 3);
        assert_eq!(empty[2].label, "New floating pane");
        assert_eq!(
            empty[2].action,
            MenuAction::Command(Command::NewFloating {
                workspace: None,
                at: Some(Pos { x: 1, y: 2 }),
                cwd: None
            })
        );
        let tabs_empty = build_menu(&MenuKind::TabBarEmpty, Lang::En, &MenuContext::default());
        assert_eq!(tabs_empty.len(), 2);
        assert_eq!(tabs_empty[1].action, add_en[1].action);
        // Every new menu label is localized too.
        let ru_floating = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::Ru,
            &MenuContext::default(),
        );
        assert_eq!(ru_floating[2].label, "Сделать плавающей");
        let ru_tabs = build_menu(&MenuKind::TabsAdd, Lang::Ru, &MenuContext::default());
        assert_eq!(ru_tabs[1].label, "Новая плавающая панель");
        let ru_empty = build_menu(
            &MenuKind::WorkspaceEmpty {
                at: Pos { x: 0, y: 0 },
            },
            Lang::Ru,
            &MenuContext::default(),
        );
        assert_eq!(ru_empty[2].label, "Новая плавающая панель");
        let sidebar = build_menu(
            &MenuKind::SidebarWorkspace { workspace: 4 },
            Lang::En,
            &MenuContext::default(),
        );
        assert_eq!(
            sidebar[0].action,
            MenuAction::OpenDialog(DialogKind::RenameWorkspace(4))
        );
        assert_eq!(
            sidebar[1].action,
            MenuAction::Command(Command::RemoveWorkspace { workspace: 4 })
        );
        let sidebar_empty = build_menu(&MenuKind::SidebarEmpty, Lang::En, &MenuContext::default());
        assert_eq!(
            sidebar_empty[0].action,
            MenuAction::OpenDialog(DialogKind::NewWorkspace)
        );
        let tab = build_menu(&MenuKind::Tab { tab: 9 }, Lang::En, &MenuContext::default());
        assert_eq!(tab.len(), 2);
        assert_eq!(
            tab[0].action,
            MenuAction::OpenDialog(DialogKind::RenameTab(9))
        );
        assert_eq!(
            tab[1].action,
            MenuAction::Command(Command::CloseTab { tab: 9 })
        );
    }

    #[test]
    fn workspace_empty_menu_targets_focused_tiled_pane() {
        let ctx = MenuContext {
            focused_tiled: Some(5),
            ..MenuContext::default()
        };
        let items = build_menu(
            &MenuKind::WorkspaceEmpty {
                at: Pos { x: 0, y: 0 },
            },
            Lang::En,
            &ctx,
        );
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
        let unfocused = build_menu(
            &MenuKind::WorkspaceEmpty {
                at: Pos { x: 0, y: 0 },
            },
            Lang::En,
            &MenuContext::default(),
        );
        assert_eq!(
            unfocused[0].action,
            MenuAction::Command(Command::SplitPane {
                pane: None,
                axis: Axis::Horizontal,
                cwd: None
            })
        );
    }

    #[test]
    fn content_menu_copy_depends_on_selection_and_navigation_skips_disabled_items() {
        let none = MenuContext {
            has_selection: false,
            ..MenuContext::default()
        };
        let items = build_menu(&MenuKind::PaneContent { pane: 8 }, Lang::En, &none);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "Copy");
        assert_eq!(items[1].label, "Paste");
        assert!(!items[0].enabled, "Copy is disabled without a selection");
        assert!(items[1].enabled);
        assert_eq!(
            items[0].action,
            MenuAction::Command(Command::CopySelection { pane: 8 })
        );
        assert_eq!(items[1].action, MenuAction::Paste { pane: 8 });

        let ru = build_menu(&MenuKind::PaneContent { pane: 8 }, Lang::Ru, &none);
        assert_eq!(ru[0].label, "Копировать");
        assert_eq!(ru[1].label, "Вставить");
        assert_eq!(ru[0].action, items[0].action);
        assert_eq!(ru[1].action, items[1].action);

        let some = MenuContext {
            has_selection: true,
            ..MenuContext::default()
        };
        let enabled = build_menu(&MenuKind::PaneContent { pane: 8 }, Lang::En, &some);
        assert!(enabled.iter().all(|item| item.enabled));
        let mut menu = MenuState::new(
            MenuKind::PaneContent { pane: 8 },
            enabled,
            Rect::new(0, 0, 12, 4),
        );
        assert_eq!(menu.selected, 0);
        assert_eq!(
            menu.activate_selected(),
            Some(MenuAction::Command(Command::CopySelection { pane: 8 }))
        );
        menu.move_selection(1);
        assert_eq!(menu.selected, 1);
        assert_eq!(
            menu.activate_selected(),
            Some(MenuAction::Paste { pane: 8 })
        );

        // Without a selection the first enabled item (Paste) is selected and Copy is skipped.
        let disabled = build_menu(&MenuKind::PaneContent { pane: 8 }, Lang::En, &none);
        let mut menu = MenuState::new(
            MenuKind::PaneContent { pane: 8 },
            disabled,
            Rect::new(0, 0, 12, 4),
        );
        assert_eq!(menu.selected, 1);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 1, "disabled Copy is skipped");
        assert_eq!(
            menu.activate_selected(),
            Some(MenuAction::Paste { pane: 8 })
        );
    }

    #[test]
    fn menu_size_accounts_for_labels_and_borders() {
        let items = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::En,
            &MenuContext::default(),
        );
        let (w, h) = menu_size(&items);
        let widest = items
            .iter()
            .map(|item| display_width(&item.label))
            .max()
            .unwrap_or(0);
        assert_eq!(widest, display_width("Make floating"));
        assert_eq!(w, widest as u16 + 4);
        assert_eq!(h, 5 + 2);
        let empty: Vec<MenuItem> = Vec::new();
        assert_eq!(menu_size(&empty), (4, 2));
        let wide = vec![MenuItem {
            label: "日本語".to_string(),
            action: MenuAction::Detach,
            enabled: true,
        }];
        assert_eq!(menu_size(&wide), (6 + 4, 3));
    }

    #[test]
    fn item_hit_testing_covers_interior_only() {
        let menu = sample_menu();
        // rect = x 10..30, y 5..12; interior x 11..29, y 6..12 (5 items on rows 6..=10).
        assert_eq!(menu.item_at(11, 6), Some(0));
        assert_eq!(menu.item_at(28, 6), Some(0));
        assert_eq!(menu.item_at(11, 9), Some(3));
        assert_eq!(menu.item_at(11, 10), Some(4));
        // Border cells are not items.
        assert_eq!(menu.item_at(10, 6), None);
        assert_eq!(menu.item_at(29, 6), None);
        assert_eq!(menu.item_at(11, 5), None);
        assert_eq!(menu.item_at(11, 11), None);
        // Inside the box but beyond the last item row.
        let tall = MenuState::new(
            MenuKind::TabsAdd,
            build_menu(&MenuKind::TabsAdd, Lang::En, &MenuContext::default()),
            Rect::new(0, 0, 12, 6),
        );
        assert_eq!(tall.item_at(1, 1), Some(0));
        assert_eq!(tall.item_at(1, 2), Some(1));
        assert_eq!(tall.item_at(1, 3), None);
        assert_eq!(tall.item_rect(0), Rect::new(1, 1, 10, 1));
    }

    #[test]
    fn selection_moves_and_skips_disabled_items() {
        let items = vec![
            MenuItem {
                label: "one".to_string(),
                action: MenuAction::Detach,
                enabled: true,
            },
            MenuItem {
                label: "two".to_string(),
                action: MenuAction::Detach,
                enabled: false,
            },
            MenuItem {
                label: "three".to_string(),
                action: MenuAction::Detach,
                enabled: true,
            },
        ];
        let mut menu = MenuState::new(MenuKind::TabsAdd, items, Rect::new(0, 0, 10, 5));
        assert_eq!(menu.selected, 0);
        assert_eq!(menu.highlighted(), 0);

        menu.move_selection(1);
        assert_eq!(menu.selected, 2, "disabled item is skipped");
        // At the end: no wrap.
        menu.move_selection(1);
        assert_eq!(menu.selected, 2);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);

        menu.hover = Some(2);
        assert_eq!(menu.highlighted(), 2);
        assert!(menu.activate_selected().is_some());
        menu.hover = Some(1);
        assert!(
            menu.activate_selected().is_none(),
            "disabled items do not activate"
        );
    }
}
