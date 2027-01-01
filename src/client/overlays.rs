//! Overlay rendering: toasts, context menus and modal dialogs, plus buffer helpers shared with
//! the chrome renderer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::config::{BorderStyle, CursorStyle, Lang};
use crate::i18n;
use crate::layout::{display_width, truncate_to_width};
use crate::protocol::ToastLevel;
use crate::theme::Theme;

use super::app::{MAX_TOASTS, ToastEntry};
use super::borders::glyphs;
use super::cursor::{CursorRender, paint_cursor, paint_cursor_preview};
use super::dialogs::{
    ConfirmChoice, DialogLayout, DialogState, HELP_TAB_HPAD, HelpDialog, SETTINGS_LABEL_WIDTH,
    SelectPopupLayout, TextInput, dialog_layout, select_popup_layout, wrap_text, wrap_words,
};
use super::hints::{
    HelpRow, Hint, HintContext, help_rows_for_tab, help_tab_titles, help_wrap_width,
    hint_page_span, hint_pages, hints_for,
};
use super::menu::{LABEL_HINT_GAP, MenuEntry, MenuState};
use super::scrollbar::{draw_vertical_scrollbar, scrollbar_styles};
use super::settings::{
    FIELD_FLOATING_HEIGHT, FIELD_FLOATING_WIDTH, SettingsForm, SettingsValue, description_key,
    label_key,
};

/// Returns `true` if `(col, row)` lies inside `rect`.
pub fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Intersection of two ratatui rectangles, or `None` when they do not overlap.
pub fn clamp_rect_to(rect: Rect, bounds: Rect) -> Option<Rect> {
    let x0 = rect.x.max(bounds.x);
    let y0 = rect.y.max(bounds.y);
    let x1 = rect
        .x
        .saturating_add(rect.width)
        .min(bounds.x.saturating_add(bounds.width));
    let y1 = rect
        .y
        .saturating_add(rect.height)
        .min(bounds.y.saturating_add(bounds.height));
    if x0 < x1 && y0 < y1 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// Resets every cell in `rect` (clipped to the buffer) to a blank with `style`.
pub fn fill_rect(buf: &mut Buffer, rect: Rect, style: Style) {
    let Some(clipped) = clamp_rect_to(rect, buf.area) else {
        return;
    };
    for y in clipped.y..clipped.y.saturating_add(clipped.height) {
        for x in clipped.x..clipped.x.saturating_add(clipped.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
                cell.set_symbol(" ");
                cell.set_style(style);
            }
        }
    }
}

/// Writes a single symbol into one cell when it is inside the buffer.
pub fn put_cell(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol);
        cell.set_style(style);
    }
}

/// Draws `text` at `(x, y)`, clipped to `max_width` cells and to the buffer bounds.
pub fn draw_text(buf: &mut Buffer, x: u16, y: u16, text: &str, max_width: usize, style: Style) {
    if max_width == 0 {
        return;
    }
    let area = buf.area;
    if y < area.y || y >= area.y.saturating_add(area.height) {
        return;
    }
    if x < area.x || x >= area.x.saturating_add(area.width) {
        return;
    }
    let available = usize::from(area.x.saturating_add(area.width).saturating_sub(x)).min(max_width);
    buf.set_stringn(x, y, text, available, style);
}

/// Draws a single-line box border inside `rect` using the corner/edge glyphs of `border_style`
/// (`╭─╮ │ ╰─╯` for rounded, `┌─┐ │ └─┘` for square).
pub fn draw_box(buf: &mut Buffer, rect: Rect, style: Style, border_style: BorderStyle) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let g = glyphs(border_style);
    let right = rect.x.saturating_add(rect.width - 1);
    let bottom = rect.y.saturating_add(rect.height - 1);

    if rect.height == 1 {
        for x in rect.x..=right {
            put_cell(buf, x, rect.y, g.horizontal, style);
        }
        return;
    }
    if rect.width == 1 {
        for y in rect.y..=bottom {
            put_cell(buf, rect.x, y, g.vertical, style);
        }
        return;
    }

    for x in rect.x..=right {
        let (top, bottom_sym) = if x == rect.x {
            (g.top_left, g.bottom_left)
        } else if x == right {
            (g.top_right, g.bottom_right)
        } else {
            (g.horizontal, g.horizontal)
        };
        put_cell(buf, x, rect.y, top, style);
        put_cell(buf, x, bottom, bottom_sym, style);
    }
    for y in rect.y.saturating_add(1)..bottom {
        put_cell(buf, rect.x, y, g.vertical, style);
        put_cell(buf, right, y, g.vertical, style);
    }
}

// ---------------------------------------------------------------------------------------------
// Toasts
// ---------------------------------------------------------------------------------------------

/// Minimum outer width of a toast box in cells.
pub const TOAST_MIN_WIDTH: u16 = 16;
/// Maximum outer width of a toast box in cells.
pub const TOAST_MAX_WIDTH: u16 = 48;
/// Minimum outer height of a toast box in cells (top border, one line, bottom border).
pub const TOAST_MIN_HEIGHT: u16 = 3;
/// Horizontal padding between the toast border and its message on each side.
pub const TOAST_PADDING_X: u16 = 1;

/// One visible toast: index into the client's toast list and its screen rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastHit {
    pub index: usize,
    pub rect: Rect,
}

/// Computes the top-right rectangles of the newest toasts (newest at the top).
///
/// Each toast is a bordered box at least [`TOAST_MIN_HEIGHT`] rows tall. Long messages wrap
/// across interior lines; content is bounded by the screen height. Shared by rendering and click
/// hit-testing so both always agree.
pub fn toast_layout(area: Rect, toasts: &[ToastEntry]) -> Vec<ToastHit> {
    let mut hits = Vec::new();
    if area.width == 0 || area.height < TOAST_MIN_HEIGHT {
        return hits;
    }
    let min_width = TOAST_MIN_WIDTH.min(area.width).max(1);
    let max_width = area.width.min(TOAST_MAX_WIDTH).max(min_width);
    let mut used_height: u16 = 0;
    for (index, entry) in toasts.iter().enumerate().rev().take(MAX_TOASTS) {
        let remaining = area.height.saturating_sub(used_height);
        if remaining < TOAST_MIN_HEIGHT {
            break;
        }
        let desired = display_width(&entry.toast.message)
            .saturating_add(usize::from(2 + 2 * TOAST_PADDING_X));
        let width = u16::try_from(desired)
            .unwrap_or(u16::MAX)
            .clamp(min_width, max_width);
        let interior_w = usize::from(width.saturating_sub(2 + 2 * TOAST_PADDING_X).max(1));
        let mut lines = wrap_text(&entry.toast.message, interior_w);
        let max_rows = usize::from(remaining.saturating_sub(2));
        if lines.len() > max_rows {
            lines.truncate(max_rows);
            if let Some(last) = lines.last_mut() {
                *last = truncate_to_width(last, interior_w);
            }
        }
        let content_rows = u16::try_from(lines.len().max(1)).unwrap_or(u16::MAX);
        let height = content_rows
            .saturating_add(2)
            .max(TOAST_MIN_HEIGHT)
            .min(remaining);
        let x = area.x.saturating_add(area.width).saturating_sub(width);
        let y = area.y.saturating_add(used_height);
        hits.push(ToastHit {
            index,
            rect: Rect::new(x, y, width, height),
        });
        used_height = used_height.saturating_add(height);
    }
    hits
}

/// Style of a toast depending on its severity (transparent background, text/accent foreground).
pub fn toast_style(level: ToastLevel, theme: &Theme) -> Style {
    match level {
        ToastLevel::Info => Style::default().fg(theme.toast_fg).bg(theme.toast_bg),
        ToastLevel::Warn => Style::default()
            .fg(theme.toast_warn_fg)
            .bg(theme.toast_bg)
            .add_modifier(Modifier::BOLD),
        ToastLevel::Error => Style::default()
            .fg(theme.toast_error_fg)
            .bg(theme.toast_bg)
            .add_modifier(Modifier::BOLD),
    }
}

/// Draws the visible toasts into the top-right corner of `area`.
///
/// Each toast is a rounded bordered box with a transparent background, wrapped text and an
/// accent-colored right border column (including the right corners).
pub fn draw_toasts(buf: &mut Buffer, area: Rect, toasts: &[ToastEntry], theme: &Theme) {
    for hit in toast_layout(area, toasts) {
        let Some(entry) = toasts.get(hit.index) else {
            continue;
        };
        let rect = hit.rect;
        let style = toast_style(entry.toast.level, theme);
        let base = Style::default().fg(theme.text).bg(theme.background);
        let border = Style::default().fg(theme.border).bg(theme.background);
        fill_rect(buf, rect, base);
        draw_box(buf, rect, border, theme.border_style);
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        // Accent right border column (including the right corners).
        let right = rect.x.saturating_add(rect.width.saturating_sub(1));
        for y in rect.y..rect.y.saturating_add(rect.height) {
            if let Some(cell) = buf.cell_mut((right, y)) {
                cell.set_fg(theme.accent);
            }
        }
        let text_w = rect.width.saturating_sub(2 + 2 * TOAST_PADDING_X);
        if text_w == 0 || rect.height < TOAST_MIN_HEIGHT {
            continue;
        }
        let text_x = rect.x.saturating_add(1 + TOAST_PADDING_X);
        let max_rows = usize::from(rect.height - 2);
        let mut lines = wrap_text(&entry.toast.message, usize::from(text_w));
        lines.truncate(max_rows);
        for (index, line) in lines.iter().enumerate() {
            let Ok(row_offset) = u16::try_from(index) else {
                break;
            };
            let y = rect.y.saturating_add(1).saturating_add(row_offset);
            if y >= rect.y.saturating_add(rect.height).saturating_sub(1) {
                break;
            }
            let clipped = truncate_to_width(line, usize::from(text_w));
            draw_text(buf, text_x, y, &clipped, usize::from(text_w), style);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Menus
// ---------------------------------------------------------------------------------------------

/// Shared prominent highlight for the hovered/selected context-menu row: brighter accent text
/// and bold on a transparent row.
fn row_hover_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.menu_selected_fg)
        .bg(theme.menu_selected_bg)
        .add_modifier(Modifier::BOLD)
}

/// Hover highlight for a settings row: the row text becomes the base text color (white by
/// default) and bold on a transparent row, while the active row keeps its accent style.
fn settings_hover_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.dialog_fg)
        .bg(theme.menu_selected_bg)
        .add_modifier(Modifier::BOLD)
}

