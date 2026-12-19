//! Overlay rendering: toasts, context menus and modal dialogs, plus buffer helpers shared with
//! the chrome renderer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::config::Lang;
use crate::i18n;
use crate::layout::truncate_to_width;
use crate::protocol::ToastLevel;

use super::app::{MAX_TOASTS, ToastEntry};
use super::dialogs::{DialogLayout, DialogState, SETTINGS_LABEL_WIDTH, TextInput, dialog_layout};
use super::menu::MenuState;
use super::settings::{SettingsForm, SettingsValue, label_key};

pub const DIALOG_BG: Color = Color::Rgb(0x1F, 0x24, 0x2C);
pub const MENU_BG: Color = Color::Rgb(0x26, 0x2B, 0x33);
pub const MENU_BORDER: Color = Color::Rgb(0x80, 0x88, 0x94);
pub const MENU_HIGHLIGHT_BG: Color = Color::Rgb(0x2F, 0x5F, 0x8F);
pub const DIALOG_ERROR_FG: Color = Color::Rgb(0xFF, 0x7B, 0x72);
pub const DIALOG_DIM_FG: Color = Color::Rgb(0x90, 0x98, 0xA4);
pub const FIELD_BG: Color = Color::Rgb(0x28, 0x2D, 0x35);
pub const FIELD_ACTIVE_BG: Color = Color::Rgb(0x2B, 0x3B, 0x52);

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

/// Draws a box border inside `rect` (single or double line).
pub fn draw_box(buf: &mut Buffer, rect: Rect, style: Style, double: bool) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let (tl, tr, bl, br, h, v) = if double {
        ("╔", "╗", "╚", "╝", "═", "║")
    } else {
        ("┌", "┐", "└", "┘", "─", "│")
    };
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

/// One visible toast: index into the client's toast list and its screen rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastHit {
    pub index: usize,
    pub rect: Rect,
}

/// Computes the bottom-right rectangles of the newest toasts (newest at the bottom).
///
/// Shared by rendering and click hit-testing so both always agree.
pub fn toast_layout(area: Rect, toasts: &[ToastEntry]) -> Vec<ToastHit> {
    let mut hits = Vec::new();
    if area.width == 0 || area.height == 0 {
        return hits;
    }
    for (offset, (index, entry)) in toasts.iter().enumerate().rev().take(MAX_TOASTS).enumerate() {
        if offset >= usize::from(area.height) {
            break;
        }
        let text = format!(" {} ", entry.toast.message);
        let width = crate::layout::display_width(&text).min(usize::from(area.width)) as u16;
        if width == 0 {
            continue;
        }
        let x = area.x.saturating_add(area.width).saturating_sub(width);
        let y = area
            .y
            .saturating_add(area.height)
            .saturating_sub(1)
            .saturating_sub(offset as u16);
        hits.push(ToastHit {
            index,
            rect: Rect::new(x, y, width, 1),
        });
    }
    hits
}

/// Style of a toast depending on its severity.
pub fn toast_style(level: ToastLevel) -> Style {
    match level {
        ToastLevel::Info => Style::default()
            .fg(Color::Rgb(240, 240, 240))
            .bg(Color::Rgb(60, 70, 90)),
        ToastLevel::Warn => Style::default()
            .fg(Color::Rgb(0, 0, 0))
            .bg(Color::Rgb(230, 180, 40)),
        ToastLevel::Error => Style::default()
            .fg(Color::Rgb(255, 255, 255))
            .bg(Color::Rgb(190, 40, 40)),
    }
}

/// Draws the visible toasts into the bottom-right corner of `area`.
pub fn draw_toasts(buf: &mut Buffer, area: Rect, toasts: &[ToastEntry]) {
    for hit in toast_layout(area, toasts) {
        let Some(entry) = toasts.get(hit.index) else {
            continue;
        };
        let style = toast_style(entry.toast.level);
        let text = format!(" {} ", entry.toast.message);
        let max_width = usize::from(hit.rect.width);
        let clipped = truncate_to_width(&text, max_width);
        fill_rect(buf, hit.rect, style);
        draw_text(buf, hit.rect.x, hit.rect.y, &clipped, max_width, style);
    }
}

// ---------------------------------------------------------------------------------------------
// Menus
// ---------------------------------------------------------------------------------------------

