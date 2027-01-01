//! Client-side modal dialogs: single-line text editing, dialog state and pure layout math.

use ratatui::layout::Rect;
use unicode_width::UnicodeWidthChar;

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;
use crate::model::{PaneId, TabId, WorkspaceId};

use super::hints::{HELP_TAB_COUNT, help_row_count, help_tab_titles};
use super::settings::{FIELD_COUNT, SettingsForm, description_key, starts_group};

/// Maximum dialog width in cells.
pub const DIALOG_MAX_WIDTH: u16 = 60;
/// Maximum width of the settings dialog in cells.
pub const SETTINGS_MAX_WIDTH: u16 = 64;
/// Maximum width of the help dialog in cells.
pub const HELP_MAX_WIDTH: u16 = 96;
/// Maximum height of the help dialog in cells.
pub const HELP_MAX_HEIGHT: u16 = 27;
/// Horizontal padding between the help dialog border and its content on each side.
pub const HELP_HPAD: u16 = 2;
/// Padding inside each help tab fill on both the left and right sides.
pub const HELP_TAB_HPAD: u16 = 1;
/// Blank cells separating adjacent help tab blocks.
const HELP_TAB_GAP: u16 = 1;
/// Horizontal padding between the dialog border and its content on each side.
pub const DIALOG_HPAD: u16 = 1;
/// Vertical padding rows between the dialog border and its content (top and bottom).
pub const DIALOG_VPAD: u16 = 1;
/// Preferred vertical spacing between logical dialog groups and before the error row.
pub const DIALOG_VGAP: u16 = 1;
/// Preferred gap between dialog buttons.
pub const DIALOG_BUTTON_GAP: u16 = 2;
/// Width of the label column inside the settings dialog (fits the longest Russian label).
pub const SETTINGS_LABEL_WIDTH: u16 = 30;
/// Horizontal chrome of the dropdown popup: 2 borders + 2 padding + 2 marker cells.
pub const SELECT_POPUP_CHROME: u16 = 6;
/// Extra option width reserved for preview selects (color swatch or cursor preview cell plus a
/// separating space).
pub const SELECT_POPUP_SWATCH_WIDTH: u16 = 2;

/// Maximum number of undo snapshots kept per text input.
const TEXT_INPUT_UNDO_LIMIT: usize = 100;

/// Saved editing state used by undo/redo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TextInputSnapshot {
    value: String,
    cursor: usize,
}

/// A single-line text input with a byte-index cursor kept on a character boundary, optional
/// selection anchor and undo/redo history.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize,
    selection_anchor: Option<usize>,
    undo_stack: Vec<TextInputSnapshot>,
    redo_stack: Vec<TextInputSnapshot>,
}

impl TextInput {
    /// Creates an input pre-filled with `value`; the cursor starts at the end.
    pub fn new(value: impl Into<String>) -> TextInput {
        let value = value.into();
        let cursor = value.len();
        TextInput {
            value,
            cursor,
            selection_anchor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    fn normalize_offset(value: &str, offset: usize) -> usize {
        let mut offset = offset.min(value.len());
        while offset > 0 && !value.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn clamp_cursor(&mut self) {
        self.cursor = Self::normalize_offset(&self.value, self.cursor);
        if let Some(anchor) = self.selection_anchor {
            let anchor = Self::normalize_offset(&self.value, anchor);
            self.selection_anchor = (anchor != self.cursor).then_some(anchor);
        }
    }

    /// Returns the selected byte range in reading order, or `None` when nothing is selected.
    pub fn selected_range(&self) -> Option<(usize, usize)> {
        let cursor = Self::normalize_offset(&self.value, self.cursor);
        let anchor = Self::normalize_offset(&self.value, self.selection_anchor?);
        if anchor == cursor {
            return None;
        }
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    /// Returns the selected text, if any.
    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selected_range()?;
        self.value.get(start..end)
    }

    /// Copies the selected text without modifying the input.
    pub fn copy_selection(&self) -> Option<String> {
        self.selected_text().map(str::to_string)
    }

    /// Removes the selected text and returns it for clipboard cut.
    pub fn cut_selection(&mut self) -> Option<String> {
        let text = self.copy_selection()?;
        let (start, end) = self.selected_range()?;
        self.replace_range(start, end, "");
        Some(text)
    }

    /// Selects the whole value.
    pub fn select_all(&mut self) {
        self.clamp_cursor();
        if self.value.is_empty() {
            self.cursor = 0;
            self.selection_anchor = None;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = self.value.len();
        }
    }

    /// Clears any active selection without moving the cursor.
    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    fn snapshot(&self) -> TextInputSnapshot {
        TextInputSnapshot {
            value: self.value.clone(),
            cursor: Self::normalize_offset(&self.value, self.cursor),
        }
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(self.snapshot());
        if self.undo_stack.len() > TEXT_INPUT_UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// Restores the previous edit state. Returns `true` when history had an entry.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.snapshot());
        self.value = previous.value;
        self.cursor = previous.cursor;
        self.selection_anchor = None;
        self.clamp_cursor();
        true
    }

    /// Reapplies an undone edit state. Returns `true` when history had an entry.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.snapshot());
        self.value = next.value;
        self.cursor = next.cursor;
        self.selection_anchor = None;
        self.clamp_cursor();
        true
    }

    fn replace_range(&mut self, start: usize, end: usize, replacement: &str) -> bool {
        let start = Self::normalize_offset(&self.value, start);
        let end = Self::normalize_offset(&self.value, end).max(start);
        if self.value.get(start..end).is_none() {
            return false;
        }
        if self.value[start..end] == *replacement {
            self.cursor = start + replacement.len();
            self.selection_anchor = None;
            return false;
        }
        self.push_undo();
        self.value.replace_range(start..end, replacement);
        self.cursor = start + replacement.len();
        self.selection_anchor = None;
        true
    }

    /// Inserts a character at the cursor, replacing the selection. Control characters are ignored.
    pub fn insert_char(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        let mut buf = [0u8; 4];
        self.insert_str(c.encode_utf8(&mut buf));
    }

    /// Inserts text at the cursor, replacing the selection and dropping control characters
    /// (single-line fields).
    pub fn insert_str(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        self.clamp_cursor();
        let (start, end) = self.selected_range().unwrap_or((self.cursor, self.cursor));
        self.replace_range(start, end, &filtered);
    }

    pub fn backspace(&mut self) {
        self.clamp_cursor();
        if let Some((start, end)) = self.selected_range() {
            self.replace_range(start, end, "");
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let Some((start, _)) = Self::prev_char(&self.value, self.cursor) else {
            return;
        };
        self.replace_range(start, self.cursor, "");
    }

    pub fn delete(&mut self) {
        self.clamp_cursor();
        if let Some((start, end)) = self.selected_range() {
            self.replace_range(start, end, "");
            return;
        }
        let Some((index, ch)) = Self::next_char(&self.value, self.cursor) else {
            return;
        };
        self.replace_range(index, index + ch.len_utf8(), "");
    }

    /// Deletes the selection or the previous word (`Ctrl+Backspace`).
    pub fn delete_word_left(&mut self) {
        self.clamp_cursor();
        if let Some((start, end)) = self.selected_range() {
            self.replace_range(start, end, "");
            return;
        }
        let start = Self::prev_word_boundary(&self.value, self.cursor);
        if start < self.cursor {
            self.replace_range(start, self.cursor, "");
        }
    }

    /// Deletes the selection or the next word (`Ctrl+Delete`).
    pub fn delete_word_right(&mut self) {
        self.clamp_cursor();
        if let Some((start, end)) = self.selected_range() {
            self.replace_range(start, end, "");
            return;
        }
        let end = Self::next_word_boundary(&self.value, self.cursor);
        if end > self.cursor {
            self.replace_range(self.cursor, end, "");
        }
    }

    fn prev_char(value: &str, offset: usize) -> Option<(usize, char)> {
        let offset = Self::normalize_offset(value, offset);
        if offset == 0 {
            return None;
        }
        value[..offset].char_indices().next_back()
    }

    fn next_char(value: &str, offset: usize) -> Option<(usize, char)> {
        let offset = Self::normalize_offset(value, offset);
        value[offset..]
            .char_indices()
            .next()
            .map(|(index, ch)| (offset + index, ch))
    }

    fn prev_word_boundary(value: &str, offset: usize) -> usize {
        let mut pos = Self::normalize_offset(value, offset);
        while let Some((index, ch)) = Self::prev_char(value, pos) {
            if !ch.is_whitespace() {
                break;
            }
            pos = index;
        }
        while let Some((index, ch)) = Self::prev_char(value, pos) {
            if ch.is_whitespace() {
                break;
            }
            pos = index;
        }
        pos
    }

    fn next_word_boundary(value: &str, offset: usize) -> usize {
        let mut pos = Self::normalize_offset(value, offset);
        while let Some((index, ch)) = Self::next_char(value, pos) {
            if !ch.is_whitespace() {
                break;
            }
            pos = index + ch.len_utf8();
        }
        while let Some((index, ch)) = Self::next_char(value, pos) {
            if ch.is_whitespace() {
                break;
            }
            pos = index + ch.len_utf8();
        }
        pos
    }

    fn set_cursor(&mut self, target: usize, extend: bool) {
        self.clamp_cursor();
        let target = Self::normalize_offset(&self.value, target);
        if extend {
            let anchor = self.selection_anchor.unwrap_or(self.cursor);
            let anchor = Self::normalize_offset(&self.value, anchor);
            self.selection_anchor = (anchor != target).then_some(anchor);
            self.cursor = target;
        } else {
            self.selection_anchor = None;
            self.cursor = target;
        }
    }

    fn move_left(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((start, _)) = self.selected_range() {
            self.set_cursor(start, false);
            return;
        }
        let target = Self::prev_char(&self.value, self.cursor)
            .map(|(index, _)| index)
            .unwrap_or(0);
        self.set_cursor(target, extend);
    }

    fn move_right(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((_, end)) = self.selected_range() {
            self.set_cursor(end, false);
            return;
        }
        let target = Self::next_char(&self.value, self.cursor)
            .map(|(index, ch)| index + ch.len_utf8())
            .unwrap_or(self.value.len());
        self.set_cursor(target, extend);
    }

    fn move_word_left(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((start, _)) = self.selected_range() {
            self.set_cursor(start, false);
            return;
        }
        let target = Self::prev_word_boundary(&self.value, self.cursor);
        self.set_cursor(target, extend);
    }

    fn move_word_right(&mut self, extend: bool) {
        self.clamp_cursor();
        if !extend && let Some((_, end)) = self.selected_range() {
            self.set_cursor(end, false);
            return;
        }
        let target = Self::next_word_boundary(&self.value, self.cursor);
        self.set_cursor(target, extend);
    }

    pub fn left(&mut self) {
        self.move_left(false);
    }

    pub fn left_extend(&mut self) {
        self.move_left(true);
    }

    pub fn right(&mut self) {
        self.move_right(false);
    }

    pub fn right_extend(&mut self) {
        self.move_right(true);
    }

    pub fn word_left(&mut self) {
        self.move_word_left(false);
    }

    pub fn word_left_extend(&mut self) {
        self.move_word_left(true);
    }

    pub fn word_right(&mut self) {
        self.move_word_right(false);
    }

    pub fn word_right_extend(&mut self) {
        self.move_word_right(true);
    }

    pub fn home(&mut self) {
        self.set_cursor(0, false);
    }

    pub fn home_extend(&mut self) {
        self.set_cursor(0, true);
    }

    pub fn end(&mut self) {
        self.set_cursor(self.value.len(), false);
    }

    pub fn end_extend(&mut self) {
        self.set_cursor(self.value.len(), true);
    }

    pub fn clear(&mut self) {
        if self.value.is_empty() {
            self.selection_anchor = None;
            self.cursor = 0;
            return;
        }
        self.push_undo();
        self.value.clear();
        self.cursor = 0;
        self.selection_anchor = None;
    }

    /// Number of characters before the cursor (used by renderers and tests).
    pub fn cursor_char_index(&self) -> usize {
        let cursor = Self::normalize_offset(&self.value, self.cursor);
        self.value[..cursor].chars().count()
    }
}

/// Which object a rename dialog edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameTarget {
    Workspace(WorkspaceId),
    Tab(TabId),
    Pane(PaneId),
}

/// Which irreversible action a confirmation dialog guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    ClosePane(PaneId),
    CloseTab(TabId),
    RemoveWorkspace(WorkspaceId),
    StopWorkspaceSessions(WorkspaceId),
}

impl ConfirmAction {
    /// i18n key of the question shown for this action.
    pub fn message_key(self) -> &'static str {
        match self {
            ConfirmAction::ClosePane(_) => "dialog.confirm.close_pane",
            ConfirmAction::CloseTab(_) => "dialog.confirm.close_tab",
            ConfirmAction::RemoveWorkspace(_) => "dialog.confirm.remove_workspace",
            ConfirmAction::StopWorkspaceSessions(_) => "dialog.confirm.stop_workspace_sessions",
        }
    }
}

