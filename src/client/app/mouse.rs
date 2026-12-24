use super::*;

impl ClientApp {
    // -----------------------------------------------------------------------------------------
    // Mouse routing
    // -----------------------------------------------------------------------------------------

    pub(super) fn handle_mouse(&mut self, m: MouseInput) {
        self.cancel_prefix();
        match (m.kind, m.button) {
            (MouseKindDto::Move, _) => self.handle_mouse_move(&m),
            (MouseKindDto::Down, Some(MouseButtonDto::Right)) => {
                self.handle_right_click(&m);
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
                if let Some(index) = self.toast_at(m.col, m.row) {
                    if index < self.toasts.len() {
                        self.toasts.remove(index);
                        self.dirty = true;
                    }
                    return;
                }
                let hit = layout::hit_test(&self.view.layout, m.col, m.row);
                self.update_focus_area(&hit);
                match hit {
                    Hit::TabAdd => {
                        self.open_menu(MenuKind::TabsAdd, Pos { x: m.col, y: m.row });
                        return;
                    }
                    Hit::HelpButton => {
                        self.open_help();
                        return;
                    }
                    Hit::TabClose(tab) => {
                        self.request_close_tab(tab);
                        return;
                    }
                    _ => {}
                }
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
            _ => {
                // Middle click on a tab closes it (with confirmation when needed) without
                // forwarding the press.
                if m.kind == MouseKindDto::Down && m.button == Some(MouseButtonDto::Middle) {
                    let hit = layout::hit_test(&self.view.layout, m.col, m.row);
                    if let Hit::Tab(tab) = &hit {
                        self.update_focus_area(&hit);
                        self.request_close_tab(*tab);
                        return;
                    }
                }
                // Local right-button events inside pane content are ignored entirely (no fram
                // menu and no forwarding to the server/inner application).
                if m.button == Some(MouseButtonDto::Right)
                    && let Hit::PaneContent { pane, .. } =
                        layout::hit_test(&self.view.layout, m.col, m.row)
                    && self.content_mouse_is_local(pane, m.mods.alt)
                {
                    return;
                }
                self.send(ClientMsg::Input(InputEvent::Mouse(m)));
            }
        }
    }

    fn update_focus_area(&mut self, hit: &Hit) {
        self.focus_area = if matches!(
            hit,
            Hit::SidebarItem(_) | Hit::SidebarEmpty | Hit::SidebarResize | Hit::SidebarToggle
        ) {
            FocusArea::Sidebar
        } else if matches!(
            hit,
            Hit::Tab(_) | Hit::TabClose(_) | Hit::TabAdd | Hit::HelpButton | Hit::TabBarEmpty
        ) {
            FocusArea::TabBar
        } else if matches!(
            hit,
            Hit::PaneBorder { .. } | Hit::PaneContent { .. } | Hit::MinimizedPane(_)
        ) {
            FocusArea::Pane
        } else {
            // Hint bar, empty workspace, outside cells, dividers and divider junctions.
            FocusArea::Workspace
        };
    }

    /// Whether mouse events inside `pane` belong to the local terminal (selection, scrollback):
    /// mouse reporting is off or Alt is held.
    fn content_mouse_is_local(&self, pane: PaneId, alt: bool) -> bool {
        let reporting = self
            .viewports
            .get(&pane)
            .map(|viewport| viewport.modes.mouse_reporting)
            .unwrap_or(MouseReporting::Off);
        reporting == MouseReporting::Off || alt
    }

    /// Motion events are only forwarded to applications that enabled motion reporting (1003);
    /// crossterm emits them for every pointer movement. When `auto_focus` is enabled, moving the
    /// pointer into a different pane also asks the server to focus it.
    fn handle_mouse_move(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        let hovered_pane = match &hit {
            Hit::PaneContent { pane, .. } | Hit::PaneBorder { pane, .. } => Some(*pane),
            _ => None,
        };
        if self.view.config.auto_focus {
            if hovered_pane != self.hover_pane
                && let Some(pane) = hovered_pane
                && self.view.focused != Some(pane)
            {
                self.send(ClientMsg::Command(Command::FocusPane { pane: Some(pane) }));
            }
            self.hover_pane = hovered_pane;
        } else {
            self.hover_pane = None;
        }
        if let Hit::PaneContent { pane, .. } = hit
            && self.view.focused == Some(pane)
            && self
                .viewports
                .get(&pane)
                .is_some_and(|viewport| viewport.modes.mouse_reporting == MouseReporting::Motion)
        {
            self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
        }
    }

    /// Right click inside the focused pane's content belongs to the application inside the pane
    /// when mouse reporting is enabled and Alt is not held; otherwise it does nothing. Right
    /// click on an inactive pane opens that pane's context menu (as if its title was clicked)
    /// without focusing it.
    fn handle_right_click(&mut self, m: &MouseInput) {
        let hit = layout::hit_test(&self.view.layout, m.col, m.row);
        if let Hit::PaneContent { pane, .. } = hit {
            if self.view.focused == Some(pane) {
                if !self.content_mouse_is_local(pane, m.mods.alt) {
                    self.send(ClientMsg::Input(InputEvent::Mouse(m.clone())));
                }
                return;
            }
            let floating = self
                .view
                .layout
                .panes
                .iter()
                .any(|layout_pane| layout_pane.pane == pane && layout_pane.floating);
            let kind = if floating {
                MenuKind::FloatingPane { pane }
            } else {
                MenuKind::PaneBorder { pane }
            };
            self.open_menu(kind, Pos { x: m.col, y: m.row });
            return;
        }
        self.open_context_menu(m);
    }

    fn open_context_menu(&mut self, m: &MouseInput) {
        // Divider-junction cells do not open pane menus; regular divider bands cover adjacent
        // pane borders (including the title row of a lower pane in a vertical split), so context
        // menus resolve the pane underneath.
        let raw = layout::hit_test(&self.view.layout, m.col, m.row);
        if matches!(raw, Hit::DividerJunction { .. }) {
            return;
        }
        let hit = layout::hit_test_ignoring_dividers(&self.view.layout, m.col, m.row);
        let kind = match hit {
            Hit::PaneBorder {
                pane,
                floating: true,
                ..
            } => Some(MenuKind::FloatingPane { pane }),
            Hit::PaneBorder {
                pane,
                floating: false,
                ..
            } => Some(MenuKind::PaneBorder { pane }),
            Hit::MinimizedPane(pane) => Some(MenuKind::FloatingPane { pane }),
            Hit::Tab(tab) => Some(MenuKind::Tab { tab }),
            Hit::TabAdd => Some(MenuKind::TabsAdd),
            Hit::TabBarEmpty => Some(MenuKind::TabBarEmpty),
            Hit::SidebarEmpty => Some(MenuKind::SidebarEmpty),
            Hit::SidebarItem(workspace) => Some(MenuKind::SidebarWorkspace { workspace }),
            Hit::WorkspaceEmpty { .. } => Some(MenuKind::WorkspaceEmpty {
                at: Pos { x: m.col, y: m.row },
            }),
            _ => None,
        };
        if let Some(kind) = kind {
            self.open_menu(kind, Pos { x: m.col, y: m.row });
        }
    }

    /// Builds the context needed to render `kind` from the current view and modifier state.
    pub(super) fn menu_context(&self, kind: &MenuKind) -> MenuContext {
        let focused_pane = self.view.focused;
        let focused_tiled = focused_pane.filter(|pane| {
            self.view
                .layout
                .panes
                .iter()
                .any(|layout| layout.pane == *pane && !layout.floating)
        });
        let has_startup_command = match kind {
            MenuKind::PaneBorder { pane } | MenuKind::FloatingPane { pane } => {
                find_pane(&self.view, *pane).is_some_and(|p| p.startup_command.is_some())
            }
            MenuKind::Tab { tab } => self
                .view
                .state
                .active_workspace()
                .and_then(|ws| ws.tabs.iter().find(|t| t.id == *tab))
                .is_some_and(|t| t.panes.values().any(|p| p.startup_command.is_some())),
            _ => false,
        };
        let floating_minimized = match kind {
            MenuKind::FloatingPane { pane } => self
                .view
                .state
                .active_tab()
                .is_some_and(|tab| tab.is_minimized(*pane)),
            _ => false,
        };
        let zoom_available = match kind {
            MenuKind::PaneBorder { pane } | MenuKind::FloatingPane { pane } => {
                pane_can_zoom(&self.view, *pane)
            }
            _ => false,
        };
        let (tab_can_move_left, tab_can_move_right) = match kind {
            MenuKind::Tab { tab } => self
                .view
                .state
                .active_workspace()
                .and_then(|ws| {
                    ws.tabs
                        .iter()
                        .position(|candidate| candidate.id == *tab)
                        .map(|index| {
                            (
                                index > 0,
                                index
                                    .checked_add(1)
                                    .is_some_and(|next| next < ws.tabs.len()),
                            )
                        })
                })
                .unwrap_or((false, false)),
            _ => (false, false),
        };
        let (workspace_can_move_up, workspace_can_move_down) = match kind {
            MenuKind::SidebarWorkspace { workspace } => {
                let len = self.view.state.workspaces.len();
                self.view
                    .state
                    .workspaces
                    .iter()
                    .position(|ws| ws.id == *workspace)
                    .map(|index| {
                        (
                            index > 0,
                            index.checked_add(1).is_some_and(|next| next < len),
                        )
                    })
                    .unwrap_or((false, false))
            }
            _ => (false, false),
        };
        let workspace_has_running_sessions = match kind {
            MenuKind::SidebarWorkspace { workspace } => {
                self.view.running_workspaces.contains(workspace)
            }
            _ => false,
        };
        MenuContext {
            focused_pane,
            focused_tiled,
            has_startup_command,
            zoomed_pane: self.view.layout.zoomed_pane,
            zoom_available,
            floating_minimized,
            control_held: self.control_held,
            tab_can_move_left,
            tab_can_move_right,
            workspace_can_move_up,
            workspace_can_move_down,
            workspace_has_running_sessions,
            prefix_display: crate::input::prefix_display(&self.view.config.prefix),
        }
    }

    /// Rebuilds the open menu with current modifier labels and re-places it at its anchor.
    pub(super) fn refresh_open_menu(&mut self) {
        let Some(menu) = self.menu.as_ref() else {
            return;
        };
        let kind = menu.kind;
        let selected = menu.selected;
        let hover = menu.hover;
        let anchor = self.menu_anchor.unwrap_or(Pos {
            x: menu.rect.x,
            y: menu.rect.y,
        });
        let ctx = self.menu_context(&kind);
        let (title, entries) = build_menu(&kind, self.lang(), &ctx);
        if entries.is_empty() {
            self.menu = None;
            return;
        }
        let size = menu_size(&title, &entries);
        let screen = layout::Rect::new(0, 0, self.size.0, self.size.1);
        let placed = layout::place_menu_at(anchor, size, screen);
        let rect = Rect::new(placed.x, placed.y, placed.w, placed.h);
        let mut refreshed = MenuState::new(kind, title, entries, rect);
        if selected < refreshed.entries.len() {
            refreshed.selected = selected;
        }
        if hover.is_some_and(|index| index < refreshed.entries.len()) {
            refreshed.hover = hover;
        }
        self.menu = Some(refreshed);
        self.dirty = true;
    }

    /// Opens a context menu with its top-left corner at `anchor`, placed inside the screen.
    pub fn open_menu(&mut self, kind: MenuKind, anchor: Pos) {
        self.cancel_prefix();
        let ctx = self.menu_context(&kind);
        let (title, entries) = build_menu(&kind, self.lang(), &ctx);
        if entries.is_empty() {
            return;
        }
        let size = menu_size(&title, &entries);
        let screen = layout::Rect::new(0, 0, self.size.0, self.size.1);
        let placed = layout::place_menu_at(anchor, size, screen);
        let rect = Rect::new(placed.x, placed.y, placed.w, placed.h);
        self.menu = Some(MenuState::new(kind, title, entries, rect));
        self.menu_anchor = Some(anchor);
        self.dialog = None;
        self.scroll_drag = None;
        self.dirty = true;
    }

    fn activate_highlighted_menu_item(&mut self, modifiers: KeyModifiers) {
        let action = self.menu.as_ref().and_then(MenuState::activate_selected);
        if let Some(action) = action {
            self.menu = None;
            self.perform_menu_action(action, modifiers.contains(KeyModifiers::CONTROL));
        }
    }

    fn perform_menu_action(&mut self, action: MenuAction, modified: bool) {
        self.dirty = true;
        match action {
            MenuAction::Command(mut command) => {
                if let Command::RestartPane { skip_startup, .. }
                | Command::RestartTab { skip_startup, .. } = &mut command
                {
                    *skip_startup = modified;
                }
                self.request_command(command);
            }
            MenuAction::OpenDialog(kind) => self.open_dialog(kind),
            MenuAction::OpenSettings => self.open_settings(),
            MenuAction::Exit => {
                if modified {
                    self.send(ClientMsg::Command(Command::Quit));
                } else {
                    self.send(ClientMsg::Command(Command::Detach));
                }
                self.should_quit = Some(ExitReason::Detached);
            }
        }
    }

    pub(super) fn handle_menu_key(&mut self, key: &KeyEvent) {
        // Prefix shortcuts remain available while a menu is open: they close the menu and
        // perform their normal focused-pane action. Hints are only shown for menu items
        // whose shortcut would perform the displayed action in the current context.
        match self.prefix.on_key(&key_event_to_chord(key)) {
            PrefixOutcome::PrefixPressed => {
                self.dirty = true;
                return;
            }
            PrefixOutcome::Action(action) => {
                self.menu = None;
                self.execute_prefix_action(action);
                return;
            }
            PrefixOutcome::Cancelled => {
                self.dirty = true;
                return;
            }
            PrefixOutcome::Literal => {
                self.menu = None;
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
                self.dirty = true;
                return;
            }
            PrefixOutcome::ForwardToTerminal => {}
        }
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.dirty = true;
            }
            KeyCode::Up => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.move_selection(-1);
                }
                self.dirty = true;
            }
            KeyCode::Down => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.move_selection(1);
                }
                self.dirty = true;
            }
            KeyCode::Enter => self.activate_highlighted_menu_item(key.modifiers),
            KeyCode::Char(' ')
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.activate_highlighted_menu_item(key.modifiers);
            }
            _ => {}
        }
    }

    pub(super) fn handle_menu_mouse(&mut self, m: MouseInput) {
        if self.handle_bottom_hint_mouse(&m) {
            return;
        }
        match (m.kind, m.button) {
            (MouseKindDto::Move, _) => {
                if let Some(menu) = self.menu.as_mut() {
                    match menu.item_at(m.col, m.row) {
                        Some(index) => {
                            menu.hover = Some(index);
                            menu.selected = index;
                        }
                        None => menu.hover = None,
                    }
                }
                self.dirty = true;
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => {
                let Some(menu) = self.menu.as_ref() else {
                    return;
                };
                if let Some(index) = menu.item_at(m.col, m.row) {
                    let action = menu.entry_action(index);
                    if let Some(action) = action {
                        self.cancel_prefix();
                        self.menu = None;
                        self.perform_menu_action(action, m.mods.ctrl);
                    }
                    // Disabled item rows keep the menu open.
                    return;
                }
                if menu.is_inside(m.col, m.row) {
                    // Borders, padding and separator rows ignore left clicks.
                    return;
                }
                self.cancel_prefix();
                self.menu = None;
                self.dirty = true;
            }
            (MouseKindDto::Down, Some(MouseButtonDto::Right)) => {
                self.cancel_prefix();
                self.menu = None;
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn toast_at(&self, col: u16, row: u16) -> Option<usize> {
        let area = Rect::new(0, 0, self.size.0, self.size.1);
        toast_layout(area, &self.toasts)
            .into_iter()
            .find(|hit| rect_contains(hit.rect, col, row))
            .map(|hit| hit.index)
    }
}