/// Draws an open context menu: transparent background, rounded border with an embedded title,
/// items, semantic separators, right-aligned shortcut hints and the highlighted row.
pub fn draw_menu(buf: &mut Buffer, menu: &MenuState, theme: &Theme) {
    let base = Style::default().fg(theme.menu_fg).bg(theme.background);
    let border = Style::default().fg(theme.menu_border).bg(theme.background);
    let rect = menu.rect;
    fill_rect(buf, rect, base);
    draw_box(buf, rect, border, theme.border_style);
    if rect.width == 0 || rect.height == 0 {
        return;
    }

    // Title embedded in the top border: `╭─ Title ────╮` (corners follow border_style). The
    // leading dash at rect.x + 1 stays border-styled; only the title text uses the accent token.
    let title_room = usize::from(rect.width.saturating_sub(3));
    if title_room > 0 && !menu.title.is_empty() {
        let title_x = rect.x.saturating_add(2);
        put_cell(buf, title_x, rect.y, " ", border);
        let title_width = title_room.saturating_sub(1);
        if title_width > 0 {
            let title_style = Style::default()
                .fg(theme.menu_title)
                .bg(theme.background)
                .add_modifier(Modifier::BOLD);
            let clipped = truncate_to_width(&menu.title, title_width);
            let drawn = display_width(&clipped);
            draw_text(
                buf,
                title_x.saturating_add(1),
                rect.y,
                &clipped,
                title_width,
                title_style,
            );
            if let Ok(drawn) = u16::try_from(drawn) {
                let trail_x = title_x.saturating_add(1).saturating_add(drawn);
                if trail_x < rect.right().saturating_sub(1) {
                    put_cell(buf, trail_x, rect.y, " ", border);
                }
            }
        }
    }

    let highlighted = menu.highlighted_entry();
    // Separators use the exact same border color as the menu outline (no dimming).
    let separator_style = Style::default()
        .fg(theme.menu_separator)
        .bg(theme.background);
    let left_border_x = rect.x;
    let right_border_x = rect.x.saturating_add(rect.width.saturating_sub(1));
    for (index, entry) in menu.entries.iter().enumerate() {
        let row = menu.item_rect(index);
        match entry {
            MenuEntry::Separator => {
                let interior_end = row.x.saturating_add(row.width);
                for x in row.x..interior_end {
                    put_cell(buf, x, row.y, "─", separator_style);
                }
                put_cell(buf, left_border_x, row.y, "├", separator_style);
                put_cell(buf, right_border_x, row.y, "┤", separator_style);
            }
            MenuEntry::Item(item) => {
                let hint_base = Style::default().fg(theme.menu_hint).bg(theme.background);
                let (style, hint_style) = if !item.enabled {
                    let disabled = Style::default()
                        .fg(theme.menu_disabled)
                        .bg(theme.background);
                    (disabled, disabled)
                } else if index == highlighted {
                    (
                        row_hover_style(theme),
                        hint_base.add_modifier(Modifier::BOLD),
                    )
                } else {
                    (base, hint_base)
                };
                fill_rect(buf, row, style);

                let label_x = rect.x.saturating_add(2);
                // A long hint must not hide the action itself on a narrow terminal.
                let hint_info = item.hint.as_deref().and_then(|hint| {
                    let room = usize::from(rect.width)
                        .saturating_sub(4 + LABEL_HINT_GAP + display_width(&item.label));
                    let hint = if display_width(hint) <= room {
                        hint
                    } else {
                        let (keys, _) = hint.split_once(" — ")?;
                        (display_width(keys) <= room).then_some(keys)?
                    };
                    let hint_width = display_width(hint);
                    let hint_x = rect
                        .x
                        .saturating_add(rect.width)
                        .saturating_sub(2)
                        .saturating_sub(u16::try_from(hint_width).unwrap_or(u16::MAX));
                    Some((hint, hint_width, hint_x))
                });
                let max_label = match &hint_info {
                    Some((_, _, hint_x)) => hint_x
                        .saturating_sub(label_x)
                        .saturating_sub(u16::try_from(LABEL_HINT_GAP).unwrap_or(u16::MAX))
                        as usize,
                    None => {
                        let right_padding = right_border_x.saturating_sub(1);
                        right_padding.saturating_sub(label_x) as usize
                    }
                };
                let label = truncate_to_width(&item.label, max_label);
                draw_text(buf, label_x, row.y, &label, max_label, style);

                if let Some((hint, hint_width, hint_x)) = hint_info {
                    draw_text(buf, hint_x, row.y, hint, hint_width, hint_style);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------------------------

/// Draws a modal dialog centered on `screen` using `theme` tokens (transparent background).
///
/// The hint line is rendered outside the dialog, directly below its bottom border. When a
/// settings dropdown is open its popup is painted last so it covers the dialog border, buttons
/// and hint line underneath.
#[allow(clippy::too_many_arguments)]
pub fn draw_dialog(
    buf: &mut Buffer,
    dialog: &DialogState,
    lang: Lang,
    screen: (u16, u16),
    theme: &Theme,
    pointer: Option<(u16, u16)>,
    cursor: CursorRender,
) {
    draw_dialog_with_hint_page(buf, dialog, lang, screen, theme, pointer, cursor, 0);
}

/// Draws a modal dialog showing `hint_page` of its contextual hint line.
#[allow(clippy::too_many_arguments)]
pub fn draw_dialog_with_hint_page(
    buf: &mut Buffer,
    dialog: &DialogState,
    lang: Lang,
    screen: (u16, u16),
    theme: &Theme,
    pointer: Option<(u16, u16)>,
    cursor: CursorRender,
    hint_page: usize,
) {
    let layout = dialog_layout(dialog, lang, screen);
    let rect = layout.rect;
    let base = Style::default().fg(theme.dialog_fg).bg(theme.background);
    let border_style = Style::default()
        .fg(theme.dialog_border)
        .bg(theme.background);

    fill_rect(buf, rect, base);
    draw_box(buf, rect, border_style, theme.border_style);

    // Title on the top border.
    let title = format!(" {} ", i18n::t(lang, dialog.title_key()));
    let title_width = usize::from(rect.width.saturating_sub(4));
    if title_width > 0 {
        let title = truncate_to_width(&title, title_width);
        let style = Style::default()
            .fg(theme.dialog_title)
            .bg(theme.background)
            .add_modifier(Modifier::BOLD);
        draw_text(
            buf,
            rect.x.saturating_add(2),
            rect.y,
            &title,
            title_width,
            style,
        );
    }

    let dim = Style::default().fg(theme.dialog_dim).bg(theme.background);
    let active_label = Style::default()
        .fg(theme.text_accent)
        .bg(theme.background)
        .add_modifier(Modifier::BOLD);

    match dialog {
        DialogState::NewWorkspace(ws) => {
            draw_label(
                buf,
                layout.label_path,
                i18n::t(lang, "dialog.field.path"),
                ws.active_field == 0,
                active_label,
                dim,
            );
            if let Some(field) = layout.field_path {
                draw_input(
                    buf,
                    field,
                    &ws.path,
                    ws.active_field == 0,
                    false,
                    theme,
                    "",
                    cursor,
                );
            }
            draw_label(
                buf,
                layout.label_name,
                i18n::t(lang, "dialog.field.name_optional"),
                ws.active_field == 1,
                active_label,
                dim,
            );
            if let Some(field) = layout.field_name {
                draw_input(
                    buf,
                    field,
                    &ws.name,
                    ws.active_field == 1,
                    false,
                    theme,
                    "",
                    cursor,
                );
            }
        }
        DialogState::Rename(rename) => {
            if let Some(field) = layout.field_title {
                draw_input(
                    buf,
                    field,
                    &rename.input,
                    true,
                    false,
                    theme,
                    &rename.placeholder,
                    cursor,
                );
            }
        }
        DialogState::StartupCommand(dlg) => {
            draw_label(
                buf,
                layout.label_startup,
                i18n::t(lang, "dialog.field.startup_command"),
                dlg.active_field == super::dialogs::STARTUP_COMMAND_FIELD,
                active_label,
                dim,
            );
            if let Some(field) = layout.field_title {
                draw_input(
                    buf,
                    field,
                    &dlg.input,
                    dlg.active_field == super::dialogs::STARTUP_COMMAND_FIELD,
                    false,
                    theme,
                    i18n::t(lang, "dialog.startup_command.placeholder"),
                    cursor,
                );
            }
            draw_label(
                buf,
                layout.label_startup_delay,
                i18n::t(lang, "dialog.field.startup_command_delay"),
                dlg.active_field == super::dialogs::STARTUP_DELAY_FIELD,
                active_label,
                dim,
            );
            if let Some(field) = layout.field_startup_delay {
                draw_input(
                    buf,
                    field,
                    &dlg.delay_input,
                    dlg.active_field == super::dialogs::STARTUP_DELAY_FIELD,
                    false,
                    theme,
                    "0",
                    cursor,
                );
            }
        }
        DialogState::Confirm(confirm) => {
            if let Some(message) = layout.message {
                let text = i18n::t(lang, confirm.action.message_key());
                let max_width = usize::from(message.width);
                for (index, line) in wrap_words(text, max_width).iter().enumerate() {
                    let Ok(offset) = u16::try_from(index) else {
                        break;
                    };
                    let y = message.y.saturating_add(offset);
                    if y >= message.bottom() {
                        break;
                    }
                    draw_text(buf, message.x, y, line, max_width, base);
                }
            }
        }
        DialogState::Settings(form) => {
            draw_settings(buf, &layout, form, lang, theme, active_label, dim, cursor);
        }
        DialogState::Help(help) => {
            if let Some(body) = layout.help {
                draw_help(buf, body, help, lang, &layout, pointer, theme);
            }
        }
    }

    if let Some(error_rect) = layout.error
        && let Some(error) = dialog.error()
    {
        let style = Style::default().fg(theme.dialog_error).bg(theme.background);
        let text = truncate_to_width(error, usize::from(error_rect.width));
        draw_text(
            buf,
            error_rect.x,
            error_rect.y,
            &text,
            usize::from(error_rect.width),
            style,
        );
    }

    if let Some(description_rect) = layout.description
        && let DialogState::Settings(form) = dialog
        && description_rect.width > 0
        && description_rect.height > 0
    {
        let width = usize::from(description_rect.width);
        let lines = wrap_text(i18n::t(lang, description_key(form.active_field)), width);
        for (index, line) in lines
            .iter()
            .take(usize::from(description_rect.height))
            .enumerate()
        {
            let Ok(offset) = u16::try_from(index) else {
                break;
            };
            let y = description_rect.y.saturating_add(offset);
            let clipped = truncate_to_width(line, width);
            let description_style = Style::default().fg(theme.dialog_dim).bg(theme.background);
            draw_text(
                buf,
                description_rect.x,
                y,
                &clipped,
                width,
                description_style,
            );
        }
    }

    // Footer separator (`├───┤`) between the content and the plain-text buttons.
    if let Some(sep) = layout.separator
        && sep.width > 0
        && rect.width >= 2
        && sep.y > rect.y
        && sep.y < rect.bottom()
    {
        put_cell(buf, rect.x, sep.y, "├", border_style);
        for x in rect.x.saturating_add(1)..rect.right().saturating_sub(1) {
            put_cell(buf, x, sep.y, "─", border_style);
        }
        put_cell(
            buf,
            rect.right().saturating_sub(1),
            sep.y,
            "┤",
            border_style,
        );
    }

    let hovered = |rect: Rect| pointer.is_some_and(|(col, row)| rect_contains(rect, col, row));
    if let DialogState::Help(_) = dialog {
        if let Some(close) = layout.close {
            draw_button(
                buf,
                close,
                i18n::t(lang, "dialog.button.close"),
                true,
                hovered(close),
                theme,
            );
        }
    } else if let DialogState::Confirm(confirm) = dialog {
        // The selected answer uses the primary button styling so keyboard selection is visible;
        // hovering either button still applies the shared hover foreground.
        let yes_selected = confirm.choice == ConfirmChoice::Yes;
        draw_button(
            buf,
            layout.save,
            i18n::t(lang, "dialog.button.yes"),
            yes_selected,
            hovered(layout.save),
            theme,
        );
        draw_button(
            buf,
            layout.cancel,
            i18n::t(lang, "dialog.button.no"),
            !yes_selected,
            hovered(layout.cancel),
            theme,
        );
    } else {
        draw_button(
            buf,
            layout.save,
            i18n::t(lang, "dialog.button.save"),
            true,
            hovered(layout.save),
            theme,
        );
        draw_button(
            buf,
            layout.cancel,
            i18n::t(lang, "dialog.button.cancel"),
            false,
            hovered(layout.cancel),
            theme,
        );
    }

    // Contextual hints are drawn outside the dialog, directly below its bottom border.
    let hint_context = match dialog {
        DialogState::Settings(form) if form.open_select.is_some() => HintContext::SettingsDropdown,
        DialogState::Settings(_) => HintContext::Settings,
        DialogState::Help(_) => HintContext::Help,
        DialogState::Confirm(_) => HintContext::Confirm,
        _ => HintContext::Dialog,
    };
    let hints = hints_for(hint_context, lang, "");
    draw_hint_line_page(
        buf,
        layout.hint,
        &hints,
        hint_page,
        theme,
        matches!(dialog, DialogState::Settings(_)),
    );

    if let DialogState::Settings(form) = dialog
        && let Some(popup) = select_popup_layout(form, &layout, lang, screen)
    {
        draw_select_popup(buf, form, &popup, lang, theme, cursor.blink_on);
    }
}

/// Left indent of help shortcut rows inside the body.
const HELP_ITEM_INDENT: usize = 2;

/// Draws the horizontal tab bar, its underline rule and the scrollable help body.
fn draw_help(
    buf: &mut Buffer,
    body: Rect,
    help: &HelpDialog,
    lang: Lang,
    layout: &DialogLayout,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) {
    if body.width == 0 || body.height == 0 {
        return;
    }
    let titles = help_tab_titles(lang);
    let active = help.tab.min(titles.len().saturating_sub(1));
    let active_tab_style = Style::default()
        .fg(theme.help_tab_active_fg)
        .bg(theme.help_tab_active_bg)
        .add_modifier(Modifier::BOLD);
    let inactive_tab_style = Style::default().fg(theme.help_tab_fg).bg(theme.background);
    let hovered_tab_style = Style::default()
        .fg(theme.help_tab_active_fg)
        .bg(theme.help_tab_hover_bg)
        .add_modifier(Modifier::BOLD);
    let tab_pad = usize::from(HELP_TAB_HPAD);
    for (index, (rect, title)) in layout.help_tabs.iter().zip(titles.iter()).enumerate() {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let hovered =
            index != active && pointer.is_some_and(|(col, row)| rect_contains(*rect, col, row));
        let style = if index == active {
            active_tab_style
        } else if hovered {
            hovered_tab_style
        } else {
            inactive_tab_style
        };
        if index == active || hovered {
            fill_rect(buf, *rect, style);
        }
        let width = usize::from(rect.width).saturating_sub(tab_pad.saturating_mul(2));
        if width == 0 {
            continue;
        }
        let label = truncate_to_width(title, width);
        let label_x = rect.x.saturating_add(HELP_TAB_HPAD);
        draw_text(buf, label_x, rect.y, &label, width, style);
    }

    let rows = help_rows_for_tab(
        lang,
        &help.prefix_display,
        help.tab,
        usize::from(body.width),
    );
    let visible = usize::from(body.height);
    let max_scroll = rows.len().saturating_sub(visible);
    let scroll = help.scroll.min(max_scroll);
    let scrollable = rows.len() > visible && body.width > 1;
    let content_width = help_wrap_width(usize::from(body.width));
    if content_width == 0 {
        return;
    }
    let key_style = Style::default()
        .fg(theme.dialog_fg)
        .bg(theme.background)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(theme.dialog_dim).bg(theme.background);
    let text_style = Style::default().fg(theme.dialog_fg).bg(theme.background);
    let section_style = Style::default()
        .fg(theme.text_accent)
        .bg(theme.background)
        .add_modifier(Modifier::BOLD);
    let item_area_width = content_width.saturating_sub(HELP_ITEM_INDENT);
    let key_col = rows
        .iter()
        .filter_map(|row| match row {
            HelpRow::Item(item) => Some(display_width(&item.keys)),
            HelpRow::Section(_) | HelpRow::Text(_) | HelpRow::Spacer => None,
        })
        .max()
        .unwrap_or(0);
    let max_key_col = item_area_width.saturating_sub(8).max(1);
    let key_col = key_col.min(max_key_col);
    let label_offset = HELP_ITEM_INDENT.saturating_add(key_col).saturating_add(2);
    for (index, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let Ok(offset) = u16::try_from(index) else {
            break;
        };
        let y = body.y.saturating_add(offset);
        match row {
            HelpRow::Spacer => {}
            HelpRow::Section(title) => {
                let clipped = truncate_to_width(title, content_width);
                draw_text(buf, body.x, y, &clipped, content_width, section_style);
            }
            HelpRow::Text(line) => {
                let clipped = truncate_to_width(line, content_width);
                draw_text(buf, body.x, y, &clipped, content_width, text_style);
            }
            HelpRow::Item(item) => {
                if item_area_width == 0 {
                    continue;
                }
                let item_x = body.x.saturating_add(HELP_ITEM_INDENT as u16);
                let keys = truncate_to_width(&item.keys, key_col);
                draw_text(buf, item_x, y, &keys, key_col, key_style);
                let label_width = content_width.saturating_sub(label_offset);
                if label_width > 0 {
                    let label = truncate_to_width(&item.text, label_width);
                    let label_x = body.x.saturating_add(label_offset as u16);
                    draw_text(buf, label_x, y, &label, label_width, label_style);
                }
            }
        }
    }
    if scrollable {
        let track_x = body.x.saturating_add(body.width.saturating_sub(1));
        let track = Rect::new(track_x, body.y, 1, body.height);
        let (track_style, thumb_style) = scrollbar_styles(theme.dialog_border, theme.background);
        draw_vertical_scrollbar(
            buf,
            track,
            rows.len(),
            visible,
            scroll,
            track_style,
            thumb_style,
        );
    }
}

/// Draws one contextual hint line into `rect` using the dim hint-bar tokens.
pub fn draw_hint_line(buf: &mut Buffer, rect: Rect, hints: &[Hint], theme: &Theme) {
    draw_hint_line_page(buf, rect, hints, 0, theme, false);
}

/// Draws one contextual hint line horizontally centered inside `rect`.
pub fn draw_hint_line_centered(buf: &mut Buffer, rect: Rect, hints: &[Hint], theme: &Theme) {
    draw_hint_line_page(buf, rect, hints, 0, theme, true);
}

/// Draws `page` of a contextual hint line, adding clickable ellipsis indicators when hints do
/// not fit `rect.width`.
pub fn draw_hint_line_page(
    buf: &mut Buffer,
    rect: Rect,
    hints: &[Hint],
    page: usize,
    theme: &Theme,
    centered: bool,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    fill_rect(buf, rect, Style::default().bg(theme.background));
    let key_style = Style::default()
        .fg(theme.hint_bar_key_fg)
        .bg(theme.background)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(theme.hint_bar_fg).bg(theme.background);
    let sep_style = Style::default()
        .fg(theme.hint_bar_sep_fg)
        .bg(theme.background);
    let width = usize::from(rect.width);
    let pages = hint_pages(hints, width);
    let Some(current) = pages.get(page.min(pages.len().saturating_sub(1))) else {
        return;
    };
    let span = hint_page_span(hints, current);
    let shift = if centered {
        u16::try_from(width.saturating_sub(span) / 2).unwrap_or(u16::MAX)
    } else {
        0
    };
    let mut x = rect.x.saturating_add(shift);
    let end = rect.x.saturating_add(rect.width);
    if current.leading_more {
        draw_hint_segment(buf, &mut x, end, rect.y, "… ", label_style);
    }
    let start = current.start.min(hints.len());
    let stop = current.end.min(hints.len()).max(start);
    for (index, hint) in hints[start..stop].iter().enumerate() {
        if index > 0 {
            draw_hint_segment(buf, &mut x, end, rect.y, " · ", sep_style);
        }
        draw_hint_segment(buf, &mut x, end, rect.y, &hint.keys, key_style);
        draw_hint_segment(buf, &mut x, end, rect.y, " ", label_style);
        draw_hint_segment(buf, &mut x, end, rect.y, &hint.text, label_style);
        if x >= end {
            break;
        }
    }
    if current.trailing_more && x < end {
        draw_hint_segment(buf, &mut x, end, rect.y, " …", label_style);
    }
}

fn draw_hint_segment(buf: &mut Buffer, x: &mut u16, end: u16, y: u16, text: &str, style: Style) {
    if *x >= end || text.is_empty() {
        return;
    }
    let remaining = usize::from(end.saturating_sub(*x));
    let clipped = truncate_to_width(text, remaining);
    let width = display_width(&clipped);
    draw_text(buf, *x, y, &clipped, remaining, style);
    *x = x.saturating_add(u16::try_from(width).unwrap_or(u16::MAX));
}

#[allow(clippy::too_many_arguments)]
fn draw_settings(
    buf: &mut Buffer,
    layout: &DialogLayout,
    form: &SettingsForm,
    lang: Lang,
    theme: &Theme,
    active_label: Style,
    dim: Style,
    cursor: CursorRender,
) {
    let Some(settings) = &layout.settings else {
        return;
    };
    let error_field = form.error.as_ref().map(|(field, _)| *field);
    for (index, row) in settings.rows.iter().enumerate() {
        let Some(value) = form.fields.get(index) else {
            continue;
        };
        let active = index == form.active_field;
        let hovered = form.open_select.is_none() && form.hovered_field == Some(index) && !active;
        if hovered {
            fill_rect(buf, *row, settings_hover_style(theme));
        }
        let label_style = if error_field == Some(index) {
            Style::default()
                .fg(theme.dialog_error)
                .bg(theme.background)
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            settings_hover_style(theme)
        } else if active {
            active_label
        } else {
            dim
        };
        let label_width = usize::from(SETTINGS_LABEL_WIDTH.min(row.width));
        if label_width > 0 {
            let label = i18n::t(lang, label_key(index));
            draw_text(
                buf,
                row.x,
                row.y,
                &truncate_to_width(label, label_width),
                label_width,
                label_style,
            );
        }

        let value_x = row.x.saturating_add(SETTINGS_LABEL_WIDTH);
        let value_width = row.width.saturating_sub(SETTINGS_LABEL_WIDTH);
        if value_width == 0 {
            continue;
        }
        let value_rect = Rect::new(value_x, row.y, value_width, 1);
        match value {
            SettingsValue::Text(input) => {
                let placeholder = if matches!(index, FIELD_FLOATING_WIDTH | FIELD_FLOATING_HEIGHT) {
                    i18n::t(lang, "settings.floating_unset")
                } else {
                    ""
                };
                draw_input(
                    buf,
                    value_rect,
                    input,
                    active,
                    hovered,
                    theme,
                    placeholder,
                    cursor,
                )
            }
            _ => draw_select_closed(
                buf,
                value_rect,
                value,
                lang,
                active,
                hovered,
                form.open_select == Some(index),
                theme,
                cursor.blink_on,
            ),
        }
    }
}

/// Glyph drawn as the color swatch in settings color selects and their dropdown options.
pub const COLOR_SWATCH_GLYPH: &str = "■";
/// Cells reserved in a dropdown option row for the swatch and the space after it.
pub const POPUP_SWATCH_WIDTH: u16 = 2;

/// Draws a closed select value (`[ Visible value ▾ ]`) in a transparent field-like box.
///
/// When `hovered`, the box uses the shared full-row hover highlight; active styling applies
/// otherwise.
#[allow(clippy::too_many_arguments)]
fn draw_select_closed(
    buf: &mut Buffer,
    rect: Rect,
    value: &SettingsValue,
    lang: Lang,
    active: bool,
    hovered: bool,
    open: bool,
    theme: &Theme,
    blink_on: bool,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active {
        theme.dialog_field_active_bg
    } else {
        theme.dialog_field_bg
    };
    let base = if hovered {
        settings_hover_style(theme).bg(field_bg)
    } else {
        Style::default().fg(theme.dialog_field_fg).bg(field_bg)
    };
    fill_rect(buf, rect, base);
    let inner_width = rect.width.saturating_sub(2);
    if inner_width == 0 {
        return;
    }
    let label = value.display_label(lang).unwrap_or_default();
    let indicator = if open { "▴" } else { "▾" };
    let style = if hovered {
        settings_hover_style(theme).bg(field_bg)
    } else if active {
        Style::default()
            .fg(theme.text_accent)
            .bg(field_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        base
    };
    let content_x = rect.x.saturating_add(1);
    let end_x = content_x.saturating_add(inner_width);
    let mut x = content_x;
    draw_hint_segment(buf, &mut x, end_x, rect.y, "[ ", style);
    if value.has_color_swatches() {
        let swatch_style = Style::default()
            .fg(value.swatch().unwrap_or(theme.dialog_field_fg))
            .bg(field_bg);
        draw_hint_segment(buf, &mut x, end_x, rect.y, COLOR_SWATCH_GLYPH, swatch_style);
        draw_hint_segment(buf, &mut x, end_x, rect.y, " ", style);
    } else if let Some(cursor_style) = value.cursor_style() {
        draw_cursor_preview_cell(
            buf,
            &mut x,
            end_x,
            rect.y,
            cursor_style,
            theme,
            style,
            blink_on,
        );
    }
    let suffix = format!(" {indicator} ]");
    let suffix_width = u16::try_from(display_width(&suffix)).unwrap_or(u16::MAX);
    let label_width = usize::from(end_x.saturating_sub(x).saturating_sub(suffix_width));
    let clipped_label = truncate_to_width(&label, label_width);
    draw_hint_segment(buf, &mut x, end_x, rect.y, &clipped_label, style);
    draw_hint_segment(buf, &mut x, end_x, rect.y, &suffix, style);
}

/// Draws a one-cell cursor-style preview followed by a separating space at `*x`, advancing `*x`
/// and staying inside `end_x`. The preview sample always uses the base text color on a
/// transparent background, never the active/selected field accent, and honors `blink_on` for
/// blinking styles.
#[allow(clippy::too_many_arguments)]
fn draw_cursor_preview_cell(
    buf: &mut Buffer,
    x: &mut u16,
    end_x: u16,
    y: u16,
    style: CursorStyle,
    theme: &Theme,
    base_style: Style,
    blink_on: bool,
) {
    if *x >= end_x {
        return;
    }
    let preview_x = *x;
    let preview_style = Style::default().fg(theme.text).bg(theme.background);
    put_cell(buf, preview_x, y, " ", preview_style);
    paint_cursor_preview(buf, preview_x, y, style, theme.text, blink_on);
    *x = x.saturating_add(1);
    if *x < end_x {
        put_cell(buf, *x, y, " ", base_style);
        *x = x.saturating_add(1);
    }
}

/// Draws the open dropdown popup: cleared transparent background, rounded border, one option per
/// row with 1-cell padding, a `✓` marker on the current value, color swatches for color selects
/// and a distinct highlight.
fn draw_select_popup(
    buf: &mut Buffer,
    form: &SettingsForm,
    popup: &SelectPopupLayout,
    lang: Lang,
    theme: &Theme,
    blink_on: bool,
) {
    let rect = popup.rect;
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.select_fg).bg(theme.select_bg);
    let border = Style::default().fg(theme.select_border).bg(theme.select_bg);
    fill_rect(buf, rect, base);
    draw_box(buf, rect, border, theme.border_style);

    let Some(field) = form.open_select else {
        return;
    };
    let Some(value) = form.fields.get(field) else {
        return;
    };
    let labels = value.option_labels(lang);
    let current = value.option_index();
    let swatches = value.has_color_swatches();
    for visible_index in 0..popup.visible {
        let option = popup.first_visible.saturating_add(visible_index);
        let Some(label) = labels.get(option) else {
            break;
        };
        let row = popup.option_rect(visible_index);
        if row.width == 0 {
            continue;
        }
        let selected = option == current;
        let highlighted = option == popup.highlighted;
        let fg = if highlighted {
            theme.select_hover_fg
        } else if selected {
            theme.select_selected_fg
        } else {
            theme.select_fg
        };
        let mut style = Style::default().fg(fg).bg(theme.select_bg);
        if highlighted {
            style = style.add_modifier(Modifier::BOLD);
        }
        fill_rect(buf, row, style);
        let marker = if selected { "✓" } else { " " };
        let marker_style = if selected {
            Style::default()
                .fg(theme.select_selected_fg)
                .bg(theme.select_bg)
        } else {
            style
        };
        put_cell(buf, row.x.saturating_add(1), row.y, marker, marker_style);
        let mut label_offset = 3u16;
        if swatches {
            let swatch_style = Style::default()
                .fg(value.option_swatch(option).unwrap_or(theme.select_fg))
                .bg(theme.select_bg);
            let swatch_x = row.x.saturating_add(label_offset);
            put_cell(buf, swatch_x, row.y, COLOR_SWATCH_GLYPH, swatch_style);
            if let Some(cell) = buf.cell_mut((swatch_x, row.y)) {
                // Keep the swatch at its exact true color even on a bold highlighted row.
                cell.modifier = Modifier::empty();
            }
            label_offset = label_offset.saturating_add(POPUP_SWATCH_WIDTH);
        } else if let Some(cursor_style) = value.option_cursor_style(option) {
            let preview_x = row.x.saturating_add(label_offset);
            let preview_style = Style::default().fg(theme.text).bg(theme.background);
            put_cell(buf, preview_x, row.y, " ", preview_style);
            paint_cursor_preview(buf, preview_x, row.y, cursor_style, theme.text, blink_on);
            label_offset = label_offset.saturating_add(POPUP_SWATCH_WIDTH);
        }
        let label_x = row.x.saturating_add(label_offset);
        let label_width = usize::from(row.width.saturating_sub(label_offset.saturating_add(1)));
        if label_width > 0 {
            let clipped = truncate_to_width(label, label_width);
            draw_text(buf, label_x, row.y, &clipped, label_width, style);
        }
    }
    if let Some(track) = popup.scrollbar_track() {
        let (track_style, thumb_style) = scrollbar_styles(theme.select_border, theme.select_bg);
        draw_vertical_scrollbar(
            buf,
            track,
            popup.option_count,
            popup.visible,
            popup.first_visible,
            track_style,
            thumb_style,
        );
    }
}

fn draw_label(
    buf: &mut Buffer,
    rect: Option<Rect>,
    text: &str,
    active: bool,
    active_style: Style,
    dim_style: Style,
) {
    let Some(rect) = rect else {
        return;
    };
    let style = if active { active_style } else { dim_style };
    let max_width = usize::from(rect.width);
    draw_text(
        buf,
        rect.x,
        rect.y,
        &truncate_to_width(text, max_width),
        max_width,
        style,
    );
}

fn draw_button(
    buf: &mut Buffer,
    rect: Rect,
    label: &str,
    primary: bool,
    hovered: bool,
    theme: &Theme,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let fg = if hovered {
        theme.dialog_button_hover_fg
    } else if primary {
        theme.dialog_button_primary_fg
    } else {
        theme.dialog_button_fg
    };
    let mut style = Style::default().fg(fg).bg(theme.dialog_button_bg);
    if primary {
        style = style.add_modifier(Modifier::BOLD);
    }
    fill_rect(buf, rect, style);
    let max_width = usize::from(rect.width);
    draw_text(buf, rect.x, rect.y, label, max_width, style);
}

/// Draws a single-line text input field with its cursor when focused.
///
/// When `hovered`, the field and any placeholder use the shared row hover highlight. When the
/// input is empty, `placeholder` is drawn inline with the dim text token; the configured
/// cursor shape is painted over the first placeholder cell (block reverse, underline or beam)
/// and follows the blink phase. Cursor positions are painted over the cell at the insertion point
/// using the shared cursor helper, and at the end of the text on the next cell inside the field.
#[allow(clippy::too_many_arguments)]
fn draw_input(
    buf: &mut Buffer,
    rect: Rect,
    input: &TextInput,
    active: bool,
    hovered: bool,
    theme: &Theme,
    placeholder: &str,
    cursor_render: CursorRender,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active {
        theme.dialog_field_active_bg
    } else {
        theme.dialog_field_bg
    };
    let base = if hovered {
        settings_hover_style(theme).bg(field_bg)
    } else {
        Style::default()
            .fg(if active {
                theme.dialog_field_active_fg
            } else {
                theme.dialog_field_fg
            })
            .bg(field_bg)
    };
    fill_rect(buf, rect, base);
    let selection = if active { input.selected_range() } else { None };
    let selection_style = base.add_modifier(Modifier::REVERSED);
    let pad_x = rect.x.saturating_add(1);
    let pad_w = rect.width.saturating_sub(2);
    if pad_w == 0 {
        return;
    }
    let placeholder_shown = input.value.is_empty() && !placeholder.is_empty();
    if placeholder_shown {
        let clipped = truncate_to_width(placeholder, usize::from(pad_w));
        let placeholder_style = if hovered {
            settings_hover_style(theme).bg(field_bg)
        } else {
            Style::default().fg(theme.text_dim).bg(field_bg)
        };
        draw_text(
            buf,
            pad_x,
            rect.y,
            &clipped,
            usize::from(pad_w),
            placeholder_style,
        );
    }

    let mut cursor = input.cursor.min(input.value.len());
    while cursor > 0 && !input.value.is_char_boundary(cursor) {
        cursor -= 1;
    }

    // Group characters into display glyphs; zero-width characters attach to the previous glyph.
    let value = input.value.as_str();
    let mut glyphs: Vec<InputGlyph> = Vec::new();
    let mut cursor_cell = None;
    let mut width_before_cursor = 0usize;
    for (byte_index, ch) in value.char_indices() {
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        let char_end = byte_index.saturating_add(ch.len_utf8());
        if width == 0 {
            if let Some(last) = glyphs.last_mut() {
                last.end = char_end;
            }
            continue;
        }
        if cursor_cell.is_none() {
            if byte_index >= cursor {
                cursor_cell = Some(glyphs.len());
            } else {
                width_before_cursor = width_before_cursor.saturating_add(width);
            }
        }
        glyphs.push(InputGlyph {
            start: byte_index,
            end: char_end,
            width,
        });
    }
    let cursor_cell = cursor_cell.unwrap_or(glyphs.len());

    let avail = usize::from(pad_w);
    let mut start = 0usize;
    let mut visible_before_cursor = width_before_cursor;
    while start < cursor_cell && visible_before_cursor.saturating_add(1) > avail {
        if let Some(glyph) = glyphs.get(start) {
            visible_before_cursor = visible_before_cursor.saturating_sub(glyph.width);
        }
        start += 1;
    }

    let end_x = pad_x.saturating_add(pad_w);
    let mut x = pad_x;
    for glyph in glyphs.iter().skip(start) {
        if x >= end_x {
            break;
        }
        let Ok(width) = u16::try_from(glyph.width) else {
            continue;
        };
        let selected = selection
            .is_some_and(|(sel_start, sel_end)| glyph.start < sel_end && glyph.end > sel_start);
        let glyph_style = if selected { selection_style } else { base };
        if x.saturating_add(width) > end_x {
            put_cell(buf, x, rect.y, " ", glyph_style);
            x = x.saturating_add(1);
            continue;
        }
        let symbol = value.get(glyph.start..glyph.end).unwrap_or("");
        draw_text(buf, x, rect.y, symbol, usize::from(width), glyph_style);
        x = x.saturating_add(width);
    }

    if active && let Ok(offset) = u16::try_from(visible_before_cursor) {
        let cursor_x = pad_x.saturating_add(offset);
        if cursor_x < end_x {
            paint_cursor(buf, cursor_x, rect.y, cursor_render);
        }
    }
}

/// Byte span and display width of one base character plus any following zero-width characters.
struct InputGlyph {
    start: usize,
    end: usize,
    width: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::cursor::BEAM_CURSOR_GLYPH;
    use crate::client::dialogs::help_scroll_limits;
    use crate::client::dialogs::{
        DIALOG_VPAD, NewWorkspaceDialog, RenameDialog, RenameTarget, STARTUP_COMMAND_FIELD,
        STARTUP_DELAY_FIELD, StartupCommandDialog,
    };
    use crate::client::menu::{MenuContext, MenuEntry, MenuKind, MenuState, build_menu, menu_size};
    use crate::client::settings::{
        FIELD_ACCENT_COLOR, FIELD_BORDER_COLOR, FIELD_BORDER_STYLE, FIELD_CURSOR_STYLE,
        FIELD_LANGUAGE, FIELD_TEXT_COLOR,
    };
    use crate::config::Config;
    use crate::protocol::Toast;
    use crate::theme::{DEFAULT_THEME, parse_color, rgb_color};
    use ratatui::style::Color;
    use std::time::{Duration, Instant};

    fn theme() -> Theme {
        DEFAULT_THEME
    }

    fn cursor_render(style: crate::config::CursorStyle, blink_on: bool) -> CursorRender {
        CursorRender {
            style,
            color: theme().cursor,
            blink_on,
        }
    }

    fn block_cursor() -> CursorRender {
        cursor_render(crate::config::CursorStyle::Block, true)
    }

    fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn rect_helpers_clip_into_bounds() {
        assert!(rect_contains(Rect::new(2, 3, 4, 2), 2, 3));
        assert!(rect_contains(Rect::new(2, 3, 4, 2), 5, 4));
        assert!(!rect_contains(Rect::new(2, 3, 4, 2), 6, 4));
        assert!(!rect_contains(Rect::new(2, 3, 0, 2), 2, 3));
        assert_eq!(
            clamp_rect_to(Rect::new(0, 0, 10, 10), Rect::new(5, 5, 10, 10)),
            Some(Rect::new(5, 5, 5, 5))
        );
        assert_eq!(
            clamp_rect_to(Rect::new(0, 0, 2, 2), Rect::new(5, 5, 10, 10)),
            None
        );
    }

    #[test]
    fn draw_box_handles_tiny_rects() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
        draw_box(
            &mut buf,
            Rect::new(0, 0, 4, 3),
            Style::default(),
            BorderStyle::Rounded,
        );
        assert_eq!(&row_text(&buf, 0, 4), "╭──╮");
        assert_eq!(&row_text(&buf, 1, 4), "│  │");
        assert_eq!(&row_text(&buf, 2, 4), "╰──╯");

        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
        draw_box(
            &mut buf,
            Rect::new(0, 0, 4, 1),
            Style::default(),
            BorderStyle::Rounded,
        );
        assert_eq!(row_text(&buf, 0, 4), "────");

        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 3));
        draw_box(
            &mut buf,
            Rect::new(0, 0, 1, 3),
            Style::default(),
            BorderStyle::Rounded,
        );
        assert_eq!(row_text(&buf, 0, 1), "│");
        assert_eq!(row_text(&buf, 2, 1), "│");

        // Drawing outside the buffer does not panic.
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 2));
        draw_box(
            &mut buf,
            Rect::new(10, 10, 5, 5),
            Style::default(),
            BorderStyle::Rounded,
        );
    }

    #[test]
    fn toast_layout_stacks_newest_at_the_top() {
        let now = Instant::now();
        let toasts: Vec<ToastEntry> = (0..6)
            .map(|i| ToastEntry {
                toast: Toast {
                    level: ToastLevel::Info,
                    message: format!("t{i}"),
                },
                expires_at: now + Duration::from_secs(10),
            })
            .collect();
        // Each toast is 16x3 (minimum size); on 8 rows two fit.
        let area = Rect::new(0, 0, 20, 8);
        let hits = toast_layout(area, &toasts);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].index, 5);
        assert_eq!(hits[0].rect, Rect::new(4, 0, 16, 3));
        assert_eq!(hits[1].index, 4);
        assert_eq!(hits[1].rect, Rect::new(4, 3, 16, 3));
        // A taller screen still caps the visible toasts at MAX_TOASTS.
        let tall = toast_layout(Rect::new(0, 0, 20, 20), &toasts);
        assert_eq!(tall.len(), MAX_TOASTS);
        assert_eq!(tall[0].rect.y, 0);
        assert_eq!(tall[3].rect.y, 9);
        assert_eq!(tall[3].index, 2);
        // Screens shorter than the minimum toast height show nothing.
        assert!(toast_layout(Rect::new(0, 0, 20, 2), &toasts).is_empty());
    }

    #[test]
    fn toast_layout_wraps_wide_messages_and_bounds_short_screens() {
        let now = Instant::now();
        let long = "a very long warning message";
        let toasts = vec![ToastEntry {
            toast: Toast {
                level: ToastLevel::Warn,
                message: long.to_string(),
            },
            expires_at: now + Duration::from_secs(10),
        }];
        // 20 columns -> box width 20, interior text width 16 -> two wrapped lines.
        let hits = toast_layout(Rect::new(0, 0, 20, 10), &toasts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rect, Rect::new(0, 0, 20, 4));

        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 10));
        let theme = theme();
        draw_toasts(&mut buf, Rect::new(0, 0, 20, 10), &toasts, &theme);
        let top = row_text(&buf, 0, 20);
        assert!(top.starts_with("╭"), "top border: {top:?}");
        assert_eq!(buf[(19, 0)].fg, theme.accent, "accent right corner");
        assert_eq!(buf[(0, 0)].fg, theme.border);
        let line1 = row_text(&buf, 1, 20);
        assert!(line1.contains("a very long"), "line 1: {line1:?}");
        let line2 = row_text(&buf, 2, 20);
        assert!(line2.contains("message"), "line 2: {line2:?}");
        assert_eq!(buf[(1, 1)].bg, Color::Reset);
        assert_eq!(buf[(2, 1)].fg, theme.toast_warn_fg);
        assert_eq!(buf[(2, 1)].bg, Color::Reset);
        assert_eq!(buf[(19, 2)].fg, theme.accent, "accent right border");
        assert!(row_text(&buf, 3, 20).starts_with('╰'));
        assert_eq!(toast_style(ToastLevel::Warn, &theme).bg, Some(Color::Reset));

        // Narrow short screen: the box fits the screen width and never overflows vertically.
        let small = Rect::new(0, 0, 10, 6);
        let hits = toast_layout(small, &toasts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rect, Rect::new(0, 0, 10, 6));
        let mut small_buf = Buffer::empty(small);
        draw_toasts(&mut small_buf, small, &toasts, &theme);
        assert!(row_text(&small_buf, 5, 10).starts_with('╰'));

        // Zero-height screen: nothing is drawn or reported.
        assert!(toast_layout(Rect::new(0, 0, 10, 0), &toasts).is_empty());
    }

    #[test]
    fn menu_renders_title_separators_hints_highlight_and_settings() {
        let ctx = MenuContext {
            focused_pane: Some(3),
            focused_tiled: Some(3),
            ..MenuContext::default()
        };
        let kind = MenuKind::PaneBorder { pane: 3 };
        let (title, entries) = build_menu(&kind, Lang::En, &ctx);
        let size = menu_size(&title, &entries);
        let rect = Rect::new(2, 1, size.0, size.1);
        let mut menu = MenuState::new(kind, title, entries, rect);
        // Entry 1 is "Split down"; entry 2 is the first separator.
        menu.selected = 1;
        let mut buf = Buffer::empty(Rect::new(
            0,
            0,
            rect.x + rect.width + 2,
            rect.y + rect.height + 2,
        ));
        let theme = theme();
        draw_menu(&mut buf, &menu, &theme);

        let right = rect.x + rect.width - 1;
        let bottom = rect.y + rect.height - 1;
        assert_eq!(buf[(rect.x, rect.y)].symbol(), "╭");
        assert_eq!(buf[(right, rect.y)].symbol(), "╮");
        assert_eq!(buf[(rect.x, bottom)].symbol(), "╰");
        assert_eq!(buf[(right, bottom)].symbol(), "╯");
        let top_row: String = (rect.x..=right)
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        assert!(
            top_row.starts_with("╭─ Pane "),
            "title not embedded in top border: {top_row:?}"
        );
        // The leading border dash stays border-colored; only the title letters use the accent.
        assert_eq!(buf[(rect.x + 1, rect.y)].symbol(), "─");
        assert_eq!(buf[(rect.x + 1, rect.y)].fg, theme.menu_border);
        assert_ne!(buf[(rect.x + 1, rect.y)].fg, theme.menu_title);
        assert_eq!(buf[(rect.x + 3, rect.y)].symbol(), "P");
        assert_eq!(buf[(rect.x + 3, rect.y)].fg, theme.menu_title);
        for x in rect.x..right {
            let cell = &buf[(x, rect.y)];
            if cell.symbol() == "─" {
                assert_eq!(
                    cell.fg, theme.menu_border,
                    "border dash at x={x} must use the border color"
                );
            }
        }
        // The menu background is transparent (Reset).
        assert_eq!(buf[(rect.x, rect.y)].bg, Color::Reset);

        let row_text_of = |row: u16| -> String {
            (rect.x..=right)
                .map(|x| buf[(x, row)].symbol().to_string())
                .collect()
        };
        // First item row (entry 0).
        let split_right = row_text_of(rect.y + 1);
        assert!(split_right.contains("Split right"), "row: {split_right:?}");
        assert!(split_right.contains("Ctrl+b %"), "hint: {split_right:?}");
        assert_eq!(
            buf[(rect.x + 1, rect.y + 1)].bg,
            Color::Reset,
            "menu interior is transparent"
        );
        assert_eq!(
            buf[(rect.x + 2, rect.y + 1)].fg,
            theme.menu_fg,
            "normal item uses menu foreground"
        );
        assert!(
            !buf[(rect.x + 2, rect.y + 1)]
                .modifier
                .contains(ratatui::style::Modifier::UNDERLINED),
            "normal rows are not underlined"
        );
        // Selected row (entry 1): brighter accent bold text on a transparent row.
        let split_down = row_text_of(rect.y + 2);
        assert!(split_down.contains("Split down"), "row: {split_down:?}");
        assert!(split_down.contains("Ctrl+b \""), "hint: {split_down:?}");
        assert_eq!(
            buf[(rect.x + 2, rect.y + 2)].fg,
            theme.menu_selected_fg,
            "selected row uses the selected foreground"
        );
        assert_ne!(
            theme.menu_selected_fg, theme.menu_fg,
            "selected row uses a brighter accent than the normal text color"
        );
        assert!(
            buf[(rect.x + 2, rect.y + 2)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert!(
            !buf[(rect.x + 2, rect.y + 2)]
                .modifier
                .contains(ratatui::style::Modifier::UNDERLINED),
            "highlighted rows stay unlined"
        );
        assert_eq!(
            buf[(rect.x + 1, rect.y + 2)].bg,
            Color::Reset,
            "selected row stays transparent"
        );
        assert_eq!(buf[(rect.x + rect.width - 2, rect.y + 2)].bg, Color::Reset);
        let hover_padding = &buf[(rect.x + rect.width - 2, rect.y + 2)];
        assert_eq!(hover_padding.symbol(), " ");
        assert_eq!(hover_padding.fg, theme.menu_selected_fg);
        assert!(hover_padding.modifier.contains(Modifier::BOLD));
        assert!(!hover_padding.modifier.contains(Modifier::UNDERLINED));

        // Hint is right-aligned: last hint cell is rect.x + width - 3 and the cell before the
        // right border is a padding space.
        let hint = "Ctrl+b \"";
        let hint_width = display_width(hint) as u16;
        let hint_x = rect.x + rect.width - 2 - hint_width;
        let rendered: String = (hint_x..hint_x + hint_width)
            .map(|x| buf[(x, rect.y + 2)].symbol().to_string())
            .collect();
        assert_eq!(rendered, hint);
        // Shortcut key chords use the dimmer menu-hint color, even on a highlighted row.
        assert_eq!(buf[(hint_x, rect.y + 2)].fg, theme.menu_hint);
        assert_ne!(theme.menu_hint, theme.text);
        assert_eq!(theme.hint_bar_key_fg, theme.text);
        assert!(
            !buf[(hint_x, rect.y + 2)]
                .modifier
                .contains(ratatui::style::Modifier::UNDERLINED)
        );
        assert_eq!(buf[(rect.x + rect.width - 2, rect.y + 2)].symbol(), " ");
        // Label starts at rect.x + 2.
        assert_eq!(buf[(rect.x + 2, rect.y + 2)].symbol(), "S");

        // Separator row (entry 2) uses ├ / ┤ and a ─ interior with the same color token as
        // the menu outline and no dimming modifier.
        let sep_y = rect.y + 3;
        assert_eq!(buf[(rect.x, sep_y)].symbol(), "├");
        assert_eq!(buf[(right, sep_y)].symbol(), "┤");
        for x in rect.x + 1..right {
            assert_eq!(buf[(x, sep_y)].symbol(), "─", "separator cell x={x}");
        }
        assert_eq!(theme.menu_separator, theme.menu_border);
        assert_eq!(buf[(rect.x, rect.y)].fg, theme.menu_border);
        assert_eq!(buf[(rect.x, sep_y)].fg, theme.menu_border);
        assert_eq!(buf[(rect.x + 1, sep_y)].fg, theme.menu_border);
        assert!(
            !buf[(rect.x + 1, sep_y)]
                .modifier
                .contains(ratatui::style::Modifier::DIM)
        );
        assert_eq!(buf[(rect.x, sep_y)].bg, Color::Reset);

        // The last two entries are Settings with its prefix shortcut and Exit.
        let exit_y = rect.y + 1 + (menu.entries.len() as u16 - 1);
        let settings_y = exit_y - 1;
        let settings_row = row_text_of(settings_y);
        assert!(settings_row.contains("Settings"), "row: {settings_row:?}");
        assert!(settings_row.contains("Ctrl+b s"), "hint: {settings_row:?}");
        let exit_row = row_text_of(exit_y);
        assert!(exit_row.contains("Exit"), "row: {exit_row:?}");
        assert!(exit_row.contains("Ctrl+Click"), "hint: {exit_row:?}");

        // Everything outside the menu stays untouched.
        assert_eq!(buf[(0, 0)].symbol(), " ");

        // Drawing partially off-screen is clipped safely.
        let mut small = Buffer::empty(Rect::new(0, 0, 10, 4));
        draw_menu(&mut small, &menu, &theme);
    }

    #[test]
    fn restart_hint_preserves_action_label_on_narrow_screens() {
        let ctx = MenuContext {
            has_startup_command: true,
            ..Default::default()
        };
        let kind = MenuKind::Tab { tab: 1 };
        let (title, entries) = build_menu(&kind, Lang::Ru, &ctx);
        let restart_index = entries
            .iter()
            .position(|entry| {
                matches!(
                    entry.as_item().map(|item| &item.action),
                    Some(crate::client::menu::MenuAction::Command(
                        crate::protocol::Command::RestartTab { .. }
                    ))
                )
            })
            .expect("restart item");
        let mut menu = MenuState::new(kind, title, entries, Rect::new(0, 0, 60, 12));
        // "Перезапустить все" is 17 cells wide; with 2-cell padding, the 2-cell label/hint gap
        // and 2 borders, the 10-cell "Ctrl+Click" hint fits from width 33 (17 + 4 + 2 + 10).
        let row_y = 1 + restart_index as u16;
        for (width, hint) in [
            (60, Some("Ctrl+Click")),
            (36, Some("Ctrl+Click")),
            (33, Some("Ctrl+Click")),
            (32, None),
            (24, None),
        ] {
            menu.rect.width = width;
            let mut buf = Buffer::empty(menu.rect);
            draw_menu(&mut buf, &menu, &theme());
            let row: String = (0..width).map(|x| buf[(x, row_y)].symbol()).collect();
            assert!(row.contains("Перезапустить все"), "{row}");
            assert!(row.ends_with('│'), "{row}");
            if let Some(hint) = hint {
                assert!(row.contains(hint), "{row}");
            } else {
                assert!(!row.contains("Ctrl"), "{row}");
            }
        }
    }

    #[test]
    fn menu_renders_disabled_items_dim_and_handles_wide_titles() {
        let kind = MenuKind::TabsAdd;
        let title = "Очень длинное название меню".to_string();
        let entries = vec![
            MenuEntry::Item(crate::client::menu::MenuItem {
                label: "Disabled".to_string(),
                hint: Some("F2".to_string()),
                action: crate::client::menu::MenuAction::OpenSettings,
                enabled: false,
            }),
            MenuEntry::Separator,
            MenuEntry::Item(crate::client::menu::MenuItem {
                label: "日本語".to_string(),
                hint: None,
                action: crate::client::menu::MenuAction::Exit,
                enabled: true,
            }),
        ];
        let size = menu_size(&title, &entries);
        let rect = Rect::new(1, 1, size.0, size.1);
        let menu = MenuState::new(kind, title, entries, rect);
        let mut buf = Buffer::empty(Rect::new(
            0,
            0,
            rect.x + rect.width + 1,
            rect.y + rect.height + 1,
        ));
        let theme = theme();
        draw_menu(&mut buf, &menu, &theme);
        // Wide Russian title is clipped to the menu width and never overwrites the corner.
        let right = rect.x + rect.width - 1;
        assert_eq!(buf[(right, rect.y)].symbol(), "╮");
        // Disabled row uses the dim foreground on a transparent background.
        let disabled_cell = &buf[(rect.x + 2, rect.y + 1)];
        assert_eq!(disabled_cell.symbol(), "D");
        assert_eq!(disabled_cell.bg, Color::Reset);
        assert_eq!(disabled_cell.fg, theme.menu_disabled);
        assert_ne!(disabled_cell.fg, theme.menu_fg);
        let second_row: String = (rect.x..=right)
            .map(|x| buf[(x, rect.y + 3)].symbol().to_string())
            .collect();
        let compact: String = second_row.split_whitespace().collect();
        assert!(compact.contains("日本語"), "row: {second_row:?}");
    }

    fn sample_new_ws(error: Option<&str>) -> DialogState {
        DialogState::NewWorkspace(NewWorkspaceDialog {
            path: TextInput::new("/work/proj"),
            name: TextInput::new(""),
            active_field: 0,
            error: error.map(str::to_string),
        })
    }

    #[test]
    fn dialog_renders_title_fields_buttons_and_error() {
        let dialog = sample_new_ws(Some("Path is required"));
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        let r = layout.rect;
        let title_row = row_text(&buf, r.y, r.x + r.width);
        assert!(
            title_row.contains("New workspace"),
            "title row: {title_row:?}"
        );
        // Rounded single-line frame, no double borders.
        assert_eq!(buf[(r.x, r.y)].symbol(), "╭");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "╮");
        assert_eq!(buf[(r.x, r.y + r.height - 1)].symbol(), "╰");
        assert_eq!(buf[(r.x + r.width - 1, r.y + r.height - 1)].symbol(), "╯");
        // The dialog interior is transparent.
        assert_eq!(buf[(r.x + 1, r.y + 1)].bg, Color::Reset);

        let path_row = row_text(&buf, layout.field_path.expect("field").y, 80);
        assert!(path_row.contains("/work/proj"), "path row: {path_row:?}");
        let label_row = row_text(&buf, layout.label_path.expect("label").y, 80);
        assert!(label_row.contains("Path"), "label row: {label_row:?}");
        let name_label_row = row_text(&buf, layout.label_name.expect("label").y, 80);
        assert!(
            name_label_row.contains("Name (optional)"),
            "name label row: {name_label_row:?}"
        );

        let error_row = row_text(&buf, layout.error.expect("error row").y, 80);
        assert!(
            error_row.contains("Path is required"),
            "error row: {error_row:?}"
        );

        let save_row = row_text(&buf, layout.save.y, 80);
        assert!(
            save_row.contains("Save") && !save_row.contains('['),
            "save row: {save_row:?}"
        );
        assert!(
            save_row.contains("Cancel") && !save_row.contains(']'),
            "save row: {save_row:?}"
        );
        // Footer separator spans the width between the borders.
        let sep = layout.separator.expect("footer separator");
        let sep_row = row_text(&buf, sep.y, 80);
        assert!(sep_row.contains('├'), "separator: {sep_row:?}");
        assert!(sep_row.contains('┤'), "separator: {sep_row:?}");
        assert_eq!(buf[(r.x, sep.y)].fg, theme.dialog_border);
        // Plain-text buttons: Save is accent bold, Cancel uses the dim text token.
        let save_cell = &buf[(layout.save.x, layout.save.y)];
        assert_eq!(save_cell.symbol(), "S");
        assert_eq!(save_cell.fg, theme.dialog_button_primary_fg);
        assert!(save_cell.modifier.contains(Modifier::BOLD));
        let cancel_cell = &buf[(layout.cancel.x, layout.cancel.y)];
        assert_eq!(cancel_cell.symbol(), "C");
        assert_eq!(cancel_cell.fg, theme.dialog_button_fg);

        // Active field cursor is reversed with a transparent background.
        let field = layout.field_path.expect("field");
        let cursor_x = field.x + 1 + "/work/proj".len() as u16;
        let cursor = &buf[(cursor_x, field.y)];
        assert_eq!(cursor.bg, Color::Reset);
        assert!(cursor.modifier.contains(ratatui::style::Modifier::REVERSED));
        // The inactive field has a transparent background.
        let name_field = layout.field_name.expect("field");
        assert_eq!(buf[(name_field.x + 1, name_field.y)].bg, Color::Reset);
    }

    #[test]
    fn confirm_dialog_renders_message_buttons_hints_and_default_no_primary() {
        use crate::client::dialogs::{ConfirmAction, ConfirmDialog};

        let screen = (80, 24);
        let theme = theme();
        for (lang, title, message, yes_label, no_label, choose, confirm, cancel) in [
            (
                Lang::En,
                "Confirmation",
                "Are you sure you want to close this pane?",
                "Yes",
                "No",
                "Choose",
                "Confirm",
                "Cancel",
            ),
            (
                Lang::Ru,
                "Подтверждение",
                "Вы действительно хотите удалить панель?",
                "Да",
                "Нет",
                "Выбрать",
                "Подтвердить",
                "Отмена",
            ),
        ] {
            let dialog = DialogState::Confirm(ConfirmDialog::new(ConfirmAction::ClosePane(3)));
            let layout = dialog_layout(&dialog, lang, screen);
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let title_row = row_text(&buf, layout.rect.y, 80);
            assert!(title_row.contains(title), "title ({lang:?}): {title_row:?}");
            let message_row = row_text(&buf, layout.message.expect("message").y, 80);
            assert!(
                message_row.contains(message),
                "message ({lang:?}): {message_row:?}"
            );
            let buttons_row = row_text(&buf, layout.save.y, 80);
            assert!(
                buttons_row.contains(yes_label) && buttons_row.contains(no_label),
                "buttons ({lang:?}): {buttons_row:?}"
            );
            assert_eq!(
                buf[(layout.save.x, layout.save.y)].symbol(),
                yes_label.chars().next().expect("yes label").to_string()
            );
            // Default choice is No, which uses the primary button style; Yes is secondary.
            let yes_cell = &buf[(layout.save.x, layout.save.y)];
            let no_cell = &buf[(layout.cancel.x, layout.cancel.y)];
            assert_eq!(yes_cell.fg, theme.dialog_button_fg);
            assert!(!yes_cell.modifier.contains(Modifier::BOLD));
            assert_eq!(no_cell.fg, theme.dialog_button_primary_fg);
            assert!(no_cell.modifier.contains(Modifier::BOLD));
            // Hints are drawn outside the dialog below its bottom border.
            let hint_row = row_text(&buf, layout.hint.y, 80);
            assert!(
                hint_row.contains(choose)
                    && hint_row.contains(confirm)
                    && hint_row.contains(cancel),
                "hints ({lang:?}): {hint_row:?}"
            );

            // Selecting Yes moves the primary style to Yes.
            let mut accepted = dialog.clone();
            if let DialogState::Confirm(confirm_dialog) = &mut accepted {
                confirm_dialog.choice = ConfirmChoice::Yes;
            }
            let mut accepted_buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut accepted_buf,
                &accepted,
                lang,
                screen,
                &theme,
                Some((layout.save.x, layout.save.y)),
                block_cursor(),
            );
            let yes_cell = &accepted_buf[(layout.save.x, layout.save.y)];
            let no_cell = &accepted_buf[(layout.cancel.x, layout.cancel.y)];
            assert_eq!(yes_cell.fg, theme.dialog_button_hover_fg);
            assert!(yes_cell.modifier.contains(Modifier::BOLD));
            assert_eq!(no_cell.fg, theme.dialog_button_fg);
            assert!(!no_cell.modifier.contains(Modifier::BOLD));

            // Narrow screens clamp the layout and keep all rows visible.
            let narrow = (30, 10);
            let layout = dialog_layout(&dialog, lang, narrow);
            let mut buf = Buffer::empty(Rect::new(0, 0, narrow.0, narrow.1));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                narrow,
                &theme,
                None,
                block_cursor(),
            );
            assert!(layout.rect.x + layout.rect.width <= narrow.0);
            assert!(layout.rect.y + layout.rect.height <= narrow.1);
            assert_eq!(layout.hint.y, layout.rect.bottom());
            let buttons_row = row_text(&buf, layout.save.y, narrow.0);
            assert!(
                buttons_row.contains(yes_label) && buttons_row.contains(no_label),
                "narrow buttons ({lang:?}): {buttons_row:?}"
            );
            let message = layout.message.expect("narrow message");
            assert!(message.y >= layout.rect.y && message.y < layout.rect.bottom());
        }
    }

    #[test]
    fn stop_workspace_confirmation_renders_full_wrapped_message_and_fits_narrow_screens() {
        use crate::client::dialogs::{ConfirmAction, ConfirmDialog};

        let screen = (80, 24);
        let theme = theme();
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
            let dialog =
                DialogState::Confirm(ConfirmDialog::new(ConfirmAction::StopWorkspaceSessions(7)));
            let layout = dialog_layout(&dialog, lang, screen);
            let message = layout.message.expect("message block");
            assert!(
                message.height >= 2,
                "long prompt uses continuation rows ({lang:?})"
            );
            let mut buf = Buffer::empty(Rect::new(0, 0, screen.0, screen.1));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let mut rendered = Vec::new();
            for y in message.y..message.bottom() {
                let row: String = (message.x..message.right())
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect();
                rendered.push(row.trim_end().to_string());
            }
            assert_eq!(
                rendered.join(" "),
                expected,
                "the full prompt is visible without clipping ({lang:?})"
            );
            assert!(layout.save.y >= message.bottom());
            assert!(layout.hint.y < screen.1);

            // Narrow and tiny screens draw without panicking and stay clamped.
            for narrow in [(30, 10), (20, 8), (12, 3)] {
                let layout = dialog_layout(&dialog, lang, narrow);
                let mut buf = Buffer::empty(Rect::new(0, 0, narrow.0, narrow.1));
                draw_dialog(
                    &mut buf,
                    &dialog,
                    lang,
                    narrow,
                    &theme,
                    None,
                    block_cursor(),
                );
                assert!(layout.rect.x + layout.rect.width <= narrow.0);
                assert!(layout.rect.y + layout.rect.height <= narrow.1);
                if let Some(message) = layout.message {
                    assert!(message.y >= layout.rect.y);
                    assert!(message.bottom() <= layout.rect.bottom());
                }
            }
        }
    }

    #[test]
    fn rename_dialog_renders_title_and_prefilled_text() {
        let dialog = DialogState::Rename(RenameDialog {
            target: RenameTarget::Pane(7),
            input: TextInput::new("editor"),
            placeholder: "editor".to_string(),
            error: None,
        });
        let screen = (60, 20);
        let layout = dialog_layout(&dialog, Lang::Ru, screen);
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 20));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::Ru,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let title = row_text(&buf, layout.rect.y, 60);
        assert!(title.contains("Переименовать панель"), "title: {title:?}");
        let field = layout.field_title.expect("field");
        let row = row_text(&buf, field.y, 60);
        assert!(row.contains("editor"), "field row: {row:?}");
        let buttons = row_text(&buf, layout.save.y, 60);
        assert!(buttons.contains("Сохранить"), "buttons: {buttons:?}");
        assert!(buttons.contains("Отмена"), "buttons: {buttons:?}");
        assert!(
            !buttons.contains('['),
            "buttons are plain text: {buttons:?}"
        );
        // No error row when there is no error.
        assert!(layout.error.is_none());
    }

    #[test]
    fn rename_dialog_shows_placeholder_when_empty_in_both_languages() {
        for lang in [Lang::En, Lang::Ru] {
            let dialog = DialogState::Rename(RenameDialog {
                target: RenameTarget::Tab(1),
                input: TextInput::new(""),
                placeholder: "logs".to_string(),
                error: None,
            });
            let screen = (60, 20);
            let layout = dialog_layout(&dialog, lang, screen);
            let mut buf = Buffer::empty(Rect::new(0, 0, 60, 20));
            let theme = theme();
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let field = layout.field_title.expect("field");
            let row = row_text(&buf, field.y, 60);
            assert!(row.contains("logs"), "placeholder row ({lang:?}): {row:?}");
            // The placeholder uses the dim text token, and the cursor stays visible.
            let placeholder_cell = &buf[(field.x + 1, field.y)];
            assert_eq!(placeholder_cell.symbol(), "l");
            assert_eq!(placeholder_cell.fg, theme.text_dim);
            assert_eq!(placeholder_cell.bg, Color::Reset);
            assert!(
                placeholder_cell
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED)
            );
            assert!(layout.separator.is_some());
        }
    }

    #[test]
    fn startup_command_dialog_renders_title_prefill_delay_placeholder_and_error() {
        let screen = (80, 24);
        let theme = theme();

        // Prefilled command and delay: title and descriptive command label restored, both
        // inputs visible, command active with a cursor and delay label dimmed.
        let dialog = DialogState::StartupCommand(StartupCommandDialog {
            pane: 7,
            input: TextInput::new("cargo test --lib"),
            delay_input: TextInput::new("1500"),
            active_field: STARTUP_COMMAND_FIELD,
            error: None,
        });
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let command_label = layout.label_startup.expect("startup label");
        let command = layout.field_title.expect("startup command field");
        let delay_label = layout.label_startup_delay.expect("delay label");
        let delay = layout.field_startup_delay.expect("delay field");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let title = row_text(&buf, layout.rect.y, 80);
        assert!(title.contains("Startup command"), "title: {title:?}");
        let command_label_row = row_text(&buf, command_label.y, 80);
        assert!(
            command_label_row.contains("Runs on restore or restart"),
            "command label: {command_label_row:?}"
        );
        assert_eq!(
            buf[(command_label.x, command_label.y)].fg,
            theme.text_accent
        );
        assert!(
            buf[(command_label.x, command_label.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        let command_row = row_text(&buf, command.y, 80);
        assert!(
            command_row.contains("cargo test --lib"),
            "command field: {command_row:?}"
        );
        let delay_label_row = row_text(&buf, delay_label.y, 80);
        assert!(
            delay_label_row.contains("Delay before running (ms)"),
            "delay label: {delay_label_row:?}"
        );
        let delay_row = row_text(&buf, delay.y, 80);
        assert!(delay_row.contains("1500"), "delay field: {delay_row:?}");
        // Active command field uses the active field background and shows the cursor.
        assert_eq!(
            buf[(command.x + 1, command.y)].bg,
            theme.dialog_field_active_bg
        );
        let cursor_x = command.x + 1 + "cargo test --lib".len() as u16;
        assert_eq!(buf[(cursor_x, command.y)].bg, Color::Reset);
        assert!(
            buf[(cursor_x, command.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        // Inactive delay label is dim and the inactive delay input keeps the plain field bg.
        assert_eq!(buf[(delay_label.x, delay_label.y)].fg, theme.text_dim);
        assert!(
            !buf[(delay_label.x, delay_label.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(buf[(delay.x + 1, delay.y)].bg, theme.dialog_field_bg);
        let buttons = row_text(&buf, layout.save.y, 80);
        assert!(buttons.contains("Save"), "buttons: {buttons:?}");
        assert!(buttons.contains("Cancel"), "buttons: {buttons:?}");
        assert!(layout.error.is_none());

        // Switching focus to the delay field moves the active background/cursor there.
        let mut delay_dialog = dialog.clone();
        if let DialogState::StartupCommand(startup) = &mut delay_dialog {
            startup.active_field = STARTUP_DELAY_FIELD;
        }
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &delay_dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        assert_eq!(buf[(command.x + 1, command.y)].bg, theme.dialog_field_bg);
        assert_eq!(buf[(delay.x + 1, delay.y)].bg, theme.dialog_field_active_bg);
        assert_eq!(buf[(command_label.x, command_label.y)].fg, theme.text_dim);
        assert!(
            !buf[(command_label.x, command_label.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(buf[(delay_label.x, delay_label.y)].fg, theme.text_accent);
        assert!(
            buf[(delay_label.x, delay_label.y)]
                .modifier
                .contains(Modifier::BOLD)
        );

        // Empty command input shows the localized example placeholder, title, command label and
        // delay label in both languages.
        for (lang, title_text, command_label_text, delay_label_text, placeholder) in [
            (
                Lang::En,
                "Startup command",
                "Runs on restore or restart",
                "Delay before running (ms)",
                "e.g. npm run dev",
            ),
            (
                Lang::Ru,
                "Команда запуска",
                "При восстановлении или перезапуске",
                "Задержка перед запуском (мс)",
                "например: npm run dev",
            ),
        ] {
            let dialog = DialogState::StartupCommand(StartupCommandDialog {
                pane: 7,
                input: TextInput::new(""),
                delay_input: TextInput::new("0"),
                active_field: STARTUP_COMMAND_FIELD,
                error: None,
            });
            let layout = dialog_layout(&dialog, lang, screen);
            let command_label = layout.label_startup.expect("startup label");
            let command = layout.field_title.expect("startup command field");
            let delay_label = layout.label_startup_delay.expect("delay label");
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let title = row_text(&buf, layout.rect.y, 80);
            assert!(title.contains(title_text), "title ({lang:?}): {title:?}");
            let command_label_row = row_text(&buf, command_label.y, 80);
            assert!(
                command_label_row.contains(command_label_text),
                "command label ({lang:?}): {command_label_row:?}"
            );
            let delay_label_row = row_text(&buf, delay_label.y, 80);
            assert!(
                delay_label_row.contains(delay_label_text),
                "delay label ({lang:?}): {delay_label_row:?}"
            );
            let command_row = row_text(&buf, command.y, 80);
            assert!(
                command_row.contains(placeholder),
                "placeholder ({lang:?}): {command_row:?}"
            );
            let placeholder_cell = &buf[(command.x + 1, command.y)];
            assert_eq!(placeholder_cell.fg, theme.text_dim);
            assert_eq!(placeholder_cell.bg, Color::Reset);
            assert!(placeholder_cell.modifier.contains(Modifier::REVERSED));
        }

        // Invalid input shows the localized inline error below the fields.
        for lang in [Lang::En, Lang::Ru] {
            let error =
                i18n::startup_command_error(lang, crate::model::StartupCommandError::TooLong);
            assert!(error.contains(&crate::model::STARTUP_COMMAND_MAX_BYTES.to_string()));
            let dialog = DialogState::StartupCommand(StartupCommandDialog {
                pane: 7,
                input: TextInput::new("x".repeat(crate::model::STARTUP_COMMAND_MAX_BYTES + 1)),
                delay_input: TextInput::new("0"),
                active_field: STARTUP_COMMAND_FIELD,
                error: Some(error.clone()),
            });
            let layout = dialog_layout(&dialog, lang, screen);
            let error_rect = layout.error.expect("error row");
            let delay = layout.field_startup_delay.expect("delay field");
            assert!(error_rect.y > delay.y);
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let error_row = row_text(&buf, error_rect.y, 80);
            assert!(error_row.contains(&error), "error row: {error_row:?}");
            assert_eq!(buf[(error_rect.x, error_rect.y)].fg, theme.dialog_error);
            // Buttons remain visible and on the screen below the error.
            let buttons = row_text(&buf, layout.save.y, 80);
            if lang == Lang::En {
                assert!(buttons.contains("Save") && buttons.contains("Cancel"));
            }
            assert!(layout.rect.y + layout.rect.height <= screen.1);
            assert!(layout.hint.y <= screen.1);
        }
    }

    #[test]
    fn input_scrolls_to_keep_cursor_visible() {
        let dialog = DialogState::Rename(RenameDialog {
            target: RenameTarget::Tab(1),
            input: {
                let mut input = TextInput::new("0123456789abcdefghijklmnopqrstuvwxyz");
                input.home();
                input.right();
                input
            },
            placeholder: String::new(),
            error: None,
        });
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let field = layout.field_title.expect("field");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let row = row_text(&buf, field.y, 80);
        // Cursor after '0' -> the beginning of the string is visible.
        assert!(row.contains("0"), "row: {row:?}");
        // The cursor cell sits right after the first character.
        let cursor = &buf[(field.x + 1 + 1, field.y)];
        assert_eq!(cursor.bg, Color::Reset);
        assert!(cursor.modifier.contains(ratatui::style::Modifier::REVERSED));

        // Continue typing to push the cursor past the field width.
        let mut long = TextInput::new("x".repeat(200));
        long.home();
        let dialog = DialogState::Rename(RenameDialog {
            target: RenameTarget::Tab(1),
            input: long,
            placeholder: String::new(),
            error: None,
        });
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let field = layout.field_title.expect("field");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let row = row_text(&buf, field.y, 80);
        assert!(row.contains("xxxx"), "long input row: {row:?}");
    }

    #[test]
    fn draw_input_scrolls_long_input_and_keeps_combining_glyphs() {
        let theme = theme();
        let mut buf = Buffer::empty(Rect::new(0, 0, 14, 1));
        let input = TextInput::new("0123456789abcde");
        draw_input(
            &mut buf,
            Rect::new(0, 0, 14, 1),
            &input,
            true,
            false,
            &theme,
            "",
            block_cursor(),
        );
        // Field width 12 (padded): 15 single-width glyphs with the cursor at the end drop the
        // first four glyphs and keep the cursor one cell past the last visible glyph.
        assert_eq!(row_text(&buf, 0, 14), " 456789abcde  ");
        assert!(
            buf[(12, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );

        // Combining marks stay attached to their base glyph; wide glyphs occupy two cells.
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        let input = TextInput::new("a\u{0301}b界");
        draw_input(
            &mut buf,
            Rect::new(0, 0, 10, 1),
            &input,
            true,
            false,
            &theme,
            "",
            block_cursor(),
        );
        assert_eq!(buf[(1, 0)].symbol(), "a\u{0301}");
        assert_eq!(buf[(2, 0)].symbol(), "b");
        assert_eq!(buf[(3, 0)].symbol(), "界");
        assert!(
            buf[(5, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }

    #[test]
    fn draw_input_highlights_selected_text_only_while_active() {
        let theme = theme();
        let mut input = TextInput::new("hello");
        input.home();
        input.right_extend();
        input.right_extend();
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 1));
        draw_input(
            &mut buf,
            Rect::new(0, 0, 12, 1),
            &input,
            true,
            false,
            &theme,
            "",
            block_cursor(),
        );
        assert_eq!(buf[(1, 0)].symbol(), "h");
        assert_eq!(buf[(2, 0)].symbol(), "e");
        assert!(
            buf[(1, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
        assert!(
            buf[(2, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
        assert!(
            !buf[(4, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
        let mut inactive = Buffer::empty(Rect::new(0, 0, 12, 1));
        draw_input(
            &mut inactive,
            Rect::new(0, 0, 12, 1),
            &input,
            false,
            false,
            &theme,
            "",
            block_cursor(),
        );
        assert!(
            !inactive[(1, 0)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED),
            "inactive text fields hide the selection highlight"
        );
    }

    #[test]
    fn settings_dialog_renders_closed_selects_and_outside_hints() {
        let dialog = DialogState::Settings(SettingsForm::from_config(&Config::default()));
        let screen = (80, 30);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let settings = layout.settings.clone().expect("settings layout");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 30));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        // Active language field renders as a closed select box with a downward indicator.
        let row0 = settings.rows[0];
        let value_x = row0.x + SETTINGS_LABEL_WIDTH;
        let row0_text = row_text(&buf, row0.y, 80);
        assert!(
            row0_text.contains("[ English ▾ ]"),
            "closed select row: {row0_text:?}"
        );
        let active_cell = &buf[(value_x, row0.y)];
        assert_eq!(active_cell.bg, theme.dialog_field_active_bg);
        let active_text = &buf[(value_x + 1, row0.y)];
        assert_eq!(active_text.symbol(), "[");
        assert_eq!(active_text.fg, theme.text_accent);
        assert!(active_text.modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(row0.x, row0.y)].fg, theme.text_accent);

        // Inactive select on row 3 is dimmed on the inactive field background.
        let row3 = settings.rows[3];
        let row3_text = row_text(&buf, row3.y, 80);
        assert!(
            row3_text.contains("[ Detach ▾ ]"),
            "inactive select row: {row3_text:?}"
        );
        let inactive_cell = &buf[(row3.x + SETTINGS_LABEL_WIDTH, row3.y)];
        assert_eq!(inactive_cell.fg, theme.dialog_field_fg);
        assert_eq!(inactive_cell.bg, theme.dialog_field_bg);

        // A single blank gap row separates the General and Layout groups on a tall enough screen.
        let gap_y = settings.rows[3].y + 1;
        assert_eq!(settings.rows[4].y, gap_y + 1);
        let gap_row = row_text(&buf, gap_y, 80);
        assert_eq!(
            gap_row.trim(),
            format!("│{}│", " ".repeat(62)),
            "group separator row must be blank inside the borders"
        );

        // Hints are drawn outside the dialog, directly below the bottom border, with dimmed tokens.
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert_eq!(layout.hint.x, layout.rect.x + 1);
        assert_eq!(layout.hint.width, layout.rect.width - 2);
        let hint_row = row_text(&buf, layout.hint.y, 80);
        assert!(hint_row.contains("Field"), "hint: {hint_row:?}");
        assert!(hint_row.contains("List"), "hint: {hint_row:?}");
        assert!(hint_row.contains("Save"), "hint: {hint_row:?}");
        assert!(hint_row.contains("Cancel"), "hint: {hint_row:?}");
        assert!(
            !hint_row.contains('…'),
            "settings hints fit on one page: {hint_row:?}"
        );
        // Settings hints are centered horizontally, not left-aligned.
        let leading = hint_row.chars().take_while(|c| *c == ' ').count();
        let trailing = hint_row.chars().rev().take_while(|c| *c == ' ').count();
        assert!(leading > 0, "hint row is left-aligned: {hint_row:?}");
        assert!(
            leading.abs_diff(trailing) <= 1,
            "hint row not centered: leading {leading}, trailing {trailing}: {hint_row:?}"
        );
        let key_x = (0..80)
            .find(|&x| buf[(x, layout.hint.y)].fg == theme.hint_bar_key_fg)
            .expect("hint key cell");
        let key_cell = &buf[(key_x, layout.hint.y)];
        assert_eq!(key_cell.fg, theme.hint_bar_key_fg);
        assert!(key_cell.modifier.contains(Modifier::BOLD));

        // The active field's description is rendered at the bottom above the footer.
        let description = layout.description.expect("description block");
        let description_text: String = (0..description.height)
            .map(|offset| row_text(&buf, description.y + offset, 80))
            .collect();
        assert!(
            description_text.contains("Interface language"),
            "description: {description_text:?}"
        );
        assert!(
            description_text.contains("applied after saving"),
            "description: {description_text:?}"
        );
        assert!(
            layout.separator.expect("separator").y >= description.y + description.height,
            "description sits above the footer separator"
        );
    }

    #[test]
    fn settings_rows_highlight_on_hover_like_menu_items() {
        use crate::client::settings::{FIELD_DEFAULT_SHELL, FIELD_FLOATING_WIDTH, FIELD_ON_CLOSE};

        let screen = (80, 30);
        let theme = theme();
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_DEFAULT_SHELL;

        // Hovering the inactive select row highlights the full row with the same prominent
        // style used by highlighted context-menu rows.
        form.hovered_field = Some(FIELD_ON_CLOSE);
        let dialog = DialogState::Settings(form.clone());
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 30));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let row = rows[FIELD_ON_CLOSE];
        let label_cell = &buf[(row.x, row.y)];
        assert_eq!(label_cell.fg, theme.dialog_fg);
        assert_eq!(label_cell.bg, theme.menu_selected_bg);
        assert!(label_cell.modifier.contains(Modifier::BOLD));
        assert!(!label_cell.modifier.contains(Modifier::UNDERLINED));
        let value_padding = &buf[(row.x + SETTINGS_LABEL_WIDTH, row.y)];
        assert_eq!(value_padding.symbol(), " ");
        assert_eq!(value_padding.fg, theme.dialog_fg);
        assert_eq!(value_padding.bg, theme.dialog_field_bg);
        assert!(value_padding.modifier.contains(Modifier::BOLD));
        assert!(!value_padding.modifier.contains(Modifier::UNDERLINED));
        let value_cell = &buf[(row.x + SETTINGS_LABEL_WIDTH + 1, row.y)];
        assert_eq!(value_cell.symbol(), "[");
        assert_eq!(value_cell.fg, theme.dialog_fg);
        assert_eq!(value_cell.bg, theme.dialog_field_bg);
        assert!(value_cell.modifier.contains(Modifier::BOLD));
        assert!(!value_cell.modifier.contains(Modifier::UNDERLINED));
        // The hover style spans the whole row, including blank padding after the label.
        let padding = &buf[(row.x + SETTINGS_LABEL_WIDTH - 1, row.y)];
        assert_eq!(padding.symbol(), " ");
        assert_eq!(padding.fg, theme.dialog_fg);
        assert_eq!(padding.bg, theme.menu_selected_bg);
        assert!(padding.modifier.contains(Modifier::BOLD));
        assert!(!padding.modifier.contains(Modifier::UNDERLINED));
        // The active row keeps its accent style, even while hovered.
        let active = rows[FIELD_DEFAULT_SHELL];
        let active_label = &buf[(active.x, active.y)];
        assert_eq!(active_label.fg, theme.text_accent);
        assert_ne!(active_label.fg, theme.dialog_fg);
        assert!(!active_label.modifier.contains(Modifier::UNDERLINED));
        let mut active_hover = SettingsForm::from_config(&Config::default());
        active_hover.active_field = FIELD_DEFAULT_SHELL;
        active_hover.hovered_field = Some(FIELD_DEFAULT_SHELL);
        let dialog = DialogState::Settings(active_hover);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 30));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let active_row = rows[FIELD_DEFAULT_SHELL];
        assert_eq!(buf[(active_row.x, active_row.y)].fg, theme.text_accent);

        // Hovering an empty text field highlights its label and placeholder too.
        let mut text_form = SettingsForm::from_config(&Config::default());
        text_form.active_field = FIELD_DEFAULT_SHELL;
        text_form.hovered_field = Some(FIELD_FLOATING_WIDTH);
        let dialog = DialogState::Settings(text_form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 30));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let row = rows[FIELD_FLOATING_WIDTH];
        let label_cell = &buf[(row.x, row.y)];
        assert_eq!(label_cell.fg, theme.dialog_fg);
        assert!(label_cell.modifier.contains(Modifier::BOLD));
        assert!(!label_cell.modifier.contains(Modifier::UNDERLINED));
        let placeholder = &buf[(row.x + SETTINGS_LABEL_WIDTH + 1, row.y)];
        assert_eq!(placeholder.symbol(), "o");
        assert_eq!(placeholder.fg, theme.dialog_fg);
        assert_eq!(placeholder.bg, theme.dialog_field_bg);
        assert!(placeholder.modifier.contains(Modifier::BOLD));
        assert!(!placeholder.modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn settings_floating_size_fields_render_placeholders_and_cursor_styles() {
        let screen = (80, 24);
        let theme = theme();
        let form = SettingsForm::from_config(&Config::default());
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        for field in [
            crate::client::settings::FIELD_FLOATING_WIDTH,
            crate::client::settings::FIELD_FLOATING_HEIGHT,
        ] {
            let row = rows[field];
            let value_x = row.x + SETTINGS_LABEL_WIDTH;
            let text = row_text(&buf, row.y, 80);
            assert!(
                text.contains(i18n::t(Lang::En, "settings.floating_unset")),
                "floating field {field} placeholder row: {text:?}"
            );
            let placeholder_cell = &buf[(value_x + 1, row.y)];
            assert_eq!(placeholder_cell.symbol(), "o");
            assert_eq!(placeholder_cell.fg, theme.text_dim);
            assert_eq!(placeholder_cell.bg, theme.dialog_field_bg);
            assert!(!placeholder_cell.modifier.contains(Modifier::REVERSED));
        }

        // Russian UI uses the localized placeholder.
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::Ru,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        for field in [
            crate::client::settings::FIELD_FLOATING_WIDTH,
            crate::client::settings::FIELD_FLOATING_HEIGHT,
        ] {
            let row = row_text(&buf, rows[field].y, 80);
            assert!(
                row.contains(i18n::t(Lang::Ru, "settings.floating_unset")),
                "floating field {field} RU placeholder row: {row:?}"
            );
        }

        // The active empty field draws the configured cursor over the placeholder's first cell.
        for (style, expected_symbol, reversed, underlined) in [
            (CursorStyle::Block, "o", true, false),
            (CursorStyle::Underline, "o", false, true),
            (CursorStyle::Beam, BEAM_CURSOR_GLYPH, false, false),
        ] {
            let mut form = SettingsForm::from_config(&Config::default());
            form.active_field = crate::client::settings::FIELD_FLOATING_WIDTH;
            let dialog = DialogState::Settings(form);
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(style, true),
            );
            let row = rows[crate::client::settings::FIELD_FLOATING_WIDTH];
            let cell = &buf[(row.x + SETTINGS_LABEL_WIDTH + 1, row.y)];
            assert_eq!(cell.symbol(), expected_symbol, "{style:?} symbol");
            assert_eq!(
                cell.modifier.contains(Modifier::REVERSED),
                reversed,
                "{style:?} reversed"
            );
            assert_eq!(
                cell.modifier.contains(Modifier::UNDERLINED),
                underlined,
                "{style:?} underlined"
            );
            if style.shape() == crate::config::CursorShape::Beam {
                assert_eq!(cell.fg, theme.cursor);
            }
            // The inactive floating height field keeps the plain dim placeholder.
            let height_row = rows[crate::client::settings::FIELD_FLOATING_HEIGHT];
            let height_cell = &buf[(height_row.x + SETTINGS_LABEL_WIDTH + 1, height_row.y)];
            assert_eq!(height_cell.symbol(), "o");
            assert!(!height_cell.modifier.contains(Modifier::REVERSED));
        }

        // Configured values replace the placeholder and show their number.
        let form = SettingsForm::from_config(&Config {
            floating_width: Some(60),
            floating_height: None,
            ..Config::default()
        });
        let dialog = DialogState::Settings(form);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let width_row = rows[crate::client::settings::FIELD_FLOATING_WIDTH];
        let width_text = row_text(&buf, width_row.y, 80);
        assert!(
            width_text.contains("60"),
            "configured width row: {width_text:?}"
        );
        let height_row = rows[crate::client::settings::FIELD_FLOATING_HEIGHT];
        assert!(
            row_text(&buf, height_row.y, 80).contains("off"),
            "unset height keeps placeholder"
        );
    }

    #[test]
    fn settings_dropdown_renders_popup_and_replaces_dialog_hints() {
        let mut form = SettingsForm::from_config(&Config::default());
        assert!(form.open_active_select());
        let dialog = DialogState::Settings(form);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("expected settings dialog");
        };
        let popup =
            select_popup_layout(form, &layout, Lang::En, screen).expect("open select popup");
        assert_eq!(popup.rect, Rect::new(40, 2, 13, 4));
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        // The active select box switches to the upward indicator while its list is open.
        let row0 = layout.settings.as_ref().expect("settings").rows[0];
        let row0_text = row_text(&buf, row0.y, 80);
        assert!(
            row0_text.contains("[ English ▴ ]"),
            "open select row: {row0_text:?}"
        );

        // Popup has rounded borders on the select background.
        let r = popup.rect;
        assert_eq!(buf[(r.x, r.y)].symbol(), "╭", "popup top-left border");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "╮");
        assert_eq!(buf[(r.x, r.y + r.height - 1)].symbol(), "╰");
        assert_eq!(buf[(r.x + r.width - 1, r.y + r.height - 1)].symbol(), "╯");
        let border_cell = &buf[(r.x, r.y)];
        assert_eq!(border_cell.fg, theme.select_border);
        assert_eq!(border_cell.bg, theme.select_bg);
        assert_eq!(buf[(r.x + 1, r.y + 1)].bg, theme.select_bg);

        // Current option carries the checkmark; highlighted option is bold with hover color.
        let first = popup.option_rect(0);
        assert_eq!(buf[(first.x + 1, first.y)].symbol(), "✓");
        assert_eq!(buf[(first.x + 1, first.y)].fg, theme.select_selected_fg);
        let highlighted = &buf[(first.x + 3, first.y)];
        assert_eq!(highlighted.fg, theme.select_hover_fg);
        assert!(highlighted.modifier.contains(Modifier::BOLD));
        let second = popup.option_rect(1);
        let second_row = row_text(&buf, second.y, r.x + r.width);
        assert!(second_row.contains("Русский"), "option row: {second_row:?}");
        let normal = &buf[(second.x + 3, second.y)];
        assert_eq!(normal.fg, theme.select_fg);
        assert!(!normal.modifier.contains(Modifier::BOLD));

        // Hints under the dialog switch to dropdown controls.
        let hint_row = row_text(&buf, layout.hint.y, 80);
        assert!(hint_row.contains("Choose"), "hint: {hint_row:?}");
        assert!(hint_row.contains("Confirm"), "hint: {hint_row:?}");
        assert!(hint_row.contains("Close"), "hint: {hint_row:?}");
        assert!(!hint_row.contains("Field"), "hint: {hint_row:?}");
        assert!(!hint_row.contains("List"), "hint: {hint_row:?}");
        assert!(!hint_row.contains("Shift+?"), "hint: {hint_row:?}");
    }

    #[test]
    fn settings_dropdown_scrolls_long_color_list_and_paints_over_chrome() {
        let config = Config {
            text_color: "lightcyan".to_string(),
            ..Config::default()
        };
        let mut form = SettingsForm::from_config(&config);
        form.active_field = FIELD_TEXT_COLOR;
        assert!(form.open_active_select());
        form.highlighted_option = 15;
        let dialog = DialogState::Settings(form);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("expected settings dialog");
        };
        let popup = select_popup_layout(form, &layout, Lang::En, screen).expect("open color popup");
        // Width includes the 2 extra cells reserved for each option's color swatch + space.
        assert_eq!(popup.rect, Rect::new(40, 0, 21, 13));
        assert_eq!(popup.first_visible, 5);
        assert_eq!(popup.visible, 11);
        assert_eq!(popup.option_count, 16);
        assert_eq!(popup.highlighted, 15);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        // The popup covers the dialog top border and scrolls to keep option 15 visible.
        assert_eq!(buf[(popup.rect.x, 0)].symbol(), "╭");
        let first = popup.option_rect(0);
        let first_row = row_text(&buf, first.y, popup.rect.x + popup.rect.width);
        assert!(
            first_row.contains("Magenta"),
            "first visible: {first_row:?}"
        );
        assert!(!first_row.contains("Black"), "scrolled out: {first_row:?}");
        assert!(!first_row.contains("Blue"), "scrolled out: {first_row:?}");

        // The scrollable list draws a continuous half-block scrollbar inside the right border.
        let thumb_glyph = crate::client::scrollbar::SCROLLBAR_THUMB_GLYPH;
        let track_x = popup.rect.x + popup.rect.width - 2;
        let scrollbar_rows = popup.rect.y + 1..popup.rect.y + popup.rect.height - 1;
        assert!(
            scrollbar_rows
                .clone()
                .all(|y| buf[(track_x, y)].symbol() == thumb_glyph),
            "dropdown scrollbar track missing"
        );
        let dim_track = crate::theme::dim_color(theme.select_border);
        assert!(
            scrollbar_rows
                .clone()
                .any(|y| buf[(track_x, y)].fg == theme.select_border),
            "dropdown scrollbar thumb must use the border color"
        );
        assert!(
            scrollbar_rows
                .clone()
                .all(|y| buf[(track_x, y)].fg == dim_track
                    || buf[(track_x, y)].fg == theme.select_border),
            "dropdown scrollbar track is dimmed and thumb uses the border color"
        );
        assert!(
            scrollbar_rows
                .clone()
                .any(|y| buf[(track_x, y)].fg == dim_track),
            "dropdown scrollbar track must be dimmed"
        );
        assert_eq!(
            buf[(popup.rect.x + popup.rect.width - 1, popup.rect.y + 1)].symbol(),
            "│"
        );

        // Option 14 (current "lightcyan") is visible and checked; option 15 is highlighted.
        let current = popup.option_rect(9);
        let current_row = row_text(&buf, current.y, popup.rect.x + popup.rect.width);
        assert!(
            current_row.contains("Light cyan"),
            "current: {current_row:?}"
        );
        assert_eq!(buf[(current.x + 1, current.y)].symbol(), "✓");
        let highlighted = popup.option_rect(10);
        let highlighted_row = row_text(&buf, highlighted.y, popup.rect.x + popup.rect.width);
        assert!(
            highlighted_row.contains("White"),
            "highlight: {highlighted_row:?}"
        );
        assert_eq!(
            buf[(highlighted.x + 5, highlighted.y)].fg,
            theme.select_hover_fg
        );
        assert!(
            buf[(highlighted.x + 5, highlighted.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn settings_dropdown_paints_over_buttons_border_and_hint_row() {
        // Border style is the last settings row, so its short popup opens below and covers the
        // footer padding, separator, buttons and bottom border while the hint row stays visible.
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_BORDER_STYLE;
        assert!(form.open_active_select());
        form.move_highlight(1, form.open_select_option_count().expect("count"));
        let dialog = DialogState::Settings(form);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("expected settings dialog");
        };
        let popup =
            select_popup_layout(form, &layout, Lang::En, screen).expect("open border popup");
        assert_eq!(popup.rect, Rect::new(40, 18, 13, 4));
        assert_eq!(
            popup.rect.y,
            layout.settings.as_ref().expect("settings").rows[FIELD_BORDER_STYLE].y + 1
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        // Popup spans the dialog footer and buttons, stopping one row above the bottom border.
        let bottom = popup.rect.y + popup.rect.height - 1;
        assert_eq!(bottom, layout.rect.bottom() - 2);
        assert!(layout.save.y >= popup.rect.y && layout.save.y <= bottom);
        assert_eq!(buf[(popup.rect.x, bottom)].symbol(), "╰");
        assert_eq!(buf[(popup.rect.x, bottom)].fg, theme.select_border);
        assert_eq!(buf[(popup.rect.x, bottom)].bg, theme.select_bg);
        assert_eq!(buf[(popup.rect.x + 1, bottom)].symbol(), "─");
        // Hint text in the centered hint row stays visible with hint styling.
        let hint_x = (0..80)
            .find(|&x| buf[(x, layout.hint.y)].fg == theme.hint_bar_key_fg)
            .expect("hint key cell");
        let left_hint = &buf[(hint_x, layout.hint.y)];
        assert_eq!(left_hint.symbol(), "↑");
        assert_eq!(left_hint.fg, theme.hint_bar_key_fg);
        // Buttons under the popup were overwritten with the popup background.
        let covered = &buf[(layout.save.x.max(popup.rect.x + 1), layout.save.y)];
        assert_eq!(covered.bg, theme.select_bg);

        // Current value "Rounded" is checked; highlighted "Square" is bold hover.
        let first = popup.option_rect(0);
        assert_eq!(buf[(first.x + 1, first.y)].symbol(), "✓");
        let second = popup.option_rect(1);
        let second_row = row_text(&buf, second.y, popup.rect.x + popup.rect.width);
        assert!(second_row.contains("Square"), "row: {second_row:?}");
        assert_eq!(buf[(second.x + 3, second.y)].fg, theme.select_hover_fg);
        assert!(
            buf[(second.x + 3, second.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn cursor_style_popup_flips_above_the_last_appearance_row() {
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_CURSOR_STYLE;
        assert!(form.open_active_select());
        form.move_highlight(1, form.open_select_option_count().expect("count"));
        let dialog = DialogState::Settings(form);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("expected settings dialog");
        };
        let popup =
            select_popup_layout(form, &layout, Lang::En, screen).expect("open cursor popup");
        let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
        // Six options would not fit below the row on 24 rows, so the popup flips above it.
        assert_eq!(popup.rect.bottom(), row.y);
        assert_eq!(popup.rect.x, row.x + SETTINGS_LABEL_WIDTH);
        assert_eq!(popup.rect.width, 28);
        assert_eq!(popup.rect.height, 8);
        assert_eq!(popup.option_count, 6);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        // Current "Block" is checked; highlighted "Block (blinking)" is bold hover with preview.
        let first = popup.option_rect(0);
        assert_eq!(buf[(first.x + 1, first.y)].symbol(), "✓");
        let second = popup.option_rect(1);
        let row_text_second = row_text(&buf, second.y, popup.rect.x + popup.rect.width);
        assert!(
            row_text_second.contains("Block (blinking)"),
            "row: {row_text_second:?}"
        );
        assert_eq!(buf[(second.x + 5, second.y)].fg, theme.select_hover_fg);
        assert!(
            buf[(second.x + 5, second.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            buf[(second.x + 3, second.y)]
                .modifier
                .contains(Modifier::REVERSED),
            "block preview stays reversed on the highlighted row"
        );
        // Popup rows cover the appearance rows above while leaving the dialog title/corners.
        assert_eq!(buf[(popup.rect.x, popup.rect.y)].symbol(), "╭");
        assert_eq!(buf[(popup.rect.x, popup.rect.y)].fg, theme.select_border);
    }

    #[test]
    fn dialogs_render_vertical_padding_rows_and_footer_order() {
        let screen = (80, 24);
        let dialogs = [
            DialogState::Settings(SettingsForm::from_config(&Config::default())),
            sample_new_ws(None),
            DialogState::Rename(RenameDialog {
                target: RenameTarget::Pane(3),
                input: TextInput::new("editor"),
                placeholder: "editor".to_string(),
                error: None,
            }),
            DialogState::StartupCommand(StartupCommandDialog {
                pane: 3,
                input: TextInput::new("cargo test"),
                delay_input: TextInput::new("0"),
                active_field: STARTUP_COMMAND_FIELD,
                error: None,
            }),
        ];
        let theme = theme();
        for dialog in dialogs {
            let layout = dialog_layout(&dialog, Lang::En, screen);
            let rect = layout.rect;
            let sep = layout.separator.expect("footer separator");
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            // Body vertical padding: one blank row after the top border and one blank row after
            // the last body content, immediately above the footer separator. The settings dialog
            // collapses that padding on 80x24 to keep the active-field description visible.
            if matches!(dialog, DialogState::Settings(_)) {
                let description = layout.description.expect("settings description");
                let row_count = layout.settings.as_ref().expect("settings").rows.len() as u16;
                assert_eq!(description.y, rect.y + 2 + row_count);
                let gap_row: String = (rect.x + 1..rect.right() - 1)
                    .map(|x| buf[(x, description.y - 1)].symbol().to_string())
                    .collect();
                assert!(
                    gap_row.trim().is_empty(),
                    "description top gap: {gap_row:?}"
                );
                assert_eq!(description.bottom(), sep.y);
                assert!(layout.save.y > sep.y);
            } else {
                let body_pad_rows = [rect.y + 1, sep.y - 1];
                assert_eq!(body_pad_rows[1], rect.bottom() - 4);
                for y in body_pad_rows {
                    let inside: String = (rect.x + 1..rect.right() - 1)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect();
                    assert!(
                        inside.trim().is_empty(),
                        "body padding row {y} must be blank: {inside:?}"
                    );
                    assert_eq!(buf[(rect.x + 1, y)].bg, Color::Reset);
                    assert!(!buf[(rect.x + 1, y)].modifier.contains(Modifier::DIM));
                }
            }
            // Footer is exactly separator + buttons + bottom border: the separator sits between
            // the body bottom padding and the buttons, and the buttons sit directly above the
            // bottom border with no blank row in between.
            assert_eq!(sep.y, layout.save.y - 1);
            assert_eq!(layout.save.y, rect.bottom() - 2);
            assert_eq!(
                layout.save.y + 1,
                rect.bottom() - 1,
                "buttons are directly above the bottom border"
            );
            assert_eq!(buf[(rect.x, sep.y)].symbol(), "├");
            assert_eq!(buf[(rect.right() - 1, sep.y)].symbol(), "┤");
            assert_ne!(buf[(layout.save.x, layout.save.y)].symbol(), " ");
            assert_eq!(buf[(rect.x, rect.bottom() - 1)].symbol(), "╰");
            assert_eq!(DIALOG_VPAD, 1);
        }
    }

    #[test]
    fn dialog_text_inputs_render_each_cursor_shape_and_honor_blink_phase() {
        let screen = (80, 24);
        let theme = theme();
        // Rename placeholder: static cursor stays visible even with blink off.
        for (style, shape) in [
            (CursorStyle::Block, "block"),
            (CursorStyle::Underline, "underline"),
            (CursorStyle::Beam, "beam"),
        ] {
            let dialog = DialogState::Rename(RenameDialog {
                target: RenameTarget::Tab(1),
                input: TextInput::new(""),
                placeholder: "logs".to_string(),
                error: None,
            });
            let layout = dialog_layout(&dialog, Lang::En, screen);
            let field = layout.field_title.expect("field");
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(style, false),
            );
            let cell = &buf[(field.x + 1, field.y)];
            match shape {
                "block" => {
                    assert_eq!(cell.symbol(), "l", "placeholder glyph stays readable");
                    assert!(cell.modifier.contains(Modifier::REVERSED));
                }
                "underline" => {
                    assert_eq!(cell.symbol(), "l");
                    assert!(cell.modifier.contains(Modifier::UNDERLINED));
                }
                "beam" => {
                    assert_eq!(cell.symbol(), BEAM_CURSOR_GLYPH);
                    assert_eq!(cell.fg, theme.cursor);
                    assert!(!cell.modifier.contains(Modifier::REVERSED));
                    assert!(!cell.modifier.contains(Modifier::UNDERLINED));
                }
                _ => unreachable!(),
            }
        }

        // Blinking variants hide the cursor while blink is off and draw it when on.
        for style in [
            CursorStyle::BlockBlink,
            CursorStyle::UnderlineBlink,
            CursorStyle::BeamBlink,
        ] {
            let dialog = DialogState::Rename(RenameDialog {
                target: RenameTarget::Tab(1),
                input: TextInput::new(""),
                placeholder: "logs".to_string(),
                error: None,
            });
            let layout = dialog_layout(&dialog, Lang::En, screen);
            let field = layout.field_title.expect("field");
            let mut hidden = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut hidden,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(style, false),
            );
            let cell = &hidden[(field.x + 1, field.y)];
            assert_eq!(
                cell.symbol(),
                "l",
                "hidden blinking cursor keeps placeholder"
            );
            assert!(!cell.modifier.contains(Modifier::REVERSED));
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));

            let mut shown = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut shown,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(style, true),
            );
            let cell = &shown[(field.x + 1, field.y)];
            match style.shape() {
                crate::config::CursorShape::Block => {
                    assert!(cell.modifier.contains(Modifier::REVERSED))
                }
                crate::config::CursorShape::Underline => {
                    assert!(cell.modifier.contains(Modifier::UNDERLINED))
                }
                crate::config::CursorShape::Beam => {
                    assert_eq!(cell.symbol(), BEAM_CURSOR_GLYPH);
                    assert_eq!(cell.fg, theme.cursor);
                }
            }
        }

        // New workspace: cursor at the end of the active field, none in the inactive field.
        let mut dialog = sample_new_ws(None);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let path_field = layout.field_path.expect("path");
        let name_field = layout.field_name.expect("name");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::Beam, false),
        );
        let end_x = path_field.x + 1 + "/work/proj".len() as u16;
        assert_eq!(buf[(end_x, path_field.y)].symbol(), BEAM_CURSOR_GLYPH);
        assert_eq!(buf[(end_x, path_field.y)].fg, theme.cursor);
        assert_eq!(buf[(name_field.x + 1, name_field.y)].symbol(), " ");
        assert!(
            !buf[(name_field.x + 1, name_field.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !buf[(name_field.x + 1, name_field.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );

        // Switching the active field moves the cursor to the other input.
        if let DialogState::NewWorkspace(ws) = &mut dialog {
            ws.active_field = 1;
            ws.name.insert_str("api");
        }
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let path_field = layout.field_path.expect("path");
        let name_field = layout.field_name.expect("name");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::Underline, true),
        );
        let name_end = name_field.x + 1 + 3;
        assert!(
            buf[(name_end, name_field.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        assert!(
            !buf[(path_field.x + 1 + 10, path_field.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    #[test]
    fn settings_text_field_shows_cursor_only_when_active_and_select_has_none() {
        let screen = (80, 24);
        let theme = theme();
        let config = Config {
            default_shell: "/bin/sh".to_string(),
            ..Config::default()
        };
        let mut form = SettingsForm::from_config(&config);
        form.active_field = crate::client::settings::FIELD_DEFAULT_SHELL;
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let shell_row = rows[crate::client::settings::FIELD_DEFAULT_SHELL];
        let shell_field_x = shell_row.x + SETTINGS_LABEL_WIDTH;
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::BeamBlink, true),
        );
        let end_x = shell_field_x + 1 + "/bin/sh".len() as u16;
        assert_eq!(buf[(end_x, shell_row.y)].symbol(), BEAM_CURSOR_GLYPH);
        assert_eq!(buf[(end_x, shell_row.y)].fg, theme.cursor);
        // Inactive text fields (prefix, numeric fields) never draw a cursor.
        let prefix_row = rows[crate::client::settings::FIELD_PREFIX];
        let prefix_x = prefix_row.x + SETTINGS_LABEL_WIDTH + 1;
        assert_eq!(buf[(prefix_x, prefix_row.y)].symbol(), "C");
        assert!(
            !buf[(prefix_x, prefix_row.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            !buf[(prefix_x, prefix_row.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );

        // Blink off hides the blinking cursor but keeps the text readable.
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::BeamBlink, false),
        );
        assert_eq!(buf[(shell_field_x + 1, shell_row.y)].symbol(), "/");

        // Active select field (language): no text field has an active cursor.
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_LANGUAGE;
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let shell_row = rows[crate::client::settings::FIELD_DEFAULT_SHELL];
        let shell_x = shell_row.x + SETTINGS_LABEL_WIDTH + 1;
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::Block, true),
        );
        assert_eq!(buf[(shell_x, shell_row.y)].symbol(), " ");
        assert!(
            !buf[(shell_x, shell_row.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn cursor_select_shows_style_preview_closed_and_for_all_dropdown_options() {
        let screen = (80, 24);
        let theme = theme();
        // Closed select preview for each of the six styles, always in the uniform text color.
        assert_eq!(theme.cursor, theme.text);
        for style in CursorStyle::ALL {
            let mut form = SettingsForm::from_config(&Config {
                cursor_style: style,
                ..Config::default()
            });
            form.active_field = FIELD_CURSOR_STYLE;
            let dialog = DialogState::Settings(form);
            let layout = dialog_layout(&dialog, Lang::En, screen);
            let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
            let value_x = row.x + SETTINGS_LABEL_WIDTH;
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let preview = &buf[(value_x + 3, row.y)];
            match style.shape() {
                crate::config::CursorShape::Block => {
                    assert_eq!(preview.symbol(), " ");
                    assert!(preview.modifier.contains(Modifier::REVERSED));
                }
                crate::config::CursorShape::Underline => {
                    assert_eq!(preview.symbol(), " ");
                    assert!(preview.modifier.contains(Modifier::UNDERLINED));
                }
                crate::config::CursorShape::Beam => {
                    assert_eq!(preview.symbol(), BEAM_CURSOR_GLYPH);
                    assert_eq!(preview.fg, theme.text);
                }
            }
            assert_eq!(
                preview.fg, theme.text,
                "closed preview for {style:?} uses the text color"
            );
            assert_ne!(preview.fg, theme.text_accent);
            assert!(!preview.modifier.contains(Modifier::BOLD));
            assert_eq!(preview.bg, theme.dialog_field_active_bg);
            // The localized label starts after the preview cell and its separating space.
            let row_text_buf = row_text(&buf, row.y, 80);
            assert!(
                row_text_buf.contains("Block")
                    || row_text_buf.contains("Underline")
                    || row_text_buf.contains("Beam")
            );
        }

        // Open dropdown: all six options show their shape preview before the label.
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_CURSOR_STYLE;
        form.highlighted_option = 2;
        assert!(form.open_active_select());
        form.highlighted_option = 2;
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
        let DialogState::Settings(form) = &dialog else {
            panic!("settings");
        };
        let popup = select_popup_layout(form, &layout, Lang::En, screen).expect("popup");
        assert_eq!(popup.option_count, 6);
        assert_eq!(popup.visible, 6, "all six options fit on screen");
        // Width reserves marker + preview + space + longest label.
        assert_eq!(popup.rect.width, 6 + 2 + 20);
        assert_eq!(popup.rect.bottom(), row.y);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let labels = form
            .fields
            .get(FIELD_CURSOR_STYLE)
            .expect("cursor field")
            .option_labels(Lang::En);
        for (index, label) in labels.iter().enumerate().take(6) {
            let option_row = popup.option_rect(index);
            let style = CursorStyle::ALL[index];
            let preview = &buf[(option_row.x + 3, option_row.y)];
            match style.shape() {
                crate::config::CursorShape::Block => {
                    assert_eq!(preview.symbol(), " ", "block preview is a sample cell");
                    assert!(
                        preview.modifier.contains(Modifier::REVERSED),
                        "option {index} block preview is reversed even on highlighted rows"
                    );
                }
                crate::config::CursorShape::Underline => {
                    assert_eq!(preview.symbol(), " ");
                    assert!(preview.modifier.contains(Modifier::UNDERLINED));
                }
                crate::config::CursorShape::Beam => {
                    assert_eq!(preview.symbol(), BEAM_CURSOR_GLYPH);
                    assert_eq!(preview.fg, theme.text);
                }
            }
            assert_eq!(
                preview.fg, theme.text,
                "option {index} preview ({style:?}) uses the text color"
            );
            assert_ne!(preview.fg, theme.text_accent);
            assert_ne!(preview.fg, theme.select_hover_fg);
            assert_eq!(preview.bg, theme.select_bg);
            let label_start = option_row.x + 5;
            let label_row = row_text(&buf, option_row.y, 80);
            assert!(
                label_row.contains(label.as_str()),
                "option {index} label missing: {label_row:?}"
            );
            assert!(label_start + label.len() as u16 <= option_row.x + option_row.width);
            if index == 0 {
                assert_eq!(buf[(option_row.x + 1, option_row.y)].symbol(), "✓");
            }
        }
        // Highlighted option 2 ("Underline") keeps its preview readable and label hover-styled.
        let highlighted = popup.option_rect(2);
        assert_eq!(buf[(highlighted.x + 3, highlighted.y)].symbol(), " ");
        assert!(
            buf[(highlighted.x + 3, highlighted.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        assert_eq!(
            buf[(highlighted.x + 5, highlighted.y)].fg,
            theme.select_hover_fg
        );
        assert!(
            buf[(highlighted.x + 5, highlighted.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn blinking_cursor_previews_follow_the_blink_phase() {
        let screen = (80, 24);
        let theme = theme();
        let sample = Style::default().fg(theme.text);

        // The shared preview helper shows static styles in both phases and hides blinking styles
        // when the phase is off.
        for style in CursorStyle::ALL {
            let mut on = Buffer::empty(Rect::new(0, 0, 1, 1));
            put_cell(&mut on, 0, 0, " ", sample);
            assert!(paint_cursor_preview(&mut on, 0, 0, style, theme.text, true));
            assert!(preview_visible(&on[(0, 0)], style.shape()));

            let mut off = Buffer::empty(Rect::new(0, 0, 1, 1));
            put_cell(&mut off, 0, 0, " ", sample);
            let drawn = paint_cursor_preview(&mut off, 0, 0, style, theme.text, false);
            assert_eq!(drawn, !style.blinks(), "{style:?} visibility");
            if style.blinks() {
                assert_eq!(off[(0, 0)].symbol(), " ");
                assert!(!off[(0, 0)].modifier.contains(Modifier::REVERSED));
                assert!(!off[(0, 0)].modifier.contains(Modifier::UNDERLINED));
                assert_eq!(off[(0, 0)].fg, theme.text);
            } else {
                assert!(preview_visible(&off[(0, 0)], style.shape()));
            }
        }

        // Closed cursor-style select holding a blinking style: visible when on, plain cell when off.
        for style in [
            CursorStyle::BlockBlink,
            CursorStyle::UnderlineBlink,
            CursorStyle::BeamBlink,
        ] {
            let mut form = SettingsForm::from_config(&Config {
                cursor_style: style,
                ..Config::default()
            });
            form.active_field = FIELD_CURSOR_STYLE;
            let dialog = DialogState::Settings(form);
            let layout = dialog_layout(&dialog, Lang::En, screen);
            let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
            let preview_x = row.x + SETTINGS_LABEL_WIDTH + 3;
            let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(CursorStyle::Block, false),
            );
            let hidden = &buf[(preview_x, row.y)];
            assert_eq!(hidden.symbol(), " ", "{style:?} hidden preview symbol");
            assert!(!hidden.modifier.contains(Modifier::REVERSED));
            assert!(!hidden.modifier.contains(Modifier::UNDERLINED));
            assert_eq!(hidden.fg, theme.text);
            assert_ne!(hidden.fg, theme.text_accent);
            // The label is unaffected by the blink phase.
            let row_line = row_text(&buf, row.y, 80);
            assert!(row_line.contains("blinking"), "row: {row_line:?}");

            let mut shown = Buffer::empty(Rect::new(0, 0, 80, 24));
            draw_dialog(
                &mut shown,
                &dialog,
                Lang::En,
                screen,
                &theme,
                None,
                cursor_render(CursorStyle::Block, true),
            );
            assert!(preview_visible(&shown[(preview_x, row.y)], style.shape()));
        }

        // Open cursor dropdown with a static current value: static previews stay visible while
        // blinking option previews hide when the blink phase is off.
        let mut form = SettingsForm::from_config(&Config::default());
        form.active_field = FIELD_CURSOR_STYLE;
        assert!(form.open_active_select());
        form.highlighted_option = 2;
        let dialog = DialogState::Settings(form);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let DialogState::Settings(form) = &dialog else {
            panic!("settings");
        };
        let popup = select_popup_layout(form, &layout, Lang::En, screen).expect("popup");
        let layout_before = (popup.rect, popup.option_count, popup.visible);
        let labels = form
            .fields
            .get(FIELD_CURSOR_STYLE)
            .expect("cursor field")
            .option_labels(Lang::En);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::Block, false),
        );
        assert_eq!(
            (popup.rect, popup.option_count, popup.visible),
            layout_before
        );
        for (index, label) in labels.iter().enumerate().take(6) {
            let option_row = popup.option_rect(index);
            let style = CursorStyle::ALL[index];
            let preview = &buf[(option_row.x + 3, option_row.y)];
            if style.blinks() {
                assert_eq!(preview.symbol(), " ", "option {index} hidden symbol");
                assert!(!preview.modifier.contains(Modifier::REVERSED));
                assert!(!preview.modifier.contains(Modifier::UNDERLINED));
            } else {
                assert!(
                    preview_visible(preview, style.shape()),
                    "static option {index} stays visible"
                );
            }
            assert_eq!(preview.fg, theme.text, "option {index} text color");
            assert_ne!(preview.fg, theme.text_accent);
            assert_ne!(preview.fg, theme.select_hover_fg);
            let label_row = row_text(&buf, option_row.y, 80);
            assert!(
                label_row.contains(label.as_str()),
                "option {index} label missing: {label_row:?}"
            );
        }
        // Selected row 0 (static Block) preview stays reversed even with blink off.
        let selected = popup.option_rect(0);
        assert!(
            buf[(selected.x + 3, selected.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );

        // With the phase on all six dropdown previews are visible.
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            cursor_render(CursorStyle::Block, true),
        );
        for (index, style) in CursorStyle::ALL.iter().enumerate() {
            let option_row = popup.option_rect(index);
            assert!(
                preview_visible(&buf[(option_row.x + 3, option_row.y)], style.shape()),
                "option {index} visible with blink on"
            );
        }
    }

    fn preview_visible(cell: &ratatui::buffer::Cell, shape: crate::config::CursorShape) -> bool {
        match shape {
            crate::config::CursorShape::Block => {
                cell.symbol() == " " && cell.modifier.contains(Modifier::REVERSED)
            }
            crate::config::CursorShape::Underline => {
                cell.symbol() == " " && cell.modifier.contains(Modifier::UNDERLINED)
            }
            crate::config::CursorShape::Beam => cell.symbol() == BEAM_CURSOR_GLYPH,
        }
    }

    #[test]
    fn square_border_style_draws_square_boxes_popups_and_toasts() {
        let square = Theme {
            border_style: BorderStyle::Square,
            ..DEFAULT_THEME
        };
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
        draw_box(
            &mut buf,
            Rect::new(0, 0, 5, 3),
            Style::default(),
            BorderStyle::Square,
        );
        assert_eq!(row_text(&buf, 0, 5), "┌───┐");
        assert_eq!(row_text(&buf, 1, 5), "│   │");
        assert_eq!(row_text(&buf, 2, 5), "└───┘");

        let now = Instant::now();
        let toasts = vec![ToastEntry {
            toast: Toast {
                level: ToastLevel::Info,
                message: "ok".to_string(),
            },
            expires_at: now + Duration::from_secs(10),
        }];
        let area = Rect::new(0, 0, 30, 5);
        let mut buf = Buffer::empty(area);
        draw_toasts(&mut buf, area, &toasts, &square);
        let hit = toast_layout(area, &toasts)[0].rect;
        assert_eq!(buf[(hit.x, hit.y)].symbol(), "┌");
        assert_eq!(buf[(hit.x + hit.width - 1, hit.y)].symbol(), "┐");
        assert_eq!(buf[(hit.x, hit.y + hit.height - 1)].symbol(), "└");
        assert_eq!(
            buf[(hit.x + hit.width - 1, hit.y + hit.height - 1)].symbol(),
            "┘"
        );

        // Menu and dialog boxes use square corners with the square theme.
        let kind = MenuKind::PaneBorder { pane: 3 };
        let (title, entries) = build_menu(&kind, Lang::En, &MenuContext::default());
        let size = menu_size(&title, &entries);
        let rect = Rect::new(1, 1, size.0, size.1);
        let menu = MenuState::new(kind, title, entries, rect);
        let mut buf = Buffer::empty(Rect::new(0, 0, 50, 20));
        draw_menu(&mut buf, &menu, &square);
        assert_eq!(buf[(rect.x, rect.y)].symbol(), "┌");
        assert_eq!(buf[(rect.x + rect.width - 1, rect.y)].symbol(), "┐");
        assert_eq!(buf[(rect.x, rect.y + rect.height - 1)].symbol(), "└");
        let top: String = (rect.x..rect.x + rect.width)
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        assert!(top.starts_with("┌─ Pane "), "square menu title: {top:?}");
        assert_eq!(buf[(rect.x + 1, rect.y)].symbol(), "─");
        assert_eq!(buf[(rect.x + 1, rect.y)].fg, square.menu_border);
        assert_eq!(buf[(rect.x + 3, rect.y)].fg, square.menu_title);

        let dialog = sample_new_ws(None);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &square,
            None,
            block_cursor(),
        );
        let r = layout.rect;
        assert_eq!(buf[(r.x, r.y)].symbol(), "┌");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "┐");
        assert_eq!(buf[(r.x, r.y + r.height - 1)].symbol(), "└");
        assert_eq!(buf[(r.x + r.width - 1, r.y + r.height - 1)].symbol(), "┘");
        if let Some(sep) = layout.separator {
            assert_eq!(buf[(r.x, sep.y)].symbol(), "├");
            assert_eq!(buf[(r.x + r.width - 1, sep.y)].symbol(), "┤");
        }
    }

    #[test]
    fn settings_color_selects_draw_swatches_closed_and_in_dropdown() {
        let config = Config {
            text_color: "#ff8800".to_string(),
            border_color: "blue".to_string(),
            accent_color: "cyan".to_string(),
            ..Config::default()
        };
        let mut form = SettingsForm::from_config(&config);
        form.active_field = FIELD_TEXT_COLOR;
        let dialog = DialogState::Settings(form);
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let rows = layout.settings.as_ref().expect("settings").rows.clone();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );

        // Non-color selects keep their closed format and draw no swatch.
        let lang_row = rows[FIELD_LANGUAGE];
        let lang_value_x = lang_row.x + SETTINGS_LABEL_WIDTH;
        let lang_text = row_text(&buf, lang_row.y, 80);
        assert!(
            lang_text.contains("[ English ▾ ]"),
            "language select: {lang_text:?}"
        );
        assert_ne!(
            buf[(lang_value_x + 3, lang_row.y)].symbol(),
            COLOR_SWATCH_GLYPH
        );

        // Color selects draw a square swatch in the actual RGB color before the label.
        for (field, label, raw) in [
            (FIELD_TEXT_COLOR, "#ff8800", "#ff8800"),
            (FIELD_BORDER_COLOR, "Blue", "blue"),
            (FIELD_ACCENT_COLOR, "Cyan", "cyan"),
        ] {
            let row = rows[field];
            let value_x = row.x + SETTINGS_LABEL_WIDTH;
            let text = row_text(&buf, row.y, 80);
            assert!(
                text.contains(&format!("[ ■ {label} ▾ ]")),
                "color select row {field}: {text:?}"
            );
            let swatch = &buf[(value_x + 3, row.y)];
            assert_eq!(swatch.symbol(), COLOR_SWATCH_GLYPH);
            assert_eq!(
                swatch.fg,
                rgb_color(parse_color(raw).expect("valid test color"))
            );
            assert_eq!(swatch.bg, theme.dialog_field_bg);
        }
        assert_eq!(crate::layout::display_width(COLOR_SWATCH_GLYPH), 1);
        // The active color field keeps accent brackets/label while the swatch stays true color.
        let active_row = rows[FIELD_TEXT_COLOR];
        let active_value_x = active_row.x + SETTINGS_LABEL_WIDTH;
        let bracket = &buf[(active_value_x + 1, active_row.y)];
        assert_eq!(bracket.symbol(), "[");
        assert_eq!(bracket.fg, theme.text_accent);
        assert!(bracket.modifier.contains(Modifier::BOLD));
        let active_swatch = &buf[(active_value_x + 3, active_row.y)];
        assert_eq!(active_swatch.fg, Color::Rgb(0xff, 0x88, 0x00));
        assert!(!active_swatch.modifier.contains(Modifier::BOLD));

        // Open the text-color dropdown: each option carries its own true-color swatch and the
        // popup is wide enough for the swatch spacing.
        let DialogState::Settings(mut open_form) = dialog.clone() else {
            panic!("expected settings");
        };
        open_form.active_field = FIELD_TEXT_COLOR;
        assert!(open_form.open_active_select());
        let open_dialog = DialogState::Settings(open_form);
        let layout = dialog_layout(&open_dialog, Lang::En, screen);
        let DialogState::Settings(form_ref) = &open_dialog else {
            panic!("expected settings");
        };
        let popup =
            select_popup_layout(form_ref, &layout, Lang::En, screen).expect("open color popup");
        assert_eq!(popup.rect.width, 21);
        assert_eq!(popup.first_visible, 6);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &open_dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        for visible in 0..popup.visible {
            let row = popup.option_rect(visible);
            let option = popup.first_visible + visible;
            let raw = form_ref
                .fields
                .get(FIELD_TEXT_COLOR)
                .and_then(|value| value.option_raw_color(option))
                .expect("color option");
            let swatch = &buf[(row.x + 3, row.y)];
            assert_eq!(swatch.symbol(), COLOR_SWATCH_GLYPH);
            assert_eq!(
                swatch.fg,
                rgb_color(parse_color(raw).expect("valid option color")),
                "option {option} swatch"
            );
            assert_eq!(swatch.bg, theme.select_bg);
            assert!(!swatch.modifier.contains(Modifier::BOLD));
        }
        // First visible option is palette cyan; its label starts after the swatch + space.
        let first = popup.option_rect(0);
        assert_eq!(buf[(first.x + 1, first.y)].symbol(), " ");
        assert_eq!(buf[(first.x + 5, first.y)].symbol(), "C");
        assert!(row_text(&buf, first.y, 80).contains("Cyan"));
        assert_eq!(buf[(first.x + 5, first.y)].fg, theme.select_fg);
        // The custom option is current (checkmark) and highlighted; label/marker styling still
        // applies while the swatch shows the custom RGB color.
        let custom_visible = 16 - popup.first_visible;
        let custom = popup.option_rect(custom_visible);
        assert_eq!(buf[(custom.x + 1, custom.y)].symbol(), "✓");
        assert_eq!(buf[(custom.x + 1, custom.y)].fg, theme.select_selected_fg);
        assert_eq!(
            buf[(custom.x + 3, custom.y)].fg,
            Color::Rgb(0xff, 0x88, 0x00)
        );
        assert_ne!(buf[(custom.x + 3, custom.y)].fg, theme.select_hover_fg);
        assert_eq!(buf[(custom.x + 5, custom.y)].fg, theme.select_hover_fg);
        assert!(
            buf[(custom.x + 5, custom.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert!(row_text(&buf, custom.y, 80).contains("#ff8800"));
    }

    #[test]
    fn help_dialog_renders_tabs_guide_rows_and_scrolls_per_tab() {
        let mut help = HelpDialog::new("Ctrl+b");
        let dialog = DialogState::Help(help.clone());
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let theme = theme();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let title_row = row_text(&buf, layout.rect.y, 80);
        assert!(title_row.contains("Help"), "{title_row:?}");
        // Tabs are filled blocks with left/right padding inside the fill, no separator lines,
        // no text underline and no rule line below the bar.
        assert!(layout.help_tabs.len() >= 7);
        let tab_y = layout.help_tabs[0].y;
        let tab_row = row_text(&buf, tab_y, 80);
        let tab_interior: String = (layout.help_tabs[0].x
            ..layout.help_tabs.last().map_or(0, |rect| rect.right()))
            .map(|x| buf[(x, tab_y)].symbol().to_string())
            .collect();
        assert!(
            !tab_interior.contains('│'),
            "tab bar lines: {tab_interior:?}"
        );
        assert_eq!(
            layout.help_tabs[0].x + layout.help_tabs[0].width + 1,
            layout.help_tabs[1].x
        );
        for title in [
            "General",
            "Workspaces",
            "Tabs",
            "Panes",
            "Mouse",
            "Dialogs",
            "Menus",
        ] {
            assert!(tab_row.contains(title), "tab bar: {tab_row:?}");
        }
        let active_tab = layout.help_tabs[0];
        // Padding cell inside the fill and the label cell share the active fill and contrast fg.
        let active_pad = &buf[(active_tab.x, active_tab.y)];
        assert_eq!(active_pad.symbol(), " ");
        assert_eq!(active_pad.bg, theme.help_tab_active_bg);
        assert_eq!(active_pad.fg, theme.help_tab_active_fg);
        let active_cell = &buf[(active_tab.x + 1, active_tab.y)];
        assert_eq!(active_cell.fg, theme.help_tab_active_fg);
        assert_eq!(active_cell.bg, theme.help_tab_active_bg);
        assert!(active_cell.modifier.contains(Modifier::BOLD));
        assert!(!active_cell.modifier.contains(Modifier::UNDERLINED));
        let active_end_pad = &buf[(active_tab.right() - 1, active_tab.y)];
        assert_eq!(active_end_pad.symbol(), " ");
        assert_eq!(active_end_pad.bg, theme.help_tab_active_bg);
        let inactive_tab = layout.help_tabs[1];
        let inactive_cell = &buf[(inactive_tab.x + 1, inactive_tab.y)];
        assert_eq!(inactive_cell.fg, theme.help_tab_fg);
        assert_eq!(inactive_cell.bg, Color::Reset);
        assert!(!inactive_cell.modifier.contains(Modifier::UNDERLINED));
        assert!(!inactive_cell.modifier.contains(Modifier::BOLD));
        let gap_cell = &buf[(inactive_tab.x - 1, tab_y)];
        assert_eq!(gap_cell.symbol(), " ");
        assert_eq!(gap_cell.bg, Color::Reset);
        // A blank row sits above the tabs, and the row between the tabs and the body stays
        // blank (no horizontal rule).
        for blank_y in [tab_y - 1, tab_y + 1] {
            let blank_row = row_text(&buf, blank_y, 80);
            let blank_interior: String = blank_row
                .chars()
                .skip(usize::from(layout.rect.x + 1))
                .take(usize::from(layout.rect.width.saturating_sub(2)))
                .collect();
            assert!(
                blank_interior.trim().is_empty(),
                "blank tab gap row {blank_y}: {blank_row:?}"
            );
        }

        // Hovering an inactive tab fills it with a dimmer accent background and keeps the
        // left/right padding inside the fill.
        let hover_point = Some((inactive_tab.x + 1, inactive_tab.y));
        let mut hover_buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut hover_buf,
            &dialog,
            Lang::En,
            screen,
            &theme,
            hover_point,
            block_cursor(),
        );
        let hover_cell = &hover_buf[(inactive_tab.x + 1, inactive_tab.y)];
        assert_eq!(hover_cell.fg, theme.help_tab_active_fg);
        assert_eq!(hover_cell.bg, theme.help_tab_hover_bg);
        assert_ne!(theme.help_tab_hover_bg, theme.help_tab_active_bg);
        let hover_pad = &hover_buf[(inactive_tab.x, inactive_tab.y)];
        assert_eq!(hover_pad.symbol(), " ");
        assert_eq!(hover_pad.bg, theme.help_tab_hover_bg);
        let hover_end_pad = &hover_buf[(inactive_tab.right() - 1, inactive_tab.y)];
        assert_eq!(hover_end_pad.symbol(), " ");
        assert_eq!(hover_end_pad.bg, theme.help_tab_hover_bg);
        assert!(!hover_cell.modifier.contains(Modifier::UNDERLINED));

        let body = layout.help.expect("help body");
        let first = row_text(&buf, body.y, 80);
        assert!(
            first.contains("Getting started"),
            "first help row: {first:?}"
        );
        let section_cell = &buf[(body.x, body.y)];
        assert_eq!(section_cell.fg, theme.text_accent);
        assert!(section_cell.modifier.contains(Modifier::BOLD));
        let spacer = row_text(&buf, body.y + 1, 80);
        let interior: String = spacer[usize::from(body.x)..usize::from(body.x + body.width - 1)]
            .trim()
            .to_string();
        assert!(interior.is_empty(), "blank row after heading: {spacer:?}");
        let paragraph = row_text(&buf, body.y + 2, 80);
        assert!(
            paragraph.contains("terminal multiplexer"),
            "overview paragraph: {paragraph:?}"
        );
        // Main guide text starts at the left edge with no indentation and uses the text color.
        assert_ne!(buf[(body.x, body.y + 2)].symbol(), " ");
        assert_eq!(buf[(body.x, body.y + 2)].fg, theme.dialog_fg);
        let body_start: String = (0..body.height)
            .map(|offset| row_text(&buf, body.y + offset, 80))
            .collect();
        assert!(
            body_start.contains("Ctrl+b"),
            "help shortcuts: {body_start:?}"
        );
        assert!(
            body_start.contains("Prefix key"),
            "help shortcuts: {body_start:?}"
        );
        // Shortcut rows are indented; the key chord is white while its description is dimmer.
        let item_x = body.x + HELP_ITEM_INDENT as u16;
        let shortcut_y = (body.y..body.y + body.height)
            .find(|&y| buf[(item_x, y)].symbol() == "C" && row_text(&buf, y, 80).contains("Ctrl+b"))
            .expect("shortcut row");
        assert_eq!(buf[(body.x, shortcut_y)].symbol(), " ");
        assert_eq!(buf[(body.x + 1, shortcut_y)].symbol(), " ");
        assert_eq!(buf[(item_x, shortcut_y)].fg, theme.dialog_fg);
        assert!(buf[(item_x, shortcut_y)].modifier.contains(Modifier::BOLD));
        assert!(
            (item_x..body.x + body.width).any(|x| buf[(x, shortcut_y)].fg == theme.dialog_dim),
            "shortcut description uses the dimmer text tone"
        );
        let close = layout.close.expect("close button");
        let close_row = row_text(&buf, close.y, 80);
        assert!(close_row.contains("Close"), "close row: {close_row:?}");
        let hint_row = row_text(&buf, layout.hint.y, 80);
        assert!(hint_row.contains("Scroll"), "help hint: {hint_row:?}");
        assert!(hint_row.contains("Switch tab"), "help hint: {hint_row:?}");
        assert!(hint_row.contains("Close"), "help hint: {hint_row:?}");

        // The General tab fits on 80x24 without scrolling; the Panes tab overflows and draws
        // the scrollbar in its rightmost body column with a border-colored thumb.
        let (_, general_max) = help_scroll_limits(Lang::En, &layout, 0);
        assert_eq!(general_max, 0, "the first tab fits on 80x24");
        help.tab = 3;
        let panes_dialog = DialogState::Help(help.clone());
        let panes_layout = dialog_layout(&panes_dialog, Lang::En, screen);
        let (_, max_scroll) = help_scroll_limits(Lang::En, &panes_layout, 3);
        assert!(max_scroll > 0);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &panes_dialog,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let panes_body = panes_layout.help.expect("help body");
        let gap_y = panes_layout.separator.expect("footer separator").y - 1;
        let gap_is_blank = |buf: &Buffer| {
            (panes_body.x..panes_body.right()).all(|x| buf[(x, gap_y)].symbol() == " ")
        };
        assert!(gap_is_blank(&buf));
        let track_glyph = crate::client::scrollbar::SCROLLBAR_TRACK_GLYPH;
        let track_x = panes_body.x + panes_body.width - 1;
        let scrollbar_rows = panes_body.y..panes_body.y + panes_body.height;
        assert!(
            scrollbar_rows
                .clone()
                .all(|y| buf[(track_x, y)].symbol() == track_glyph),
            "help scrollbar track missing"
        );
        assert!(
            scrollbar_rows
                .clone()
                .any(|y| buf[(track_x, y)].fg == theme.dialog_border),
            "help scrollbar thumb must use the border color"
        );
        assert!(
            scrollbar_rows
                .clone()
                .any(|y| buf[(track_x, y)].fg == crate::theme::dim_color(theme.dialog_border)),
            "help scrollbar track must be dimmed"
        );

        // Scrolling to the end reaches the second section of the Panes tab.
        help.scroll = max_scroll;
        let scrolled = DialogState::Help(help);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &scrolled,
            Lang::En,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let last_row = row_text(&buf, panes_body.y + panes_body.height - 1, 80);
        assert!(gap_is_blank(&buf));
        assert!(
            last_row.contains("Minimize floating"),
            "last Panes row: {last_row:?}"
        );
        let all_body: String = (0..panes_body.height)
            .map(|offset| row_text(&buf, panes_body.y + offset, 80))
            .collect();
        assert!(
            all_body.contains("Floating panes"),
            "scrolled help: {all_body:?}"
        );

        // Russian help localizes the title, tabs, section heading and close button.
        let ru_dialog = DialogState::Help(HelpDialog::new("Ctrl+b"));
        let ru_layout = dialog_layout(&ru_dialog, Lang::Ru, screen);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(
            &mut buf,
            &ru_dialog,
            Lang::Ru,
            screen,
            &theme,
            None,
            block_cursor(),
        );
        let title_row = row_text(&buf, ru_layout.rect.y, 80);
        assert!(
            title_row.contains(i18n::t(Lang::Ru, "help.title")),
            "{title_row:?}"
        );
        let tab_row = row_text(&buf, ru_layout.help_tabs[0].y, 80);
        assert!(
            tab_row.contains(i18n::t(Lang::Ru, "help.tab.general")),
            "RU tab bar: {tab_row:?}"
        );
        let first_body = row_text(&buf, ru_layout.help.expect("body").y, 80);
        assert!(
            first_body.contains(i18n::t(Lang::Ru, "help.section.general")),
            "{first_body:?}"
        );
        let close = ru_layout.close.expect("close");
        assert!(row_text(&buf, close.y, 80).contains(i18n::t(Lang::Ru, "dialog.button.close")));
    }

    #[test]
    fn settings_description_renders_above_footer_for_active_field_and_language() {
        use crate::client::settings::{FIELD_COUNT, FIELD_ON_CLOSE};

        let screen = (90, 24);
        let theme = theme();
        let mut form = SettingsForm::from_config(&Config::default());
        let render_texts = |form: &SettingsForm, lang: Lang| {
            let dialog = DialogState::Settings(form.clone());
            let layout = dialog_layout(&dialog, lang, screen);
            let description = layout.description.expect("description block");
            let separator = layout.separator.expect("footer separator");
            assert_eq!(
                separators_to_description_gap(description, separator),
                0,
                "description sits directly above the footer separator"
            );
            let mut buf = Buffer::empty(Rect::new(0, 0, 90, 24));
            draw_dialog(
                &mut buf,
                &dialog,
                lang,
                screen,
                &theme,
                None,
                block_cursor(),
            );
            let rendered: String = (0..description.height)
                .map(|offset| row_text(&buf, description.y + offset, 90))
                .collect();
            assert_eq!(
                buf[(description.x, description.y)].bg,
                Color::Reset,
                "description is drawn on a transparent dialog background"
            );
            assert_eq!(
                buf[(description.x, description.y)].fg,
                theme.dialog_dim,
                "description uses the dimmer dialog text tone"
            );
            (rendered, layout)
        };

        // The active field's description is always visible at the bottom of the dialog.
        let (rendered, layout) = render_texts(&form, Lang::En);
        assert!(
            rendered.contains("Interface language") && rendered.contains("applied after saving"),
            "default description: {rendered:?}"
        );
        assert!(layout.description.expect("description").y > layout.save.y.saturating_sub(8));

        // Changing the active field (not hover) switches the description text.
        form.active_field = FIELD_ON_CLOSE;
        form.set_hovered_field(Some(0), FIELD_COUNT);
        let (rendered, _) = render_texts(&form, Lang::En);
        assert!(
            rendered.contains("What happens to the server")
                && rendered.contains("stops the server"),
            "active On close description: {rendered:?}"
        );
        assert!(
            !rendered.contains("Interface language"),
            "hover must not replace the active field description: {rendered:?}"
        );

        // Russian descriptions wrap and stay above the footer too.
        let (rendered, _) = render_texts(&form, Lang::Ru);
        assert!(
            rendered.contains("Отсоединить") && rendered.contains("Завершить сервер"),
            "ru description: {rendered:?}"
        );
    }

    fn separators_to_description_gap(description: Rect, separator: Rect) -> u16 {
        separator
            .y
            .saturating_sub(description.y + description.height)
    }
}