/// Draws an open context menu: opaque background, border, items and the highlighted row.
pub fn draw_menu(buf: &mut Buffer, menu: &MenuState) {
    let base = Style::default()
        .fg(Color::Rgb(0xE0, 0xE0, 0xE0))
        .bg(MENU_BG);
    let border = Style::default().fg(MENU_BORDER).bg(MENU_BG);
    fill_rect(buf, menu.rect, base);
    draw_box(buf, menu.rect, border, false);

    let highlighted = menu.highlighted();
    for (index, item) in menu.items.iter().enumerate() {
        let row = menu.item_rect(index);
        let style = if !item.enabled {
            Style::default()
                .fg(Color::Rgb(0x70, 0x70, 0x70))
                .bg(MENU_BG)
        } else if index == highlighted {
            Style::default()
                .fg(Color::Rgb(0xFF, 0xFF, 0xFF))
                .bg(MENU_HIGHLIGHT_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            base
        };
        fill_rect(buf, row, style);
        let text = format!(" {} ", item.label);
        draw_text(buf, row.x, row.y, &text, usize::from(row.width), style);
    }
}

// ---------------------------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------------------------

/// Draws a modal dialog centered on `screen` (with `accent` used for focus highlights).
pub fn draw_dialog(
    buf: &mut Buffer,
    dialog: &DialogState,
    lang: Lang,
    screen: (u16, u16),
    accent: Color,
) {
    let layout = dialog_layout(dialog, lang, screen);
    let rect = layout.rect;
    let base = Style::default()
        .fg(Color::Rgb(0xE6, 0xE6, 0xE6))
        .bg(DIALOG_BG);
    let border_style = Style::default().fg(accent).bg(DIALOG_BG);

    fill_rect(buf, rect, base);
    draw_box(buf, rect, border_style, true);

    // Title on the top border.
    let title = format!(" {} ", i18n::t(lang, dialog.title_key()));
    let title_width = usize::from(rect.width.saturating_sub(4));
    if title_width > 0 {
        let title = truncate_to_width(&title, title_width);
        let style = Style::default()
            .fg(accent)
            .bg(DIALOG_BG)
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

    let dim = Style::default().fg(DIALOG_DIM_FG).bg(DIALOG_BG);
    let active_label = Style::default()
        .fg(accent)
        .bg(DIALOG_BG)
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
                draw_input(buf, field, &ws.path, ws.active_field == 0, accent);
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
                draw_input(buf, field, &ws.name, ws.active_field == 1, accent);
            }
        }
        DialogState::Rename(rename) => {
            draw_label(
                buf,
                layout.label_title,
                i18n::t(lang, "dialog.field.title"),
                true,
                active_label,
                dim,
            );
            if let Some(field) = layout.field_title {
                draw_input(buf, field, &rename.input, true, accent);
            }
        }
        DialogState::Settings(form) => {
            draw_settings(buf, &layout, form, lang, accent, active_label, dim);
        }
    }

    if let Some(error_rect) = layout.error
        && let Some(error) = dialog.error()
    {
        let style = Style::default().fg(DIALOG_ERROR_FG).bg(DIALOG_BG);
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

    let hint = match dialog {
        DialogState::Settings(_) => settings_hint(lang),
        _ => i18n::t(lang, "dialog.hint").to_string(),
    };
    draw_text(
        buf,
        layout.hint.x,
        layout.hint.y,
        &truncate_to_width(&hint, usize::from(layout.hint.width)),
        usize::from(layout.hint.width),
        dim,
    );

    draw_button(
        buf,
        layout.save,
        &format!("[ {} ]", i18n::t(lang, "dialog.button.save")),
        true,
        accent,
    );
    draw_button(
        buf,
        layout.cancel,
        &format!("[ {} ]", i18n::t(lang, "dialog.button.cancel")),
        false,
        accent,
    );
}

/// Combined settings help line (navigation, toggling, save, cancel).
fn settings_hint(lang: Lang) -> String {
    format!(
        "{} · {} · {} · {}",
        i18n::t(lang, "settings.hint_navigate"),
        i18n::t(lang, "settings.hint_toggle"),
        i18n::t(lang, "settings.hint_save"),
        i18n::t(lang, "settings.hint_cancel"),
    )
}

fn draw_settings(
    buf: &mut Buffer,
    layout: &DialogLayout,
    form: &SettingsForm,
    lang: Lang,
    accent: Color,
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
                .fg(DIALOG_ERROR_FG)
                .bg(DIALOG_BG)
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
            SettingsValue::Text(input) => draw_input(buf, value_rect, input, active, accent),
            _ => draw_toggle(buf, value_rect, value, lang, active, accent),
        }
    }
}

