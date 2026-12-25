use super::*;

impl ClientApp {
    // -----------------------------------------------------------------------------------------
    // Dialogs
    // -----------------------------------------------------------------------------------------

    pub fn open_dialog(&mut self, kind: DialogKind) {
        self.cancel_prefix();
        let dialog = match kind {
            DialogKind::NewWorkspace => {
                let prefill = self
                    .view
                    .state
                    .active_workspace()
                    .map(|ws| ws.path.display().to_string())
                    .unwrap_or_default();
                DialogState::NewWorkspace(NewWorkspaceDialog {
                    path: TextInput::new(prefill),
                    name: TextInput::new(String::new()),
                    active_field: 0,
                    error: None,
                })
            }
            DialogKind::RenameWorkspace(id) => {
                let Some(ws) = self.view.state.workspaces.iter().find(|ws| ws.id == id) else {
                    return;
                };
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Workspace(id),
                    placeholder: ws.name.clone(),
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::RenameTab(id) => {
                let lang = self.lang();
                let Some(tab) = self
                    .view
                    .state
                    .active_workspace()
                    .and_then(|ws| ws.tabs.iter().find(|tab| tab.id == id))
                else {
                    return;
                };
                let placeholder = crate::client::render::tab_display_title(&self.view, tab, lang);
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Tab(id),
                    placeholder,
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::RenamePane(id) => {
                let lang = self.lang();
                let Some(tab) = self.view.state.active_tab() else {
                    return;
                };
                let Some(pane) = tab.panes.get(&id) else {
                    return;
                };
                let runtime = self.view.runtime.iter().find(|runtime| runtime.pane == id);
                let placeholder = crate::model::view::pane_display_title(
                    pane_title_custom(pane),
                    runtime.and_then(|runtime| runtime.osc_title.as_deref()),
                    runtime.is_some_and(|runtime| runtime.exited.is_some()),
                    lang,
                );
                DialogState::Rename(RenameDialog {
                    target: RenameTarget::Pane(id),
                    placeholder,
                    input: TextInput::new(String::new()),
                    error: None,
                })
            }
            DialogKind::StartupCommand(id) => {
                let Some(pane) = find_pane(&self.view, id) else {
                    return;
                };
                DialogState::StartupCommand(StartupCommandDialog {
                    pane: id,
                    input: TextInput::new(pane.startup_command.clone().unwrap_or_default()),
                    delay_input: TextInput::new(pane.startup_command_delay_ms.to_string()),
                    active_field: STARTUP_COMMAND_FIELD,
                    error: None,
                })
            }
        };
        self.menu = None;
        self.scroll_drag = None;
        self.dialog = Some(dialog);
        self.dirty = true;
    }

    /// Opens a confirmation dialog defaulting to the safe **No** choice.
    pub(super) fn open_confirm(&mut self, action: ConfirmAction) {
        self.cancel_prefix();
        self.menu = None;
        self.scroll_drag = None;
        self.dialog = Some(DialogState::Confirm(ConfirmDialog::new(action)));
        self.dirty = true;
    }

    /// Opens the modal settings screen from the current configuration (closing any menu).
    pub fn open_settings(&mut self) {
        self.cancel_prefix();
        self.menu = None;
        self.scroll_drag = None;
        self.pending_config = None;
        let form = SettingsForm::from_config(&self.view.config);
        self.dialog = Some(DialogState::Settings(form));
        self.dirty = true;
    }

    /// Opens the keyboard-shortcuts help dialog using the configured prefix display.
    pub fn open_help(&mut self) {
        self.cancel_prefix();
        self.menu = None;
        self.scroll_drag = None;
        let prefix = crate::input::prefix_display(&self.view.config.prefix);
        self.dialog = Some(DialogState::Help(HelpDialog::new(prefix)));
        self.dirty = true;
    }

    pub(super) fn close_dialog(&mut self) {
        self.dialog = None;
        self.scroll_drag = None;
        self.pending_config = None;
        self.dirty = true;
    }

    fn handle_confirm_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc => self.close_dialog(),
            KeyCode::Enter => self.submit_dialog(),
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Up
            | KeyCode::Down => {
                if let Some(DialogState::Confirm(confirm)) = self.dialog.as_mut() {
                    confirm.choice = match confirm.choice {
                        ConfirmChoice::No => ConfirmChoice::Yes,
                        ConfirmChoice::Yes => ConfirmChoice::No,
                    };
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_dialog_key(&mut self, key: &KeyEvent) {
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            self.handle_settings_key(key);
            return;
        }
        if matches!(self.dialog, Some(DialogState::Help(_))) {
            self.handle_help_key(key);
            return;
        }
        if matches!(self.dialog, Some(DialogState::Confirm(_))) {
            self.handle_confirm_key(key);
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.close_dialog();
                return;
            }
            KeyCode::Enter => {
                self.submit_dialog();
                return;
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                match self.dialog.as_mut() {
                    Some(DialogState::NewWorkspace(dialog)) => {
                        dialog.active_field = usize::from(dialog.active_field == 0);
                    }
                    Some(DialogState::StartupCommand(dialog)) => {
                        dialog.active_field = if dialog.active_field == STARTUP_COMMAND_FIELD {
                            STARTUP_DELAY_FIELD
                        } else {
                            STARTUP_COMMAND_FIELD
                        };
                    }
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            _ => {}
        }

        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        let result = match dialog.active_input_mut() {
            Some(input) => handle_text_input_key(
                input,
                key,
                crate::platform::clipboard_get_text,
                crate::platform::clipboard_set_text,
            ),
            None => InputKeyResult::default(),
        };
        if result.edited {
            dialog.clear_error();
        }
        if result.edited || result.moved {
            self.dirty = true;
        }
    }

    /// Inserts bracketed-paste text into the active dialog input.
    pub(super) fn handle_dialog_paste(&mut self, text: &str) {
        let changed = {
            let Some(dialog) = self.dialog.as_mut() else {
                return;
            };
            let Some(input) = dialog.active_input_mut() else {
                return;
            };
            let before = input.value.clone();
            input.insert_str(text);
            input.value != before
        };
        if changed {
            if let Some(dialog) = self.dialog.as_mut() {
                dialog.clear_error();
            }
            self.dirty = true;
        }
    }

    fn handle_help_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                self.close_dialog();
                return;
            }
            KeyCode::Tab | KeyCode::Right => {
                let Some(DialogState::Help(help)) = self.dialog.as_mut() else {
                    return;
                };
                let next = (help.tab + 1) % crate::client::hints::HELP_TAB_COUNT.max(1);
                if help.select_tab(next) {
                    self.dirty = true;
                }
                return;
            }
            KeyCode::BackTab | KeyCode::Left => {
                let Some(DialogState::Help(help)) = self.dialog.as_mut() else {
                    return;
                };
                let count = crate::client::hints::HELP_TAB_COUNT.max(1);
                let prev = (help.tab + count - 1) % count;
                if help.select_tab(prev) {
                    self.dirty = true;
                }
                return;
            }
            _ => {}
        }
        let lang = self.lang();
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let Some(DialogState::Help(help_state)) = self.dialog.as_ref() else {
            return;
        };
        let tab = help_state.tab;
        let layout = dialog_layout(dialog, lang, self.size);
        let (visible, max_scroll) = help_scroll_limits(lang, &layout, tab);
        let Some(DialogState::Help(help)) = self.dialog.as_mut() else {
            return;
        };
        let before = help.scroll;
        let page = visible.max(1);
        match key.code {
            KeyCode::Up => help.scroll = help.scroll.saturating_sub(1),
            KeyCode::Down => help.scroll = help.scroll.saturating_add(1),
            KeyCode::PageUp => help.scroll = help.scroll.saturating_sub(page),
            KeyCode::PageDown => help.scroll = help.scroll.saturating_add(page),
            KeyCode::Home => help.scroll = 0,
            KeyCode::End => help.scroll = max_scroll,
            _ => {}
        }
        help.scroll = help.scroll.min(max_scroll);
        if help.scroll != before {
            self.dirty = true;
        }
    }

    fn handle_settings_key(&mut self, key: &KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let sup = key.modifiers.contains(KeyModifiers::SUPER);

        if let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            && form.clear_hover()
        {
            self.dirty = true;
        }

        let dropdown_open = matches!(
            &self.dialog,
            Some(DialogState::Settings(form)) if form.open_select.is_some()
        );
        if dropdown_open {
            let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
                return;
            };
            let option_count = form.open_select_option_count().unwrap_or(0);
            let mut changed = false;
            let mut dirty = true;
            match key.code {
                KeyCode::Up => form.move_highlight(-1, option_count),
                KeyCode::Down => form.move_highlight(1, option_count),
                KeyCode::Enter => {
                    changed = form.commit_highlight();
                }
                KeyCode::Char(' ') if !ctrl && !alt && !sup => {
                    changed = form.commit_highlight();
                }
                KeyCode::Esc => form.close_select(),
                KeyCode::Tab => {
                    form.close_select();
                    form.move_field(1);
                }
                KeyCode::BackTab => {
                    form.close_select();
                    form.move_field(-1);
                }
                // Everything else (typing, Left/Right, ...) is ignored while the list is open.
                _ => dirty = false,
            }
            if changed {
                form.clear_error();
            }
            if dirty || changed {
                self.dirty = true;
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                self.close_dialog();
                return;
            }
            KeyCode::Enter => {
                self.submit_settings();
                return;
            }
            KeyCode::Down if alt => {
                let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
                    return;
                };
                if form.open_active_select() {
                    form.clear_error();
                    self.dirty = true;
                }
                return;
            }
            _ => {}
        }

