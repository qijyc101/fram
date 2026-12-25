use super::*;

impl ClientApp {
    // -----------------------------------------------------------------------------------------
    // Terminal events
    // -----------------------------------------------------------------------------------------

    /// Applies a terminal event (key, resize, focus, mouse).
    pub fn handle_term(&mut self, event: Event) {
        match event {
            Event::Key(key) => {
                if matches!(key.code, KeyCode::Modifier(_)) {
                    self.handle_modifier_key(&key);
                    return;
                }
                if key.kind == KeyEventKind::Release {
                    return;
                }
                if self.set_control_held(key.modifiers.contains(KeyModifiers::CONTROL)) {
                    self.sync_drag_modifiers();
                }
                self.reset_blink();
                let key = self.translate_shortcut_key(key);
                if self.dialog.is_some() {
                    self.handle_dialog_key(&key);
                } else if self.menu.is_some() {
                    self.handle_menu_key(&key);
                } else {
                    self.handle_key(key);
                }
            }
            Event::Mouse(mouse) => {
                let input = mouse_event_to_input(&mouse);
                let input_kind = input.kind;
                if input.button == Some(MouseButtonDto::Left) {
                    match input_kind {
                        MouseKindDto::Down => self.left_button_down = true,
                        MouseKindDto::Up => self.left_button_down = false,
                        _ => {}
                    }
                }
                let control_changed = self.control_held != input.mods.ctrl;
                if input_kind == MouseKindDto::Move {
                    self.set_control_held(input.mods.ctrl);
                } else {
                    self.control_held = input.mods.ctrl;
                }
                let position = Some((input.col, input.row));
                if input.kind == MouseKindDto::Down {
                    self.reset_blink();
                }
                if self.pointer != position || input.kind == MouseKindDto::Move {
                    self.dirty = true;
                }
                self.pointer = position;
                if control_changed && input_kind == MouseKindDto::Move {
                    self.sync_drag_modifiers();
                }
                if self.dialog.is_some() {
                    self.handle_dialog_mouse(input);
                } else if self.menu.is_some() {
                    self.handle_menu_mouse(input);
                } else if self.handle_bottom_hint_mouse(&input) {
                    // The paged bottom hint line handled the click/wheel itself.
                    self.cancel_prefix();
                } else {
                    self.handle_mouse(input);
                }
                if control_changed && input_kind != MouseKindDto::Move && self.menu.is_some() {
                    self.refresh_open_menu();
                }
            }
            Event::Paste(text) => self.handle_paste(text),
            Event::Resize(cols, rows) => {
                let cols = cols.max(MIN_COLS);
                let rows = rows.max(MIN_ROWS);
                self.size = (cols, rows);
                // The layout is about to change; an open menu no longer matches it.
                self.menu = None;
                self.send(ClientMsg::Resize { cols, rows });
                self.dirty = true;
            }
            Event::FocusGained => {
                self.window_focused = true;
                self.reset_blink();
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: true }));
                }
            }
            Event::FocusLost => {
                self.window_focused = false;
                let control_changed = self.set_control_held(false);
                if control_changed {
                    // Clear a docking preview while the drag flag is still set, then drop the
                    // physical button state because release events may never arrive unfocused.
                    self.sync_drag_modifiers();
                }
                self.left_button_down = false;
                self.reset_blink();
                if self.dialog.is_none() {
                    self.send(ClientMsg::Input(InputEvent::Focus { focused: false }));
                }
            }
        }
    }

    /// Tracks lone Control presses/releases delivered by the terminal keyboard protocol.
    fn handle_modifier_key(&mut self, key: &KeyEvent) {
        if matches!(
            key.code,
            KeyCode::Modifier(ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl)
        ) && self.set_control_held(key.kind != KeyEventKind::Release)
        {
            self.sync_drag_modifiers();
        }
    }

    /// Applies a polled platform Control state while the outer terminal is focused.
    pub fn sync_polled_control(&mut self, held: bool) {
        if self.window_focused && self.set_control_held(held) {
            self.sync_drag_modifiers();
        }
    }

    /// Updates the held-Control state and refreshes open-menu modifier labels if it changed.
    fn set_control_held(&mut self, held: bool) -> bool {
        if self.control_held == held {
            return false;
        }
        self.control_held = held;
        if self.menu.is_some() {
            self.refresh_open_menu();
        }
        true
    }

    /// Whether a pane title is being dragged with the physical left button currently held down.
    fn dragging_pane_title(&self) -> bool {
        self.left_button_down
            && matches!(
                &self.view.layout.active_drag,
                Some(layout::ActiveDrag::PaneTitle { .. })
            )
    }

    /// Sends a synthetic drag at the last pointer cell so the server can update or clear the
    /// docking preview immediately when Control changes during a pane title drag.
    fn sync_drag_modifiers(&mut self) {
        if !self.dragging_pane_title() {
            return;
        }
        let Some((col, row)) = self.pointer else {
            return;
        };
        let input = MouseInput {
            kind: MouseKindDto::Drag,
            button: Some(MouseButtonDto::Left),
            col,
            row,
            mods: Mods {
                ctrl: self.control_held,
                ..Mods::default()
            },
        };
        self.send(ClientMsg::Input(InputEvent::Mouse(input)));
    }

    /// Whether the client loop should poll the platform Control key at a reduced interval for
    /// live modifier feedback (open context menus and pane title drag docking previews).
    pub fn wants_fast_control_poll(&self) -> bool {
        self.menu.is_some() || self.dragging_pane_title()
    }

    /// Translates a key chord typed in a non-Latin layout when `translate_hotkeys` is enabled.
    fn translate_shortcut_key(&self, mut key: KeyEvent) -> KeyEvent {
        if !self.view.config.translate_hotkeys {
            return key;
        }
        let command_modifier = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if command_modifier && let KeyCode::Char(c) = key.code {
            key.code = KeyCode::Char(crate::input::cyrillic_to_latin_key(c));
        }
        key
    }

    /// Inserts pasted text into an open dialog input or forwards it to the focused pane.
    fn handle_paste(&mut self, text: String) {
        if self.dialog.is_some() {
            self.reset_blink();
            self.handle_dialog_paste(&text);
            return;
        }
        if self.menu.is_some() {
            return;
        }
        if self.view.focused.is_none() {
            return;
        }
        self.reset_blink();
        self.send(ClientMsg::Input(InputEvent::Paste { text }));
    }

    #[cfg(windows)]
    pub(super) fn try_clipboard_paste(
        &mut self,
        pane: PaneId,
        key: &KeyEvent,
        read: impl FnOnce() -> Option<String>,
    ) -> bool {
        let bracketed = self
            .viewports
            .get(&pane)
            .is_some_and(|viewport| viewport.modes.bracketed_paste);
        let Some(text) = paste_text_for_key(key, bracketed, read) else {
            return false;
        };
        self.handle_paste(text);
        true
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        let chord = key_event_to_chord(&key);

        match self.prefix.on_key(&chord) {
            PrefixOutcome::PrefixPressed => {
                self.dirty = true;
            }
            PrefixOutcome::ForwardToTerminal => {
                let Some(pane) = self.view.focused else {
                    return;
                };
                #[cfg(not(windows))]
                let _ = pane;
                // Legacy Windows consoles (conhost raw mode) deliver `Ctrl+V` as a key chord.
                // For bracketed-paste panes forward the system clipboard text as a paste;
                // otherwise keep forwarding the chord unchanged. Windows Terminal delivers
                // bracketed paste (including empty image-only packets) via raw VT input
                // parsing instead.
                #[cfg(windows)]
                if self.try_clipboard_paste(pane, &key, crate::platform::clipboard_get_text) {
                    return;
                }
                self.send(ClientMsg::Input(InputEvent::Key(chord)));
            }
            PrefixOutcome::Literal => {
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
            }
            PrefixOutcome::Action(action) => self.execute_prefix_action(action),
            PrefixOutcome::Cancelled => {
                self.dirty = true;
            }
        }
    }

    /// Routes user-initiated commands that can discard configuration through confirmation.
    pub(super) fn request_command(&mut self, command: Command) {
        match command {
            Command::ClosePane { pane } => self.request_close_pane(pane),
            Command::CloseTab { tab } => self.request_close_tab(tab),
            Command::RemoveWorkspace { workspace } => self.request_remove_workspace(workspace),
            Command::StopWorkspaceSessions { workspace } => {
                self.request_stop_workspace_sessions(workspace)
            }
            other => self.send(ClientMsg::Command(other)),
        }
    }

    /// Closes `pane` directly when it is default or cannot be removed; otherwise confirms.
    fn request_close_pane(&mut self, pane: PaneId) {
        let needs_confirm = pane_owner(&self.view.state, pane)
            .and_then(|(_, tab_id)| {
                self.view
                    .state
                    .workspaces
                    .iter()
                    .flat_map(|ws| ws.tabs.iter())
                    .find(|tab| tab.id == tab_id)
            })
            .is_some_and(|tab| {
                tab.panes.get(&pane).is_some_and(pane_is_configured)
                    && crate::model::ops::can_remove_pane(tab, pane)
            });
        if needs_confirm {
            self.open_confirm(ConfirmAction::ClosePane(pane));
        } else {
            self.send(ClientMsg::Command(Command::ClosePane { pane }));
        }
    }

    /// Closes `tab` directly when it is the last/default/unconfigured tab; otherwise confirms.
    pub(super) fn request_close_tab(&mut self, tab_id: TabId) {
        let needs_confirm = self
            .view
            .state
            .active_workspace()
            .filter(|ws| ws.tabs.len() > 1)
            .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == tab_id))
            .is_some_and(tab_needs_close_confirmation);
        if needs_confirm {
            self.open_confirm(ConfirmAction::CloseTab(tab_id));
        } else {
            self.send(ClientMsg::Command(Command::CloseTab { tab: tab_id }));
        }
    }

    /// Always confirms removal of an existing workspace; missing ids take the server error path.
    fn request_remove_workspace(&mut self, workspace: WorkspaceId) {
        if self
            .view
            .state
            .workspaces
            .iter()
            .any(|ws| ws.id == workspace)
        {
            self.open_confirm(ConfirmAction::RemoveWorkspace(workspace));
        } else {
            self.send(ClientMsg::Command(Command::RemoveWorkspace { workspace }));
        }
    }

    /// Confirms stopping all sessions of an existing workspace; missing ids take the server
    /// error path directly.
    fn request_stop_workspace_sessions(&mut self, workspace: WorkspaceId) {
        if self
            .view
            .state
            .workspaces
            .iter()
            .any(|ws| ws.id == workspace)
        {
            self.open_confirm(ConfirmAction::StopWorkspaceSessions(workspace));
        } else {
            self.send(ClientMsg::Command(Command::StopWorkspaceSessions {
                workspace,
            }));
        }
    }

    pub(super) fn execute_prefix_action(&mut self, action: PrefixAction) {
        match action {
            PrefixAction::NewTab => {
                self.send(ClientMsg::Command(Command::NewTab {
                    workspace: None,
                    cwd: None,
                }));
            }
            PrefixAction::NewWorkspace => self.open_dialog(DialogKind::NewWorkspace),
            PrefixAction::SplitRight => {
                self.send(ClientMsg::Command(Command::SplitPane {
                    pane: self.view.focused,
                    axis: Axis::Horizontal,
                    cwd: None,
                }));
            }
            PrefixAction::SplitDown => {
                self.send(ClientMsg::Command(Command::SplitPane {
                    pane: self.view.focused,
                    axis: Axis::Vertical,
                    cwd: None,
                }));
            }
            PrefixAction::ToggleFloating => match self.view.focused {
                Some(pane) => {
                    let floating = self
                        .view
                        .state
                        .active_tab()
                        .is_some_and(|tab| tab.is_floating(pane));
                    let command = if floating {
                        Command::TileBack { pane, zone: None }
                    } else {
                        Command::MakeFloating { pane, at: None }
                    };
                    self.send(ClientMsg::Command(command));
                }
                None => {
                    self.send(ClientMsg::Command(Command::NewFloating {
                        workspace: None,
                        at: None,
                        cwd: None,
                    }));
                }
            },
            PrefixAction::ToggleFloatingMinimized => {
                if let Some((pane, minimized)) = self.focused_floating_entry() {
                    self.send(ClientMsg::Command(Command::SetFloatingMinimized {
                        pane,
                        minimized: !minimized,
                    }));
                }
            }
            PrefixAction::ToggleZoom => {
                if let Some(pane) = self.view.focused {
                    self.send(ClientMsg::Command(Command::ZoomPane { pane }));
                }
            }
            PrefixAction::ClosePane => {
                if let Some(pane) = self.view.focused {
                    self.request_command(Command::ClosePane { pane });
                }
            }
            PrefixAction::FocusDir(dir) => {
                self.send(ClientMsg::Command(Command::FocusDir { dir }));
            }
            PrefixAction::PrevTab => self.cycle_tab(false),
            PrefixAction::NextTab => self.cycle_tab(true),
            PrefixAction::SelectTabIndex(index) => {
                let target = self
                    .view
                    .state
                    .active_workspace()
                    .and_then(|ws| ws.tabs.get(index))
                    .map(|tab| tab.id);
                if let Some(tab) = target {
                    self.send(ClientMsg::Command(Command::SelectTab { tab }));
                }
            }
            PrefixAction::Detach => {
                self.send(ClientMsg::Detach);
                self.should_quit = Some(ExitReason::Detached);
            }
            PrefixAction::OpenSettings => self.open_settings(),
            PrefixAction::Literal => {
                if self.view.focused.is_some() {
                    let prefix = self.prefix_chord.clone();
                    self.send(ClientMsg::Input(InputEvent::Key(prefix)));
                }
            }
            PrefixAction::Unknown => {
                let message = i18n::t(self.lang(), "prefix.unknown").to_string();
                self.push_toast(Toast {
                    level: ToastLevel::Info,
                    message,
                });
            }
        }
        self.dirty = true;
    }

    fn cycle_tab(&mut self, forward: bool) {
        let Some(ws) = self.view.state.active_workspace() else {
            return;
        };
        if ws.tabs.is_empty() {
            return;
        }
        let current = ws
            .active_tab
            .and_then(|id| ws.tabs.iter().position(|tab| tab.id == id))
            .unwrap_or(0);
        let len = ws.tabs.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let tab = ws.tabs[next].id;
        self.send(ClientMsg::Command(Command::SelectTab { tab }));
    }

    /// Cancels a pending prefix (kept for callers that need to reset it explicitly).
    pub fn cancel_prefix(&mut self) {
        if self.prefix.pending() {
            self.prefix.cancel();
            self.dirty = true;
        }
    }
}