/// Draws a toggle value (`◀ Yes ▶`) in a field-like box.
fn draw_toggle(
    buf: &mut Buffer,
    rect: Rect,
    value: &SettingsValue,
    lang: Lang,
    active: bool,
    accent: Color,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active { FIELD_ACTIVE_BG } else { FIELD_BG };
    let base = Style::default()
        .fg(Color::Rgb(0xF0, 0xF0, 0xF0))
        .bg(field_bg);
    fill_rect(buf, rect, base);
    let max_width = usize::from(rect.width.saturating_sub(2));
    if max_width == 0 {
        return;
    }
    let label = value.display_label(lang).unwrap_or_default();
    let text = format!("◀ {label} ▶");
    let style = if active {
        Style::default()
            .fg(accent)
            .bg(field_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        base
    };
    let clipped = truncate_to_width(&text, max_width);
    draw_text(
        buf,
        rect.x.saturating_add(1),
        rect.y,
        &clipped,
        max_width,
        style,
    );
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

fn draw_button(buf: &mut Buffer, rect: Rect, label: &str, primary: bool, accent: Color) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let style = if primary {
        Style::default()
            .fg(Color::Rgb(0xFF, 0xFF, 0xFF))
            .bg(MENU_HIGHLIGHT_BG)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(accent).bg(FIELD_BG)
    };
    fill_rect(buf, rect, style);
    let max_width = usize::from(rect.width);
    draw_text(buf, rect.x, rect.y, label, max_width, style);
}

/// Draws a single-line text input field with its cursor when focused.
fn draw_input(buf: &mut Buffer, rect: Rect, input: &TextInput, active: bool, accent: Color) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let field_bg = if active { FIELD_ACTIVE_BG } else { FIELD_BG };
    let base = Style::default()
        .fg(Color::Rgb(0xF0, 0xF0, 0xF0))
        .bg(field_bg);
    fill_rect(buf, rect, base);
    let pad_x = rect.x.saturating_add(1);
    let pad_w = rect.width.saturating_sub(2);
    if pad_w == 0 {
        return;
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
    let cursor_style = Style::default().fg(field_bg).bg(accent);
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
        put_cell(buf, x, rect.y, " ", cursor_style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::dialogs::{NewWorkspaceDialog, RenameDialog, RenameTarget};
    use crate::client::menu::{MenuContext, MenuKind, MenuState, build_menu};
    use crate::protocol::Toast;
    use std::time::{Duration, Instant};

    fn cell_style(buf: &Buffer, x: u16, y: u16) -> Style {
        let cell = &buf[(x, y)];
        Style::default()
            .fg(cell.fg)
            .bg(cell.bg)
            .add_modifier(cell.modifier)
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
        draw_box(&mut buf, Rect::new(0, 0, 4, 3), Style::default(), false);
        assert_eq!(&row_text(&buf, 0, 4), "┌──┐");
        assert_eq!(&row_text(&buf, 1, 4), "│  │");
        assert_eq!(&row_text(&buf, 2, 4), "└──┘");

        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
        draw_box(&mut buf, Rect::new(0, 0, 4, 1), Style::default(), true);
        assert_eq!(row_text(&buf, 0, 4), "════");

        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 3));
        draw_box(&mut buf, Rect::new(0, 0, 1, 3), Style::default(), false);
        assert_eq!(row_text(&buf, 0, 1), "│");
        assert_eq!(row_text(&buf, 2, 1), "│");

        // Drawing outside the buffer does not panic.
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 2));
        draw_box(&mut buf, Rect::new(10, 10, 5, 5), Style::default(), false);
    }

    #[test]
    fn toast_layout_stacks_newest_at_the_bottom() {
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
        let area = Rect::new(0, 0, 20, 4);
        let hits = toast_layout(area, &toasts);
        assert_eq!(hits.len(), MAX_TOASTS);
        // Newest (index 5) on the bottom row, oldest visible (index 2) on top row.
        assert_eq!(hits[0].index, 5);
        assert_eq!(hits[0].rect, Rect::new(20 - 4, 3, 4, 1));
        assert_eq!(hits[1].index, 4);
        assert_eq!(hits[1].rect.y, 2);
        assert_eq!(hits[3].index, 2);
        assert_eq!(hits[3].rect.y, 0);
    }

    #[test]
    fn toast_layout_clips_wide_messages_and_short_screens() {
        let now = Instant::now();
        let toasts = vec![ToastEntry {
            toast: Toast {
                level: ToastLevel::Warn,
                message: "a very long warning message".to_string(),
            },
            expires_at: now + Duration::from_secs(10),
        }];
        let hits = toast_layout(Rect::new(0, 0, 10, 2), &toasts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rect, Rect::new(0, 1, 10, 1));

        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        draw_toasts(&mut buf, Rect::new(0, 0, 10, 2), &toasts);
        let row = row_text(&buf, 1, 10);
        assert!(row.ends_with('…'), "truncated toast: {row:?}");
        assert_eq!(
            buf[(1, 1)].bg,
            toast_style(ToastLevel::Warn).bg.unwrap_or(Color::Reset)
        );

        // Zero-height screen: nothing is drawn or reported.
        assert!(toast_layout(Rect::new(0, 0, 10, 0), &toasts).is_empty());
    }

    #[test]
    fn menu_renders_highlighted_item_and_border() {
        let items = build_menu(
            &MenuKind::PaneBorder { pane: 3 },
            Lang::En,
            &MenuContext::default(),
        );
        let rect = Rect::new(2, 1, 20, 7);
        let mut menu = MenuState::new(MenuKind::PaneBorder { pane: 3 }, items, rect);
        menu.selected = 1;
        let mut buf = Buffer::empty(Rect::new(0, 0, 26, 10));
        draw_menu(&mut buf, &menu);

        assert_eq!(buf[(2, 1)].symbol(), "┌");
        assert_eq!(buf[(21, 1)].symbol(), "┐");
        assert_eq!(buf[(2, 7)].symbol(), "└");
        assert_eq!(buf[(21, 7)].symbol(), "┘");
        let first = row_text(&buf, 2, 22);
        assert!(first.contains("Split right"), "row: {first:?}");
        let second = row_text(&buf, 3, 22);
        assert!(second.contains("Split down"), "row: {second:?}");
        let third = row_text(&buf, 4, 22);
        assert!(third.contains("Make floating"), "row: {third:?}");
        // Selected row has the highlight background.
        assert_eq!(cell_style(&buf, 4, 3).bg, Some(MENU_HIGHLIGHT_BG));
        let last = row_text(&buf, 6, 22);
        assert!(last.contains("Close pane"), "row: {last:?}");
        // Everything outside the menu stays untouched.
        assert_eq!(buf[(0, 0)].symbol(), " ");

        // Drawing partially off-screen is clipped safely.
        let mut small = Buffer::empty(Rect::new(0, 0, 10, 4));
        draw_menu(&mut small, &menu);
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
        draw_dialog(
            &mut buf,
            &dialog,
            Lang::En,
            screen,
            Color::Rgb(0x00, 0xCD, 0xCD),
        );

        let r = layout.rect;
        let title_row = row_text(&buf, r.y, r.x + r.width);
        assert!(
            title_row.contains("New workspace"),
            "title row: {title_row:?}"
        );
        assert_eq!(buf[(r.x, r.y)].symbol(), "╔");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "╗");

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
        assert!(save_row.contains("[ Save ]"), "save row: {save_row:?}");
        assert!(save_row.contains("[ Cancel ]"), "save row: {save_row:?}");

        // Active field cursor is drawn with the accent background.
        let field = layout.field_path.expect("field");
        let cursor_x = field.x + 1 + "/work/proj".len() as u16;
        let cursor = &buf[(cursor_x, field.y)];
        assert_eq!(cursor.bg, Color::Rgb(0x00, 0xCD, 0xCD));
        // The inactive field has the normal field background.
        let name_field = layout.field_name.expect("field");
        assert_eq!(buf[(name_field.x + 1, name_field.y)].bg, FIELD_BG);
    }

    #[test]
    fn rename_dialog_renders_title_and_prefilled_text() {
        let dialog = DialogState::Rename(RenameDialog {
            target: RenameTarget::Pane(7),
            input: TextInput::new("editor"),
            error: None,
        });
        let screen = (60, 20);
        let layout = dialog_layout(&dialog, Lang::Ru, screen);
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 20));
        draw_dialog(&mut buf, &dialog, Lang::Ru, screen, Color::Cyan);
        let title = row_text(&buf, layout.rect.y, 60);
        assert!(title.contains("Переименовать панель"), "title: {title:?}");
        let field = layout.field_title.expect("field");
        let row = row_text(&buf, field.y, 60);
        assert!(row.contains("editor"), "field row: {row:?}");
        let buttons = row_text(&buf, layout.save.y, 60);
        assert!(buttons.contains("Сохранить"), "buttons: {buttons:?}");
        assert!(buttons.contains("Отмена"), "buttons: {buttons:?}");
        // No error row when there is no error.
        assert!(layout.error.is_none());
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
            error: None,
        });
        let screen = (80, 24);
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let field = layout.field_title.expect("field");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(&mut buf, &dialog, Lang::En, screen, Color::Cyan);
        let row = row_text(&buf, field.y, 80);
        // Cursor after '0' -> the beginning of the string is visible.
        assert!(row.contains("0"), "row: {row:?}");
        // The cursor cell sits right after the first character.
        assert_eq!(buf[(field.x + 1 + 1, field.y)].bg, Color::Cyan);

        // Continue typing to push the cursor past the field width.
        let mut long = TextInput::new("x".repeat(200));
        long.home();
        let dialog = DialogState::Rename(RenameDialog {
            target: RenameTarget::Tab(1),
            input: long,
            error: None,
        });
        let layout = dialog_layout(&dialog, Lang::En, screen);
        let field = layout.field_title.expect("field");
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
        draw_dialog(&mut buf, &dialog, Lang::En, screen, Color::Cyan);
        let row = row_text(&buf, field.y, 80);
        assert!(row.contains("xxxx"), "long input row: {row:?}");
    }
}
