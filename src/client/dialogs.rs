//! Client-side modal dialogs: single-line text editing, dialog state and pure layout math.

use ratatui::layout::Rect;

use crate::config::Lang;
use crate::i18n;
use crate::layout::display_width;
use crate::model::{PaneId, TabId, WorkspaceId};

use super::settings::{FIELD_COUNT, SettingsForm};

/// Maximum dialog width in cells.
pub const DIALOG_MAX_WIDTH: u16 = 60;
/// Maximum width of the settings dialog in cells.
pub const SETTINGS_MAX_WIDTH: u16 = 64;
/// Width of the label column inside the settings dialog (fits the longest Russian label).
pub const SETTINGS_LABEL_WIDTH: u16 = 30;

/// A single-line text input with a byte-index cursor kept on a character boundary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize,
}

impl TextInput {
    /// Creates an input pre-filled with `value`; the cursor starts at the end.
    pub fn new(value: impl Into<String>) -> TextInput {
        let value = value.into();
        let cursor = value.len();
        TextInput { value, cursor }
    }

    fn clamp_cursor(&mut self) {
        if self.cursor > self.value.len() {
            self.cursor = self.value.len();
        }
        while self.cursor > 0 && !self.value.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    /// Inserts a character at the cursor. Control characters are ignored.
    pub fn insert_char(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        let mut buf = [0u8; 4];
        self.insert_str(c.encode_utf8(&mut buf));
    }

    /// Inserts text at the cursor, dropping control characters (single-line fields).
    pub fn insert_str(&mut self, text: &str) {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        self.clamp_cursor();
        self.value.insert_str(self.cursor, &filtered);
        self.cursor += filtered.len();
    }

    pub fn backspace(&mut self) {
        self.clamp_cursor();
        if self.cursor == 0 {
            return;
        }
        let prev_len = self.value[..self.cursor]
            .chars()
            .next_back()
            .map(char::len_utf8)
            .unwrap_or(0);
        let start = self.cursor - prev_len;
        self.value.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn delete(&mut self) {
        self.clamp_cursor();
        let Some(next) = self.value[self.cursor..].chars().next() else {
            return;
        };
        let end = self.cursor + next.len_utf8();
        self.value.replace_range(self.cursor..end, "");
    }

    pub fn left(&mut self) {
        self.clamp_cursor();
        if self.cursor == 0 {
            return;
        }
        let prev_len = self.value[..self.cursor]
            .chars()
            .next_back()
            .map(char::len_utf8)
            .unwrap_or(0);
        self.cursor -= prev_len;
    }

    pub fn right(&mut self) {
        self.clamp_cursor();
        let Some(next) = self.value[self.cursor..].chars().next() else {
            return;
        };
        self.cursor += next.len_utf8();
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.value.len();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    /// Number of characters before the cursor (used by renderers and tests).
    pub fn cursor_char_index(&self) -> usize {
        let mut cursor = self.cursor.min(self.value.len());
        while cursor > 0 && !self.value.is_char_boundary(cursor) {
            cursor -= 1;
        }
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
    pub error: Option<String>,
}

/// An open modal dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogState {
    NewWorkspace(NewWorkspaceDialog),
    Rename(RenameDialog),
    Settings(SettingsForm),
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
            DialogState::Settings(_) => "settings.title",
        }
    }

    /// The text input currently receiving typed characters, if the active field is a text
    /// input (the settings screen focuses toggles as well).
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
            DialogState::Settings(form) => form.active_text_mut(),
        }
    }

    pub fn clear_error(&mut self) {
        match self {
            DialogState::NewWorkspace(dialog) => dialog.error = None,
            DialogState::Rename(dialog) => dialog.error = None,
            DialogState::Settings(form) => form.clear_error(),
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            DialogState::NewWorkspace(dialog) => dialog.error.as_deref(),
            DialogState::Rename(dialog) => dialog.error.as_deref(),
            DialogState::Settings(form) => form.error.as_ref().map(|(_, text)| text.as_str()),
        }
    }
}

/// Screen rectangles of the settings rows and buttons (shared by render and hit-testing).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsLayout {
    /// One full-width interior row per settings field, in [`FIELD_COUNT`] order.
    pub rows: Vec<Rect>,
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
    pub label_title: Option<Rect>,
    pub field_title: Option<Rect>,
    pub error: Option<Rect>,
    pub hint: Rect,
    pub save: Rect,
    pub cancel: Rect,
    pub settings: Option<SettingsLayout>,
}

fn row_rect(rect: Rect, offset: u16) -> Rect {
    Rect::new(
        rect.x.saturating_add(1),
        rect.y.saturating_add(1).saturating_add(offset),
        rect.width.saturating_sub(2),
        1,
    )
}