        let mut changed = false;
        let mut navigated = false;
        let Some(DialogState::Settings(form)) = self.dialog.as_mut() else {
            return;
        };

        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                form.move_field(-1);
                navigated = true;
            }
            KeyCode::Down | KeyCode::Tab => {
                form.move_field(1);
                navigated = true;
            }
            KeyCode::Char(' ') if !ctrl && !alt && !sup && form.active_is_select() => {
                form.open_active_select();
                navigated = true;
            }
            _ => {
                if let Some(input) = form.active_text_mut() {
                    let result = handle_text_input_key(
                        input,
                        key,
                        crate::platform::clipboard_get_text,
                        crate::platform::clipboard_set_text,
                    );
                    if result.edited {
                        changed = true;
                    }
                    if result.moved {
                        navigated = true;
                    }
                }
                // Select fields ignore text-editing and cursor chords; they no longer cycle
                // values with Left/Right.
            }
        }
        if changed {
            form.clear_error();
        }
        if changed || navigated {
            self.dirty = true;
        }
    }

    fn submit_settings(&mut self) {
        let lang = self.lang();
        let result = match self.dialog.as_ref() {
            Some(DialogState::Settings(form)) => form.to_config(),
            _ => return,
        };
        match result {
            Ok(mut config) => {
                let warnings = config.sanitize();
                if !warnings.is_empty() {
                    tracing::warn!(
                        warnings = ?warnings,
                        "settings form produced sanitize warnings"
                    );
                }
                self.pending_config = Some(config.clone());
                self.send(ClientMsg::SetConfig(Box::new(config)));
                self.dirty = true;
            }
            Err(error) => {
                let message = settings::error_message(lang, &error);
                if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                    form.error = Some((error.field, message));
                }
                self.dirty = true;
            }
        }
    }

    /// Maps a dropdown scrollbar position to the option highlighted at the bottom of that window.
    fn popup_highlight_for_scroll(
        first_visible: usize,
        visible: usize,
        option_count: usize,
    ) -> usize {
        if option_count == 0 {
            return 0;
        }
        let visible = visible.max(1);
        let max_first = option_count.saturating_sub(visible);
        let first = first_visible.min(max_first);
        first
            .saturating_add(visible.saturating_sub(1))
            .min(option_count - 1)
    }

    /// Handles click/wheel navigation of a paged hint line (`…` indicators and horizontal wheel).
    fn handle_hint_line_mouse(
        &mut self,
        m: &MouseInput,
        rect: Rect,
        context: HintContext,
        centered: bool,
    ) -> bool {
        if rect.width == 0 || !rect_contains(rect, m.col, m.row) {
            return false;
        }
        let prefix = crate::input::prefix_display(&self.view.config.prefix);
        let hints = self.context_hints(context);
        let width = usize::from(rect.width);
        let pages = hint_pages(&hints, width);
        if pages.len() <= 1 {
            return false;
        }
        let key = HintPageKey {
            context,
            lang: self.lang(),
            prefix,
            width: rect.width,
        };
        let page = self.hint_page_for(context, rect.width).min(pages.len() - 1);
        let nav = match (m.kind, m.button) {
            (MouseKindDto::Down, Some(MouseButtonDto::Left)) => hint_nav_at(
                &hints,
                width,
                page,
                usize::from(m.col.saturating_sub(rect.x)),
                centered,
            ),
            (MouseKindDto::WheelUp, _) | (MouseKindDto::WheelLeft, _) => Some(HintNav::Prev),
            (MouseKindDto::WheelDown, _) | (MouseKindDto::WheelRight, _) => Some(HintNav::Next),
            _ => None,
        };
        let Some(nav) = nav else {
            return false;
        };
        let next = match nav {
            HintNav::Prev => {
                if page == 0 {
                    pages.len() - 1
                } else {
                    page - 1
                }
            }
            HintNav::Next => {
                if page + 1 >= pages.len() {
                    0
                } else {
                    page + 1
                }
            }
        };
        self.hint_page_key = Some(key);
        self.hint_page = next;
        self.dirty = true;
        true
    }

    pub(super) fn handle_bottom_hint_mouse(&mut self, m: &MouseInput) -> bool {
        let bar = self.view.layout.hint_area();
        let rect = Rect::new(bar.x, bar.y, bar.w, bar.h);
        let context = self.hint_context();
        self.handle_hint_line_mouse(m, rect, context, false)
    }

    fn handle_dialog_hint_mouse(&mut self, m: &MouseInput, layout: &DialogLayout) -> bool {
        let Some(dialog) = self.dialog.as_ref() else {
            return false;
        };
        let context = match dialog {
            DialogState::Settings(form) if form.open_select.is_some() => {
                HintContext::SettingsDropdown
            }
            DialogState::Settings(_) => HintContext::Settings,
            DialogState::Help(_) => HintContext::Help,
            DialogState::Confirm(_) => HintContext::Confirm,
            _ => HintContext::Dialog,
        };
        let centered = matches!(dialog, DialogState::Settings(_));
        self.handle_hint_line_mouse(m, layout.hint, context, centered)
    }

    /// Updates help/dropdown scrollbar dragging; scrollbars belong only to fram's interface.
    fn handle_dialog_scrollbar_mouse(&mut self, m: &MouseInput, layout: &DialogLayout) -> bool {
        if let Some(drag) = self.scroll_drag {
            match (m.kind, m.button) {
                (MouseKindDto::Drag | MouseKindDto::Move, _) => {
                    self.update_dialog_scrollbar_drag(drag, m, layout);
                    return true;
                }
                (MouseKindDto::Up, Some(MouseButtonDto::Left)) => {
                    self.scroll_drag = None;
                    return true;
                }
                _ => {}
            }
        }
        if m.kind != MouseKindDto::Down || m.button != Some(MouseButtonDto::Left) {
            return false;
        }

        if let Some(DialogState::Help(help)) = self.dialog.as_ref()
            && let Some(track) = help_scrollbar_track(self.lang(), layout, help.tab)
            && rect_contains(track, m.col, m.row)
        {
            let tab = help.tab;
            let (visible, max_scroll) = help_scroll_limits(self.lang(), layout, tab);
            let total = visible.saturating_add(max_scroll);
            let offset = help.scroll.min(max_scroll);
            let row = m.row.saturating_sub(track.y);
            if let Some((new_offset, grab)) =
                scrollbar_drag_offset(track.height, total, visible, offset, row)
                && let Some((_, thumb_len)) = scrollbar_thumb(track.height, total, visible, offset)
            {
                if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                    help.scroll = new_offset;
                }
                self.scroll_drag = Some(ScrollbarDrag {
                    target: ScrollbarTarget::Help,
                    thumb_len,
                    grab,
                    last: new_offset,
                });
                self.dirty = true;
                return true;
            }
        }

        if let Some(DialogState::Settings(form)) = self.dialog.as_ref()
            && let Some(popup) = select_popup_layout(form, layout, self.lang(), self.size)
            && let Some(track) = popup.scrollbar_track()
            && rect_contains(track, m.col, m.row)
        {
            let total = popup.option_count;
            let visible = popup.visible;
            let offset = popup.first_visible;
            let row = m.row.saturating_sub(track.y);
            if let Some((new_first, grab)) =
                scrollbar_drag_offset(track.height, total, visible, offset, row)
                && let Some((_, thumb_len)) = scrollbar_thumb(track.height, total, visible, offset)
            {
                let highlight = Self::popup_highlight_for_scroll(new_first, visible, total);
                if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                    form.highlighted_option = highlight;
                }
                self.scroll_drag = Some(ScrollbarDrag {
                    target: ScrollbarTarget::Popup,
                    thumb_len,
                    grab,
                    last: highlight,
                });
                self.dirty = true;
                return true;
            }
        }
        false
    }

    fn update_dialog_scrollbar_drag(
        &mut self,
        drag: ScrollbarDrag,
        m: &MouseInput,
        layout: &DialogLayout,
    ) {
        match drag.target {
            ScrollbarTarget::Help => {
                let Some(DialogState::Help(help)) = self.dialog.as_ref() else {
                    self.scroll_drag = None;
                    return;
                };
                let tab = help.tab;
                let Some(track) = help_scrollbar_track(self.lang(), layout, tab) else {
                    self.scroll_drag = None;
                    return;
                };
                let (visible, max_scroll) = help_scroll_limits(self.lang(), layout, tab);
                let total = visible.saturating_add(max_scroll);
                let row = m.row.saturating_sub(track.y);
                let Some(new_offset) = scrollbar_drag_update(
                    track.height,
                    total,
                    visible,
                    drag.thumb_len,
                    drag.grab,
                    row,
                ) else {
                    return;
                };
                let new_offset = new_offset.min(max_scroll);
                if new_offset != drag.last {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = new_offset;
                    }
                    if let Some(active) = self.scroll_drag.as_mut() {
                        active.last = new_offset;
                    }
                    self.dirty = true;
                }
            }
            ScrollbarTarget::Popup => {
                let Some(DialogState::Settings(form)) = self.dialog.as_ref() else {
                    self.scroll_drag = None;
                    return;
                };
                let Some(popup) = select_popup_layout(form, layout, self.lang(), self.size) else {
                    self.scroll_drag = None;
                    return;
                };
                let Some(track) = popup.scrollbar_track() else {
                    self.scroll_drag = None;
                    return;
                };
                let row = m.row.saturating_sub(track.y);
                let Some(new_first) = scrollbar_drag_update(
                    track.height,
                    popup.option_count,
                    popup.visible,
                    drag.thumb_len,
                    drag.grab,
                    row,
                ) else {
                    return;
                };
                let highlight =
                    Self::popup_highlight_for_scroll(new_first, popup.visible, popup.option_count);
                if highlight != drag.last {
                    if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                        form.highlighted_option = highlight;
                    }
                    if let Some(active) = self.scroll_drag.as_mut() {
                        active.last = highlight;
                    }
                    self.dirty = true;
                }
            }
        }
    }

    pub(super) fn handle_dialog_mouse(&mut self, m: MouseInput) {
        let layout = {
            let Some(dialog) = self.dialog.as_ref() else {
                return;
            };
            dialog_layout(dialog, self.lang(), self.size)
        };
        if self.handle_dialog_scrollbar_mouse(&m, &layout) {
            return;
        }

        // The help dialog handles wheel scrolling, tabs, its scrollbar thumb, hint navigation
        // and its single Close button locally.
        let help_state = match self.dialog.as_ref() {
            Some(DialogState::Help(help)) => Some((help.scroll, help.tab)),
            _ => None,
        };
        if let Some((scroll, tab)) = help_state {
            if self.handle_dialog_hint_mouse(&m, &layout) {
                return;
            }
            let (_, max_scroll) = help_scroll_limits(self.lang(), &layout, tab);
            match m.kind {
                MouseKindDto::WheelUp => {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = scroll.saturating_sub(HELP_WHEEL_SCROLL_ROWS);
                    }
                    self.dirty = true;
                }
                MouseKindDto::WheelDown => {
                    if let Some(DialogState::Help(help)) = self.dialog.as_mut() {
                        help.scroll = scroll
                            .saturating_add(HELP_WHEEL_SCROLL_ROWS)
                            .min(max_scroll);
                    }
                    self.dirty = true;
                }
                MouseKindDto::Down
                    if m.button == Some(MouseButtonDto::Left)
                        && layout
                            .close
                            .is_some_and(|rect| rect_contains(rect, m.col, m.row)) =>
                {
                    self.close_dialog();
                }
                MouseKindDto::Down if m.button == Some(MouseButtonDto::Left) => {
                    if let Some(index) = layout
                        .help_tabs
                        .iter()
                        .position(|rect| rect_contains(*rect, m.col, m.row))
                    {
                        let changed = match self.dialog.as_mut() {
                            Some(DialogState::Help(help)) => help.select_tab(index),
                            _ => false,
                        };
                        if changed {
                            self.dirty = true;
                        }
                        return;
                    }
                    let in_hint = rect_contains(layout.hint, m.col, m.row);
                    if !rect_contains(layout.rect, m.col, m.row) && !in_hint {
                        self.close_dialog();
                    }
                }
                _ => {}
            }
            return;
        }

        // Pointer movement tracks the hovered settings row for its highlight, and while a
        // dropdown is open highlights the option under the cursor.
        if m.kind == MouseKindDto::Move {
            let popup = match self.dialog.as_ref() {
                Some(DialogState::Settings(form)) => {
                    select_popup_layout(form, &layout, self.lang(), self.size)
                }
                _ => None,
            };
            let hovered_row = if popup.is_some() {
                None
            } else {
                layout.settings.as_ref().and_then(|settings| {
                    settings
                        .rows
                        .iter()
                        .position(|row| rect_contains(*row, m.col, m.row))
                })
            };
            let hovered_option = popup.and_then(|popup| popup.option_at(m.col, m.row));
            let field_count = self
                .dialog
                .as_ref()
                .and_then(|dialog| match dialog {
                    DialogState::Settings(form) => Some(form.fields.len()),
                    _ => None,
                })
                .unwrap_or(0);
            let mut changed = false;
            if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                if form.set_hovered_field(hovered_row, field_count) {
                    changed = true;
                }
                if let Some(option) = hovered_option
                    && form.highlighted_option != option
                {
                    form.highlighted_option = option;
                    changed = true;
                }
            }
            if changed {
                self.dirty = true;
            }
            return;
        }

        if matches!(
            m.kind,
            MouseKindDto::WheelUp
                | MouseKindDto::WheelDown
                | MouseKindDto::WheelLeft
                | MouseKindDto::WheelRight
        ) {
            let popup = match self.dialog.as_ref() {
                Some(DialogState::Settings(form)) => {
                    select_popup_layout(form, &layout, self.lang(), self.size)
                }
                _ => None,
            };
            if let Some(popup) = popup
                && rect_contains(popup.rect, m.col, m.row)
                && matches!(m.kind, MouseKindDto::WheelUp | MouseKindDto::WheelDown)
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                let max = popup.option_count.saturating_sub(1);
                let current = form.highlighted_option.min(max);
                let next = if m.kind == MouseKindDto::WheelUp {
                    current.saturating_sub(POPUP_WHEEL_ROWS)
                } else {
                    current.saturating_add(POPUP_WHEEL_ROWS).min(max)
                };
                if form.highlighted_option != next {
                    form.highlighted_option = next;
                    self.dirty = true;
                }
                return;
            }
            if self.handle_dialog_hint_mouse(&m, &layout) {
                return;
            }
            return;
        }
        if m.kind != MouseKindDto::Down || m.button != Some(MouseButtonDto::Left) {
            return;
        }

        // An open dropdown swallows clicks: an option click commits it, any other click only
        // closes the dropdown without activating the control underneath.
        let open_popup = match self.dialog.as_ref() {
            Some(DialogState::Settings(form)) => {
                select_popup_layout(form, &layout, self.lang(), self.size)
            }
            _ => None,
        };
        if let Some(popup) = open_popup {
            if let Some(option) = popup.option_at(m.col, m.row)
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                form.highlighted_option = option;
                let _ = form.commit_highlight();
                form.clear_error();
                self.dirty = true;
                return;
            }
            let on_backdrop = !rect_contains(layout.rect, m.col, m.row)
                && !rect_contains(layout.hint, m.col, m.row)
                && !rect_contains(popup.rect, m.col, m.row);
            if let Some(DialogState::Settings(form)) = self.dialog.as_mut() {
                form.close_select();
            }
            if on_backdrop {
                self.close_dialog();
                return;
            }
            self.dirty = true;
            return;
        }

        if self.handle_dialog_hint_mouse(&m, &layout) {
            return;
        }

        // A left click on the dimmed backdrop outside the dialog (and its hint line) cancels it,
        // matching the Cancel/No/Close button.
        if !rect_contains(layout.rect, m.col, m.row) && !rect_contains(layout.hint, m.col, m.row) {
            self.close_dialog();
            return;
        }

        if rect_contains(layout.save, m.col, m.row) {
            // Clicking Yes on a confirmation dialog accepts even while No is selected.
            if let Some(DialogState::Confirm(confirm)) = self.dialog.as_mut() {
                confirm.choice = ConfirmChoice::Yes;
            }
            self.submit_dialog();
            return;
        }
        if rect_contains(layout.cancel, m.col, m.row) {
            self.close_dialog();
            return;
        }
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            let Some(settings) = layout.settings.as_ref() else {
                return;
            };
            let hit_row = settings
                .rows
                .iter()
                .position(|row| rect_contains(*row, m.col, m.row));
            if let Some(index) = hit_row
                && let Some(DialogState::Settings(form)) = self.dialog.as_mut()
            {
                form.active_field = index;
                form.clear_error();
                if form.fields.get(index).is_some_and(SettingsValue::is_select) {
                    form.clear_hover();
                    form.open_active_select();
                } else {
                    form.close_select();
                    form.set_hovered_field(Some(index), form.fields.len());
                }
                self.dirty = true;
            }
            return;
        }
        if let Some(DialogState::NewWorkspace(ws)) = self.dialog.as_mut() {
            if layout
                .field_path
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                ws.active_field = 0;
                self.dirty = true;
            } else if layout
                .field_name
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                ws.active_field = 1;
                self.dirty = true;
            }
        }
        if let Some(DialogState::StartupCommand(startup)) = self.dialog.as_mut() {
            if layout
                .field_title
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
                || layout
                    .label_startup
                    .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                startup.active_field = STARTUP_COMMAND_FIELD;
                startup.error = None;
                self.dirty = true;
            } else if layout
                .field_startup_delay
                .is_some_and(|rect| rect_contains(rect, m.col, m.row))
                || layout
                    .label_startup_delay
                    .is_some_and(|rect| rect_contains(rect, m.col, m.row))
            {
                startup.active_field = STARTUP_DELAY_FIELD;
                startup.error = None;
                self.dirty = true;
            }
        }
    }

    fn submit_dialog(&mut self) {
        if matches!(self.dialog, Some(DialogState::Settings(_))) {
            self.submit_settings();
            return;
        }
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let lang = self.lang();
        match dialog {
            DialogState::NewWorkspace(mut ws) => {
                let path = ws.path.value.trim().to_string();
                if path.is_empty() {
                    ws.error = Some(i18n::t(lang, "error.path_required").to_string());
                    self.dialog = Some(DialogState::NewWorkspace(ws));
                    self.dirty = true;
                    return;
                }
                let name_text = ws.name.value.trim();
                let name = if name_text.is_empty() {
                    None
                } else {
                    Some(name_text.to_string())
                };
                self.send(ClientMsg::Command(Command::AddWorkspace { name, path }));
            }
            DialogState::Rename(rename) => {
                let text = rename.input.value.trim().to_string();
                if text.is_empty() {
                    // Empty input keeps the existing title unchanged (no command is sent).
                    self.dirty = true;
                    return;
                }
                match rename.target {
                    RenameTarget::Workspace(id) => {
                        self.send(ClientMsg::Command(Command::RenameWorkspace {
                            workspace: id,
                            name: text,
                        }));
                    }
                    RenameTarget::Tab(id) => {
                        self.send(ClientMsg::Command(Command::RenameTab {
                            tab: id,
                            title: Some(text),
                        }));
                    }
                    RenameTarget::Pane(id) => {
                        self.send(ClientMsg::Command(Command::RenamePane {
                            pane: id,
                            title: Some(text),
                        }));
                    }
                }
            }
            DialogState::StartupCommand(mut startup) => {
                let command = match normalize_startup_command(&startup.input.value) {
                    Ok(command) => command,
                    Err(error) => {
                        startup.error = Some(i18n::startup_command_error(lang, error));
                        self.dialog = Some(DialogState::StartupCommand(startup));
                        self.dirty = true;
                        return;
                    }
                };
                let delay_text = startup.delay_input.value.trim();
                let delay_ms = if delay_text.is_empty() {
                    0
                } else {
                    match delay_text.parse::<u32>() {
                        Ok(value) if value <= STARTUP_COMMAND_DELAY_MAX_MS => value,
                        _ => {
                            startup.error =
                                Some(i18n::t(lang, "error.startup_command_delay").to_string());
                            self.dialog = Some(DialogState::StartupCommand(startup));
                            self.dirty = true;
                            return;
                        }
                    }
                };
                self.send(ClientMsg::Command(Command::SetStartupCommand {
                    pane: startup.pane,
                    command,
                    delay_ms,
                }));
            }
            DialogState::Confirm(confirm) => {
                if confirm.choice == ConfirmChoice::Yes {
                    match confirm.action {
                        ConfirmAction::ClosePane(pane) => {
                            self.send(ClientMsg::Command(Command::ClosePane { pane }));
                        }
                        ConfirmAction::CloseTab(tab) => {
                            self.send(ClientMsg::Command(Command::CloseTab { tab }));
                        }
                        ConfirmAction::RemoveWorkspace(workspace) => {
                            self.send(ClientMsg::Command(Command::RemoveWorkspace { workspace }));
                        }
                        ConfirmAction::StopWorkspaceSessions(workspace) => {
                            self.send(ClientMsg::Command(Command::StopWorkspaceSessions {
                                workspace,
                            }));
                        }
                    }
                }
            }
            DialogState::Settings(_) => {}
            DialogState::Help(_) => {}
        }
        self.dirty = true;
    }
}