/// Choice selected in a confirmation dialog; the safe choice is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmChoice {
    #[default]
    No,
    Yes,
}

/// State of a confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub action: ConfirmAction,
    pub choice: ConfirmChoice,
}

impl ConfirmDialog {
    /// Creates a confirmation dialog defaulting to **No**.
    pub fn new(action: ConfirmAction) -> ConfirmDialog {
        ConfirmDialog {
            action,
            choice: ConfirmChoice::No,
        }
    }
}

/// Fields of the "New workspace" dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspaceDialog {
    pub path: TextInput,
    pub name: TextInput,
    /// `0` = path field, `1` = name field.
    pub active_field: usize,
    pub error: Option<String>,
}

/// Fields of a rename dialog (workspace, tab or pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDialog {
    pub target: RenameTarget,
    pub input: TextInput,
    /// Previous name shown as an inline placeholder while the input is empty.
    pub placeholder: String,
    pub error: Option<String>,
}

/// Field index of the command input in [`StartupCommandDialog`].
pub const STARTUP_COMMAND_FIELD: usize = 0;
/// Field index of the delay input in [`StartupCommandDialog`].
pub const STARTUP_DELAY_FIELD: usize = 1;

/// Fields of the pane startup command dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupCommandDialog {
    pub pane: PaneId,
    pub input: TextInput,
    /// Delay in milliseconds before the command runs on restore (empty means `0`).
    pub delay_input: TextInput,
    /// `STARTUP_COMMAND_FIELD` (command) or `STARTUP_DELAY_FIELD` (delay).
    pub active_field: usize,
    pub error: Option<String>,
}

/// State of the full help dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpDialog {
    /// Formatted prefix key shown in the shortcut list.
    pub prefix_display: String,
    /// Index of the active horizontal help tab.
    pub tab: usize,
    /// Index of the first visible row of the active tab.
    pub scroll: usize,
}

impl HelpDialog {
    pub fn new(prefix_display: impl Into<String>) -> HelpDialog {
        HelpDialog {
            prefix_display: prefix_display.into(),
            tab: 0,
            scroll: 0,
        }
    }

    /// Switches to tab `tab` (clamped to the available tab count) and resets scrolling.
    pub fn select_tab(&mut self, tab: usize) -> bool {
        let tab = tab.min(HELP_TAB_COUNT.saturating_sub(1));
        if self.tab == tab {
            return false;
        }
        self.tab = tab;
        self.scroll = 0;
        true
    }
}

/// An open modal dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogState {
    NewWorkspace(NewWorkspaceDialog),
    Rename(RenameDialog),
    StartupCommand(StartupCommandDialog),
    Confirm(ConfirmDialog),
    Settings(SettingsForm),
    Help(HelpDialog),
}

impl DialogState {
    /// i18n key of the dialog title.
    pub fn title_key(&self) -> &'static str {
        match self {
            DialogState::NewWorkspace(_) => "dialog.new_workspace.title",
            DialogState::Rename(rename) => match rename.target {
                RenameTarget::Workspace(_) => "dialog.rename_workspace.title",
                RenameTarget::Tab(_) => "dialog.rename_tab.title",
                RenameTarget::Pane(_) => "dialog.rename_pane.title",
            },
            DialogState::StartupCommand(_) => "dialog.startup_command.title",
            DialogState::Confirm(_) => "dialog.confirm.title",
            DialogState::Settings(_) => "settings.title",
            DialogState::Help(_) => "help.title",
        }
    }

    /// The text input currently receiving typed characters, if the active field is a text
    /// input (the settings screen focuses selects as well).
    pub fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        match self {
            DialogState::NewWorkspace(dialog) => {
                let field = usize::from(dialog.active_field != 0);
                if field == 0 {
                    Some(&mut dialog.path)
                } else {
                    Some(&mut dialog.name)
                }
            }
            DialogState::Rename(dialog) => Some(&mut dialog.input),
            DialogState::StartupCommand(dialog) => Some(match dialog.active_field {
                STARTUP_DELAY_FIELD => &mut dialog.delay_input,
                _ => &mut dialog.input,
            }),
            DialogState::Settings(form) => form.active_text_mut(),
            DialogState::Confirm(_) | DialogState::Help(_) => None,
        }
    }

    /// Whether the dialog currently draws an editable text cursor (a text field is active; a
    /// settings select field is not a text input).
    pub fn has_text_cursor(&self) -> bool {
        match self {
            DialogState::NewWorkspace(_)
            | DialogState::Rename(_)
            | DialogState::StartupCommand(_) => true,
            DialogState::Settings(form) => form.active_is_text(),
            DialogState::Confirm(_) | DialogState::Help(_) => false,
        }
    }

    pub fn clear_error(&mut self) {
        match self {
            DialogState::NewWorkspace(dialog) => dialog.error = None,
            DialogState::Rename(dialog) => dialog.error = None,
            DialogState::StartupCommand(dialog) => dialog.error = None,
            DialogState::Settings(form) => form.clear_error(),
            DialogState::Confirm(_) | DialogState::Help(_) => {}
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            DialogState::NewWorkspace(dialog) => dialog.error.as_deref(),
            DialogState::Rename(dialog) => dialog.error.as_deref(),
            DialogState::StartupCommand(dialog) => dialog.error.as_deref(),
            DialogState::Settings(form) => form.error.as_ref().map(|(_, text)| text.as_str()),
            DialogState::Confirm(_) | DialogState::Help(_) => None,
        }
    }
}

/// Screen rectangles of the settings rows and buttons (shared by render and hit-testing).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsLayout {
    /// One full-width interior row per settings field, in [`FIELD_COUNT`] order.
    pub rows: Vec<Rect>,
    /// Description of the active setting drawn at the bottom of the dialog above the footer.
    pub description: Option<Rect>,
    pub error: Option<Rect>,
    pub hint: Rect,
    pub save_button: Rect,
    pub cancel_button: Rect,
}

/// Screen rectangles of an open dialog, shared by rendering and mouse hit-testing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DialogLayout {
    pub rect: Rect,
    pub label_path: Option<Rect>,
    pub field_path: Option<Rect>,
    pub label_name: Option<Rect>,
    pub field_name: Option<Rect>,
    pub label_startup: Option<Rect>,
    pub field_title: Option<Rect>,
    pub label_startup_delay: Option<Rect>,
    pub field_startup_delay: Option<Rect>,
    /// Wrapped question body rows of a confirmation dialog (height equals the line count).
    pub message: Option<Rect>,
    /// Wrapped description of the active setting above the settings footer.
    pub description: Option<Rect>,
    pub error: Option<Rect>,
    /// Footer separator row (`├───┤`) between the content and the buttons.
    pub separator: Option<Rect>,
    /// Hint line drawn directly below the dialog's bottom border (outside `rect`).
    pub hint: Rect,
    pub save: Rect,
    pub cancel: Rect,
    pub settings: Option<SettingsLayout>,
    /// Clickable horizontal tab rectangles of the help dialog.
    pub help_tabs: Vec<Rect>,
    /// Visible scrollable body of the help dialog.
    pub help: Option<Rect>,
    /// Single Close button of the help dialog.
    pub close: Option<Rect>,
}

/// Greedily wraps `text` into lines of at most `max_width` display cells.
///
/// Wide characters count as two cells; spaces at wrapped line starts are dropped.
pub(crate) fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_width = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            lines.push(std::mem::take(&mut line));
            line_width = 0;
            continue;
        }
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if line_width.saturating_add(width) > max_width && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            line_width = 0;
            if ch == ' ' {
                continue;
            }
        }
        if line.is_empty() && ch == ' ' && !lines.is_empty() {
            continue;
        }
        line.push(ch);
        line_width = line_width.saturating_add(width);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Greedily wraps `text` into lines of at most `max_width` display cells, preferring word