/// Computes where the dialog and its widgets are drawn on a `size`-cell screen.
pub fn dialog_layout(dialog: &DialogState, lang: Lang, size: (u16, u16)) -> DialogLayout {
    let (cols, rows) = size;
    let has_error = dialog.error().is_some();
    let content_rows: u16 = match dialog {
        DialogState::NewWorkspace(_) => {
            if has_error {
                7
            } else {
                6
            }
        }
        DialogState::Rename(_) => {
            if has_error {
                5
            } else {
                4
            }
        }
        DialogState::Settings(_) => (FIELD_COUNT as u16) + 2 + u16::from(has_error),
    };
    let max_dialog_width = match dialog {
        DialogState::Settings(_) => SETTINGS_MAX_WIDTH,
        _ => DIALOG_MAX_WIDTH,
    };
    let max_width = if cols > 2 {
        max_dialog_width.min(cols - 2)
    } else {
        cols
    };
    let width = max_width.max(1).min(cols.max(1));
    let height = content_rows.saturating_add(2).min(rows.max(1));
    let x = cols.saturating_sub(width) / 2;
    let y = rows.saturating_sub(height) / 2;
    let rect = Rect::new(x, y, width, height);

    let inner_w = rect.width.saturating_sub(2);
    let save_label = format!("[ {} ]", i18n::t(lang, "dialog.button.save"));
    let cancel_label = format!("[ {} ]", i18n::t(lang, "dialog.button.cancel"));
    let mut save_w = u16::try_from(display_width(&save_label))
        .unwrap_or(u16::MAX)
        .min(inner_w);
    let mut cancel_w = u16::try_from(display_width(&cancel_label))
        .unwrap_or(u16::MAX)
        .min(inner_w);
    let gap = if save_w.saturating_add(cancel_w).saturating_add(1) <= inner_w {
        1
    } else {
        0
    };
    if save_w.saturating_add(gap).saturating_add(cancel_w) > inner_w {
        let budget = inner_w.saturating_sub(gap);
        save_w = save_w.min(budget / 2);
        cancel_w = cancel_w.min(budget.saturating_sub(save_w));
    }
    let total = save_w.saturating_add(gap).saturating_add(cancel_w);
    let min_x = rect.x.saturating_add(1);
    let right_limit = rect
        .x
        .saturating_add(rect.width)
        .saturating_sub(1)
        .max(min_x);
    let start = right_limit.saturating_sub(total).max(min_x);

    let mut offset: u16 = 0;
    let mut layout = DialogLayout {
        rect,
        ..DialogLayout::default()
    };
    match dialog {
        DialogState::NewWorkspace(_) => {
            layout.label_path = Some(row_rect(rect, offset));
            offset += 1;
            layout.field_path = Some(row_rect(rect, offset));
            offset += 1;
            layout.label_name = Some(row_rect(rect, offset));
            offset += 1;
            layout.field_name = Some(row_rect(rect, offset));
            offset += 1;
        }
        DialogState::Rename(_) => {
            layout.label_title = Some(row_rect(rect, offset));
            offset += 1;
            layout.field_title = Some(row_rect(rect, offset));
            offset += 1;
        }
        DialogState::Settings(_) => {
            let mut settings = SettingsLayout::default();
            for _ in 0..FIELD_COUNT {
                settings.rows.push(row_rect(rect, offset));
                offset += 1;
            }
            layout.settings = Some(settings);
        }
    }
    if has_error {
        layout.error = Some(row_rect(rect, offset));
        if let Some(settings) = &mut layout.settings {
            settings.error = layout.error;
        }
        offset += 1;
    }
    layout.hint = row_rect(rect, offset);
    offset += 1;
    let buttons_y = rect.y.saturating_add(1).saturating_add(offset);
    layout.save = Rect::new(start, buttons_y, save_w, 1);
    layout.cancel = Rect::new(
        start.saturating_add(save_w).saturating_add(gap),
        buttons_y,
        cancel_w,
        1,
    );
    if let Some(settings) = &mut layout.settings {
        settings.hint = layout.hint;
        settings.save_button = layout.save;
        settings.cancel_button = layout.cancel;
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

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
            error: error.map(str::to_string),
        })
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
    fn new_workspace_dialog_layout_centers_and_fits() {
        let dialog = new_ws_dialog(None);
        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        // width = 60, height = 8 -> x = 10, y = 8.
        assert_eq!(layout.rect, Rect::new(10, 8, 60, 8));
        let field_path = layout.field_path.expect("path field");
        let field_name = layout.field_name.expect("name field");
        assert_eq!(field_path, Rect::new(11, 10, 58, 1));
        assert_eq!(field_name, Rect::new(11, 12, 58, 1));
        assert!(layout.error.is_none());
        assert_eq!(layout.hint.y, 13);
        assert_eq!(layout.save.y, 14);
        assert!(layout.save.x > layout.rect.x);
        assert!(layout.cancel.x > layout.save.x);
        assert!(layout.cancel.x + layout.cancel.width < layout.rect.x + layout.rect.width);
        assert_eq!(layout.label_path.expect("label").y, 9);
        assert_eq!(layout.label_name.expect("label").y, 11);
    }

    #[test]
    fn dialog_with_error_grows_by_one_row() {
        let plain = dialog_layout(&new_ws_dialog(None), Lang::En, (80, 24));
        let with_error = dialog_layout(&new_ws_dialog(Some("required")), Lang::En, (80, 24));
        assert_eq!(with_error.rect.height, plain.rect.height + 1);
        assert!(with_error.error.is_some());
        // The taller dialog stays centered, so compare row offsets inside the box.
        assert_eq!(
            with_error.hint.y - with_error.rect.y,
            plain.hint.y - plain.rect.y + 1
        );
        assert_eq!(
            with_error.save.y - with_error.rect.y,
            plain.save.y - plain.rect.y + 1
        );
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
        assert_eq!(layout.rect, Rect::new(10, 9, 60, 6));
        assert!(layout.field_title.is_some());
        assert!(layout.field_path.is_none());
        assert!(layout.label_path.is_none());
        // Save/cancel labels are localized, so their widths depend on the language.
        let ru_save_w = layout.save.width;
        let en_layout = dialog_layout(&tab, Lang::En, (80, 24));
        assert!(ru_save_w >= 8);
        assert!(en_layout.save.width >= 8);
        assert!(layout.cancel.x > layout.save.x);
    }

    #[test]
    fn dialog_layout_handles_narrow_and_short_screens() {
        let dialog = new_ws_dialog(None);
        let layout = dialog_layout(&dialog, Lang::En, (30, 10));
        assert_eq!(layout.rect.width, 28);
        assert_eq!(layout.rect.x, 1);
        assert!(layout.rect.x + layout.rect.width <= 30);

        let tiny = dialog_layout(&dialog, Lang::En, (8, 4));
        assert_eq!(tiny.rect, Rect::new(1, 0, 6, 4));
        let rect_right = tiny.rect.x + tiny.rect.width;
        assert!(tiny.save.x + tiny.save.width < rect_right);
        assert!(tiny.cancel.x + tiny.cancel.width < rect_right);
        assert!(tiny.cancel.x >= tiny.save.x + tiny.save.width);

        let single = dialog_layout(&dialog, Lang::En, (1, 1));
        assert_eq!(single.rect, Rect::new(0, 0, 1, 1));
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
    fn settings_dialog_layout_places_all_rows_and_buttons_inside_the_box() {
        use super::super::settings::{FIELD_COUNT, SettingsForm};
        use crate::config::Config;

        let dialog = DialogState::Settings(SettingsForm::from_config(&Config::default()));
        let layout = dialog_layout(&dialog, Lang::En, (80, 24));
        assert_eq!(layout.rect, Rect::new(8, 5, 64, 14));
        let settings = layout.settings.expect("settings layout");
        assert_eq!(settings.rows.len(), FIELD_COUNT);
        for (index, row) in settings.rows.iter().enumerate() {
            assert_eq!(row.x, layout.rect.x + 1);
            assert_eq!(row.width, layout.rect.width - 2);
            assert_eq!(row.y, layout.rect.y + 1 + index as u16);
        }
        let last_row = settings.rows[FIELD_COUNT - 1];
        assert_eq!(layout.hint.y, last_row.y + 1);
        assert_eq!(layout.save.y, last_row.y + 2);
        assert_eq!(settings.save_button, layout.save);
        assert_eq!(settings.cancel_button, layout.cancel);
        assert!(layout.error.is_none());
        assert_eq!(dialog.title_key(), "settings.title");

        // With an error the box grows by one row and stays centered.
        let mut form = SettingsForm::from_config(&Config::default());
        form.error = Some((2, "bad".to_string()));
        let errored = DialogState::Settings(form);
        let with_error = dialog_layout(&errored, Lang::Ru, (80, 24));
        assert_eq!(with_error.rect.height, layout.rect.height + 1);
        let settings = with_error.settings.expect("settings layout");
        assert!(settings.error.is_some());
        assert_eq!(settings.error, with_error.error);
        assert_eq!(
            with_error.error.expect("error row").y,
            settings.rows[FIELD_COUNT - 1].y + 1
        );
        assert_eq!(settings.rows.len(), FIELD_COUNT);
        assert_eq!(with_error.hint.y, settings.rows[FIELD_COUNT - 1].y + 2);

        // Small and tiny screens keep the box inside the screen.
        let tiny = dialog_layout(&dialog, Lang::En, (30, 10));
        assert!(tiny.rect.x + tiny.rect.width <= 30);
        assert!(tiny.rect.y + tiny.rect.height <= 10);
        let single = dialog_layout(&dialog, Lang::En, (1, 1));
        assert_eq!(single.rect, Rect::new(0, 0, 1, 1));
    }
}