/// Result of feeding one key event to a text input.
#[derive(Debug, Clone, Copy, Default)]
struct InputKeyResult {
    edited: bool,
    moved: bool,
}

/// Applies familiar text-editing chords and cursor movement to `input`.
fn handle_text_input_key(
    input: &mut TextInput,
    key: &KeyEvent,
    read_clipboard: fn() -> Option<String>,
    write_clipboard: fn(&str) -> bool,
) -> InputKeyResult {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let sup = key.modifiers.contains(KeyModifiers::SUPER);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL) && !alt && !sup;
    let mut result = InputKeyResult::default();
    match key.code {
        KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
            'a' => {
                input.select_all();
                result.moved = true;
            }
            'c' => {
                if let Some(text) = input.copy_selection() {
                    let _ = write_clipboard(&text);
                }
            }
            'x' => {
                if let Some(text) = input.cut_selection() {
                    let _ = write_clipboard(&text);
                    result.edited = true;
                }
            }
            'v' => {
                if let Some(text) = read_clipboard() {
                    let before = input.value.clone();
                    input.insert_str(&text);
                    if input.value != before {
                        result.edited = true;
                    }
                }
            }
            'u' => {
                let before = input.value.clone();
                input.clear();
                if input.value != before {
                    result.edited = true;
                }
            }
            'z' if shift => {
                result.edited = input.redo();
            }
            'z' => {
                result.edited = input.undo();
            }
            'y' => {
                result.edited = input.redo();
            }
            _ => {}
        },
        KeyCode::Char(c) if !alt && !sup => {
            if !c.is_control() {
                input.insert_char(c);
                result.edited = true;
            }
        }
        KeyCode::Backspace => {
            if ctrl {
                input.delete_word_left();
            } else {
                input.backspace();
            }
            result.edited = true;
        }
        KeyCode::Delete => {
            if ctrl {
                input.delete_word_right();
            } else {
                input.delete();
            }
            result.edited = true;
        }
        KeyCode::Left => {
            match (ctrl, shift) {
                (true, true) => input.word_left_extend(),
                (true, false) => input.word_left(),
                (false, true) => input.left_extend(),
                (false, false) => input.left(),
            }
            result.moved = true;
        }
        KeyCode::Right => {
            match (ctrl, shift) {
                (true, true) => input.word_right_extend(),
                (true, false) => input.word_right(),
                (false, true) => input.right_extend(),
                (false, false) => input.right(),
            }
            result.moved = true;
        }
        KeyCode::Home => {
            if shift {
                input.home_extend();
            } else {
                input.home();
            }
            result.moved = true;
        }
        KeyCode::End => {
            if shift {
                input.end_extend();
            } else {
                input.end();
            }
            result.moved = true;
        }
        _ => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_CLIPBOARD: Mutex<Option<String>> = Mutex::new(None);

    fn test_read_clipboard() -> Option<String> {
        TEST_CLIPBOARD.lock().ok().and_then(|guard| guard.clone())
    }

    fn test_write_clipboard(text: &str) -> bool {
        let Ok(mut guard) = TEST_CLIPBOARD.lock() else {
            return false;
        };
        *guard = Some(text.to_string());
        true
    }

    fn press(input: &mut TextInput, code: KeyCode, modifiers: KeyModifiers) -> InputKeyResult {
        handle_text_input_key(
            input,
            &KeyEvent::new(code, modifiers),
            test_read_clipboard,
            test_write_clipboard,
        )
    }

    #[test]
    fn input_key_handler_handles_selection_clipboard_undo_and_word_keys() {
        if let Ok(mut guard) = TEST_CLIPBOARD.lock() {
            *guard = None;
        }
        let mut input = TextInput::new("hello world");
        let selected = press(&mut input, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert!(selected.moved);
        assert_eq!(input.selected_text(), Some("hello world"));
        let copied = press(&mut input, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(!copied.edited && !copied.moved);
        assert_eq!(test_read_clipboard().as_deref(), Some("hello world"));
        let cut = press(&mut input, KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert!(cut.edited);
        assert_eq!(input.value, "");
        assert_eq!(test_read_clipboard().as_deref(), Some("hello world"));
        let undone = press(&mut input, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert!(undone.edited);
        assert_eq!(input.value, "hello world");
        let redone = press(&mut input, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(redone.edited);
        assert_eq!(input.value, "");
        let undone = press(&mut input, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert!(undone.edited);
        press(&mut input, KeyCode::Char('a'), KeyModifiers::CONTROL);
        let cleared = press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert!(cleared.edited);
        assert_eq!(input.value, "");
        let pasted = press(&mut input, KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert!(pasted.edited);
        assert_eq!(input.value, "hello world");

        // Shift+Left selects one character; Ctrl+X cuts it, undo/redo and Ctrl+Shift+Z work.
        press(&mut input, KeyCode::End, KeyModifiers::NONE);
        let moved = press(&mut input, KeyCode::Left, KeyModifiers::SHIFT);
        assert!(moved.moved);
        assert_eq!(input.selected_text(), Some("d"));
        press(&mut input, KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert_eq!(input.value, "hello worl");
        assert_eq!(test_read_clipboard().as_deref(), Some("d"));
        press(&mut input, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(input.value, "hello world");
        press(
            &mut input,
            KeyCode::Char('z'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert_eq!(input.value, "hello worl");

        // Ctrl+Backspace deletes the previous word and Ctrl+Z restores it.
        let deleted = press(&mut input, KeyCode::Backspace, KeyModifiers::CONTROL);
        assert!(deleted.edited);
        assert_eq!(input.value, "hello ");
        press(&mut input, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(input.value, "hello worl");

        // Ctrl+Left moves by word, Ctrl+Right moves forward by word.
        press(&mut input, KeyCode::Home, KeyModifiers::NONE);
        press(&mut input, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(input.cursor, 5);
        press(&mut input, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(input.cursor, 10);
        press(&mut input, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(input.cursor, 6);
    }
}