/// boundaries and splitting an over-long word only when it cannot fit on its own line.
///
/// Wide characters count as two cells; spaces at wrapped line starts are dropped.
pub(crate) fn wrap_words(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_width = 0usize;
        for word in paragraph.split_whitespace() {
            let word_width = display_width(word);
            let gap = usize::from(!line.is_empty());
            if line_width.saturating_add(gap).saturating_add(word_width) <= max_width {
                if gap > 0 {
                    line.push(' ');
                    line_width = line_width.saturating_add(1);
                }
                line.push_str(word);
                line_width = line_width.saturating_add(word_width);
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line_width = 0;
            }
            if word_width <= max_width {
                line.push_str(word);
                line_width = word_width;
                continue;
            }
            for ch in word.chars() {
                let width = UnicodeWidthChar::width(ch).unwrap_or(0);
                if line_width.saturating_add(width) > max_width && !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0;
                }
                line.push(ch);
                line_width = line_width.saturating_add(width);
            }
        }
        if !line.is_empty() || lines.is_empty() {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Computes the clickable rectangles for the filled horizontal help tabs within `width` cells.
/// Each tab includes one cell of padding on both sides inside its fill; adjacent tabs are
/// separated by one blank cell and have no separator lines.
fn help_tab_rects(lang: Lang, x: u16, y: u16, width: u16) -> Vec<Rect> {
    let titles = help_tab_titles(lang);
    let right = x.saturating_add(width);
    let mut cursor = x;
    let mut rects = Vec::with_capacity(titles.len());
    for (index, title) in titles.iter().enumerate() {
        if index > 0 {
            cursor = cursor.saturating_add(HELP_TAB_GAP);
        }
        let title_w = u16::try_from(display_width(title)).unwrap_or(u16::MAX);
        let full_w = title_w.saturating_add(HELP_TAB_HPAD.saturating_mul(2));
        let visible_w = full_w.min(right.saturating_sub(cursor));
        if visible_w > 0 {
            rects.push(Rect::new(cursor, y, visible_w, 1));
        } else {
            rects.push(Rect::default());
        }
        cursor = cursor.saturating_add(full_w);
    }
    rects
}

/// Builds the layout of the full help dialog with a horizontal tab bar and a scrollable body.
fn help_dialog_layout(lang: Lang, size: (u16, u16)) -> DialogLayout {
    let (cols, rows) = size;
    if cols == 0 || rows == 0 {
        return DialogLayout::default();
    }
    let max_width = if cols > 2 { cols - 2 } else { cols };
    let width = HELP_MAX_WIDTH.min(max_width).max(1).min(cols);
    let x = cols.saturating_sub(width) / 2;
    let hpad = if width >= 8 {
        HELP_HPAD.min(width.saturating_sub(2) / 2)
    } else if width >= 4 {
        DIALOG_HPAD.min(width.saturating_sub(2) / 2)
    } else {
        0
    };
    let content_w = width.saturating_sub(2 + 2 * hpad);
    let max_height = if rows > 1 {
        rows.saturating_sub(1).min(HELP_MAX_HEIGHT)
    } else {
        rows
    }
    .max(1);
    let height = max_height;
    let pair_height = height.saturating_add(u16::from(height > 0));
    let y = if rows == 0 || height == 0 {
        0
    } else if pair_height <= rows {
        (rows - pair_height) / 2
    } else {
        0
    };
    let rect = Rect::new(x, y, width, height);

    let content_x = rect
        .x
        .saturating_add(1)
        .saturating_add(hpad)
        .min(rect.right().saturating_sub(1).max(rect.x));

    let close_label = i18n::t(lang, "dialog.button.close");
    let mut close_w = u16::try_from(display_width(close_label))
        .unwrap_or(u16::MAX)
        .min(content_w);
    let mut layout = DialogLayout {
        rect,
        ..DialogLayout::default()
    };
    let content_top = rect.y.saturating_add(1);
    let (content_bottom, footer) = if height >= 4 {
        let sep_y = rect.bottom().saturating_sub(3);
        let buttons_y = rect.bottom().saturating_sub(2);
        layout.separator = Some(Rect::new(
            rect.x.saturating_add(1),
            sep_y,
            width.saturating_sub(2),
            u16::from(width > 2),
        ));
        (sep_y, Some(buttons_y))
    } else if height == 3 {
        (
            rect.bottom().saturating_sub(1),
            Some(rect.bottom().saturating_sub(2)),
        )
    } else {
        (rect.bottom().saturating_sub(1), None)
    };
    if content_w > 0 {
        let inner_h = content_bottom.saturating_sub(content_top);
        if inner_h >= 4 {
            // One blank row separates the top border from the tab bar, and another separates
            // the tabs from the scrollable body.
            let tab_y = content_top.saturating_add(1);
            layout.help_tabs = help_tab_rects(lang, content_x, tab_y, content_w);
            let body_y = tab_y.saturating_add(2);
            // Mirror the gap below the tabs above the footer, keeping at least one row.
            let body_h = content_bottom
                .saturating_sub(body_y)
                .saturating_sub(1)
                .max(1);
            layout.help = Some(Rect::new(content_x, body_y, content_w, body_h));
        } else {
            let body_h = content_bottom.saturating_sub(content_top);
            if body_h > 0 {
                layout.help = Some(Rect::new(content_x, content_top, content_w, body_h));
            }
        }
    }
    if let Some(buttons_y) = footer {
        close_w = close_w.max(1).min(content_w.max(1));
        // The single Close button is right-aligned inside the dialog content area.
        let close_x = content_x.saturating_add(content_w.saturating_sub(close_w));
        layout.close = Some(Rect::new(close_x, buttons_y, close_w, 1));
    }
    let hint_y = rect.y.saturating_add(height);
    layout.hint = Rect::new(
        rect.x.saturating_add(1),
        hint_y,
        rect.width.saturating_sub(2),
        u16::from(height > 0 && rect.width > 2),
    );
    layout
}

/// Returns `(visible_rows, max_scroll)` for `tab` of the help dialog with `layout`.
pub fn help_scroll_limits(lang: Lang, layout: &DialogLayout, tab: usize) -> (usize, usize) {
    let total = layout
        .help
        .map_or(0, |rect| help_row_count(lang, tab, usize::from(rect.width)));
    let visible = layout.help.map_or(0, |rect| usize::from(rect.height));
    let max_scroll = total.saturating_sub(visible);
    (visible, max_scroll)
}

/// Screen rectangle of the help list's one-column scrollbar track when `tab` overflows.
pub fn help_scrollbar_track(lang: Lang, layout: &DialogLayout, tab: usize) -> Option<Rect> {
    let body = layout.help?;
    let (visible, max_scroll) = help_scroll_limits(lang, layout, tab);
    if visible == 0 || max_scroll == 0 || body.width <= 2 || body.height == 0 {
        return None;
    }
    Some(Rect::new(
        body.x.saturating_add(body.width.saturating_sub(1)),
        body.y,
        1,
        body.height,
    ))
}

/// Computes where the dialog and its widgets are drawn on a `size`-cell screen.
///
/// Content is padded horizontally by [`DIALOG_HPAD`] cell on both sides. Vertical padding of
/// [`DIALOG_VPAD`] blank rows belongs to the body: one blank row after the top border and one
/// blank row after the last body row (content or error), immediately before the footer separator.
/// Fields are grouped logically: rows inside a group are consecutive and a single blank row
/// separates groups. The footer is exactly a separator rule (`├───┤`), a plain-text button row
/// and the bottom border directly below the buttons (no padding row inside the footer). The hint
/// line sits outside the dialog border, directly below it. The dialog + hint pair is centered
/// vertically. On short screens the inter-group gaps collapse first, then the error gap, and
/// finally the body vertical padding shrinks to zero, so the dialog never overflows the screen.
pub fn dialog_layout(dialog: &DialogState, lang: Lang, size: (u16, u16)) -> DialogLayout {
    if matches!(dialog, DialogState::Help(_)) {
        return help_dialog_layout(lang, size);
    }
    let (cols, rows) = size;
    let has_error = dialog.error().is_some();
    let (max_dialog_width, group_breaks) = match dialog {
        DialogState::NewWorkspace(_) => (DIALOG_MAX_WIDTH, 1u16),
        DialogState::Rename(_) => (DIALOG_MAX_WIDTH, 0),
        DialogState::StartupCommand(_) => (DIALOG_MAX_WIDTH, 1),
        DialogState::Confirm(_) => (DIALOG_MAX_WIDTH, 0),
        DialogState::Settings(_) => (
            SETTINGS_MAX_WIDTH,
            super::settings::FIELD_GROUP_STARTS.len() as u16,
        ),
        DialogState::Help(_) => (HELP_MAX_WIDTH, 0),
    };
    let max_width = if cols > 2 {
        max_dialog_width.min(cols - 2)
    } else {
        cols
    };
    let width = if cols == 0 {
        0
    } else {
        max_width.max(1).min(cols)
    };
    let hpad = if width >= 4 {
        DIALOG_HPAD.min(width.saturating_sub(2) / 2)
    } else {
        0
    };
    let content_w = width.saturating_sub(2 + 2 * hpad);
    // Confirmation prompts wrap onto continuation rows so long questions stay fully readable.
    let field_rows = match dialog {
        DialogState::NewWorkspace(_) => 4u16,
        DialogState::Rename(_) => 1,
        DialogState::StartupCommand(_) => 4,
        DialogState::Confirm(confirm) => {
            let text = i18n::t(lang, confirm.action.message_key());
            let lines = wrap_words(text, usize::from(content_w));
            u16::try_from(lines.len().max(1)).unwrap_or(u16::MAX)
        }
        DialogState::Settings(_) => FIELD_COUNT as u16,
        DialogState::Help(_) => 0,
    };
    // The settings dialog shows the active field's description in its own block above the
    // footer. Its rows are added to the content and shrunk only when the screen is too short.
    let description_lines = match dialog {
        DialogState::Settings(form) => {
            let text = i18n::t(lang, description_key(form.active_field));
            wrap_text(text, usize::from(content_w))
        }
        _ => Vec::new(),
    };
    let mut description_rows = u16::try_from(description_lines.len()).unwrap_or(u16::MAX);
    // One blank row separates the settings list from the active-field description when room
    // allows; on short screens the gap collapses before the description itself is shortened.
    let mut description_gap = u16::from(description_rows > 0);

    // Interior rows: body top/bottom padding, content, group gaps, optional error row, footer
    // separator and buttons.
    let interior =
        |group_gap: u16, error_gap: u16, vpad: u16, desc_gap: u16, description: u16| -> u16 {
            let mut total = field_rows
                .saturating_add(desc_gap)
                .saturating_add(description)
                .saturating_add(group_gap.saturating_mul(group_breaks))
                .saturating_add(vpad.saturating_mul(2));
            if has_error {
                total = total.saturating_add(error_gap).saturating_add(1);
            }
            total
                .saturating_add(1) // footer separator
                .saturating_add(1) // button row
        };
    let mut group_gap = DIALOG_VGAP;
    let mut error_gap = DIALOG_VGAP;
    let mut vpad = DIALOG_VPAD;
    // The dialog needs its two border rows plus one hint row below it.
    let fits = |g: u16, e: u16, v: u16, gap: u16, d: u16| {
        interior(g, e, v, gap, d).saturating_add(3) <= rows
    };
    if !fits(
        group_gap,
        error_gap,
        vpad,
        description_gap,
        description_rows,
    ) {
        group_gap = 0;
    }
    if !fits(
        group_gap,
        error_gap,
        vpad,
        description_gap,
        description_rows,
    ) {
        error_gap = 0;
    }
    if !fits(
        group_gap,
        error_gap,
        vpad,
        description_gap,
        description_rows,
    ) {
        vpad = 0;
    }
    if !fits(
        group_gap,
        error_gap,
        vpad,
        description_gap,
        description_rows,
    ) {
        description_gap = 0;
    }
    while description_rows > 0
        && !fits(
            group_gap,
            error_gap,
            vpad,
            description_gap,
            description_rows,
        )
    {
        description_rows -= 1;
    }
    let needed = interior(
        group_gap,
        error_gap,
        vpad,
        description_gap,
        description_rows,
    );
    let height = if rows == 0 {
        0
    } else {
        needed.saturating_add(2).min(rows).max(1)
    };
    let x = cols.saturating_sub(width) / 2;
    let pair_height = height.saturating_add(u16::from(height > 0));
    let y = if rows == 0 || height == 0 {
        0
    } else if pair_height <= rows {
        (rows - pair_height) / 2
    } else {
        0
    };
    let rect = Rect::new(x, y, width, height);

    let content_x = rect
        .x
        .saturating_add(1)
        .saturating_add(hpad)
        .min(rect.right().saturating_sub(1).max(rect.x));

    // Buttons are plain localized labels (no brackets). Confirmation dialogs place Yes in the
    // left (primary) slot and No in the right (cancel) slot.
    let (save_label, cancel_label) = if matches!(dialog, DialogState::Confirm(_)) {
        (
            i18n::t(lang, "dialog.button.yes"),
            i18n::t(lang, "dialog.button.no"),
        )
    } else {
        (
            i18n::t(lang, "dialog.button.save"),
            i18n::t(lang, "dialog.button.cancel"),
        )
    };
    let mut save_w = u16::try_from(display_width(save_label))
        .unwrap_or(u16::MAX)
        .min(content_w);
    let mut cancel_w = u16::try_from(display_width(cancel_label))
        .unwrap_or(u16::MAX)
        .min(content_w);
    let gap = if save_w
        .saturating_add(cancel_w)
        .saturating_add(DIALOG_BUTTON_GAP)
        <= content_w
    {
        DIALOG_BUTTON_GAP
    } else if save_w.saturating_add(cancel_w).saturating_add(1) <= content_w {
        1
    } else {
        0
    };
    if save_w.saturating_add(gap).saturating_add(cancel_w) > content_w {
        let budget = content_w.saturating_sub(gap);
        save_w = save_w.min(budget / 2);
        cancel_w = cancel_w.min(budget.saturating_sub(save_w));
    }
    let total = save_w.saturating_add(gap).saturating_add(cancel_w);
    let start = content_x.saturating_add(content_w.saturating_sub(total));

    let inner_rows = height.saturating_sub(2);
    let (buttons_y, button_h, separator, max_row_y) = if inner_rows >= 3 + 2 * vpad {
        // Footer is separator + button row directly above the bottom border; the body's bottom
        // padding row sits between the last body row and the separator.
        let buttons_y = rect.bottom().saturating_sub(2);
        let sep_y = buttons_y.saturating_sub(1);
        let sep = Rect::new(
            rect.x.saturating_add(1),
            sep_y,
            width.saturating_sub(2),
            u16::from(width > 2),
        );
        (
            buttons_y,
            u16::from(content_w > 0),
            Some(sep),
            sep_y.saturating_sub(1).saturating_sub(vpad),
        )
    } else if inner_rows == 2 {
        let buttons_y = rect.bottom().saturating_sub(2);
        (
            buttons_y,
            u16::from(content_w > 0),
            None,
            rect.y.saturating_add(1),
        )
    } else if inner_rows == 1 {
        (
            rect.y.saturating_add(1),
            u16::from(content_w > 0),
            None,
            rect.y.saturating_add(1),
        )
    } else {
        (rect.y, 0, None, rect.y)
    };
    let row_h = if inner_rows >= 2 && content_w > 0 {
        1
    } else {
        0
    };
    let first_row_y = rect.y.saturating_add(1).saturating_add(vpad);
    let row_rect_at = |offset: u16| -> Rect {
        let max_y = max_row_y.min(rect.bottom().saturating_sub(1)).max(rect.y);
        let y = first_row_y.saturating_add(offset).min(max_y);
        Rect::new(content_x, y, content_w, row_h)
    };

    let mut offset: u16 = 0;
    let mut layout = DialogLayout {
        rect,
        separator,
        ..DialogLayout::default()
    };
    match dialog {
        DialogState::NewWorkspace(_) => {
            layout.label_path = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
            layout.field_path = Some(row_rect_at(offset));
            offset = offset.saturating_add(1).saturating_add(group_gap);
            layout.label_name = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
            layout.field_name = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
        }
        DialogState::Rename(_) => {
            layout.field_title = Some(row_rect_at(offset));
        }
        DialogState::StartupCommand(_) => {
            layout.label_startup = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
            layout.field_title = Some(row_rect_at(offset));
            offset = offset.saturating_add(1).saturating_add(group_gap);
            layout.label_startup_delay = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
            layout.field_startup_delay = Some(row_rect_at(offset));
            offset = offset.saturating_add(1);
        }
        DialogState::Confirm(_) => {
            let top = row_rect_at(offset);
            let max_y = max_row_y.min(rect.bottom().saturating_sub(1)).max(rect.y);
            let available = if row_h == 0 {
                0
            } else {
                max_y.saturating_sub(top.y).saturating_add(1)
            };
            layout.message = Some(Rect::new(
                top.x,
                top.y,
                top.width,
                field_rows.min(available),
            ));
        }
        DialogState::Settings(_) => {
            let mut settings = SettingsLayout::default();
            for index in 0..FIELD_COUNT {
                if index > 0 && starts_group(index) {
                    offset = offset.saturating_add(group_gap);
                }
                settings.rows.push(row_rect_at(offset));
                offset = offset.saturating_add(1);
            }
            layout.settings = Some(settings);
        }
        DialogState::Help(_) => {}
    }
    if has_error {
        offset = offset.saturating_add(error_gap);
        layout.error = Some(row_rect_at(offset));
        if let Some(settings) = &mut layout.settings {
            settings.error = layout.error;
        }
        offset = offset.saturating_add(1);
    }
    if description_rows > 0 {
        offset = offset.saturating_add(description_gap);
        let top = row_rect_at(offset);
        let max_y = max_row_y.min(rect.bottom().saturating_sub(1)).max(rect.y);
        let available = if row_h == 0 {
            0
        } else {
            max_y.saturating_sub(top.y).saturating_add(1)
        };
        let description = Rect::new(top.x, top.y, top.width, description_rows.min(available));
        layout.description = Some(description);
        if let Some(settings) = &mut layout.settings {
            settings.description = layout.description;
        }
    }
    layout.save = Rect::new(start, buttons_y, save_w, button_h);
    layout.cancel = Rect::new(
        start.saturating_add(save_w).saturating_add(gap),
        buttons_y,
        cancel_w,
        button_h,
    );
    // The hint line is aligned with the dialog's inner width directly under its bottom border.
    let hint_y = rect.y.saturating_add(height);
    layout.hint = Rect::new(
        rect.x.saturating_add(1),
        hint_y,
        rect.width.saturating_sub(2),
        u16::from(height > 0 && rect.width > 2),
    );
    if let Some(settings) = &mut layout.settings {
        settings.hint = layout.hint;
        settings.save_button = layout.save;
        settings.cancel_button = layout.cancel;
    }
    layout
}

/// Screen geometry of an open select dropdown popup, shared by rendering and mouse hit-testing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectPopupLayout {
    /// Outer rounded-border rectangle of the popup (clamped to the screen).
    pub rect: Rect,
    /// Index of the first visible option when the list is scrolled.
    pub first_visible: usize,
    /// Number of option rows visible inside the border.
    pub visible: usize,
    /// Total number of options.
    pub option_count: usize,
    /// Full option index that is highlighted (keyboard or hover).
    pub highlighted: usize,
}

