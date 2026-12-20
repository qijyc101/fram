//! Overlay rendering: toasts, context menus and modal dialogs, plus buffer helpers shared with
//! the chrome renderer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::config::Lang;
use crate::i18n;
use crate::layout::{display_width, truncate_to_width};
use crate::protocol::ToastLevel;
use crate::theme::Theme;

use super::app::{MAX_TOASTS, ToastEntry};
use super::dialogs::{
    DialogLayout, DialogState, SETTINGS_LABEL_WIDTH, SelectPopupLayout, TextInput, dialog_layout,
    select_popup_layout,
};
use super::hints::{Hint, HintContext, hints_for};
use super::menu::{LABEL_HINT_GAP, MenuEntry, MenuState};
use super::settings::{SettingsForm, SettingsValue, label_key};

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

/// Draws a single-line rounded box border inside `rect` (`╭─╮ │ ╰─╯`).
pub fn draw_box(buf: &mut Buffer, rect: Rect, style: Style) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let (tl, tr, bl, br, h, v) = ("╭", "╮", "╰", "╯", "─", "│");
    let right = rect.x.saturating_add(rect.width - 1);
    let bottom = rect.y.saturating_add(rect.height - 1);

    if rect.height == 1 {
        for x in rect.x..=right {
            put_cell(buf, x, rect.y, h, style);
        }
        return;
    }
    if rect.width == 1 {
        for y in rect.y..=bottom {
            put_cell(buf, rect.x, y, v, style);
        }
        return;
    }

    for x in rect.x..=right {
        let (top, bottom_sym) = if x == rect.x {
            (tl, bl)
        } else if x == right {
            (tr, br)
        } else {
            (h, h)
        };
        put_cell(buf, x, rect.y, top, style);
        put_cell(buf, x, bottom, bottom_sym, style);
    }
    for y in rect.y.saturating_add(1)..bottom {
        put_cell(buf, rect.x, y, v, style);
        put_cell(buf, right, y, v, style);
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

/// Greedily wraps `text` into lines of at most `max_width` display cells.
///
/// Wide characters count as two cells; spaces at wrapped line starts are dropped.
fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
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
        draw_box(buf, rect, border);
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

/// Draws an open context menu: transparent background, rounded border with an embedded title,
/// items, semantic separators, right-aligned shortcut hints and the highlighted row.
pub fn draw_menu(buf: &mut Buffer, menu: &MenuState, theme: &Theme) {
    let base = Style::default().fg(theme.menu_fg).bg(theme.background);
    let border = Style::default().fg(theme.menu_border).bg(theme.background);
    let rect = menu.rect;
    fill_rect(buf, rect, base);
    draw_box(buf, rect, border);
    if rect.width == 0 || rect.height == 0 {
        return;
    }

    // Title embedded in the top border: `╭─ Title ────╮`.
    let title_width = usize::from(rect.width.saturating_sub(2));
    if title_width > 0 && !menu.title.is_empty() {
        let title = format!("─ {} ", menu.title);
        let clipped = truncate_to_width(&title, title_width);
        let title_style = Style::default()
            .fg(theme.menu_title)
            .bg(theme.background)
            .add_modifier(Modifier::BOLD);
        draw_text(
            buf,
            rect.x.saturating_add(1),
            rect.y,
            &clipped,
            title_width,
            title_style,
        );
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
                let (style, hint_style) = if !item.enabled {
                    let disabled = Style::default()
                        .fg(theme.menu_disabled)
                        .bg(theme.background);
                    (disabled, disabled)
                } else if index == highlighted {
                    let selected = Style::default()
                        .fg(theme.menu_selected_fg)
                        .bg(theme.menu_selected_bg)
                        .add_modifier(Modifier::BOLD);
                    (selected, selected)
                } else {
                    let hint = Style::default().fg(theme.menu_hint).bg(theme.background);
                    (base, hint)
                };
                fill_rect(buf, row, style);

                let label_x = rect.x.saturating_add(2);
                let hint_info = item.hint.as_ref().map(|hint| {
                    let hint_width = display_width(hint);
                    let hint_x = rect
                        .x
                        .saturating_add(rect.width)
                        .saturating_sub(2)
                        .saturating_sub(u16::try_from(hint_width).unwrap_or(u16::MAX));
                    (hint, hint_width, hint_x)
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
                    let hint_room = usize::from(rect.width);
                    let clipped = truncate_to_width(hint, hint_width.min(hint_room));
                    let draw_width = hint_width.min(hint_room);
                    draw_text(buf, hint_x, row.y, &clipped, draw_width, hint_style);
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
pub fn draw_dialog(
    buf: &mut Buffer,
    dialog: &DialogState,
    lang: Lang,
    screen: (u16, u16),
    theme: &Theme,
    pointer: Option<(u16, u16)>,
) {
    let layout = dialog_layout(dialog, lang, screen);
    let rect = layout.rect;
    let base = Style::default().fg(theme.dialog_fg).bg(theme.background);
    let border_style = Style::default()
        .fg(theme.dialog_border)
        .bg(theme.background);

    fill_rect(buf, rect, base);
    draw_box(buf, rect, border_style);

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
                draw_input(buf, field, &ws.path, ws.active_field == 0, theme, "");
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
                draw_input(buf, field, &ws.name, ws.active_field == 1, theme, "");
            }
        }
        DialogState::Rename(rename) => {
            if let Some(field) = layout.field_title {
                draw_input(buf, field, &rename.input, true, theme, &rename.placeholder);
            }
        }
        DialogState::Settings(form) => {
            draw_settings(buf, &layout, form, lang, theme, active_label, dim);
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

    // Contextual hints are drawn outside the dialog, directly below its bottom border.
    let hint_context = match dialog {
        DialogState::Settings(form) if form.open_select.is_some() => HintContext::SettingsDropdown,
        DialogState::Settings(_) => HintContext::Settings,
        _ => HintContext::Dialog,
    };
    draw_hint_line(buf, layout.hint, &hints_for(hint_context, lang, ""), theme);

    // The open dropdown paints over everything drawn so far (including border, buttons and hints).
    if let DialogState::Settings(form) = dialog
        && let Some(popup) = select_popup_layout(form, &layout, lang, screen)
    {
        draw_select_popup(buf, form, &popup, lang, theme);
    }
}

/// Draws one contextual hint line into `rect` using the dim hint-bar tokens.
pub fn draw_hint_line(buf: &mut Buffer, rect: Rect, hints: &[Hint], theme: &Theme) {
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
    let mut x = rect.x;
    let end = rect.x.saturating_add(rect.width);
    for (index, hint) in hints.iter().enumerate() {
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
        let label_style = if error_field == Some(index) {
            Style::default()
                .fg(theme.dialog_error)
                .bg(theme.background)
                .add_modifier(Modifier::BOLD)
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
            SettingsValue::Text(input) => draw_input(buf, value_rect, input, active, theme, ""),
            _ => draw_select_closed(
                buf,
                value_rect,
                value,
                lang,
                active,
                form.open_select == Some(index),
                theme,
            ),
        }
    }
}

/// Draws a closed select value (`[ Visible value ▾ ]`) in a transparent field-like box.
fn draw_select_closed(
    buf: &mut Buffer,
    rect: Rect,
    value: &SettingsValue,
    lang: Lang,
    active: bool,
    open: bool,
    theme: &Theme,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active {
        theme.dialog_field_active_bg
    } else {
        theme.dialog_field_bg
    };
    let base = Style::default().fg(theme.dialog_field_fg).bg(field_bg);
    fill_rect(buf, rect, base);
    let inner_width = rect.width.saturating_sub(2);
    if inner_width == 0 {
        return;
    }
    let label = value.display_label(lang).unwrap_or_default();
    let indicator = if open { "▴" } else { "▾" };
    // Reserve space for the brackets, the space before the indicator and the indicator itself.
    let chrome = 5u16; // "[ " + " " + indicator + " ]"
    let label_width = usize::from(inner_width.saturating_sub(chrome));
    let clipped_label = truncate_to_width(&label, label_width);
    let text = format!("[ {clipped_label} {indicator} ]");
    let style = if active {
        Style::default()
            .fg(theme.text_accent)
            .bg(field_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        base
    };
    draw_text(
        buf,
        rect.x.saturating_add(1),
        rect.y,
        &truncate_to_width(&text, usize::from(inner_width)),
        usize::from(inner_width),
        style,
    );
}

/// Draws the open dropdown popup: cleared transparent background, rounded border, one option per
/// row with 1-cell padding, a `✓` marker on the current value and a distinct highlight.
fn draw_select_popup(
    buf: &mut Buffer,
    form: &SettingsForm,
    popup: &SelectPopupLayout,
    lang: Lang,
    theme: &Theme,
) {
    let rect = popup.rect;
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.select_fg).bg(theme.select_bg);
    let border = Style::default().fg(theme.select_border).bg(theme.select_bg);
    fill_rect(buf, rect, base);
    draw_box(buf, rect, border);

    let Some(field) = form.open_select else {
        return;
    };
    let Some(value) = form.fields.get(field) else {
        return;
    };
    let labels = value.option_labels(lang);
    let current = value.option_index();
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
        let label_x = row.x.saturating_add(3);
        let label_width = usize::from(row.width.saturating_sub(4));
        if label_width > 0 {
            let clipped = truncate_to_width(label, label_width);
            draw_text(buf, label_x, row.y, &clipped, label_width, style);
        }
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
/// When the input is empty, `placeholder` is drawn inline with the dim text token; the cursor
/// stays visible over the first placeholder cell.
fn draw_input(
    buf: &mut Buffer,
    rect: Rect,
    input: &TextInput,
    active: bool,
    theme: &Theme,
    placeholder: &str,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active {
        theme.dialog_field_active_bg
    } else {
        theme.dialog_field_bg
    };
    let base = Style::default()
        .fg(if active {
            theme.dialog_field_active_fg
        } else {
            theme.dialog_field_fg
        })
        .bg(field_bg);
    fill_rect(buf, rect, base);
    let pad_x = rect.x.saturating_add(1);
    let pad_w = rect.width.saturating_sub(2);
    if pad_w == 0 {
        return;
    }
    let placeholder_shown = input.value.is_empty() && !placeholder.is_empty();
    if placeholder_shown {
        let clipped = truncate_to_width(placeholder, usize::from(pad_w));
        let placeholder_style = Style::default().fg(theme.text_dim).bg(field_bg);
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

    // Group characters into display cells; zero-width characters attach to the previous cell.
    let mut glyphs: Vec<(String, usize, usize)> = Vec::new(); // (symbol, width, byte start)
    for (byte_index, ch) in input.value.char_indices() {
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width == 0 {
            if let Some(last) = glyphs.last_mut() {
                last.0.push(ch);
            }
            continue;
        }
        let mut tmp = [0u8; 4];
        glyphs.push((ch.encode_utf8(&mut tmp).to_string(), width, byte_index));
    }
    let cursor_cell = glyphs
        .iter()
        .position(|(_, _, start)| *start >= cursor)
        .unwrap_or(glyphs.len());

    let avail = usize::from(pad_w);
    let mut start = 0usize;
    loop {
        let width_before: usize = glyphs[start..cursor_cell.min(glyphs.len())]
            .iter()
            .map(|(_, width, _)| *width)
            .sum();
        if start >= cursor_cell || width_before.saturating_add(1) <= avail {
            break;
        }
        start += 1;
    }

    let end_x = pad_x.saturating_add(pad_w);
    let cursor_style = Style::default()
        .fg(theme.dialog_field_active_fg)
        .bg(field_bg)
        .add_modifier(Modifier::REVERSED);
    let mut x = pad_x;
    for (index, (symbol, width, _)) in glyphs.iter().enumerate().skip(start) {
        if x >= end_x {
            break;
        }
        if active && index == cursor_cell {
            put_cell(buf, x, rect.y, " ", cursor_style);
            x = x.saturating_add(1);
            if x >= end_x {
                break;
            }
        }
        let Ok(width) = u16::try_from(*width) else {
            continue;
        };
        if x.saturating_add(width) > end_x {
            put_cell(buf, x, rect.y, " ", base);
            x = x.saturating_add(1);
            continue;
        }
        draw_text(buf, x, rect.y, symbol, usize::from(width), base);
        x = x.saturating_add(width);
    }
    if active && cursor_cell >= glyphs.len() && x < end_x {
        if placeholder_shown {
            // Keep the placeholder glyph readable and mark the cursor cell as reversed.
            if let Some(cell) = buf.cell_mut((x, rect.y)) {
                cell.modifier.insert(Modifier::REVERSED);
            }
        } else {
            put_cell(buf, x, rect.y, " ", cursor_style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::dialogs::{NewWorkspaceDialog, RenameDialog, RenameTarget};
    use crate::client::menu::{MenuContext, MenuEntry, MenuKind, MenuState, build_menu, menu_size};
    use crate::client::settings::{FIELD_CURSOR_STYLE, FIELD_TEXT_COLOR};
    use crate::config::Config;
    use crate::protocol::Toast;
    use crate::theme::DEFAULT_THEME;
    use ratatui::style::Color;
    use std::time::{Duration, Instant};

    fn theme() -> Theme {
        DEFAULT_THEME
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
        draw_box(&mut buf, Rect::new(0, 0, 4, 3), Style::default());
        assert_eq!(&row_text(&buf, 0, 4), "╭──╮");
        assert_eq!(&row_text(&buf, 1, 4), "│  │");
        assert_eq!(&row_text(&buf, 2, 4), "╰──╯");

        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
        draw_box(&mut buf, Rect::new(0, 0, 4, 1), Style::default());
        assert_eq!(row_text(&buf, 0, 4), "────");

        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 3));
        draw_box(&mut buf, Rect::new(0, 0, 1, 3), Style::default());
        assert_eq!(row_text(&buf, 0, 1), "│");
        assert_eq!(row_text(&buf, 2, 1), "│");

        // Drawing outside the buffer does not panic.
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 2));
        draw_box(&mut buf, Rect::new(10, 10, 5, 5), Style::default());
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
        let ctx = MenuContext::default();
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
        // Selected row (entry 1): bold highlighted text on a transparent background.
        let split_down = row_text_of(rect.y + 2);
        assert!(split_down.contains("Split down"), "row: {split_down:?}");
        assert!(split_down.contains("Ctrl+b \""), "hint: {split_down:?}");
        assert_eq!(
            buf[(rect.x + 2, rect.y + 2)].fg,
            theme.menu_selected_fg,
            "selected row uses the selected foreground"
        );
        assert!(
            buf[(rect.x + 2, rect.y + 2)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert_eq!(
            buf[(rect.x + 1, rect.y + 2)].bg,
            Color::Reset,
            "selected row stays transparent"
        );
        assert_eq!(buf[(rect.x + rect.width - 2, rect.y + 2)].bg, Color::Reset);

        // Hint is right-aligned: last hint cell is rect.x + width - 3 and the cell before the
        // right border is a padding space.
        let hint = "Ctrl+b \"";
        let hint_width = display_width(hint) as u16;
        let hint_x = rect.x + rect.width - 2 - hint_width;
        let rendered: String = (hint_x..hint_x + hint_width)
            .map(|x| buf[(x, rect.y + 2)].symbol().to_string())
            .collect();
        assert_eq!(rendered, hint);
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

        // Last entry is Settings with F2.
        let settings_y = rect.y + 1 + (menu.entries.len() as u16 - 1);
        let settings_row = row_text_of(settings_y);
        assert!(settings_row.contains("Settings"), "row: {settings_row:?}");
        assert!(settings_row.contains("F2"), "hint: {settings_row:?}");

        // Everything outside the menu stays untouched.
        assert_eq!(buf[(0, 0)].symbol(), " ");

        // Drawing partially off-screen is clipped safely.
        let mut small = Buffer::empty(Rect::new(0, 0, 10, 4));
        draw_menu(&mut small, &menu, &theme);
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
                action: crate::client::menu::MenuAction::Detach,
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
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);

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
        draw_dialog(&mut buf, &dialog, Lang::Ru, screen, &theme, None);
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
            draw_dialog(&mut buf, &dialog, lang, screen, &theme, None);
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
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);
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
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);
        let row = row_text(&buf, field.y, 80);
        assert!(row.contains("xxxx"), "long input row: {row:?}");
    }

    #[test]
    fn settings_dialog_renders_closed_selects_and_outside_hints() {
        let dialog = DialogState::Settings(SettingsForm::from_config(&Config::default()));
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let settings = layout.settings.clone().expect("settings layout");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);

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

        // A single blank gap row separates the General and Layout groups.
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
        let hint_row = row_text(&buf, layout.hint.y, 80);
        assert!(hint_row.contains("Open list"), "hint: {hint_row:?}");
        assert!(hint_row.contains("Save / OK"), "hint: {hint_row:?}");
        let key_cell = &buf[(layout.hint.x, layout.hint.y)];
        assert_eq!(key_cell.fg, theme.hint_bar_key_fg);
        assert!(key_cell.modifier.contains(Modifier::BOLD));
        assert!(hint_row.contains("Field"), "hint label: {hint_row:?}");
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
        assert_eq!(popup.rect, Rect::new(40, 4, 13, 4));
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);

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
        assert!(!hint_row.contains("Open list"), "hint: {hint_row:?}");
        assert!(!hint_row.contains("Save / OK"), "hint: {hint_row:?}");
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
        assert_eq!(popup.rect, Rect::new(40, 0, 19, 13));
        assert_eq!(popup.first_visible, 5);
        assert_eq!(popup.visible, 11);
        assert_eq!(popup.option_count, 16);
        assert_eq!(popup.highlighted, 15);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);

        // The popup covers the dialog top border and scrolls to keep option 15 visible.
        assert_eq!(buf[(popup.rect.x, 0)].symbol(), "╭");
        let first = popup.option_rect(0);
        let first_row = row_text(&buf, first.y, popup.rect.x + popup.rect.width);
        assert!(
            first_row.contains("Magenta"),
            "first visible: {first_row:?}"
        );
        assert!(!first_row.contains("Black"), "scrolled out: {first_row:?}");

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
            buf[(highlighted.x + 3, highlighted.y)].fg,
            theme.select_hover_fg
        );
        assert!(
            buf[(highlighted.x + 3, highlighted.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn settings_dropdown_paints_over_buttons_border_and_hint_row() {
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
        assert_eq!(popup.rect, Rect::new(40, 17, 15, 5));
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        let theme = theme();
        draw_dialog(&mut buf, &dialog, Lang::En, screen, &theme, None);

        // The popup covers the footer, buttons, bottom border and the hint row.
        assert!(layout.hint.y >= popup.rect.y);
        let bottom = popup.rect.y + popup.rect.height - 1;
        assert!(layout.hint.y < bottom);
        assert_eq!(buf[(popup.rect.x, bottom)].symbol(), "╰");
        assert_eq!(buf[(popup.rect.x, bottom)].fg, theme.select_border);
        assert_eq!(buf[(popup.rect.x, bottom)].bg, theme.select_bg);
        assert_eq!(buf[(popup.rect.x + 1, bottom)].symbol(), "─");
        // Hint text left of the popup remains visible with hint styling.
        let left_hint = &buf[(layout.hint.x, layout.hint.y)];
        assert_eq!(left_hint.symbol(), "↑");
        assert_eq!(left_hint.fg, theme.hint_bar_key_fg);
        // Under the popup the hint cells were overwritten by popup option text.
        let covered = &buf[(popup.rect.x + 5, layout.hint.y)];
        assert_eq!(covered.bg, theme.select_bg);
        assert_ne!(covered.fg, theme.hint_bar_key_fg);

        // Current value "Block" is checked; highlighted "Underline" is bold hover.
        let first = popup.option_rect(0);
        assert_eq!(buf[(first.x + 1, first.y)].symbol(), "✓");
        let second = popup.option_rect(1);
        let second_row = row_text(&buf, second.y, popup.rect.x + popup.rect.width);
        assert!(second_row.contains("Underline"), "row: {second_row:?}");
        assert_eq!(buf[(second.x + 3, second.y)].fg, theme.select_hover_fg);
        assert!(
            buf[(second.x + 3, second.y)]
                .modifier
                .contains(Modifier::BOLD)
        );
    }
}