impl SelectPopupLayout {
    /// Screen row rectangle of the `visible_index`-th visible option (inside the border).
    pub fn option_rect(&self, visible_index: usize) -> Rect {
        Rect::new(
            self.rect.x.saturating_add(1),
            self.rect
                .y
                .saturating_add(1)
                .saturating_add(u16::try_from(visible_index).unwrap_or(u16::MAX)),
            self.rect.width.saturating_sub(2),
            1,
        )
    }

    /// Full option index under `(col, row)`, if the cell lies on an option row.
    pub fn option_at(&self, col: u16, row: u16) -> Option<usize> {
        if self.rect.width < 3 || self.visible == 0 {
            return None;
        }
        let left = self.rect.x.saturating_add(1);
        let right = self.rect.right().saturating_sub(1);
        let top = self.rect.y.saturating_add(1);
        if col < left || col >= right || row < top {
            return None;
        }
        let visible_index = usize::from(row - top);
        if visible_index >= self.visible {
            return None;
        }
        let option = self.first_visible.saturating_add(visible_index);
        (option < self.option_count).then_some(option)
    }

    /// Screen rectangle of the one-column scrollbar track inside the popup border when the list
    /// overflows.
    pub fn scrollbar_track(&self) -> Option<Rect> {
        if self.option_count <= self.visible
            || self.visible == 0
            || self.rect.width < 3
            || self.rect.height < 3
        {
            return None;
        }
        Some(Rect::new(
            self.rect
                .x
                .saturating_add(self.rect.width.saturating_sub(2)),
            self.rect.y.saturating_add(1),
            1,
            self.rect.height.saturating_sub(2),
        ))
    }
}

/// Computes popup geometry anchored below `anchor` (a field row), flipping above or clamping when
/// there is not enough room on screen. The visible window scrolls to keep `highlighted` visible.
pub fn popup_geometry(
    anchor: Rect,
    option_count: usize,
    max_label_width: u16,
    screen: (u16, u16),
    highlighted: usize,
) -> SelectPopupLayout {
    let (cols, rows) = screen;
    if cols == 0 || rows == 0 || option_count == 0 {
        return SelectPopupLayout {
            option_count,
            highlighted,
            ..SelectPopupLayout::default()
        };
    }
    let width = max_label_width
        .saturating_add(SELECT_POPUP_CHROME)
        .min(cols)
        .max(1);
    let x = {
        let preferred = anchor.x.min(cols.saturating_sub(1));
        if preferred.saturating_add(width) > cols {
            cols.saturating_sub(width)
        } else {
            preferred
        }
    };
    let desired_height = u16::try_from(option_count)
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let below_y = anchor.y.saturating_add(1);
    let available_below = rows.saturating_sub(below_y.min(rows));
    let available_above = anchor.y.min(rows);
    let (mut top, mut height) = if available_below >= desired_height {
        (below_y, desired_height)
    } else if available_above >= desired_height {
        (anchor.y.saturating_sub(desired_height), desired_height)
    } else if available_below >= available_above {
        (below_y.min(rows), available_below.min(desired_height))
    } else {
        let h = available_above.min(desired_height);
        (anchor.y.saturating_sub(h), h)
    };
    height = height.min(rows);
    top = top.min(rows.saturating_sub(height));
    let rect = Rect::new(x, top, width, height);
    let visible = usize::from(height.saturating_sub(2)).min(option_count);
    let highlighted = highlighted.min(option_count - 1);
    let first_visible = if visible == 0 {
        0
    } else {
        let max_first = option_count.saturating_sub(visible);
        highlighted
            .saturating_add(1)
            .saturating_sub(visible)
            .min(max_first)
    };
    SelectPopupLayout {
        rect,
        first_visible,
        visible,
        option_count,
        highlighted,
    }
}

/// Layout of the open select dropdown for `form` inside `dialog`, or `None` when closed.
pub fn select_popup_layout(
    form: &SettingsForm,
    dialog: &DialogLayout,
    lang: Lang,
    screen: (u16, u16),
) -> Option<SelectPopupLayout> {
    let field = form.open_select?;
    let row = *dialog.settings.as_ref()?.rows.get(field)?;
    let value = form.fields.get(field)?;
    let labels = value.option_labels(lang);
    if labels.is_empty() {
        return None;
    }
    let max_label = labels
        .iter()
        .map(|label| display_width(label))
        .max()
        .unwrap_or(0);
    let max_label = u16::try_from(max_label).unwrap_or(u16::MAX);
    let max_label = if value.has_preview() {
        max_label.saturating_add(SELECT_POPUP_SWATCH_WIDTH)
    } else {
        max_label
    };
    let anchor_x = row.x.saturating_add(SETTINGS_LABEL_WIDTH.min(row.width));
    let anchor = Rect::new(anchor_x, row.y, 1, 1);
    Some(popup_geometry(
        anchor,
        labels.len(),
        max_label,
        screen,
        form.highlighted_option,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::settings::{FIELD_CURSOR_STYLE, FIELD_TEXT_COLOR};
    use crate::config::Config;
    use crate::theme::COLOR_PALETTE;

    fn new_ws_dialog(error: Option<&str>) -> DialogState {
        DialogState::NewWorkspace(NewWorkspaceDialog {
            path: TextInput::new("/work/proj"),
            name: TextInput::new(""),
            active_field: 0,
            error: error.map(str::to_string),
        })
    }

    fn rename_dialog(target: RenameTarget, error: Option<&str>) -> DialogState {
        DialogState::Rename(RenameDialog {
            target,
            input: TextInput::new("tab"),
            placeholder: "previous".to_string(),
            error: error.map(str::to_string),
        })
    }

    fn startup_dialog(value: &str, error: Option<&str>) -> DialogState {
        DialogState::StartupCommand(StartupCommandDialog {
            pane: 3,
            input: TextInput::new(value),
            delay_input: TextInput::new("0"),
            active_field: STARTUP_COMMAND_FIELD,
            error: error.map(str::to_string),
        })
    }

    fn confirm_dialog(action: ConfirmAction) -> DialogState {
        DialogState::Confirm(ConfirmDialog::new(action))
    }

    #[test]
    fn text_input_edits_at_the_cursor() {
        let mut input = TextInput::new("hello");
        assert_eq!(input.cursor, 5);
        assert_eq!(input.cursor_char_index(), 5);

        input.insert_char('!');
        assert_eq!(input.value, "hello!");
        input.backspace();
        assert_eq!(input.value, "hello");
        input.backspace();
        assert_eq!(input.value, "hell");
        input.delete();
        assert_eq!(input.value, "hell", "delete at the end is a no-op");

        input.home();
        assert_eq!(input.cursor, 0);
        input.insert_str("say ");
        assert_eq!(input.value, "say hell");
        input.end();
        input.left();
        input.delete();
        assert_eq!(input.value, "say hel");
        assert_eq!(input.cursor, input.value.len());
        // Cursor is at the end now, so delete does nothing; backspace removes the last char.
        input.delete();
        assert_eq!(input.value, "say hel");
        input.backspace();
        assert_eq!(input.value, "say he");
        assert_eq!(input.cursor, "say he".len());
        input.right();
        assert_eq!(input.cursor, input.value.len());
        input.left();
        input.delete();
        assert_eq!(input.value, "say h");
    }

    #[test]
    fn text_input_handles_unicode_boundaries() {
        let mut input = TextInput::new("aé中");
        let len = input.value.len();
        assert_eq!(input.cursor, len);
        input.left();
        assert_eq!(input.cursor, len - '中'.len_utf8());
        assert_eq!(input.cursor, 3);
        input.backspace();
        assert_eq!(input.value, "a中");
        assert_eq!(input.cursor, 1);
        input.insert_char('я');
        assert_eq!(input.value, "aя中");
        assert_eq!(input.cursor, 1 + 'я'.len_utf8());
        input.delete();
        assert_eq!(input.value, "aя");
        assert_eq!(input.cursor, input.value.len());
        input.insert_str("x\ny\tz");
        assert_eq!(input.value, "aяxyz");
        assert_eq!(input.cursor_char_index(), 5);
    }

    #[test]
    fn text_input_clear_and_empty_operations_are_safe() {
        let mut input = TextInput::default();
        input.backspace();
        input.delete();
        input.left();
        input.right();
        assert_eq!(input.value, "");
        assert_eq!(input.cursor, 0);
        input.insert_str("");
        input.insert_char('\n');
        assert_eq!(input.value, "");
        input.insert_str("abc");
        input.clear();
        assert_eq!(input.value, "");
        assert_eq!(input.cursor, 0);
    }

    #[test]
    fn text_input_selection_copy_cut_and_undo_redo() {
        let mut input = TextInput::new("abc def");
        input.home();
        input.word_right();
        assert_eq!(input.cursor, 3);
        input.word_right();
        assert_eq!(input.cursor, 7);
        input.word_left();
        assert_eq!(input.cursor, 4);
        input.home();

        // Shift+arrows extend a selection that typing replaces as one undoable edit.
        input.right_extend();
        input.right_extend();
        assert_eq!(input.selected_range(), Some((0, 2)));
        assert_eq!(input.selected_text(), Some("ab"));
        input.insert_char('X');
        assert_eq!(input.value, "Xc def");
        assert_eq!(input.cursor, 1);
        assert_eq!(input.selected_range(), None);
        assert!(input.undo());
        assert_eq!(input.value, "abc def");
        assert_eq!(input.cursor, 2);
        assert!(input.redo());
        assert_eq!(input.value, "Xc def");
        assert!(input.undo());
        assert_eq!(input.value, "abc def");

        // Select-all, copy and cut work on the whole value and cut is undoable.
        input.select_all();
        assert_eq!(input.selected_range(), Some((0, 7)));
        assert_eq!(input.copy_selection().as_deref(), Some("abc def"));
        assert_eq!(input.cut_selection().as_deref(), Some("abc def"));
        assert_eq!(input.value, "");
        assert_eq!(input.cursor, 0);
        assert!(input.undo());
        assert_eq!(input.value, "abc def");
        assert!(input.redo());
        assert_eq!(input.value, "");

        // Backspace/Delete remove the selection; Home/End with shift select to the edges.
        input.undo();
        input.end();
        input.home_extend();
        assert_eq!(input.selected_range(), Some((0, 7)));
        input.backspace();
        assert_eq!(input.value, "");
        input.undo();
        input.end();
        input.home();
        input.end_extend();
        assert_eq!(input.selected_text(), Some("abc def"));
        input.delete();
        assert_eq!(input.value, "");
        input.undo();
        input.home();
        input.left_extend();
        assert_eq!(
            input.selected_range(),
            None,
            "extending past the start clamps"
        );
        input.end();
        input.right_extend();
        assert_eq!(
            input.selected_range(),
            None,
            "extending past the end clamps"
        );
    }

    #[test]
    fn text_input_word_deletion_and_unicode_selection() {
        let mut input = TextInput::new("alpha beta gamma");
        input.word_left();
        assert_eq!(input.cursor, 11);
        input.delete_word_right();
        assert_eq!(input.value, "alpha beta ");
        assert_eq!(input.cursor, 11);
        input.home();
        input.delete_word_right();
        assert_eq!(input.value, " beta ");
        assert_eq!(input.cursor, 0);
        input.end();
        input.delete_word_left();
        assert_eq!(input.value, " ");

        let mut input = TextInput::new("aé中");
        input.home();
        input.right_extend();
        input.right_extend();
        assert_eq!(input.selected_text(), Some("aé"));
        input.insert_str("界");
        assert_eq!(input.value, "界中");
        assert_eq!(input.cursor, "界".len());
        assert!(input.undo());
        assert_eq!(input.value, "aé中");
    }

    #[test]
    fn new_workspace_dialog_layout_centers_pair_and_fits() {
        let dialog = new_ws_dialog(None);
        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        // Height 11: 4 content rows + one group gap + 2 body vertical padding rows + separator +
        // buttons + 2 borders. Dialog + 1-row hint = 12 -> centered y = 6.
        assert_eq!(layout.rect, Rect::new(10, 6, 60, 11));
        let field_path = layout.field_path.expect("path field");
        let field_name = layout.field_name.expect("name field");
        // Content is padded 1 cell from each border: x = 10 + 1 + 1, width = 60 - 2 - 2.
        assert_eq!(field_path, Rect::new(12, 9, 56, 1));
        assert_eq!(field_name, Rect::new(12, 12, 56, 1));
        assert!(layout.error.is_none());
        // Label directly above each field; one blank row separates the two groups.
        assert_eq!(layout.label_path.expect("label"), Rect::new(12, 8, 56, 1));
        assert_eq!(layout.label_name.expect("label"), Rect::new(12, 11, 56, 1));
        // One blank body padding row sits between the top border and the first content row.
        assert_eq!(
            layout.label_path.expect("label").y,
            layout.rect.y + 1 + DIALOG_VPAD
        );
        assert_eq!(
            field_name.y - field_path.y,
            3,
            "label, field, blank group gap"
        );
        // One blank body padding row sits between the last body row and the footer separator;
        // the footer is exactly separator + buttons + bottom border.
        let separator = layout.separator.expect("footer separator");
        assert_eq!(separator, Rect::new(11, 14, 58, 1));
        assert_eq!(
            separator.y - 1,
            field_name.y + 1,
            "body bottom padding row sits directly above the footer separator"
        );
        assert_eq!(layout.save.y, 15);
        assert_eq!(layout.cancel.y, 15);
        assert_eq!(
            layout.save.y + 1,
            layout.rect.bottom() - 1,
            "buttons sit directly above the bottom border"
        );
        assert_eq!(layout.save.width, 4, "plain \"Save\" label width");
        assert_eq!(layout.cancel.width, 6, "plain \"Cancel\" label width");
        assert!(layout.save.x > layout.rect.x + 2);
        assert!(layout.cancel.x >= layout.save.x + layout.save.width + 2);
        assert!(layout.cancel.x + layout.cancel.width < layout.rect.x + layout.rect.width);
        // Hint sits outside the dialog directly below its bottom border.
        assert_eq!(layout.hint, Rect::new(11, 17, 58, 1));
        assert_eq!(layout.hint.y, layout.rect.bottom());
        for rect in [
            layout.save,
            layout.cancel,
            layout.label_path.expect("label"),
            field_path,
            field_name,
        ] {
            assert!(rect.x >= layout.rect.x + 2, "left padding: {rect:?}");
            assert!(
                rect.right() <= layout.rect.x + layout.rect.width - 2,
                "right padding: {rect:?}"
            );
            assert!(rect.y > layout.rect.y && rect.bottom() < layout.rect.bottom());
        }
    }

    #[test]
    fn confirm_dialog_defaults_to_no_and_lays_out_message_and_buttons() {
        for (action, key) in [
            (ConfirmAction::ClosePane(3), "dialog.confirm.close_pane"),
            (ConfirmAction::CloseTab(2), "dialog.confirm.close_tab"),
            (
                ConfirmAction::RemoveWorkspace(1),
                "dialog.confirm.remove_workspace",
            ),
            (
                ConfirmAction::StopWorkspaceSessions(1),
                "dialog.confirm.stop_workspace_sessions",
            ),
        ] {
            assert_eq!(action.message_key(), key);
            let dialog = confirm_dialog(action);
            assert_eq!(dialog.title_key(), "dialog.confirm.title");
            assert_eq!(dialog.error(), None);
            assert!(!dialog.has_text_cursor());
            match &dialog {
                DialogState::Confirm(confirm) => assert_eq!(confirm.choice, ConfirmChoice::No),
                _ => panic!("expected confirmation dialog"),
            }
            let mut cleared = dialog.clone();
            cleared.clear_error();
            assert!(cleared.active_input_mut().is_none());
        }

        // On 80x24 the pair of dialog (7 rows) and outside hint row is centered at y = 8.
        for (lang, yes_w, no_w) in [(Lang::En, 3, 2), (Lang::Ru, 2, 3)] {
            let dialog = confirm_dialog(ConfirmAction::ClosePane(3));
            let layout = dialog_layout(&dialog, lang, (80, 24));
            assert_eq!(layout.rect, Rect::new(10, 8, 60, 7));
            assert_eq!(layout.message, Some(Rect::new(12, 10, 56, 1)));
            assert_eq!(layout.error, None);
            assert_eq!(layout.hint.y, layout.rect.bottom());
            let separator = layout.separator.expect("separator");
            assert_eq!(separator, Rect::new(11, 12, 58, 1));
            assert_eq!(layout.save.y, 13);
            assert_eq!(layout.cancel.y, 13);
            assert_eq!(layout.save.width, yes_w);
            assert_eq!(layout.cancel.width, no_w);
            assert!(layout.save.x > layout.rect.x + 2);
            assert!(layout.cancel.x >= layout.save.x + layout.save.width + 2);
            assert!(layout.cancel.x + layout.cancel.width < layout.rect.x + layout.rect.width);
            assert_eq!(
                layout.message.expect("message").y,
                layout.rect.y + 1 + DIALOG_VPAD
            );
            assert_eq!(
                layout.message.expect("message").y + 1 + DIALOG_VPAD,
                separator.y
            );
            // Narrow and short screens stay inside the screen.
            for size in [(40, 12), (20, 8), (12, 3), (1, 1), (0, 0)] {
                let layout = dialog_layout(&dialog, lang, size);
                assert!(layout.rect.x + layout.rect.width <= size.0);
                assert!(layout.rect.y + layout.rect.height <= size.1);
                if layout.rect.height > 0
                    && let Some(message) = layout.message
                {
                    assert!(message.y >= layout.rect.y && message.y < layout.rect.bottom());
                }
            }
        }
    }

    #[test]
    fn stop_workspace_sessions_confirmation_defaults_to_no_and_fits_80x24() {
        let action = ConfirmAction::StopWorkspaceSessions(7);
        let dialog = confirm_dialog(action);
        match &dialog {
            DialogState::Confirm(confirm) => {
                assert_eq!(confirm.action, action);
                assert_eq!(confirm.choice, ConfirmChoice::No);
                assert_eq!(
                    confirm.action.message_key(),
                    "dialog.confirm.stop_workspace_sessions"
                );
            }
            _ => panic!("expected confirmation dialog"),
        }
        for (lang, expected) in [
            (
                Lang::En,
                "Are you sure you want to stop all sessions in this workspace?",
            ),
            (
                Lang::Ru,
                "Вы действительно хотите остановить все сессии в этом воркспейсе?",
            ),
        ] {
            let layout = dialog_layout(&dialog, lang, (80, 24));
            assert!(layout.rect.x + layout.rect.width <= 80);
            assert!(layout.rect.y + layout.rect.height <= 24);
            assert!(layout.hint.y < 24);
            let message = layout.message.expect("message block");
            assert!(message.x >= layout.rect.x);
            assert!(message.right() <= layout.rect.right());
            assert!(message.y > layout.rect.y && message.bottom() < layout.rect.bottom());
            assert!(
                message.height >= 2,
                "the long prompt wraps onto continuation rows ({lang:?})"
            );
            let lines = wrap_words(expected, usize::from(message.width));
            assert_eq!(usize::from(message.height), lines.len());
            assert_eq!(
                lines.join(" "),
                expected,
                "wrapping must preserve the entire sentence ({lang:?})"
            );
            for line in &lines {
                assert!(display_width(line) <= usize::from(message.width));
            }

            // Narrow and tiny screens keep the dialog clamped inside the screen.
            for size in [(40, 12), (30, 10), (20, 8), (12, 3), (1, 1), (0, 0)] {
                let layout = dialog_layout(&dialog, lang, size);
                assert!(layout.rect.x + layout.rect.width <= size.0);
                assert!(layout.rect.y + layout.rect.height <= size.1);
                assert!(layout.hint.y <= size.1);
                if layout.rect.height > 0
                    && let Some(message) = layout.message
                {
                    assert!(message.y >= layout.rect.y);
                    assert!(message.bottom() <= layout.rect.bottom());
                }
            }
        }
    }

    #[test]
    fn dialog_with_error_grows_by_one_row_plus_gap() {
        let plain = dialog_layout(&new_ws_dialog(None), Lang::En, (80, 24));
        let with_error = dialog_layout(&new_ws_dialog(Some("required")), Lang::En, (80, 24));
        // The error row adds a blank separator row plus the error row itself.
        assert_eq!(with_error.rect.height, plain.rect.height + 2);
        assert!(with_error.error.is_some());
        // The taller dialog + hint pair stays centered, so compare offsets inside the box.
        assert_eq!(
            with_error.hint.y - with_error.rect.y,
            plain.hint.y - plain.rect.y + 2
        );
        assert_eq!(
            with_error.save.y - with_error.rect.y,
            plain.save.y - plain.rect.y + 2
        );
        let error_rect = with_error.error.expect("error row");
        let sep = with_error.separator.expect("separator");
        assert_eq!(
            error_rect.y + 1,
            sep.y - DIALOG_VPAD,
            "body bottom padding row sits between the error row and the separator"
        );
        assert_eq!(error_rect.y, with_error.save.y - 3);
        assert!(error_rect.y > with_error.rect.y);
        assert!(error_rect.y < with_error.hint.y);
    }

    #[test]
    fn rename_dialogs_have_single_field_and_specific_titles() {
        let ws = rename_dialog(RenameTarget::Workspace(1), None);
        assert_eq!(ws.title_key(), "dialog.rename_workspace.title");
        let tab = rename_dialog(RenameTarget::Tab(2), None);
        assert_eq!(tab.title_key(), "dialog.rename_tab.title");
        let pane = rename_dialog(RenameTarget::Pane(3), None);
        assert_eq!(pane.title_key(), "dialog.rename_pane.title");

        let layout = dialog_layout(&tab, Lang::Ru, (80, 24));
        // Height 7: one field row + 2 body padding rows + separator + buttons + 2 borders;
        // with the outside hint row the pair is 8 rows -> centered y = 8.
        assert_eq!(layout.rect, Rect::new(10, 8, 60, 7));
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert!(layout.field_title.is_some());
        let field = layout.field_title.expect("field");
        assert_eq!(field.y, layout.rect.y + 1 + DIALOG_VPAD);
        assert_eq!(
            layout.save.y + 1,
            layout.rect.bottom() - 1,
            "buttons sit directly above the bottom border"
        );
        assert_eq!(
            layout.separator.expect("separator").y,
            field.y + 1 + DIALOG_VPAD,
            "one body padding row between the field and the separator"
        );
        assert!(layout.field_path.is_none());
        assert!(layout.label_path.is_none());
        assert!(layout.separator.is_some());
        assert_eq!(
            layout.separator.expect("separator").y,
            layout.save.y - 1,
            "separator sits directly above the buttons"
        );
        // Save/cancel labels are localized plain text, so their widths depend on the language.
        let ru_save_w = layout.save.width;
        let en_layout = dialog_layout(&tab, Lang::En, (80, 24));
        assert_eq!(ru_save_w, 9, "Сохранить");
        assert_eq!(en_layout.save.width, 4, "Save");
        assert!(layout.cancel.x > layout.save.x);
    }

    #[test]
    fn startup_command_dialog_has_command_delay_fields_buttons_and_error_row() {
        let mut dialog = startup_dialog("cargo test", None);
        assert_eq!(dialog.title_key(), "dialog.startup_command.title");
        assert_eq!(
            i18n::t(Lang::Ru, "dialog.startup_command.title"),
            "Команда запуска"
        );
        assert!(dialog.has_text_cursor());
        dialog
            .active_input_mut()
            .expect("text input")
            .insert_str(" --lib");
        if let DialogState::StartupCommand(startup) = &dialog {
            assert_eq!(startup.input.value, "cargo test --lib");
            assert_eq!(startup.delay_input.value, "0");
            assert_eq!(startup.pane, 3);
            assert_eq!(startup.active_field, STARTUP_COMMAND_FIELD);
            assert_eq!(startup.error, None);
        }
        if let DialogState::StartupCommand(startup) = &mut dialog {
            startup.active_field = STARTUP_DELAY_FIELD;
        }
        let delay_input = dialog.active_input_mut().expect("delay input");
        delay_input.clear();
        delay_input.insert_str("1500");
        if let DialogState::StartupCommand(startup) = &dialog {
            assert_eq!(startup.input.value, "cargo test --lib");
            assert_eq!(startup.delay_input.value, "1500");
            assert_eq!(startup.active_field, STARTUP_DELAY_FIELD);
        }
        dialog.clear_error();
        assert_eq!(dialog.error(), None);

        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        // Height 11: command label + command field, blank group gap, delay label + delay field,
        // 2 body padding rows, separator, buttons and 2 borders; with the outside hint row the
        // pair is 12 rows -> centered y = 6.
        assert_eq!(layout.rect, Rect::new(10, 6, 60, 11));
        let command_label = layout.label_startup.expect("startup label");
        let command = layout.field_title.expect("startup command field");
        let label = layout.label_startup_delay.expect("delay label");
        let delay = layout.field_startup_delay.expect("delay field");
        assert_eq!(command_label, Rect::new(12, 8, 56, 1));
        assert_eq!(command, Rect::new(12, 9, 56, 1));
        assert_eq!(label, Rect::new(12, 11, 56, 1));
        assert_eq!(delay, Rect::new(12, 12, 56, 1));
        assert_eq!(
            command_label.y + 1,
            command.y,
            "command label and command field are consecutive rows"
        );
        assert_eq!(
            label.y,
            command.y + 2,
            "blank group gap after command field"
        );
        assert_eq!(
            delay.y,
            label.y + 1,
            "label and delay field are consecutive rows"
        );
        assert!(layout.field_path.is_none());
        assert!(layout.label_name.is_none());
        assert!(layout.error.is_none());
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert_eq!(layout.hint.y, 17);
        assert!(layout.save.y < layout.rect.bottom());
        assert_eq!(
            layout.save.y + 1,
            layout.rect.bottom() - 1,
            "buttons sit directly above the bottom border"
        );
        assert_eq!(
            layout.separator.expect("separator").y,
            delay.y + 1 + DIALOG_VPAD,
            "one body padding row between the delay field and the separator"
        );

        let errored = startup_dialog("cargo test", Some("Command is too long"));
        assert_eq!(errored.error(), Some("Command is too long"));
        let with_error = dialog_layout(&errored, Lang::En, (80, 24));
        let error_rect = with_error.error.expect("error row");
        assert_eq!(with_error.rect.height, layout.rect.height + 2);
        assert_eq!(with_error.rect.y, 5);
        assert_eq!(with_error.rect.y + with_error.rect.height, 18);
        assert_eq!(with_error.hint.y, with_error.rect.bottom());
        assert!(with_error.hint.y < 24);
        let command_label = with_error.label_startup.expect("startup label");
        let command = with_error.field_title.expect("startup command field");
        let label = with_error.label_startup_delay.expect("delay label");
        let delay = with_error.field_startup_delay.expect("delay field");
        assert_eq!(command_label.y, 7);
        assert_eq!(command.y, command_label.y + 1);
        assert_eq!(label.y, command.y + 2);
        assert_eq!(delay.y, label.y + 1);
        assert_eq!(error_rect.y, delay.y + 2, "error row after body gap");
        assert_eq!(
            error_rect.y + 1 + DIALOG_VPAD,
            with_error.separator.expect("separator").y,
            "body padding row before the footer separator"
        );
        // Fits both 80x24 languages with or without an error row.
        for lang in [Lang::En, Lang::Ru] {
            for dialog in [startup_dialog("x", None), startup_dialog("x", Some("err"))] {
                let layout = dialog_layout(&dialog, lang, (80, 24));
                assert!(layout.rect.x + layout.rect.width <= 80);
                assert!(layout.rect.y + layout.rect.height <= 24);
                assert_eq!(layout.hint.y, layout.rect.bottom());
                assert!(layout.hint.y < 24);
                assert_eq!(layout.rect.width, DIALOG_MAX_WIDTH);
            }
        }
    }

    #[test]
    fn dialog_layout_handles_narrow_and_short_screens() {
        let dialog = new_ws_dialog(None);
        let layout = dialog_layout(&dialog, Lang::En, (30, 10));
        assert_eq!(layout.rect.width, 28);
        assert_eq!(layout.rect.x, 1);
        assert!(layout.rect.x + layout.rect.width <= 30);
        // Hint row stays on screen when possible.
        assert!(layout.hint.y < 10);
        assert_eq!(layout.hint.y, layout.rect.bottom());

        let tiny = dialog_layout(&dialog, Lang::En, (8, 4));
        assert_eq!(tiny.rect, Rect::new(1, 0, 6, 4));
        let rect_right = tiny.rect.x + tiny.rect.width;
        assert!(tiny.save.x + tiny.save.width < rect_right);
        assert!(tiny.cancel.x + tiny.cancel.width < rect_right);
        assert!(tiny.cancel.x >= tiny.save.x + tiny.save.width);

        let single = dialog_layout(&dialog, Lang::En, (1, 1));
        assert_eq!(single.rect, Rect::new(0, 0, 1, 1));
        let no_room = dialog_layout(&dialog, Lang::En, (20, 0));
        assert_eq!(no_room.rect.height, 0);
        assert_eq!(no_room.hint.height, 0);
    }

    #[test]
    fn active_field_switches_input_targets() {
        let mut dialog = new_ws_dialog(None);
        dialog
            .active_input_mut()
            .expect("text input")
            .insert_str("x");
        assert_eq!(dialog.error(), None);
        match &dialog {
            DialogState::NewWorkspace(ws) => {
                assert_eq!(ws.path.value, "/work/projx");
                assert_eq!(ws.name.value, "");
                assert_eq!(ws.active_field, 0);
            }
            _ => panic!("expected new workspace dialog"),
        }
        if let DialogState::NewWorkspace(ws) = &mut dialog {
            ws.active_field = 1;
        }
        dialog
            .active_input_mut()
            .expect("text input")
            .insert_str("name");
        if let DialogState::NewWorkspace(ws) = &dialog {
            assert_eq!(ws.name.value, "name");
        }
        dialog.clear_error();
    }

    #[test]
    fn settings_dialog_groups_fields_semantically_and_stays_compact() {
        let dialog = DialogState::Settings(SettingsForm::from_config(&Config::default()));
        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        // 17 fields + a blank gap + one active-field description row + collapsed group gaps and
        // body padding + separator + button row + 2 borders = 23; with the outside hint row the
        // pair fills 24 rows -> y = 0.
        assert_eq!(layout.rect, Rect::new(8, 0, 64, 23));
        assert_eq!(
            layout.rect.height, 23,
            "settings dialog must stay compact and fit 80x24"
        );
        assert_eq!(layout.hint.y, 23, "hint row stays on the 24-row screen");
        assert_eq!(layout.hint.x, layout.rect.x + 1);
        assert_eq!(layout.hint.width, layout.rect.width - 2);
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert!(
            layout.save.y < layout.rect.bottom(),
            "buttons stay inside the dialog"
        );
        assert_eq!(
            layout.save.y + 1,
            layout.rect.bottom() - 1,
            "buttons sit directly above the bottom border"
        );
        let settings = layout.settings.expect("settings layout");
        assert_eq!(settings.rows.len(), FIELD_COUNT);
        assert_eq!(FIELD_COUNT, 17);
        assert_eq!(
            settings.rows[0].y,
            layout.rect.y + 1,
            "body padding collapses to make room for the description on 80x24"
        );
        for (index, row) in settings.rows.iter().enumerate() {
            assert_eq!(row.x, layout.rect.x + 1 + DIALOG_HPAD);
            assert_eq!(row.width, layout.rect.width - 2 - 2 * DIALOG_HPAD);
            assert!(row.y > layout.rect.y, "row {index} inside rect");
            assert!(row.y < layout.rect.bottom(), "row {index} inside rect");
            assert!(row.y < layout.save.y, "row {index} above buttons");
        }
        // On 80x24 the inter-group gaps collapse first, so every field row is consecutive.
        for index in 1..FIELD_COUNT {
            assert_eq!(
                settings.rows[index].y,
                settings.rows[index - 1].y + 1,
                "row {index} group spacing"
            );
        }
        assert!(starts_group(4) && starts_group(12), "Layout and Appearance");
        // The active-field description sits at the bottom directly above the footer separator,
        // separated from the last field row by one blank row.
        let last_row = settings.rows[FIELD_COUNT - 1];
        let description = layout.description.expect("active field description");
        assert_eq!(description.y, last_row.y + 2);
        assert_eq!(description.height, 1);
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert_eq!(layout.separator.expect("separator").y, description.bottom());
        assert_eq!(layout.save.y, description.bottom() + 1);
        assert_eq!(settings.save_button, layout.save);
        assert_eq!(settings.cancel_button, layout.cancel);
        assert!(layout.error.is_none());
        assert_eq!(dialog.title_key(), "settings.title");

        // Tall screens keep the semantic grouping and compact height.
        let tall = dialog_layout(&dialog, Lang::En, (120, 40));
        assert_eq!(tall.rect.width, SETTINGS_MAX_WIDTH);
        assert_eq!(tall.rect.height, 27);
        let tall_settings = tall.settings.expect("settings layout");
        assert_eq!(tall_settings.rows.len(), FIELD_COUNT);
        assert_eq!(tall_settings.rows[4].y, tall_settings.rows[3].y + 2);
        assert_eq!(tall_settings.rows[12].y, tall_settings.rows[11].y + 2);
        assert_eq!(tall_settings.rows[1].y, tall_settings.rows[0].y + 1);
        for row in &tall_settings.rows {
            assert!(row.x >= tall.rect.x + 2);
            assert!(row.right() <= tall.rect.x + tall.rect.width - 2);
        }
    }

    #[test]
    fn settings_dialog_error_and_short_screens_collapse_groups_first() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.error = Some((2, "bad".to_string()));
        let errored = DialogState::Settings(form);
        let plain = dialog_layout(
            &DialogState::Settings(SettingsForm::from_config(&Config::default())),
            Lang::En,
            (80, 24),
        );
        let with_error = dialog_layout(&errored, Lang::Ru, (80, 24));
        // Adding the error row collapses the group gaps and body padding while keeping all 17
        // rows, the error row, a description row, footer and outside hint row on screen.
        assert_eq!(plain.rect.height, 23);
        assert_eq!(with_error.rect.height, 23);
        assert_eq!(with_error.rect.y, 0);
        assert_eq!(with_error.hint.y, 23);
        let settings = with_error.settings.expect("settings layout");
        assert!(settings.error.is_some());
        assert_eq!(settings.error, with_error.error);
        for pair in settings.rows.windows(2) {
            assert_eq!(pair[1].y, pair[0].y + 1, "group gaps collapse on error");
        }
        assert_eq!(
            settings.error.expect("error row").y,
            settings.rows[FIELD_COUNT - 1].y + 1,
            "error row follows immediately with its gap collapsed"
        );
        let description = with_error
            .description
            .expect("description remains above footer");
        assert_eq!(description.y, settings.error.expect("error").y + 1);
        assert_eq!(description.height, 1, "description shrinks to make room");
        assert_eq!(
            with_error.separator.expect("separator").y,
            description.bottom(),
            "body vertical padding collapses on error so the separator follows the description"
        );
        assert_eq!(with_error.save.y, description.bottom() + 1);
        assert_eq!(with_error.hint.y, with_error.rect.bottom());

        // On a short screen the body vertical padding also collapses to zero so the dialog
        // still fits with every row visible.
        let short = dialog_layout(
            &DialogState::Settings(SettingsForm::from_config(&Config::default())),
            Lang::En,
            (80, 22),
        );
        assert!(short.rect.y + short.rect.height <= 22);
        assert_eq!(short.rect.height, 21);
        assert_eq!(short.hint.y, 21);
        let short_settings = short.settings.expect("settings layout");
        assert_eq!(
            short_settings.rows[0].y,
            short.rect.y + 1,
            "body vertical padding collapsed to 0 on a short screen"
        );
        for pair in short_settings.rows.windows(2) {
            assert_eq!(pair[1].y, pair[0].y + 1, "groups collapse on short screen");
        }
        assert_eq!(
            short.separator.expect("separator").y,
            short_settings.rows[FIELD_COUNT - 1].y + 1,
            "the description collapses on a short screen so the separator follows the last row"
        );
        assert!(short.hint.y <= 22, "hint row stays within/below the screen");

        // Below the minimum the box clips to the screen without overflowing.
        let clipped = dialog_layout(
            &DialogState::Settings(SettingsForm::from_config(&Config::default())),
            Lang::En,
            (80, 17),
        );
        assert_eq!(clipped.rect.height, 17);
        if let Some(settings) = &clipped.settings {
            for row in &settings.rows {
                assert!(row.y >= clipped.rect.y && row.y < clipped.rect.bottom());
            }
        }

        // Small and tiny screens keep the box inside the screen.
        let tiny = dialog_layout(
            &DialogState::Settings(SettingsForm::from_config(&Config::default())),
            Lang::En,
            (30, 10),
        );
        assert!(tiny.rect.x + tiny.rect.width <= 30);
        assert!(tiny.rect.y + tiny.rect.height <= 10);
        if let Some(settings) = &tiny.settings {
            for row in &settings.rows {
                assert!(row.y >= tiny.rect.y && row.y < tiny.rect.bottom());
            }
        }
        let single = dialog_layout(
            &DialogState::Settings(SettingsForm::from_config(&Config::default())),
            Lang::En,
            (1, 1),
        );
        assert_eq!(single.rect, Rect::new(0, 0, 1, 1));
    }

    #[test]
    fn all_dialogs_share_body_padding_and_compact_footer_on_short_screens() {
        let screen = (80, 24);
        let dialogs = [
            DialogState::Settings(SettingsForm::from_config(&Config::default())),
            new_ws_dialog(None),
            rename_dialog(RenameTarget::Pane(3), None),
            startup_dialog("cargo test", None),
        ];
        for dialog in &dialogs {
            let layout = dialog_layout(dialog, Lang::En, screen);
            let rect = layout.rect;
            let sep = layout.separator.expect("footer separator");
            // Footer is exactly separator + buttons + bottom border.
            assert_eq!(sep.y, layout.rect.bottom() - 3);
            assert_eq!(layout.save.y, layout.rect.bottom() - 2);
            assert_eq!(layout.save.y + 1, layout.rect.bottom() - 1);
            // Body top/bottom padding rows surround all body content, including the error row.
            let mut body_ys = Vec::new();
            for candidate in [
                layout.label_path,
                layout.field_path,
                layout.label_name,
                layout.field_name,
                layout.label_startup,
                layout.label_startup_delay,
                layout.field_title,
                layout.field_startup_delay,
                layout.description,
                layout.error,
            ]
            .into_iter()
            .flatten()
            {
                body_ys.push(candidate.y);
                body_ys.extend(candidate.y..candidate.y.saturating_add(candidate.height));
            }
            if let Some(settings) = &layout.settings {
                body_ys.extend(settings.rows.iter().map(|row| row.y));
            }
            let first_body = *body_ys.iter().min().expect("body rows");
            let last_body = *body_ys.iter().max().expect("body rows");
            let vpad = if matches!(dialog, DialogState::Settings(_)) {
                0
            } else {
                DIALOG_VPAD
            };
            assert_eq!(
                first_body,
                rect.y + 1 + vpad,
                "body padding matches the layout collapse level"
            );
            assert_eq!(
                last_body + 1 + vpad,
                sep.y,
                "body padding matches the layout collapse level"
            );
        }

        // Rename on a short screen collapses the body padding first while keeping the footer
        // order: top border, field, separator, buttons, bottom border.
        let short = dialog_layout(
            &rename_dialog(RenameTarget::Tab(1), None),
            Lang::En,
            (40, 7),
        );
        assert!(short.rect.y + short.rect.height <= 7);
        let field = short.field_title.expect("field");
        assert_eq!(field.y, short.rect.y + 1, "body padding collapsed");
        let sep = short.separator.expect("separator");
        assert_eq!(sep.y, field.y + 1);
        assert_eq!(short.save.y, sep.y + 1);
        assert_eq!(short.rect.bottom() - 1, short.save.y + 1);

        // All dialogs stay within short/narrow screens and keep rows inside the frame.
        for dialog in &dialogs {
            for size in [(40, 12), (40, 8), (20, 5), (12, 3), (1, 1)] {
                let layout = dialog_layout(dialog, Lang::En, size);
                assert!(layout.rect.x + layout.rect.width <= size.0);
                assert!(layout.rect.y + layout.rect.height <= size.1);
                for candidate in [
                    layout.label_path,
                    layout.field_path,
                    layout.label_name,
                    layout.field_name,
                    layout.label_startup_delay,
                    layout.field_title,
                    layout.field_startup_delay,
                    layout.error,
                ]
                .into_iter()
                .flatten()
                {
                    assert!(candidate.y >= layout.rect.y && candidate.y < layout.rect.bottom());
                }
                if let Some(settings) = &layout.settings {
                    for row in &settings.rows {
                        assert!(row.y >= layout.rect.y && row.y < layout.rect.bottom());
                    }
                }
            }
        }
    }

    #[test]
    fn popup_geometry_places_below_above_and_clamps_to_screen() {
        // Below the field when there is room.
        let below = popup_geometry(Rect::new(10, 5, 1, 1), 3, 5, (80, 24), 0);
        assert_eq!(below.rect, Rect::new(10, 6, 11, 5));
        assert_eq!(below.visible, 3);
        assert_eq!(below.first_visible, 0);
        assert_eq!(below.option_rect(0), Rect::new(11, 7, 9, 1));
        assert_eq!(below.option_at(11, 7), Some(0));
        assert_eq!(below.option_at(11, 9), Some(2));
        assert_eq!(below.option_at(11, 10), None);

        // Flips above when the field is near the bottom of the screen.
        let above = popup_geometry(Rect::new(10, 22, 1, 1), 4, 5, (80, 24), 1);
        assert_eq!(above.rect, Rect::new(10, 16, 11, 6));
        assert_eq!(above.rect.bottom(), 22);
        assert!(above.rect.y > 0 && above.rect.bottom() <= 24);
        assert_eq!(above.option_at(11, 17), Some(0));
        assert_eq!(above.option_at(11, 20), Some(3));
        assert_eq!(above.option_at(11, 21), None);

        // Clamped to the right edge and never wider than the screen.
        let right = popup_geometry(Rect::new(75, 2, 1, 1), 2, 5, (80, 24), 0);
        assert_eq!(right.rect.x, 69);
        assert_eq!(right.rect.right(), 80);
        let narrow = popup_geometry(Rect::new(0, 2, 1, 1), 2, 50, (8, 24), 0);
        assert_eq!(narrow.rect.width, 8);
        assert_eq!(narrow.rect.x, 0);
    }

    #[test]
    fn popup_geometry_scrolls_and_caps_height_for_long_lists() {
        // 16 colors on a 10-row screen: below the field there are 9 rows, so 7 options show.
        let popup = popup_geometry(Rect::new(2, 0, 1, 1), COLOR_PALETTE.len(), 12, (40, 10), 12);
        assert_eq!(popup.rect.y, 1);
        assert_eq!(popup.rect.height, 9);
        assert_eq!(popup.visible, 7);
        assert!(popup.rect.y + popup.rect.height <= 10);
        assert_eq!(popup.first_visible, 6);
        // Option rows start one row below the top border (y = 2..=8).
        assert_eq!(popup.option_at(3, 8), Some(12));
        assert_eq!(popup.option_at(3, 2), Some(6));
        assert_eq!(popup.option_at(3, 1), None);
        // Highlight near the top scrolls back to the first options.
        let top = popup_geometry(Rect::new(2, 0, 1, 1), COLOR_PALETTE.len(), 12, (40, 10), 0);
        assert_eq!(top.first_visible, 0);
        // Highlight beyond the old window keeps it visible at the bottom.
        let bottom = popup_geometry(Rect::new(2, 0, 1, 1), COLOR_PALETTE.len(), 12, (40, 10), 15);
        assert_eq!(bottom.first_visible, 9);
        assert_eq!(bottom.option_at(3, 8), Some(15));

        // Tiny screens degrade without overflowing.
        let tiny = popup_geometry(Rect::new(0, 0, 1, 1), 16, 5, (10, 1), 0);
        assert!(tiny.rect.y + tiny.rect.height <= 1);
        assert_eq!(tiny.visible, 0);
        assert_eq!(tiny.option_at(1, 1), None);
        let empty = popup_geometry(Rect::new(0, 0, 1, 1), 0, 5, (10, 10), 0);
        assert_eq!(empty.rect, Rect::default());
    }

    #[test]
    fn select_popup_layout_uses_settings_rows_and_scrolls_colors() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_CURSOR_STYLE;
        assert!(form.open_active_select());
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        let DialogState::Settings(form) = &dialog else {
            panic!("settings");
        };
        let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
        // On a tall screen the popup anchors directly below the cursor-style row.
        let popup = select_popup_layout(form, &layout, Lang::En, (80, 30)).expect("popup");
        assert_eq!(popup.rect.y, row.y + 1, "popup anchored below cursor style");
        assert_eq!(popup.rect.x, row.x + SETTINGS_LABEL_WIDTH);
        assert_eq!(popup.option_count, 6);
        assert_eq!(popup.highlighted, 0);
        assert_eq!(popup.first_visible, 0);
        // Width = longest label ("Underline (blinking)", 20) + preview 2 + chrome 6.
        assert_eq!(popup.rect.width, 28);
        // On 24 rows there is no room below the row, so the popup flips above it.
        let flipped = select_popup_layout(form, &layout, Lang::En, (80, 24)).expect("popup");
        assert_eq!(flipped.rect.bottom(), row.y);
        assert_eq!(flipped.rect.x, row.x + SETTINGS_LABEL_WIDTH);
        assert_eq!(flipped.option_count, 6);
        assert!(flipped.rect.bottom() <= 24);
        assert!(flipped.rect.right() <= 80);

        // 16 palette colors plus the custom value on a short screen stay inside the screen.
        let mut form = SettingsForm::from_config(&Config {
            text_color: "#ff8800".to_string(),
            ..Config::default()
        });
        form.active_field = FIELD_TEXT_COLOR;
        assert!(form.open_active_select());
        let dialog = DialogState::Settings(form);
        let screen = (60, 12);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("settings");
        };
        let popup = select_popup_layout(form, &layout, Lang::En, screen).expect("popup");
        assert_eq!(popup.option_count, COLOR_PALETTE.len() + 1);
        assert!(popup.rect.y + popup.rect.height <= screen.1);
        assert!(popup.rect.x + popup.rect.width <= screen.0);
        assert!(popup.visible >= 1);
    }

    #[test]
    fn help_dialog_layout_fits_the_screen_and_reports_scroll_limits() {
        let dialog = DialogState::Help(HelpDialog::new("Ctrl+b"));
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        // The larger help dialog uses the full 80x24 height and nearly the full width.
        assert_eq!(layout.rect, Rect::new(1, 0, 78, 23));
        let body = layout.help.expect("help body");
        assert_eq!(body, Rect::new(4, 4, 72, 15));
        assert_eq!(layout.help_tabs.len(), HELP_TAB_COUNT);
        assert!(layout.help_tabs.iter().all(|rect| rect.width > 0));
        // Tabs sit one blank row below the top border.
        assert_eq!(layout.help_tabs[0].y, layout.rect.y + 2);
        assert!(body.y > layout.help_tabs[0].y + 1);
        // Filled tabs include one cell of padding on both sides of the label.
        let first_title = crate::client::hints::help_tab_titles(Lang::En)[0].clone();
        assert_eq!(
            layout.help_tabs[0].width,
            u16::try_from(display_width(&first_title)).unwrap_or(u16::MAX) + 2 * HELP_TAB_HPAD
        );
        let separator = layout.separator.expect("footer separator");
        assert_eq!(separator.y, 20);
        assert_eq!(body.bottom() + 1, separator.y);
        let close = layout.close.expect("close button");
        assert_eq!(close.y, 21);
        assert_eq!(close.x + close.width, body.x + body.width);
        assert!(close.x > layout.rect.x + layout.rect.width / 2);
        assert_eq!(layout.hint.y, 23);
        assert!(layout.hint.y < screen.1);
        let (visible, max_scroll) = help_scroll_limits(Lang::En, &layout, 0);
        assert_eq!(visible, 15);
        assert_eq!(max_scroll, 0, "the General tab fits on 80x24");
        // Every tab has the same visible height; the long Panes tab overflows in both languages.
        for tab in 0..HELP_TAB_COUNT {
            let (visible, _) = help_scroll_limits(Lang::En, &layout, tab);
            assert_eq!(visible, usize::from(body.height));
        }
        let (_, panes_max) = help_scroll_limits(Lang::En, &layout, 3);
        assert_eq!(panes_max, help_row_count(Lang::En, 3, 72) - visible);
        assert!(panes_max > 0);
        let (ru_visible, ru_max) = help_scroll_limits(Lang::Ru, &layout, 3);
        assert_eq!(ru_visible, visible);
        assert!(ru_max > 0);
        // Russian tabs all fit the horizontal tab bar as well.
        let ru_layout = dialog_layout(&dialog, Lang::Ru, screen);
        assert!(
            ru_layout.help_tabs.iter().all(|rect| rect.width > 0),
            "all Russian tabs fit: {:?}",
            ru_layout.help_tabs
        );

        // Small screens never overflow and still keep the hint inside the screen.
        for size in [(20, 10), (10, 5), (40, 3), (1, 1), (0, 0)] {
            let layout = dialog_layout(&dialog, Lang::En, size);
            assert!(layout.rect.x + layout.rect.width <= size.0);
            assert!(layout.rect.y + layout.rect.height <= size.1);
            assert!(layout.hint.y + layout.hint.height <= size.1);
        }
    }

    #[test]
    fn settings_dialog_description_follows_active_field_and_fits_all_languages() {
        let mut form = SettingsForm::from_config(&Config::default());
        let screen = (80, 24);
        for lang in [Lang::En, Lang::Ru] {
            for field in 0..FIELD_COUNT {
                form.active_field = field;
                let dialog = DialogState::Settings(form.clone());
                let layout = dialog_layout(&dialog, lang, screen);
                assert!(layout.rect.right() <= screen.0);
                assert!(layout.rect.bottom() <= screen.1);
                assert!(layout.hint.y + layout.hint.height <= screen.1);
                let description = layout.description.expect("active field description");
                let separator = layout.separator.expect("separator");
                assert!(description.y > layout.rect.y);
                assert!(
                    description.bottom() <= separator.y,
                    "description sits above the footer separator ({lang:?}, field {field})"
                );
                assert!(description.height >= 1);
                let expected = wrap_text(
                    i18n::t(lang, description_key(field)),
                    usize::from(description.width),
                );
                assert!(!expected.is_empty());
                assert!(usize::from(description.height) <= expected.len());
            }
        }

        // Two-line descriptions (for example Russian "On close") fit on 80x24 with the hint.
        form.active_field = crate::client::settings::FIELD_ON_CLOSE;
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::Ru, screen);
        let description = layout.description.expect("ru description");
        assert!(description.height >= 1);
        assert!(layout.rect.bottom() <= screen.1);
        assert!(layout.hint.y < screen.1);

        // Hovering only changes the row highlight state, never the description block.
        form = SettingsForm::from_config(&Config::default());
        assert!(form.set_hovered_field(Some(FIELD_COUNT - 1), FIELD_COUNT));
        assert_eq!(form.hovered_field, Some(FIELD_COUNT - 1));
        assert!(!form.set_hovered_field(Some(FIELD_COUNT - 1), FIELD_COUNT));
        assert!(form.clear_hover());
        assert_eq!(form.hovered_field, None);
    }
}
