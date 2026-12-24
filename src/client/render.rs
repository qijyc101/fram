//! Top-level frame rendering: workspace sidebar, tab bar, tiled pane frames and content, and
//! overlays (context menu, modal dialogs, toasts).

use ratatui::Frame;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::config::{BorderStyle, Lang};
use crate::i18n;
use crate::layout::{self, Hit};
use crate::model::view::{pane_title_custom, tab_custom_title};
use crate::model::{Edge, PaneId};
use crate::model::{Tab, Workspace};
use crate::protocol::SessionView;
use crate::theme::dim_color;

use super::app::ClientApp;
use super::borders::{DASHED_HORIZONTAL, DASHED_VERTICAL, glyphs as border_glyphs};
use super::cursor::CursorRender;
use super::dialogs::DialogState;
use super::hints::HintContext;
use super::menu::MenuKind;
use super::overlays::{
    clamp_rect_to, draw_box, draw_dialog_with_hint_page, draw_hint_line_page, draw_menu, draw_text,
    draw_toasts, fill_rect, put_cell,
};
use super::terminal_view::render_viewport;

/// Transparent base style used for the whole screen and all chrome surfaces.
pub fn base_style() -> Style {
    Style::default()
}

/// Draws one complete frame.
pub fn draw(frame: &mut Frame, app: &ClientApp) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, base_style());
    if area.width == 0 || area.height == 0 {
        return;
    }

    let chrome_pointer = if app.dialog.is_some() {
        None
    } else {
        app.pointer
    };
    draw_sidebar(buf, area, app);
    draw_tab_bar(buf, area, app, chrome_pointer);
    draw_panes(buf, area, app);
    draw_hint_bar(buf, area, app);
    apply_hover_highlights(buf, app, chrome_pointer);

    if let Some(menu) = &app.menu {
        draw_menu(buf, menu, &app.theme);
    }
    if app.dialog.is_some() {
        // Dim the entire frame behind the modal dialog uniformly; the dialog, its hint line and
        // any open dropdown popup repaint their cells with full theme colors afterwards.
        dim_backdrop(buf, area);
    }
    if let Some(dialog) = &app.dialog {
        let cursor = CursorRender {
            style: app.view.config.cursor_style,
            color: app.theme.cursor,
            blink_on: app.blink_visible,
        };
        let hint_context = match dialog {
            DialogState::Settings(form) if form.open_select.is_some() => {
                HintContext::SettingsDropdown
            }
            DialogState::Settings(_) => HintContext::Settings,
            DialogState::Help(_) => HintContext::Help,
            DialogState::Confirm(_) => HintContext::Confirm,
            _ => HintContext::Dialog,
        };
        let hint_width =
            super::dialogs::dialog_layout(dialog, app.lang(), (area.width, area.height))
                .hint
                .width;
        let hint_page = app.hint_page_for(hint_context, hint_width);
        draw_dialog_with_hint_page(
            buf,
            dialog,
            app.lang(),
            (area.width, area.height),
            &app.theme,
            app.pointer,
            cursor,
            hint_page,
        );
    }
    draw_toasts(buf, area, &app.toasts, &app.theme);
    if let Some(dialog) = &app.dialog {
        super::overlays::draw_dialog_tooltip(
            buf,
            dialog,
            app.lang(),
            (area.width, area.height),
            &app.theme,
        );
    }
}

/// Uniformly dims every cell in `area` behind a modal dialog.
///
/// Explicit RGB, ANSI-named and indexed colors are scaled toward black by the theme's
/// [`crate::theme::MODAL_DIM_NUM`]/[`crate::theme::MODAL_DIM_DEN`] factor, preserving hue;
/// `Color::Reset` stays transparent so the user's terminal background shows through. Every
/// dimmed cell also gets [`Modifier::DIM`] as a uniform fallback for terminal-default colors.
/// Glyphs and other modifiers are untouched.
pub fn dim_backdrop(buf: &mut Buffer, area: Rect) {
    let Some(clipped) = clamp_rect_to(area, buf.area) else {
        return;
    };
    for y in clipped.y..clipped.bottom() {
        for x in clipped.x..clipped.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.fg = dim_color(cell.fg);
                cell.bg = dim_color(cell.bg);
                cell.modifier.insert(Modifier::DIM);
            }
        }
    }
}

fn to_ui(rect: layout::Rect) -> Rect {
    Rect::new(rect.x, rect.y, rect.w, rect.h)
}

/// One-cell workspace session indicator glyph drawn left of the workspace name.
const SIDEBAR_INDICATOR_GLYPH: &str = "●";
/// Display width of the sidebar workspace indicator glyph in cells.
const SIDEBAR_INDICATOR_WIDTH: u16 = 1;
/// Gap cell between the sidebar indicator and the workspace name/path.
const SIDEBAR_INDICATOR_GAP: u16 = 1;
/// Cells reserved at the start of a workspace item for the indicator and gap.
const SIDEBAR_INDICATOR_RESERVED: u16 = SIDEBAR_INDICATOR_WIDTH + SIDEBAR_INDICATOR_GAP;

fn draw_sidebar(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    let sidebar = to_ui(app.view.layout.sidebar);
    let Some(sidebar) = clamp_rect_to(sidebar, area) else {
        return;
    };
    fill_rect(buf, sidebar, base_style());

    for item in &app.view.layout.sidebar_items {
        let Some(ws) = app
            .view
            .state
            .workspaces
            .iter()
            .find(|ws| ws.id == item.workspace)
        else {
            continue;
        };
        let rect = to_ui(item.rect);
        let Some(rect) = clamp_rect_to(rect, sidebar) else {
            continue;
        };
        let active = app.view.state.active_workspace == Some(ws.id);
        let name_style = if active {
            base_style()
                .fg(app.theme.sidebar_active_fg)
                .bg(app.theme.sidebar_active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            base_style()
                .fg(app.theme.sidebar_fg)
                .bg(app.theme.background)
        };
        let available = usize::from(rect.width.saturating_sub(2));
        if available == 0 {
            continue;
        }
        let indicator_x = rect.x.saturating_add(1);
        let running = app.view.running_workspaces.contains(&ws.id);
        let indicator_style = base_style().fg(app.theme.workspace_indicator(
            active,
            running,
            app.workspace_pulse_level,
        ));
        draw_text(
            buf,
            indicator_x,
            rect.y,
            SIDEBAR_INDICATOR_GLYPH,
            usize::from(SIDEBAR_INDICATOR_WIDTH),
            indicator_style,
        );
        let text_x = indicator_x.saturating_add(SIDEBAR_INDICATOR_RESERVED);
        let text_width = available.saturating_sub(usize::from(SIDEBAR_INDICATOR_RESERVED));
        if text_width > 0 {
            let name = layout::truncate_to_width(&ws.name, text_width);
            draw_text(buf, text_x, rect.y, &name, text_width, name_style);

            if item.show_path && rect.height > 1 {
                let path_text = ws.path.display().to_string();
                let path = layout::truncate_to_width(&path_text, text_width);
                let path_style = base_style().fg(app.theme.sidebar_dim);
                draw_text(
                    buf,
                    text_x,
                    rect.y.saturating_add(1),
                    &path,
                    text_width,
                    path_style,
                );
            }
        }
    }
}

fn pointer_in(pointer: Option<(u16, u16)>, rect: layout::Rect) -> bool {
    pointer.is_some_and(|(col, row)| {
        col >= rect.x && col < rect.right() && row >= rect.y && row < rect.bottom()
    })
}

fn draw_tab_bar(buf: &mut Buffer, area: Rect, app: &ClientApp, pointer: Option<(u16, u16)>) {
    let tab_bar = to_ui(app.view.layout.tab_bar);
    let Some(tab_bar) = clamp_rect_to(tab_bar, area) else {
        return;
    };
    fill_rect(buf, tab_bar, base_style());

    // Sidebar toggle: collapse when expanded, expand when collapsed (3x2 hit region, glyph on
    // its top row).
    if let Some(toggle) = app.view.layout.sidebar_toggle {
        let raw = to_ui(toggle);
        if let Some(toggle) = clamp_rect_to(raw, tab_bar) {
            fill_rect(buf, toggle, base_style());
            let fg = if pointer_in(pointer, app.view.layout.sidebar_toggle.unwrap_or_default()) {
                app.theme.sidebar_toggle_hover_fg
            } else {
                app.theme.sidebar_toggle_fg
            };
            let style = base_style().fg(fg).add_modifier(Modifier::BOLD);
            let glyph = if app.view.state.sidebar_collapsed {
                " › "
            } else {
                " ‹ "
            };
            draw_text(
                buf,
                toggle.x,
                toggle.y,
                glyph,
                usize::from(toggle.width),
                style,
            );
        }
    }

    let lang = app.lang();
    if let Some(ws) = app.view.state.active_workspace() {
        for item in &app.view.layout.tab_items {
            let Some(tab) = ws.tabs.iter().find(|tab| tab.id == item.tab) else {
                continue;
            };
            let Some(rect) = clamp_rect_to(to_ui(item.rect), tab_bar) else {
                continue;
            };
            let active = ws.active_tab == Some(tab.id);
            let hovered = pointer_in(pointer, item.rect);
            let (fg, border_fg) = match (active, hovered) {
                (true, true) => (
                    app.theme.tab_active_hover_fg,
                    app.theme.tab_active_hover_border,
                ),
                (true, false) => (app.theme.tab_active_fg, app.theme.tab_active_border),
                (false, true) => (app.theme.tab_hover_fg, app.theme.tab_hover_border),
                (false, false) => (app.theme.tab_inactive_fg, app.theme.tab_inactive_border),
            };
            let close_fg = if pointer_in(pointer, item.close) {
                app.theme.tab_close_hover_fg
            } else {
                app.theme.tab_close_fg
            };
            let title = tab_display_title(&app.view, tab, lang);
            draw_tab_widget(
                buf,
                rect,
                &title,
                fg,
                border_fg,
                close_fg,
                active,
                app.theme.border_style,
            );
        }
    }

    if let Some(add) = app.view.layout.add_tab_button {
        let raw = to_ui(add);
        if let Some(add) = clamp_rect_to(raw, tab_bar) {
            let menu_open = app
                .menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, MenuKind::TabsAdd));
            let fg = if menu_open {
                app.theme.text_accent
            } else if pointer_in(pointer, app.view.layout.add_tab_button.unwrap_or_default()) {
                app.theme.tab_add_hover_fg
            } else {
                app.theme.tab_add_fg
            };
            let style = base_style().fg(fg).add_modifier(Modifier::BOLD);
            fill_rect(buf, add, base_style());
            draw_text(buf, add.x, add.y, " + ", usize::from(add.width), style);
        }
    }
    if let Some(help) = app.view.layout.help_button {
        let raw = to_ui(help);
        if let Some(help) = clamp_rect_to(raw, tab_bar) {
            let fg = if pointer_in(pointer, app.view.layout.help_button.unwrap_or_default()) {
                app.theme.tab_add_hover_fg
            } else {
                app.theme.tab_add_fg
            };
            let style = base_style().fg(fg).add_modifier(Modifier::BOLD);
            fill_rect(buf, help, base_style());
            draw_text(buf, help.x, help.y, " ? ", usize::from(help.width), style);
        }
    }
}

/// Draws one bordered 2-row tab widget: rounded outline, title embedded in the top border and a
/// close `×` near the right end of that same border. All cells keep a transparent background.
#[allow(clippy::too_many_arguments)]
fn draw_tab_widget(
    buf: &mut Buffer,
    rect: Rect,
    title: &str,
    fg: ratatui::style::Color,
    border_fg: ratatui::style::Color,
    close_fg: ratatui::style::Color,
    active: bool,
    border_style: BorderStyle,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    fill_rect(buf, rect, base_style());
    let glyphs = border_glyphs(border_style);
    let border = base_style().fg(border_fg);
    let mut title_style = base_style().fg(fg);
    if active {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    let close_style = base_style().fg(close_fg).add_modifier(Modifier::BOLD);
    let right = rect.x.saturating_add(rect.width - 1);
    let bottom = rect.y.saturating_add(rect.height - 1);

    if rect.height >= 2 {
        for x in rect.x..=right {
            let (top, low) = if x == rect.x {
                (glyphs.top_left, glyphs.bottom_left)
            } else if x == right {
                (glyphs.top_right, glyphs.bottom_right)
            } else {
                (glyphs.horizontal, glyphs.horizontal)
            };
            put_cell(buf, x, rect.y, top, border);
            put_cell(buf, x, bottom, low, border);
        }
    } else {
        for x in rect.x..=right {
            put_cell(buf, x, rect.y, glyphs.horizontal, border);
        }
    }

    if rect.width > layout::TAB_OVERHEAD {
        // Prefix: corner + horizontal border + one space before the title.
        put_cell(buf, rect.x.saturating_add(2), rect.y, " ", border);
        let title_x = rect.x.saturating_add(3);
        let title_width = rect.width.saturating_sub(layout::TAB_OVERHEAD);
        if title_x < right && title_width > 0 {
            let clipped = layout::truncate_to_width(title, usize::from(title_width));
            let clipped_width = u16::try_from(layout::display_width(&clipped))
                .unwrap_or(title_width)
                .min(title_width);
            draw_text(
                buf,
                title_x,
                rect.y,
                &clipped,
                usize::from(title_width),
                title_style,
            );
            // Mandatory layout after the (possibly clipped) title text: a space, at least one
            // border dash, a space before the close glyph, the close glyph, a space and a
            // trailing border dash up to the top-right corner.
            let close_x = rect.x.saturating_add(rect.width.saturating_sub(4));
            if close_x > rect.x.saturating_add(2) && close_x.saturating_add(3) == right {
                let title_end = title_x.saturating_add(clipped_width).min(close_x - 2);
                put_cell(buf, title_end, rect.y, " ", border);
                for x in title_end.saturating_add(1)..=close_x.saturating_sub(2) {
                    put_cell(buf, x, rect.y, glyphs.horizontal, border);
                }
                put_cell(buf, close_x.saturating_sub(1), rect.y, " ", border);
                put_cell(buf, close_x, rect.y, layout::TAB_CLOSE_GLYPH, close_style);
                put_cell(buf, close_x.saturating_add(1), rect.y, " ", border);
                put_cell(
                    buf,
                    close_x.saturating_add(2),
                    rect.y,
                    glyphs.horizontal,
                    border,
                );
            }
        }
    }
}

fn draw_panes(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    let lang = app.lang();
    let focused = app.view.focused;
    let active_tab = app.view.state.active_tab();

    let preview = app.view.layout.dock_preview.as_ref();
    // While a docking preview is active the existing tiled panes are drawn at their simulated
    // post-dock geometry so they visibly reflow exactly as they will after docking; their
    // pre-dock frames are not drawn at all.
    if let Some(preview) = preview {
        for pane in &preview.panes {
            draw_pane(buf, area, app, pane, lang, focused, active_tab);
        }
    } else {
        for pane in app.view.layout.panes.iter().filter(|pane| !pane.floating) {
            draw_pane(buf, area, app, pane, lang, focused, active_tab);
        }
    }
    // The docking preview is an empty dashed frame between the tiled grid and floating panes,
    // so the floating pane being dragged stays visibly on top of its own destination.
    if let Some(preview) = preview {
        draw_dock_preview(buf, area, app, preview.rect);
    }
    // Floating panes sit on top of the tiled grid: clear the outer rect first so frames and
    // terminal cells underneath never bleed through, then draw the frame, title, badge and
    // content in ascending z order. Partially offscreen panes render into a pane-local buffer
    // at their full signed frame and are clipped to the visible workspace slice.
    for pane in app.view.layout.panes.iter().filter(|pane| pane.floating) {
        if let Some(frame) = pane.frame {
            draw_clipped_floating_pane(buf, area, app, pane, frame, lang, focused, active_tab);
            continue;
        }
        let outer = to_ui(pane.outer);
        fill_rect(buf, outer, base_style());
        draw_pane(buf, area, app, pane, lang, focused, active_tab);
    }
}

/// Visible intersection of the layout workspace with `bounds` (screen/buffer area).
fn workspace_clip(snapshot: &layout::LayoutSnapshot, bounds: Rect) -> Option<layout::Rect> {
    snapshot.workspace.intersection(&layout::Rect::new(
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
    ))
}

/// Draws one floating pane whose full signed frame extends outside the workspace.
///
/// The pane is rendered into a pane-local buffer at its unclipped geometry, then only the
/// intersection with the visible workspace is blitted into `buf`. Clipped edges gain no fake
/// border and chrome outside the workspace is never overwritten; a frame with no intersection
/// draws nothing so the tiled background stays visible.
#[allow(clippy::too_many_arguments)]
fn draw_clipped_floating_pane(
    buf: &mut Buffer,
    area: Rect,
    app: &ClientApp,
    pane: &layout::PaneLayout,
    frame: layout::SignedRect,
    lang: Lang,
    focused: Option<PaneId>,
    active_tab: Option<&Tab>,
) {
    if frame.is_empty() {
        return;
    }
    let Some(workspace) = workspace_clip(&app.view.layout, area) else {
        return;
    };
    let Some(visible) = frame.intersection_rect(workspace) else {
        return;
    };

    let local_area = Rect::new(0, 0, frame.w, frame.h);
    let mut local = Buffer::empty(local_area);
    fill_rect(&mut local, local_area, base_style());
    let local_outer = layout::Rect::new(0, 0, frame.w, frame.h);
    let local_pane = layout::PaneLayout {
        outer: local_outer,
        content: local_outer.shrink(layout::BORDER),
        frame: None,
        ..pane.clone()
    };
    draw_pane(
        &mut local,
        local_area,
        app,
        &local_pane,
        lang,
        focused,
        active_tab,
    );

    let Ok(src_x) = u16::try_from(i32::from(visible.x).saturating_sub(frame.x)) else {
        return;
    };
    let Ok(src_y) = u16::try_from(i32::from(visible.y).saturating_sub(frame.y)) else {
        return;
    };
    for dy in 0..visible.h {
        for dx in 0..visible.w {
            let Some(src_pos) = src_x.checked_add(dx).zip(src_y.checked_add(dy)) else {
                continue;
            };
            let Some(src) = local.cell(src_pos) else {
                continue;
            };
            let mut cell = src.clone();
            // A wide glyph cannot be split at the visible right edge; blank it in the cell's
            // own style instead of letting it spill into the adjacent chrome.
            if cell.cell_width() > visible.w.saturating_sub(dx) {
                cell.set_symbol(" ");
            }
            let dst = (visible.x.saturating_add(dx), visible.y.saturating_add(dy));
            if let Some(target) = buf.cell_mut(dst) {
                *target = cell;
            }
        }
    }
}

/// Draws the empty dashed docking preview frame at `rect`.
///
/// Clears the destination to transparent spaces and outlines it with the configured corner style
/// and dashed edges (`┄` horizontal, `┆` vertical) in the accent-derived preview token.
fn draw_dock_preview(buf: &mut Buffer, area: Rect, app: &ClientApp, rect: layout::Rect) {
    let outer = to_ui(rect);
    if outer.width == 0 || outer.height == 0 {
        return;
    }
    let Some(visible) = clamp_rect_to(outer, area) else {
        return;
    };
    fill_rect(buf, outer, base_style());
    let glyphs = border_glyphs(app.theme.border_style);
    let style = base_style().fg(app.theme.dock_preview_border);
    let right = outer.x.saturating_add(outer.width - 1);
    let bottom = outer.y.saturating_add(outer.height - 1);

    if outer.height == 1 {
        for x in visible.x..visible.right() {
            put_cell(buf, x, outer.y, DASHED_HORIZONTAL, style);
        }
        return;
    }
    if outer.width == 1 {
        for y in visible.y..visible.bottom() {
            put_cell(buf, outer.x, y, DASHED_VERTICAL, style);
        }
        return;
    }

    if outer.y >= visible.y && outer.y < visible.bottom() {
        for x in visible.x..visible.right() {
            let symbol = if x == outer.x {
                glyphs.top_left
            } else if x == right {
                glyphs.top_right
            } else {
                DASHED_HORIZONTAL
            };
            put_cell(buf, x, outer.y, symbol, style);
        }
    }
    if bottom >= visible.y && bottom < visible.bottom() {
        for x in visible.x..visible.right() {
            let symbol = if x == outer.x {
                glyphs.bottom_left
            } else if x == right {
                glyphs.bottom_right
            } else {
                DASHED_HORIZONTAL
            };
            put_cell(buf, x, bottom, symbol, style);
        }
    }
    let rows_start = visible.y.max(outer.y.saturating_add(1));
    let rows_end = visible.bottom().min(bottom);
    if outer.x >= visible.x && outer.x < visible.right() {
        for y in rows_start..rows_end {
            put_cell(buf, outer.x, y, DASHED_VERTICAL, style);
        }
    }
    if right >= visible.x && right < visible.right() {
        for y in rows_start..rows_end {
            put_cell(buf, right, y, DASHED_VERTICAL, style);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pane(
    buf: &mut Buffer,
    area: Rect,
    app: &ClientApp,
    pane: &layout::PaneLayout,
    lang: Lang,
    focused: Option<PaneId>,
    active_tab: Option<&Tab>,
) {
    let full_outer = to_ui(pane.outer);
    let Some(outer) = clamp_rect_to(full_outer, area) else {
        return;
    };
    let is_focused = focused == Some(pane.pane);
    let border_color = if is_focused {
        app.theme.border_focused
    } else {
        app.theme.border_unfocused
    };
    let border = base_style().fg(border_color);
    draw_box(buf, outer, border, app.theme.border_style);

    // A zoomed pane carries a localized badge anchored at the right end of its top border so the
    // temporary single-pane view is never mistaken for a tab with only one pane.
    let zoomed = app.view.layout.zoomed_pane == Some(pane.pane);
    let zoom_badge = if zoomed {
        let text = i18n::t(lang, "pane.zoomed_badge");
        layout::zoom_badge_rect(pane.outer, text).map(|rect| (to_ui(rect), text))
    } else {
        None
    };
    let badge_width = zoom_badge.as_ref().map(|(rect, _)| rect.width);

    // Title on the top border: " title " or " title (exited) ", clipped well clear of the badge.
    let title = pane_display_title_for(&app.view, active_tab, pane.pane, lang);
    let title_span = layout::pane_title_span(pane.outer, &title, badge_width).map(to_ui);
    let mut title_style = base_style().fg(border_color);
    if is_focused {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    if let Some(span) = title_span {
        let mut title_width = usize::from(full_outer.width.saturating_sub(2));
        if let Some(width) = badge_width {
            title_width = title_width.saturating_sub(usize::from(width.saturating_add(2)));
        }
        put_cell(
            buf,
            full_outer.x.saturating_add(1),
            full_outer.y,
            " ",
            title_style,
        );
        let clipped = layout::truncate_to_width(&title, usize::from(span.width));
        draw_text(
            buf,
            span.x,
            span.y,
            &clipped,
            usize::from(span.width),
            title_style,
        );
        let after = span.right();
        let max_end = full_outer
            .x
            .saturating_add(1)
            .saturating_add(u16::try_from(title_width).unwrap_or(u16::MAX));
        if after < max_end {
            put_cell(buf, after, span.y, " ", title_style);
        }
    }
    if let Some((badge, text)) = zoom_badge {
        draw_text(
            buf,
            badge.x,
            badge.y,
            text,
            usize::from(badge.width),
            base_style()
                .fg(app.theme.text_accent)
                .add_modifier(Modifier::BOLD),
        );
    }

    // Terminal content inside the frame.
    let content = to_ui(pane.content);
    if let Some(content) = clamp_rect_to(content, area) {
        fill_rect(buf, content, base_style());
        if let Some(viewport) = app.viewports.get(&pane.pane) {
            render_viewport(
                buf,
                content,
                viewport,
                is_focused && app.dialog.is_none(),
                CursorRender {
                    style: app.view.config.cursor_style,
                    color: app.theme.cursor,
                    blink_on: app.blink_visible,
                },
            );
        }
    }
}

/// Draws the contextual key hints and the minimized panes on the bottom row.
///
/// Dialog hints live under the dialog border instead, so the bottom bar is left empty while a
/// dialog is open.
fn draw_hint_bar(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let y = area.y.saturating_add(area.height).saturating_sub(1);
    let row = Rect::new(area.x, y, area.width, 1);
    fill_rect(buf, row, base_style());
    if app.dialog.is_some() {
        return;
    }
    let hint_width = if app.view.layout.minimized_panes.is_empty() {
        row.width
    } else {
        row.width.min(app.view.layout.hint_area().w)
    };
    if hint_width > 0 {
        let context = app.hint_context();
        let hints = app.context_hints(context);
        let page = app.hint_page_for(context, hint_width);
        let hint_rect = Rect::new(row.x, row.y, hint_width, row.height);
        draw_hint_line_page(buf, hint_rect, &hints, page, &app.theme, false);
    }

    let tab = app.view.state.active_tab();
    for item in &app.view.layout.minimized_panes {
        let Some(rect) = clamp_rect_to(to_ui(item.rect), row) else {
            continue;
        };
        let width = usize::from(rect.width);
        let label = if width >= 3 {
            let title = pane_display_title_for(&app.view, tab, item.pane, app.lang());
            format!("[{}]", layout::truncate_to_width(&title, width - 2))
        } else {
            "▴".to_string()
        };
        let label_width = layout::display_width(&label) as u16;
        draw_text(
            buf,
            rect.right().saturating_sub(label_width),
            rect.y,
            &label,
            width,
            base_style().fg(app.theme.text),
        );
    }
}

fn recolor_cells(
    buf: &mut Buffer,
    x0: u16,
    x1: u16,
    y0: u16,
    y1: u16,
    color: ratatui::style::Color,
) {
    for y in y0..y1 {
        for x in x0..x1 {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_fg(color);
            }
        }
    }
}

/// Recolors `rect`'s visible intersection with `clip` (the workspace) in `color`.
fn recolor_signed_rect(
    buf: &mut Buffer,
    rect: layout::SignedRect,
    color: ratatui::style::Color,
    clip: layout::Rect,
) {
    if let Some(visible) = rect.intersection_rect(clip) {
        recolor_cells(
            buf,
            visible.x,
            visible.right(),
            visible.y,
            visible.bottom(),
            color,
        );
    }
}

/// Recolors the requested border edges of a signed `outer` rectangle, clipped to `clip`.
fn highlight_signed_edges(
    buf: &mut Buffer,
    outer: layout::SignedRect,
    edges: layout::EdgeMask,
    color: ratatui::style::Color,
    clip: layout::Rect,
) {
    if outer.is_empty() {
        return;
    }
    if edges.contains(Edge::Top) {
        recolor_signed_rect(
            buf,
            layout::SignedRect::new(outer.x, outer.y, outer.w, 1),
            color,
            clip,
        );
    }
    if edges.contains(Edge::Bottom) {
        recolor_signed_rect(
            buf,
            layout::SignedRect::new(outer.x, outer.bottom().saturating_sub(1), outer.w, 1),
            color,
            clip,
        );
    }
    if edges.contains(Edge::Left) {
        recolor_signed_rect(
            buf,
            layout::SignedRect::new(outer.x, outer.y, 1, outer.h),
            color,
            clip,
        );
    }
    if edges.contains(Edge::Right) {
        recolor_signed_rect(
            buf,
            layout::SignedRect::new(outer.right().saturating_sub(1), outer.y, 1, outer.h),
            color,
            clip,
        );
    }
}

/// Hover color of pane `pane`'s border: the focused pane lightens the accent, an inactive pane
/// lightens its configured base border color (never the accent).
fn pane_hover_color(app: &ClientApp, pane: PaneId) -> ratatui::style::Color {
    if app.view.focused == Some(pane) {
        app.theme.border_focused_hover
    } else {
        app.theme.border_hover
    }
}

/// Returns `true` when `divider` borders the focused tiled pane.
fn divider_borders_focused(app: &ClientApp, divider: &layout::DividerLayout) -> bool {
    let Some(focused) = app.view.focused else {
        return false;
    };
    app.view
        .layout
        .panes
        .iter()
        .any(|pane| pane.pane == focused && !pane.floating && pane.outer.intersects(&divider.band))
}

/// Width of the zoom badge drawn on `pane`'s top border, when `pane` is the zoomed pane and the
/// badge fits; matches the renderer's badge placement for title-span geometry.
fn zoom_badge_width_for(
    snapshot: &layout::LayoutSnapshot,
    pane: &layout::PaneLayout,
    lang: Lang,
) -> Option<u16> {
    if snapshot.zoomed_pane != Some(pane.pane) {
        return None;
    }
    layout::signed_zoom_badge_rect(pane.signed_outer(), i18n::t(lang, "pane.zoomed_badge"))
        .map(|rect| rect.w)
}

/// Signed screen rectangle of the title glyph cells currently drawn for `pane`.
fn pane_title_span_for(
    app: &ClientApp,
    snapshot: &layout::LayoutSnapshot,
    pane: &layout::PaneLayout,
) -> Option<layout::SignedRect> {
    let lang = app.lang();
    let active_tab = app.view.state.active_tab();
    let label = pane_display_title_for(&app.view, active_tab, pane.pane, lang);
    let badge_width = zoom_badge_width_for(snapshot, pane, lang);
    layout::signed_pane_title_span(pane.signed_outer(), &label, badge_width)
}

/// Whether `pane` can toggle transient zoom (tiled leaf or floating pane in a multi-pane tab).
fn pane_can_zoom(view: &SessionView, pane: PaneId) -> bool {
    view.state.active_tab().is_some_and(|tab| {
        tab.panes.contains_key(&pane)
            && tab.pane_ids().len() > 1
            && !tab.is_minimized(pane)
            && (tab.is_floating(pane) || crate::model::ops::tiled_panes(&tab.root).contains(&pane))
    })
}

/// Whether hovering or dragging a tiled pane's title can change anything: detaching needs another
/// tiled pane and zooming needs another pane in the tab.
fn tiled_title_interactive(app: &ClientApp, pane: PaneId) -> bool {
    let Some(tab) = app.view.state.active_tab() else {
        return false;
    };
    let tiled = crate::model::ops::tiled_panes(&tab.root);
    (tiled.contains(&pane) && tiled.len() > 1) || pane_can_zoom(&app.view, pane)
}

/// Finds the rendered tiled-pane title glyph cells containing `(col, row)`, if any.
fn tiled_title_at(
    app: &ClientApp,
    snapshot: &layout::LayoutSnapshot,
    col: u16,
    row: u16,
) -> Option<(PaneId, layout::SignedRect)> {
    let lang = app.lang();
    let active_tab = app.view.state.active_tab();
    let pointer = layout::SignedPos::new(i32::from(col), i32::from(row));
    for pane in snapshot.panes.iter().filter(|pane| !pane.floating) {
        let outer = pane.signed_outer();
        if pointer.y != outer.y {
            continue;
        }
        let label = pane_display_title_for(&app.view, active_tab, pane.pane, lang);
        let badge_width = zoom_badge_width_for(snapshot, pane, lang);
        if let Some(span) = layout::signed_pane_title_span(outer, &label, badge_width)
            && span.contains(pointer)
        {
            return Some((pane.pane, span));
        }
    }
    None
}

fn divider_hover_color(app: &ClientApp, divider: &layout::DividerLayout) -> ratatui::style::Color {
    if divider_borders_focused(app, divider) {
        app.theme.border_focused_hover
    } else {
        app.theme.border_hover
    }
}

fn highlight_divider(
    buf: &mut Buffer,
    divider: &layout::DividerLayout,
    color: ratatui::style::Color,
) {
    let band = divider.band;
    recolor_cells(buf, band.x, band.right(), band.y, band.bottom(), color);
}

/// Recolors the visible intersection of a signed title span with `clip` (the workspace).
fn highlight_signed_span(
    buf: &mut Buffer,
    span: layout::SignedRect,
    color: ratatui::style::Color,
    clip: layout::Rect,
) {
    recolor_signed_rect(buf, span, color, clip);
}

/// Highlights the geometry of the gesture in progress, independent of the pointer position.
fn apply_active_drag_highlight(buf: &mut Buffer, app: &ClientApp, drag: &layout::ActiveDrag) {
    let snapshot = &app.view.layout;
    let color = app.theme.border_drag_hover;
    let clip = workspace_clip(snapshot, buf.area);
    match drag {
        layout::ActiveDrag::Divider { path, axis } => {
            if let Some(divider) = snapshot
                .dividers
                .iter()
                .find(|divider| divider.path == *path && divider.axis == *axis)
            {
                highlight_divider(buf, divider, color);
            }
        }
        layout::ActiveDrag::DividerJunction { dividers } => {
            for target in dividers {
                if let Some(divider) = snapshot
                    .dividers
                    .iter()
                    .find(|divider| divider.path == target.path && divider.axis == target.axis)
                {
                    highlight_divider(buf, divider, color);
                }
            }
        }
        layout::ActiveDrag::FloatingResize { pane, edges } => {
            if snapshot.zoomed_pane == Some(*pane) {
                return;
            }
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == *pane && layout_pane.floating)
                && let Some(clip) = clip
            {
                highlight_signed_edges(buf, layout_pane.signed_outer(), *edges, color, clip);
            }
        }
        layout::ActiveDrag::PaneTitle { pane } => {
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == *pane)
                && let Some(span) = pane_title_span_for(app, snapshot, layout_pane)
                && let Some(clip) = clip
            {
                highlight_signed_span(buf, span, color, clip);
            }
        }
        layout::ActiveDrag::SidebarResize => {
            let sidebar = snapshot.sidebar;
            if !sidebar.is_empty() {
                let x = sidebar.right().saturating_sub(1);
                recolored_sidebar(buf, x, sidebar, color);
            }
        }
    }
}

/// Recolors borders/edges under the pointer or the active gesture so the user can see what is
/// hovered or dragged.
fn apply_hover_highlights(buf: &mut Buffer, app: &ClientApp, pointer: Option<(u16, u16)>) {
    let snapshot = &app.view.layout;
    if let Some(drag) = snapshot.active_drag.as_ref() {
        apply_active_drag_highlight(buf, app, drag);
        return;
    }
    let Some((col, row)) = pointer else {
        return;
    };
    if col >= snapshot.cols || row >= snapshot.rows {
        return;
    }
    let pointer = layout::SignedPos::new(i32::from(col), i32::from(row));
    let clip = workspace_clip(snapshot, buf.area);
    let accent_drag = app.theme.border_drag_hover;
    let previewing = snapshot.dock_preview.is_some();
    let hit = layout::hit_test(snapshot, col, row);
    match hit {
        Hit::Divider { path, axis } => {
            // During a docking preview the tiled grid is drawn at its simulated post-dock
            // geometry, so the pre-dock divider hover bands are stale; skip them.
            if previewing {
                return;
            }
            if let Some(divider) = snapshot
                .dividers
                .iter()
                .find(|divider| divider.path == path && divider.axis == axis)
            {
                let color = divider_hover_color(app, divider);
                highlight_divider(buf, divider, color);
            }
        }
        Hit::DividerJunction { dividers } => {
            if previewing {
                return;
            }
            if let Some((pane, span)) = tiled_title_at(app, snapshot, col, row) {
                if tiled_title_interactive(app, pane) {
                    let color = pane_hover_color(app, pane);
                    if let Some(clip) = clip {
                        highlight_signed_span(buf, span, color, clip);
                    }
                }
                return;
            }
            let focused = dividers.iter().any(|target| {
                snapshot
                    .dividers
                    .iter()
                    .find(|divider| divider.path == target.path && divider.axis == target.axis)
                    .is_some_and(|divider| divider_borders_focused(app, divider))
            });
            let color = if focused {
                app.theme.border_focused_hover
            } else {
                app.theme.border_hover
            };
            for target in &dividers {
                if let Some(divider) = snapshot
                    .dividers
                    .iter()
                    .find(|divider| divider.path == target.path && divider.axis == target.axis)
                {
                    highlight_divider(buf, divider, color);
                }
            }
        }
        Hit::PaneBorder {
            pane,
            floating: true,
            edges,
        } => {
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == pane && layout_pane.floating)
            {
                let color = pane_hover_color(app, pane);
                if let Some(span) = pane_title_span_for(app, snapshot, layout_pane)
                    && span.contains(pointer)
                {
                    if let Some(clip) = clip {
                        highlight_signed_span(buf, span, color, clip);
                    }
                    return;
                }
                if snapshot.zoomed_pane == Some(pane) {
                    return;
                }
                if let Some(clip) = clip {
                    highlight_signed_edges(buf, layout_pane.signed_outer(), edges, color, clip);
                }
            }
        }
        Hit::PaneBorder {
            pane,
            floating: false,
            ..
        } => {
            // Tiled hover geometry follows the pre-dock layout while previewing; skip it to
            // avoid recoloring cells that no longer belong to the pane border.
            if previewing {
                return;
            }
            let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == pane && !layout_pane.floating)
            else {
                return;
            };
            if let Some(span) = pane_title_span_for(app, snapshot, layout_pane)
                && span.contains(pointer)
            {
                if tiled_title_interactive(app, pane) {
                    let color = pane_hover_color(app, pane);
                    if let Some(clip) = clip {
                        highlight_signed_span(buf, span, color, clip);
                    }
                }
                return;
            }
            if row == layout_pane.outer.y
                && let Some(divider) = layout::adjacent_vertical_divider(snapshot, col, row)
            {
                let color = divider_hover_color(app, divider);
                highlight_divider(buf, divider, color);
            }
        }
        Hit::MinimizedPane(pane) => {
            if let Some(item) = snapshot
                .minimized_panes
                .iter()
                .find(|item| item.pane == pane)
            {
                let rect = item.rect;
                recolor_cells(
                    buf,
                    rect.x,
                    rect.right(),
                    rect.y,
                    rect.bottom(),
                    app.theme.accent,
                );
            }
        }
        Hit::SidebarResize => {
            let sidebar = snapshot.sidebar;
            if !sidebar.is_empty() {
                let x = sidebar.right().saturating_sub(1);
                recolored_sidebar(buf, x, sidebar, accent_drag);
            }
        }
        _ => {}
    }
}

fn recolored_sidebar(
    buf: &mut Buffer,
    x: u16,
    sidebar: layout::Rect,
    color: ratatui::style::Color,
) {
    recolor_cells(
        buf,
        x,
        x.saturating_add(1),
        sidebar.y,
        sidebar.bottom(),
        color,
    );
}

/// Resolves the displayed title label of a pane from the client view (custom title, OSC title,
/// exited suffix, localized default) using the shared server/client helper.
pub fn pane_display_title_for(
    view: &SessionView,
    tab: Option<&Tab>,
    pane: PaneId,
    lang: Lang,
) -> String {
    let custom = tab
        .and_then(|tab| tab.panes.get(&pane))
        .and_then(pane_title_custom);
    let runtime = view.runtime.iter().find(|runtime| runtime.pane == pane);
    let osc = runtime.and_then(|runtime| runtime.osc_title.as_deref());
    let exited = runtime.is_some_and(|runtime| runtime.exited.is_some());
    crate::model::view::pane_display_title(custom, osc, exited, lang)
}

/// Display title of a tab: its custom title, else the active pane's custom title, else the
/// localized default tab title (the same effective title the layout uses to size tabs).
pub fn tab_display_title(_view: &SessionView, tab: &Tab, lang: Lang) -> String {
    if let Some(custom) = tab_custom_title(tab) {
        return custom.to_string();
    }
    if let Some(custom) = tab
        .active_pane
        .and_then(|pane| tab.panes.get(&pane))
        .and_then(pane_title_custom)
    {
        return custom.to_string();
    }
    i18n::t(lang, "tab.default_title").to_string()
}

/// Workspace display name (kept here for symmetry with the renderer).
pub fn workspace_display_name(ws: &Workspace) -> &str {
    crate::model::view::workspace_name(ws)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::app::{ClientApp, ToastEntry};
    use crate::config::{Config, Lang};
    use crate::layout::compute_layout;
    use crate::model::ops::fixtures as ops;
    use crate::model::{PersistedState, TabId};
    use crate::protocol::{
        CellWire, ClientMsg, CursorView, DEFAULT_COLOR, DeltaBody, LineView, PaneDelta, PaneModes,
        PaneRuntimeView, SessionView, Toast, ToastLevel,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::{Color, Modifier};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    struct NoopTransport;

    impl super::super::app::ClientTransport for NoopTransport {
        fn send_message(&self, _message: &ClientMsg) -> Result<(), crate::protocol::FrameError> {
            Ok(())
        }
    }

    fn pane_delta(pane: PaneId, cols: u16, rows: u16, text: &str) -> PaneDelta {
        let blank = || CellWire(" ".to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0);
        let mut cells: Vec<CellWire> = text
            .chars()
            .map(|c| CellWire(c.to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0))
            .collect();
        cells.resize(cols as usize, blank());
        let mut lines = vec![LineView { cells }];
        for _ in 1..rows {
            lines.push(LineView {
                cells: vec![blank(); cols as usize],
            });
        }
        PaneDelta {
            pane,
            rev: 1,
            cols,
            rows,
            body: DeltaBody::Full { lines },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        }
    }

    /// Two workspaces, two tabs and two tiled panes (split horizontally) at 90x24.
    fn sample_view(size: (u16, u16)) -> (SessionView, Vec<PaneDelta>) {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
            sidebar_collapsed: false,
        };
        let p1 = ops::alloc_id(&mut state);
        let ws1 = ops::new_workspace(
            &mut state,
            "proj".to_string(),
            PathBuf::from("/work/proj"),
            p1,
        );
        let p1b = ops::alloc_id(&mut state);
        let p1b_tab = ops::alloc_id(&mut state);
        {
            let ws = state
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws1)
                .expect("ws");
            ops::new_tab(ws, p1b_tab, Some("logs".to_string()), p1b);
            ws.active_tab = ws.tabs.first().map(|t| t.id);
        }
        let p2 = ops::alloc_id(&mut state);
        ops::new_workspace(
            &mut state,
            "other".to_string(),
            PathBuf::from("/work/other"),
            p2,
        );
        state.active_workspace = Some(ws1);

        let p_split = ops::alloc_id(&mut state);
        let first_tab_id: TabId = state.workspaces[0].tabs[0].id;
        {
            let ws = &mut state.workspaces[0];
            let tab = &mut ws.tabs[0];
            assert!(ops::split_leaf(
                &mut tab.root,
                p1,
                crate::model::Axis::Horizontal,
                p_split,
                500
            ));
            tab.panes.insert(
                p_split,
                crate::model::Pane {
                    id: p_split,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: Some("editor".to_string()),
                },
            );
            tab.active_pane = Some(p_split);
            ws.active_tab = Some(first_tab_id);
        }

        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        let mut panes = Vec::new();
        for layout_pane in &layout.panes {
            let content = layout_pane.content;
            let text = if layout_pane.pane == p1 { "one" } else { "two" };
            panes.push(pane_delta(
                layout_pane.pane,
                content.w.max(2),
                content.h.max(1),
                text,
            ));
        }
        let view = SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![
                PaneRuntimeView {
                    pane: p1,
                    osc_title: None,
                    exited: None,
                },
                PaneRuntimeView {
                    pane: p_split,
                    osc_title: None,
                    exited: None,
                },
                PaneRuntimeView {
                    pane: p1b,
                    osc_title: None,
                    exited: None,
                },
                PaneRuntimeView {
                    pane: p2,
                    osc_title: None,
                    exited: None,
                },
            ],
            running_workspaces: Vec::new(),
            focused: Some(p_split),
            layout,
        };
        (view, panes)
    }

    fn row_string(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    fn span_row_string(buf: &Buffer, span: layout::Rect) -> String {
        (span.x..span.right())
            .map(|x| buf[(x, span.y)].symbol().to_string())
            .collect()
    }

    fn edge_mask(edges: &[Edge]) -> layout::EdgeMask {
        let mut mask = layout::EdgeMask::default();
        for edge in edges {
            mask.insert(*edge);
        }
        mask
    }

    fn render(app: &ClientApp, size: (u16, u16)) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).expect("test terminal");
        terminal.draw(|frame| draw(frame, app)).expect("draw");
        terminal.backend().buffer().clone()
    }

    #[test]
    fn m1_chrome_sidebar_tabs_and_panes_are_drawn() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Sidebar shows both workspace names without a frame; the active one is highlighted.
        let sidebar = layout.sidebar;
        assert_eq!(sidebar.w, 24);
        assert_eq!(buf[(sidebar.x, sidebar.y)].symbol(), " ");
        assert_eq!(buf[(sidebar.x, sidebar.y)].bg, Color::Reset);
        let first_item = layout.sidebar_items[0].rect;
        assert_eq!(first_item, layout::Rect::new(0, 0, 24, 2));
        let name_row = row_string(&buf, first_item.y, sidebar.w);
        assert!(name_row.contains("proj"), "sidebar row: {name_row:?}");
        let path_row = row_string(&buf, first_item.y + 1, sidebar.w);
        assert!(path_row.contains("/work/proj"), "path row: {path_row:?}");
        // Active workspace name uses the accent token; inactive uses the sidebar foreground.
        // The first cell after the left padding is the session dot; the name starts two cells
        // further right, after the single-cell dot and its gap.
        let active_name_fg = buf[(first_item.x + 3, first_item.y)].fg;
        assert_eq!(active_name_fg, app.theme.sidebar_active_fg);
        assert_eq!(buf[(first_item.x + 3, first_item.y)].bg, Color::Reset);
        assert_eq!(
            buf[(first_item.x + 1, first_item.y)].fg,
            app.theme.sidebar_indicator_idle
        );
        assert_eq!(
            buf[(first_item.x + 3, first_item.y + 1)].symbol(),
            "/",
            "path row aligns with the name after the reserved indicator cells"
        );
        let second_item = layout.sidebar_items[1].rect;
        let other_row = row_string(&buf, second_item.y, sidebar.w);
        assert!(other_row.contains("other"), "sidebar row: {other_row:?}");
        assert_ne!(buf[(second_item.x + 3, second_item.y)].fg, active_name_fg);

        // Tab bar: 2-row bordered tabs with a close glyph in the top border and the "+" button
        // immediately after the last tab. All tab cells stay transparent.
        let add = layout.add_tab_button.expect("add button");
        assert_eq!(
            add.x,
            layout.tab_items.last().expect("last tab").rect.right()
        );
        assert_eq!(add.y, 0);
        assert_eq!(add.h, 2);
        let add_cells: String = (0..add.w)
            .map(|dx| buf[(add.x + dx, add.y)].symbol().to_string())
            .collect();
        assert_eq!(add_cells, " + ");
        assert_eq!(buf[(add.x + 1, add.y)].fg, app.theme.tab_add_fg);
        assert_eq!(buf[(add.x + 1, add.y)].bg, Color::Reset);
        assert_eq!(buf[(add.x + 1, add.y + 1)].bg, Color::Reset);
        let active_item = layout
            .tab_items
            .iter()
            .find(|item| {
                app.view
                    .state
                    .active_tab()
                    .is_some_and(|tab| tab.id == item.tab)
            })
            .expect("active tab item");
        let inactive_item = layout
            .tab_items
            .iter()
            .find(|item| item.tab != active_item.tab)
            .expect("inactive tab item");
        let active_top: String = (0..active_item.rect.w)
            .map(|dx| {
                buf[(active_item.rect.x + dx, active_item.rect.y)]
                    .symbol()
                    .to_string()
            })
            .collect();
        let active_bottom: String = (0..active_item.rect.w)
            .map(|dx| {
                buf[(active_item.rect.x + dx, active_item.rect.y + 1)]
                    .symbol()
                    .to_string()
            })
            .collect();
        assert!(active_top.starts_with("╭─ "), "tab top: {active_top:?}");
        assert!(active_top.ends_with("─╮"), "tab top: {active_top:?}");
        assert!(active_top.contains("editor"), "tab title: {active_top:?}");
        assert!(
            active_top.contains(layout::TAB_CLOSE_GLYPH),
            "close glyph: {active_top:?}"
        );
        assert!(active_bottom.starts_with('╰') && active_bottom.ends_with('╯'));
        assert!(
            active_bottom[3..active_bottom.len() - 3]
                .chars()
                .all(|c| c == '─')
        );
        // Active/inactive tab outline and title colors come from theme tokens; backgrounds are
        // transparent.
        let active_border_cell = &buf[(active_item.rect.x, active_item.rect.y)];
        assert_eq!(active_border_cell.fg, app.theme.tab_active_border);
        assert_eq!(active_border_cell.bg, Color::Reset);
        let active_title_cell = &buf[(active_item.rect.x + 3, active_item.rect.y)];
        assert_eq!(active_title_cell.fg, app.theme.tab_active_fg);
        assert!(active_title_cell.modifier.contains(Modifier::BOLD));
        assert_eq!(active_title_cell.bg, Color::Reset);
        let inactive_border_cell = &buf[(inactive_item.rect.x, inactive_item.rect.y)];
        assert_eq!(inactive_border_cell.fg, app.theme.tab_inactive_border);
        assert_eq!(inactive_border_cell.bg, Color::Reset);
        let inactive_title = &buf[(inactive_item.rect.x + 3, inactive_item.rect.y)];
        assert_eq!(inactive_title.fg, app.theme.tab_inactive_fg);
        assert_eq!(inactive_title.bg, Color::Reset);
        let close_glyph = (active_item.close.x + 1, active_item.close.y);
        assert_eq!(buf[close_glyph].symbol(), layout::TAB_CLOSE_GLYPH);
        assert_eq!(buf[close_glyph].fg, app.theme.tab_close_fg);
        assert!(buf[close_glyph].modifier.contains(Modifier::BOLD));
        assert_eq!(
            active_item.close,
            layout::Rect::new(active_item.rect.x + active_item.rect.w - 5, 0, 3, 1)
        );
        // The tab bar itself remains transparent.
        let bar_end = layout.tab_bar.x + layout.tab_bar.w - 1;
        assert_eq!(buf[(bar_end, 0)].bg, Color::Reset);
        assert_eq!(buf[(bar_end, 1)].bg, Color::Reset);

        // Pane frames: rounded corners on the outer rects, title on the top border.
        for pane in &layout.panes {
            assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "╭");
            assert_eq!(
                buf[(pane.outer.x + pane.outer.w - 1, pane.outer.y)].symbol(),
                "╮"
            );
            assert_eq!(
                buf[(pane.outer.x, pane.outer.y + pane.outer.h - 1)].symbol(),
                "╰"
            );
        }
        let left = &layout.panes[0];
        let right = &layout.panes[1];
        let left_top = row_string(&buf, left.outer.y, 90);
        assert!(left_top.contains("Shell"), "left title: {left_top:?}");
        assert_eq!(right.pane, layout.panes[1].pane);
        let right_top = row_string(&buf, right.outer.y, 90);
        assert!(right_top.contains("editor"), "right title: {right_top:?}");

        // Focused pane border uses the focused token, unfocused uses the unfocused token.
        assert_eq!(
            buf[(left.outer.x, left.outer.y)].fg,
            app.theme.border_unfocused
        );
        assert_eq!(
            buf[(right.outer.x, right.outer.y)].fg,
            app.theme.border_focused
        );

        // Terminal content is rendered inside the frames.
        let left_content_y = left.content.y;
        let left_content_row = row_string(&buf, left_content_y, 90);
        assert!(
            left_content_row.contains("one"),
            "left content: {left_content_row:?}"
        );
        let right_content_row = row_string(&buf, right.content.y, 90);
        assert!(
            right_content_row.contains("two"),
            "right content: {right_content_row:?}"
        );
    }

    #[test]
    fn pane_title_shows_custom_or_exited_suffix() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        if let Some(rt) = view
            .runtime
            .iter_mut()
            .find(|rt| rt.pane == view.state.workspaces[0].tabs[0].active_pane.unwrap_or(0))
        {
            rt.exited = Some(crate::protocol::ExitInfo {
                code: Some(0),
                signal: None,
            });
        }
        // Mark the right pane (the split one) as exited.
        let split_pane = view.focused.expect("focused");
        if let Some(rt) = view.runtime.iter_mut().find(|rt| rt.pane == split_pane) {
            rt.exited = Some(crate::protocol::ExitInfo {
                code: Some(0),
                signal: None,
            });
        }
        let layout = view.layout.clone();
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let right = &layout.panes[1];
        let top = row_string(&buf, right.outer.y, 90);
        assert!(top.contains("editor (exited)"), "top row: {top:?}");
    }

    #[test]
    fn collapsed_sidebar_draws_expand_arrow_and_shifts_tabs() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        view.state.sidebar_collapsed = true;
        view.layout = compute_layout(&view.state, &view.config, size.0, size.1);
        assert_eq!(view.layout.sidebar.w, 0);
        let toggle = view.layout.sidebar_toggle.expect("expand arrow");
        let first_tab = view.layout.tab_items[0].rect;
        assert_eq!(first_tab.x, toggle.right());
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        let arrow = &buf[(toggle.x + 1, toggle.y)];
        assert_eq!(arrow.symbol(), "›");
        assert_eq!(arrow.fg, app.theme.text_accent);
        assert!(arrow.modifier.contains(Modifier::BOLD));
        assert_eq!(arrow.bg, Color::Reset);
        // No sidebar frame is drawn while collapsed; the workspace starts at column 0, row 2.
        assert_eq!(buf[(0, 2)].symbol(), "╭");
        assert_eq!(buf[(0, 2)].bg, Color::Reset);
        // The tab strip starts after the 3-cell arrow and is drawn as a border with a
        // transparent background.
        assert_eq!(buf[(first_tab.x, first_tab.y)].symbol(), "╭");
        assert_eq!(buf[(first_tab.x, 0)].bg, Color::Reset);
        assert_eq!(buf[(first_tab.x, 1)].bg, Color::Reset);

        // With the sidebar open the same 3-cell slot draws a left-pointing collapse glyph.
        let (view, panes) = sample_view(size);
        let toggle = view.layout.sidebar_toggle.expect("collapse toggle");
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_eq!(buf[(toggle.x + 1, toggle.y)].symbol(), "‹");
        assert_eq!(buf[(toggle.x + 1, toggle.y)].fg, app.theme.text_accent);
    }

    #[test]
    fn untitled_tab_shows_default_title_border_close_and_add_button() {
        let size = (60, 12);
        let view = session_view_small(size);
        let layout = view.layout.clone();
        assert_eq!(layout.tab_items.len(), 1);
        let tab = layout.tab_items[0].rect;
        // "Tab" (3 cells) sizes to content: title slot 3 + overhead 10 = width 13.
        assert_eq!(tab, layout::Rect::new(27, 0, 13, 2));
        assert_eq!(layout.tab_items[0].close, layout::Rect::new(35, 0, 3, 1));
        assert_eq!(layout.add_tab_button, Some(layout::Rect::new(40, 0, 3, 2)));
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);

        let top_row: String = (tab.x..tab.x + tab.w)
            .map(|x| buf[(x, tab.y)].symbol().to_string())
            .collect();
        assert_eq!(top_row, "╭─ Tab ─ ✕ ─╮", "tab top row: {top_row:?}");
        let active_title = &buf[(tab.x + 3, tab.y)];
        assert_eq!(active_title.bg, Color::Reset);
        assert_eq!(active_title.fg, app.theme.tab_active_fg);
        assert!(active_title.modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(tab.x, tab.y)].symbol(), "╭");
        assert_eq!(buf[(tab.x + tab.w - 1, tab.y)].symbol(), "╮");
        assert_eq!(buf[(tab.x, tab.y + 1)].symbol(), "╰");
        assert_eq!(buf[(tab.x + tab.w - 1, tab.y + 1)].symbol(), "╯");
        assert_eq!(buf[(tab.x, tab.y + 1)].fg, app.theme.tab_active_border);
        assert_eq!(buf[(tab.x, tab.y + 1)].bg, Color::Reset);
        let glyph_x = tab.x + tab.w - 4;
        assert_eq!(buf[(glyph_x, 0)].symbol(), layout::TAB_CLOSE_GLYPH);
        assert_eq!(buf[(glyph_x, 0)].fg, app.theme.tab_close_fg);
        assert_eq!(buf[(glyph_x, 0)].bg, Color::Reset);
        let add = layout.add_tab_button.expect("add button");
        let add_text: String = (0..3)
            .map(|dx| buf[(add.x + dx, add.y)].symbol().to_string())
            .collect();
        assert_eq!(add_text, " + ");
        // Empty tab-bar area stays transparent.
        assert_eq!(buf[(40, 0)].bg, Color::Reset);
        assert_eq!(buf[(40, 1)].bg, Color::Reset);
        // Sidebar interior and pane content are transparent as well.
        let sidebar_cell = &buf[(layout.sidebar.x + 1, layout.sidebar.y + 1)];
        assert_eq!(sidebar_cell.bg, Color::Reset);
        assert_eq!(
            buf[(layout.panes[0].content.x, layout.panes[0].content.y)].bg,
            Color::Reset
        );
    }

    #[test]
    fn single_char_tab_sizes_to_content_with_one_dash_before_close() {
        let size = (80, 24);
        let (mut state, _) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        for title in ["4", "abcd"] {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, Some(title.to_string()), pane);
        }
        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        let view = SessionView {
            config: config.clone(),
            config_warning: None,
            state,
            runtime: Vec::new(),
            running_workspaces: Vec::new(),
            focused: None,
            layout: layout.clone(),
        };
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);

        assert_eq!(layout.tab_items.len(), 3);
        let single = layout.tab_items[1].clone();
        // One-character title: width is content (1) + fixed overhead, no stretched minimum slot.
        assert_eq!(single.rect, layout::Rect::new(40, 0, 11, 2));
        assert_eq!(single.rect.w, 1 + layout::TAB_OVERHEAD);
        assert_eq!(single.close, layout::Rect::new(46, 0, 3, 1));
        let x = single.rect.x;
        let y = single.rect.y;
        let top: String = (x..x + single.rect.w)
            .map(|cx| buf[(cx, y)].symbol().to_string())
            .collect();
        assert_eq!(top, "╭─ 4 ─ ✕ ─╮");
        assert_eq!(buf[(x, y)].symbol(), "╭");
        assert_eq!(buf[(x + 1, y)].symbol(), "─");
        assert_eq!(buf[(x + 2, y)].symbol(), " ");
        assert_eq!(buf[(x + 3, y)].symbol(), "4");
        assert_eq!(buf[(x + 4, y)].symbol(), " ");
        assert_eq!(buf[(x + 5, y)].symbol(), "─");
        assert_eq!(buf[(x + 6, y)].symbol(), " ");
        assert_eq!(buf[(x + 7, y)].symbol(), layout::TAB_CLOSE_GLYPH);
        assert_eq!(buf[(x + 8, y)].symbol(), " ");
        assert_eq!(buf[(x + 9, y)].symbol(), "─");
        assert_eq!(buf[(x + 10, y)].symbol(), "╮");

        // Longer titles follow the exact same pattern: title, space, one dash, close, corner.
        let long = layout.tab_items[2].clone();
        assert_eq!(long.rect.w, 4 + layout::TAB_OVERHEAD);
        let long_top: String = (long.rect.x..long.rect.x + long.rect.w)
            .map(|cx| buf[(cx, long.rect.y)].symbol().to_string())
            .collect();
        assert_eq!(long_top, "╭─ abcd ─ ✕ ─╮");
        let add = layout.add_tab_button.expect("add button");
        assert_eq!(
            add.x,
            layout.tab_items.last().expect("last tab").rect.right()
        );
    }

    #[test]
    fn open_pane_menu_is_drawn_at_the_click_point_with_title_and_hints() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let left = layout.panes[0].outer;
        let anchor = crate::model::Pos {
            x: left.x,
            y: left.y,
        };
        app.open_menu(
            MenuKind::PaneBorder {
                pane: app.view.focused.expect("focused pane"),
            },
            anchor,
        );
        let menu = app.menu.as_ref().expect("menu");
        let rect = menu.rect;
        assert_eq!((rect.x, rect.y), (anchor.x, anchor.y));
        assert!(rect.x + rect.width <= size.0 && rect.y + rect.height <= size.1);
        let buf = render(&app, size);
        let title_row = row_string(&buf, rect.y, size.0);
        assert!(
            title_row.contains("╭─ Pane "),
            "menu title missing: {title_row:?}"
        );
        let first_item_row: String = (0..rect.width)
            .map(|x| buf[(rect.x + x, rect.y + 1)].symbol().to_string())
            .collect();
        assert!(
            first_item_row.contains("Split right"),
            "menu row: {first_item_row:?}"
        );
        assert!(
            first_item_row.contains("Ctrl+b %"),
            "menu hint missing: {first_item_row:?}"
        );
        // The last two rows are Settings with its prefix shortcut and Exit.
        let settings_row: String = (0..rect.width)
            .map(|x| {
                buf[(rect.x + x, rect.y + rect.height - 3)]
                    .symbol()
                    .to_string()
            })
            .collect();
        assert!(
            settings_row.contains("Settings") && settings_row.contains("Ctrl+b s"),
            "settings row: {settings_row:?}"
        );
        let exit_row: String = (0..rect.width)
            .map(|x| {
                buf[(rect.x + x, rect.y + rect.height - 2)]
                    .symbol()
                    .to_string()
            })
            .collect();
        assert!(
            exit_row.contains("Exit") && exit_row.contains("Ctrl+Click"),
            "exit row: {exit_row:?}"
        );
        // Content is still rendered outside the menu (the right pane is past its right edge).
        let right_content_row = row_string(&buf, layout.panes[1].content.y, size.0);
        assert!(
            right_content_row.contains("two"),
            "row: {right_content_row:?}"
        );
    }

    #[test]
    fn new_workspace_dialog_is_rendered_with_localized_title_and_buttons() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.open_dialog(crate::client::menu::DialogKind::NewWorkspace);
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);
        let title_row = row_string(&buf, layout.rect.y, size.0);
        assert!(title_row.contains("New workspace"), "title: {title_row:?}");
        let buttons_row = row_string(&buf, layout.save.y, size.0);
        assert!(buttons_row.contains("Save"), "buttons: {buttons_row:?}");
        assert!(buttons_row.contains("Cancel"), "buttons: {buttons_row:?}");
        assert!(
            !buttons_row.contains('['),
            "buttons are plain text: {buttons_row:?}"
        );
        let separator_row = row_string(&buf, layout.separator.expect("separator").y, size.0);
        assert!(separator_row.contains('├'), "separator: {separator_row:?}");
        assert!(separator_row.contains('┤'), "separator: {separator_row:?}");
        let path_row = row_string(&buf, layout.field_path.expect("path").y, size.0);
        assert!(path_row.contains("/work/proj"), "path row: {path_row:?}");
        // Dialog cells keep a transparent background so the terminal background shows through.
        let inner = &buf[(layout.rect.x + 1, layout.rect.y + 1)];
        assert_eq!(inner.bg, Color::Reset);
    }

    #[test]
    fn toast_overlay_is_drawn_at_the_top_right() {
        let area = Rect::new(0, 0, 20, 6);
        let mut buf = Buffer::empty(area);
        let mut app = ClientApp::new(
            session_view_small((20, 6)),
            Vec::new(),
            Box::new(NoopTransport),
            (20, 6),
        );
        app.toasts.push(ToastEntry {
            toast: Toast {
                level: ToastLevel::Error,
                message: "boom".to_string(),
            },
            expires_at: Instant::now() + Duration::from_secs(60),
        });

        draw_toasts(&mut buf, area, &app.toasts, &app.theme);

        // Box is top-right, 16 wide (min width) and 3 rows high.
        let top_row = row_string(&buf, 0, 20);
        assert!(
            top_row.starts_with("    ╭──────────────╮"),
            "top row: {top_row:?}"
        );
        let text_row = row_string(&buf, 1, 20);
        assert_eq!(text_row, "    │ boom         │");
        let bottom_row = row_string(&buf, 2, 20);
        assert!(bottom_row.starts_with("    ╰──────────────╯"));
        // Right border column and corners use the accent color; left border the border token.
        assert_eq!(buf[(19, 0)].fg, app.theme.accent);
        assert_eq!(buf[(19, 1)].fg, app.theme.accent);
        assert_eq!(buf[(19, 2)].fg, app.theme.accent);
        assert_eq!(buf[(4, 0)].fg, app.theme.border);
        assert_eq!(buf[(4, 1)].fg, app.theme.border);
        // Transparent background and severity-colored text.
        assert_eq!(buf[(6, 1)].fg, app.theme.toast_error_fg);
        assert_eq!(buf[(4, 0)].bg, Color::Reset);
        assert_eq!(buf[(19, 1)].bg, Color::Reset);
        // Rows below stay untouched.
        assert!(row_string(&buf, 3, 20).trim().is_empty());
    }

    fn session_view_small(size: (u16, u16)) -> SessionView {
        let (state, _) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            running_workspaces: Vec::new(),
            focused: Some(3),
            layout,
        }
    }

    #[test]
    fn draw_without_viewport_shows_blank_content_inside_frame() {
        let size = (60, 12);
        let (state, _) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        let view = SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            running_workspaces: Vec::new(),
            focused: Some(3),
            layout: layout.clone(),
        };
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let pane = &layout.panes[0];
        assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "╭");
        let content_row: String = (0..pane.content.w)
            .map(|dx| {
                buf[(pane.content.x + dx, pane.content.y)]
                    .symbol()
                    .to_string()
            })
            .collect();
        assert!(
            content_row.trim().is_empty(),
            "content row: {content_row:?}"
        );
        assert_eq!(
            buf[(pane.content.x + 1, pane.content.y + 1)].bg,
            Color::Reset
        );
    }

    #[test]
    fn inactive_pane_border_differs_from_active_border() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        view.focused = Some(
            view.state.workspaces[0].tabs[0]
                .panes
                .keys()
                .copied()
                .min()
                .unwrap_or(0),
        );
        let layout = view.layout.clone();
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let colors: Vec<Color> = layout
            .panes
            .iter()
            .map(|pane| buf[(pane.outer.x, pane.outer.y)].fg)
            .collect();
        assert_eq!(colors.len(), 2);
        assert_ne!(colors[0], colors[1]);
        // One of them is the configured focused border token.
        assert!(colors.contains(&app.theme.border_focused));
    }

    #[test]
    fn terminal_pane_border_never_draws_a_scrollbar() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let focused = app.view.focused.expect("focused pane");
        app.viewports
            .get_mut(&focused)
            .expect("viewport")
            .display_offset = 5;
        let pane = app
            .view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == focused)
            .cloned()
            .expect("focused layout pane");
        let border_x = pane.outer.x + pane.outer.w - 1;
        let buf = render(&app, size);
        for y in pane.content.y..pane.content.bottom() {
            assert_ne!(
                buf[(border_x, y)].symbol(),
                "▐",
                "pane borders are terminal chrome and must not show the interface scrollbar"
            );
        }
    }

    #[test]
    fn tab_display_title_falls_back_to_pane_title_and_default() {
        let size = (90, 24);
        let (view, _) = sample_view(size);
        let ws = view.state.active_workspace().expect("ws");
        let untitled = &ws.tabs[0];
        let titled = &ws.tabs[1];
        assert_eq!(tab_display_title(&view, titled, Lang::En), "logs");
        assert_eq!(
            tab_display_title(&view, untitled, Lang::En),
            "editor",
            "untitled tab uses the active pane's custom title"
        );
        assert_eq!(workspace_display_name(ws), "proj");
    }

    #[test]
    fn settings_dialog_renders_labels_values_and_hints_in_both_languages() {
        use crate::client::dialogs::dialog_layout;
        use crate::client::settings::label_key;

        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.open_settings();
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let layout = dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);

        let title_row = row_string(&buf, layout.rect.y, size.0);
        assert!(title_row.contains("Settings"), "title: {title_row:?}");
        let settings = layout.settings.as_ref().expect("settings layout");
        assert_eq!(settings.rows.len(), 17);
        let en_values = [
            Some("English"),
            None,
            Some("C-b"),
            Some("Detach"),
            Some("20"),
            Some("5"),
            Some("24"),
            Some("off"),
            Some("off"),
            Some("Yes"),
            Some("No"),
            Some("No"),
            Some("White"),
            Some("Gray"),
            Some("Cyan"),
            Some("Block"),
            Some("Rounded"),
        ];
        for (index, expected) in en_values.iter().enumerate() {
            let row = row_string(&buf, settings.rows[index].y, size.0);
            let label = i18n::t(Lang::En, label_key(index));
            assert!(
                row.contains(label),
                "row {index} missing {label:?}: {row:?}"
            );
            if let Some(value) = expected {
                assert!(
                    row.contains(value),
                    "row {index} missing value {value:?}: {row:?}"
                );
            }
        }
        // Select fields show a closed box with the dropdown indicator.
        let language_row = row_string(&buf, settings.rows[0].y, size.0);
        assert!(language_row.contains("▾"), "language row: {language_row:?}");
        // Active field label/value uses accent bold.
        let active_title = &buf[(settings.rows[0].x, settings.rows[0].y)];
        assert!(active_title.modifier.contains(Modifier::BOLD));
        // Hints are drawn below the dialog border, outside the box, constrained to its width.
        assert_eq!(layout.hint.y, layout.rect.bottom());
        assert_eq!(layout.hint.x, layout.rect.x + 1);
        assert_eq!(layout.hint.width, layout.rect.width - 2);
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        for key in [
            "hint.dialog.field",
            "hint.settings.list",
            "hint.settings.save",
            "hint.dialog.cancel",
        ] {
            assert!(
                hint_row.contains(i18n::t(Lang::En, key)),
                "hint row missing {key}: {hint_row:?}"
            );
        }
        assert!(hint_row.contains("…"), "overflow ellipsis: {hint_row:?}");
        assert!(
            !hint_row.contains(i18n::t(Lang::En, "hint.settings.description")),
            "fifth hint belongs to the next page: {hint_row:?}"
        );
        assert!(
            buf[(layout.hint.x, layout.hint.y)].fg != app.theme.hint_bar_key_fg,
            "settings hints must not start at the left edge"
        );
        let key_x = (0..size.0)
            .find(|&x| buf[(x, layout.hint.y)].fg == app.theme.hint_bar_key_fg)
            .expect("hint key cell");
        assert_eq!(buf[(key_x, layout.hint.y)].fg, app.theme.hint_bar_key_fg);
        // Clicking the trailing ellipsis switches to the hidden description hint.
        let ellipsis_x = (layout.hint.x..layout.hint.x + layout.hint.width)
            .find(|&x| buf[(x, layout.hint.y)].symbol() == "…")
            .expect("ellipsis cell");
        app.handle_term(crossterm::event::Event::Mouse(
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: ellipsis_x,
                row: layout.hint.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        ));
        let buf = render(&app, size);
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        assert!(hint_row.contains("…"), "back ellipsis: {hint_row:?}");
        assert!(
            hint_row.contains(&format!(
                "Shift+? {}",
                i18n::t(Lang::En, "hint.settings.description")
            )),
            "second hint page: {hint_row:?}"
        );
        let buttons = row_string(&buf, layout.save.y, size.0);
        assert!(buttons.contains("Save"), "buttons: {buttons:?}");
        assert!(buttons.contains("Cancel"), "buttons: {buttons:?}");

        // Russian UI: every label, select value, hint and button is localized.
        app.view.config.language = Lang::Ru;
        app.open_settings();
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let layout = dialog_layout(&dialog, Lang::Ru, size);
        let buf = render(&app, size);
        let title_row = row_string(&buf, layout.rect.y, size.0);
        assert!(title_row.contains("Настройки"), "title: {title_row:?}");
        let settings = layout.settings.as_ref().expect("settings layout");
        let ru_values = [
            Some("Русский"),
            None,
            None,
            Some("Отсоединить"),
            None,
            None,
            None,
            Some("выкл"),
            Some("выкл"),
            Some("Да"),
            Some("Нет"),
            Some("Нет"),
            Some("Белый"),
            Some("Серый"),
            Some("Голубой"),
            Some("Блок"),
            Some("Скруглённые"),
        ];
        for (index, expected) in ru_values.iter().enumerate() {
            let row = row_string(&buf, settings.rows[index].y, size.0);
            let label = i18n::t(Lang::Ru, label_key(index));
            assert!(
                row.contains(label),
                "row {index} missing RU label {label:?}: {row:?}"
            );
            if let Some(value) = expected {
                assert!(
                    row.contains(value),
                    "row {index} missing RU value {value:?}: {row:?}"
                );
            }
        }
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        assert!(hint_row.contains(i18n::t(Lang::Ru, "hint.settings.save")));
        assert!(hint_row.contains("…"), "RU overflow ellipsis: {hint_row:?}");
        assert!(
            !hint_row.contains(i18n::t(Lang::Ru, "hint.settings.description")),
            "RU description hint is on the next page: {hint_row:?}"
        );
        let ellipsis_x = (layout.hint.x..layout.hint.x + layout.hint.width)
            .find(|&x| buf[(x, layout.hint.y)].symbol() == "…")
            .expect("RU ellipsis cell");
        app.handle_term(crossterm::event::Event::Mouse(
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: ellipsis_x,
                row: layout.hint.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        ));
        let buf = render(&app, size);
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        assert!(hint_row.contains("…"), "RU back ellipsis: {hint_row:?}");
        assert!(
            hint_row.contains(i18n::t(Lang::Ru, "hint.settings.description")),
            "RU second hint page: {hint_row:?}"
        );
        let buttons = row_string(&buf, layout.save.y, size.0);
        assert!(buttons.contains("Сохранить"), "buttons: {buttons:?}");
        assert!(buttons.contains("Отмена"), "buttons: {buttons:?}");

        // Validation errors are drawn on the red error row.
        if let Some(crate::client::dialogs::DialogState::Settings(form)) = app.dialog.as_mut() {
            form.error = Some((2, i18n::t(Lang::Ru, "settings.error_prefix").to_string()));
        }
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let layout = dialog_layout(&dialog, Lang::Ru, size);
        let buf = render(&app, size);
        let error_row = row_string(&buf, layout.error.expect("error row").y, size.0);
        assert!(
            error_row.contains(i18n::t(Lang::Ru, "settings.error_prefix")),
            "error row: {error_row:?}"
        );
    }

    #[test]
    fn settings_cursor_previews_blink_with_the_app_phase() {
        use crate::client::cursor::BEAM_CURSOR_GLYPH;
        use crate::client::dialogs::{
            DialogState, SETTINGS_LABEL_WIDTH, dialog_layout, select_popup_layout,
        };
        use crate::client::settings::{FIELD_CURSOR_STYLE, SettingsValue};
        use crate::config::CursorStyle;

        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.view.config.cursor_style = CursorStyle::BeamBlink;
        app.open_settings();
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let layout = dialog_layout(&dialog, Lang::En, size);
        let row = layout.settings.as_ref().expect("settings").rows[FIELD_CURSOR_STYLE];
        let preview_x = row.x + SETTINGS_LABEL_WIDTH + 3;
        assert_eq!(app.theme.cursor, app.theme.text);

        // Closed cursor-style field holding a blinking style toggles with the app blink phase.
        app.blink_visible = true;
        let on = render(&app, size);
        assert_eq!(on[(preview_x, row.y)].symbol(), BEAM_CURSOR_GLYPH);
        assert_eq!(on[(preview_x, row.y)].fg, app.theme.text);
        app.blink_visible = false;
        let off = render(&app, size);
        let hidden = &off[(preview_x, row.y)];
        assert_eq!(hidden.symbol(), " ");
        assert_eq!(hidden.fg, app.theme.text);
        assert_ne!(hidden.fg, app.theme.text_accent);
        assert!(!hidden.modifier.contains(Modifier::REVERSED));
        assert!(!hidden.modifier.contains(Modifier::UNDERLINED));

        // Static selected value with the cursor dropdown open: blinking option previews follow
        // the phase while static options stay visible.
        if let Some(DialogState::Settings(form)) = app.dialog.as_mut() {
            if let Some(SettingsValue::Cursor(style)) = form.fields.get_mut(FIELD_CURSOR_STYLE) {
                *style = CursorStyle::Block;
            }
            form.active_field = FIELD_CURSOR_STYLE;
            assert!(form.open_active_select());
        }
        app.view.config.cursor_style = CursorStyle::Block;
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let layout = dialog_layout(&dialog, Lang::En, size);
        let DialogState::Settings(form) = &dialog else {
            panic!("expected settings");
        };
        let popup = select_popup_layout(form, &layout, Lang::En, size).expect("cursor popup");
        let cell_at = |index: usize| {
            let option_row = popup.option_rect(index);
            (option_row.x + 3, option_row.y)
        };

        app.blink_visible = true;
        let on = render(&app, size);
        for index in 0..popup.visible {
            let (x, y) = cell_at(index);
            assert_eq!(on[(x, y)].fg, app.theme.text, "option {index} text color");
        }
        let (x1, y1) = cell_at(1);
        assert!(on[(x1, y1)].modifier.contains(Modifier::REVERSED));
        app.blink_visible = false;
        let off = render(&app, size);
        for (index, style) in CursorStyle::ALL.iter().enumerate().take(popup.visible) {
            let (x, y) = cell_at(index);
            let cell = &off[(x, y)];
            assert_eq!(cell.fg, app.theme.text, "option {index} text color");
            assert_ne!(cell.fg, app.theme.text_accent);
            if style.blinks() {
                assert_eq!(cell.symbol(), " ", "blinking option {index} hidden");
                assert!(!cell.modifier.contains(Modifier::REVERSED));
                assert!(!cell.modifier.contains(Modifier::UNDERLINED));
            } else {
                match style.shape() {
                    crate::config::CursorShape::Block => {
                        assert!(cell.modifier.contains(Modifier::REVERSED));
                    }
                    crate::config::CursorShape::Underline => {
                        assert!(cell.modifier.contains(Modifier::UNDERLINED));
                    }
                    crate::config::CursorShape::Beam => {
                        assert_eq!(cell.symbol(), BEAM_CURSOR_GLYPH);
                    }
                }
            }
        }
    }

    #[test]
    fn sidebar_hidden_on_narrow_screens_leaves_workspace_full_width() {
        let size = (30, 10);
        let (view, panes) = sample_view(size);
        assert_eq!(view.layout.sidebar.w, 0);
        let layout = view.layout.clone();
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let pane = &layout.panes[0];
        assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "╭");
        let tabs = row_string(&buf, 0, size.0);
        assert!(tabs.contains('+') && tabs.contains(layout::TAB_CLOSE_GLYPH));
    }

    fn single_workspace_indicator_view(
        size: (u16, u16),
        name: &str,
        path: &str,
        config: Config,
    ) -> SessionView {
        let (state, _) = PersistedState::single_pane(
            name,
            std::path::Path::new(path),
            std::path::Path::new(path),
        );
        let workspace = state.workspaces.first().map(|ws| ws.id).unwrap_or(0);
        let layout = compute_layout(&state, &config, size.0, size.1);
        SessionView {
            config,
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            running_workspaces: vec![workspace],
            focused: Some(3),
            layout,
        }
    }

    fn render_sidebar_only(app: &ClientApp, size: (u16, u16)) -> Buffer {
        let area = Rect::new(0, 0, size.0, size.1);
        let mut buf = Buffer::empty(area);
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_symbol("X");
                }
            }
        }
        draw_sidebar(&mut buf, area, app);
        buf
    }

    #[test]
    fn sidebar_session_dot_marks_idle_and_running_workspaces() {
        assert_eq!(layout::display_width(SIDEBAR_INDICATOR_GLYPH), 1);
        let size = (80, 24);
        let (mut view, panes) = sample_view(size);
        let ws0 = view.state.workspaces[0].id;
        let ws1 = view.state.workspaces[1].id;
        view.running_workspaces.clear();
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        // Idle dots sit left of every workspace name: one cell of padding, one dot cell, one
        // gap cell, then the name/path at x + 3. Hit targets still cover the whole item.
        let buf = render(&app, size);
        assert_eq!(layout.sidebar_items.len(), 2);
        for item in &layout.sidebar_items {
            let rect = item.rect;
            let dot = &buf[(rect.x + 1, rect.y)];
            assert_eq!(dot.symbol(), SIDEBAR_INDICATOR_GLYPH);
            assert_eq!(dot.fg, app.theme.sidebar_indicator_idle);
            assert!(!dot.modifier.contains(Modifier::BOLD));
            assert_eq!(buf[(rect.x + 2, rect.y)].symbol(), " ");
            let ws = app
                .view
                .state
                .workspaces
                .iter()
                .find(|ws| ws.id == item.workspace)
                .expect("workspace");
            let first_name = ws.name.chars().next().expect("name char").to_string();
            assert_eq!(buf[(rect.x + 3, rect.y)].symbol(), first_name);
            assert_eq!(buf[(rect.x + 3, rect.y + 1)].symbol(), "/");
            assert_eq!(
                layout::hit_test(&layout, rect.x + 1, rect.y),
                Hit::SidebarItem(item.workspace)
            );
            assert_eq!(
                layout::hit_test(&layout, rect.x + 3, rect.y),
                Hit::SidebarItem(item.workspace)
            );
        }

        // Both active and inactive idle dots stay static idle at any pulse level.
        for level in [0u8, 8] {
            app.workspace_pulse_level = level;
            let buf = render(&app, size);
            for item in &layout.sidebar_items {
                assert_eq!(
                    buf[(item.rect.x + 1, item.rect.y)].fg,
                    app.theme.sidebar_indicator_idle
                );
            }
        }

        // A running active workspace uses the theme pulse ramp at the current level.
        app.view.running_workspaces = vec![ws0];
        app.workspace_pulse_level = 0;
        let buf = render(&app, size);
        let item0 = layout
            .sidebar_items
            .iter()
            .find(|item| item.workspace == ws0)
            .expect("active item")
            .rect;
        let item1 = layout
            .sidebar_items
            .iter()
            .find(|item| item.workspace == ws1)
            .expect("inactive item")
            .rect;
        let dot_level0 = buf[(item0.x + 1, item0.y)].fg;
        assert_eq!(dot_level0, app.theme.sidebar_indicator_pulse[0]);
        assert_eq!(dot_level0, app.theme.workspace_indicator(true, true, 0));
        assert_eq!(
            buf[(item1.x + 1, item1.y)].fg,
            app.theme.sidebar_indicator_idle
        );

        app.workspace_pulse_level = 8;
        let buf = render(&app, size);
        let dot_level8 = buf[(item0.x + 1, item0.y)].fg;
        assert_eq!(dot_level8, app.theme.sidebar_indicator_pulse[8]);
        assert_eq!(dot_level8, app.theme.workspace_indicator(true, true, 8));
        assert_ne!(dot_level8, dot_level0);

        // An inactive running workspace animates through the 70%-brightness ramp while the
        // active non-running workspace stays idle.
        app.view.running_workspaces = vec![ws1];
        app.workspace_pulse_level = 0;
        let buf = render(&app, size);
        let inactive_level0 = buf[(item1.x + 1, item1.y)].fg;
        assert_eq!(
            inactive_level0,
            app.theme.sidebar_indicator_inactive_pulse[0]
        );
        assert_eq!(
            inactive_level0,
            app.theme.workspace_indicator(false, true, 0)
        );
        assert_ne!(
            inactive_level0, app.theme.sidebar_indicator_idle,
            "inactive running dot is lit"
        );
        assert_eq!(
            buf[(item0.x + 1, item0.y)].fg,
            app.theme.sidebar_indicator_idle,
            "active non-running workspace stays idle"
        );

        app.workspace_pulse_level = 8;
        let buf = render(&app, size);
        let inactive_level8 = buf[(item1.x + 1, item1.y)].fg;
        assert_eq!(
            inactive_level8,
            app.theme.sidebar_indicator_inactive_pulse[8]
        );
        assert_eq!(
            inactive_level8,
            app.theme.workspace_indicator(false, true, 8)
        );
        assert_ne!(
            inactive_level8, inactive_level0,
            "inactive running dot animates across pulse steps"
        );
        assert_ne!(
            inactive_level0, app.theme.sidebar_indicator_pulse[0],
            "inactive running dot differs from the active ramp at the same level"
        );
        assert_ne!(
            inactive_level8, app.theme.sidebar_indicator_pulse[8],
            "inactive running dot differs from the active ramp at the brightest step"
        );
        assert_eq!(
            buf[(item0.x + 1, item0.y)].fg,
            app.theme.sidebar_indicator_idle
        );

        // With both workspaces running, the active dot uses the full-brightness ramp and the
        // inactive dot the 70% ramp at the same pulse level.
        app.view.running_workspaces = vec![ws0, ws1];
        app.workspace_pulse_level = 3;
        let buf = render(&app, size);
        let active_level3 = buf[(item0.x + 1, item0.y)].fg;
        let inactive_level3 = buf[(item1.x + 1, item1.y)].fg;
        assert_eq!(active_level3, app.theme.sidebar_indicator_pulse[3]);
        assert_eq!(
            inactive_level3,
            app.theme.sidebar_indicator_inactive_pulse[3]
        );
        assert_ne!(active_level3, inactive_level3);
    }

    #[test]
    fn sidebar_indicator_reserves_slot_and_truncates_at_min_width() {
        let name = "a-very-long-workspace-name";
        let path = "/very/long/path/for/truncation";
        let config = Config {
            sidebar_width: 8,
            show_paths: true,
            ..Config::default()
        };
        let expected_name_row = " ● a-v… ";
        let expected_path_row = "   /ve… ";
        for size in [(80, 24), (40, 24)] {
            let view = single_workspace_indicator_view(size, name, path, config.clone());
            assert_eq!(view.layout.sidebar.w, 8);
            assert_eq!(view.layout.sidebar_items.len(), 1);
            let item = view.layout.sidebar_items[0].clone();
            assert!(item.show_path);
            assert_eq!(item.rect, layout::Rect::new(0, 0, 8, 2));
            let sidebar = view.layout.sidebar;
            let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
            app.workspace_pulse_level = 2;
            let buf = render_sidebar_only(&app, size);
            assert_eq!(row_string(&buf, item.rect.y, sidebar.w), expected_name_row);
            assert_eq!(
                row_string(&buf, item.rect.y + 1, sidebar.w),
                expected_path_row
            );
            for y in 0..size.1 {
                for x in sidebar.right()..size.0 {
                    assert_eq!(
                        buf[(x, y)].symbol(),
                        "X",
                        "sidebar drawing must not overflow past {:?} at ({x},{y})",
                        sidebar
                    );
                }
            }
        }

        // With paths hidden the item is one row high; only the indicator and name are drawn.
        let no_paths = Config {
            sidebar_width: 8,
            show_paths: false,
            ..Config::default()
        };
        let size = (80, 24);
        let view = single_workspace_indicator_view(size, name, path, no_paths);
        assert_eq!(view.layout.sidebar_items.len(), 1);
        let item = view.layout.sidebar_items[0].clone();
        assert!(!item.show_path);
        assert_eq!(item.rect, layout::Rect::new(0, 0, 8, 1));
        let sidebar = view.layout.sidebar;
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        app.workspace_pulse_level = 3;
        let buf = render_sidebar_only(&app, size);
        assert_eq!(row_string(&buf, item.rect.y, sidebar.w), expected_name_row);
        assert!(
            row_string(&buf, item.rect.y + 1, sidebar.w)
                .trim()
                .is_empty()
        );
        assert_eq!(buf[(3, item.rect.y + 1)].symbol(), " ");
        for x in sidebar.right()..size.0 {
            assert_eq!(buf[(x, 0)].symbol(), "X");
        }
    }

    fn floating_sample(size: (u16, u16)) -> (SessionView, Vec<PaneDelta>) {
        floating_sample_at(size, 2, 0, 30, 10)
    }

    /// Like [`floating_sample`], but positions the floating pane at signed workspace-relative
    /// `(x, y)` with an explicit outer size, which may extend outside the workspace.
    fn floating_sample_at(
        size: (u16, u16),
        x: i32,
        y: i32,
        w: u16,
        h: u16,
    ) -> (SessionView, Vec<PaneDelta>) {
        let (mut view, _) = sample_view(size);
        let mut state = view.state.clone();
        let pane = ops::alloc_id(&mut state);
        {
            let ws = state.active_workspace_mut().expect("ws");
            let tab_id = ws.active_tab;
            let tab = ws
                .tabs
                .iter_mut()
                .find(|tab| Some(tab.id) == tab_id)
                .expect("active tab");
            tab.panes.insert(
                pane,
                crate::model::Pane {
                    id: pane,
                    cwd: PathBuf::from("/work/proj"),
                    argv: Vec::new(),
                    startup_command: None,
                    startup_command_delay_ms: 0,
                    title: None,
                },
            );
            tab.floating.push(crate::model::FloatingPane {
                pane,
                x,
                y,
                w,
                h,
                z: 1,
                minimized: false,
            });
        }
        view.state = state;
        view.runtime.push(PaneRuntimeView {
            pane,
            osc_title: None,
            exited: None,
        });
        view.focused = Some(pane);
        let layout = compute_layout(&view.state, &view.config, size.0, size.1);
        let left_pane = layout
            .panes
            .iter()
            .find(|pane| !pane.floating)
            .map(|pane| pane.pane)
            .expect("tiled pane");
        let mut deltas = Vec::new();
        for layout_pane in &layout.panes {
            let (content_w, content_h) = layout_pane.content_size();
            let cols = content_w.max(2);
            let rows = content_h.max(1);
            let text = if layout_pane.floating {
                "floaty".to_string()
            } else if layout_pane.pane == left_pane {
                "x".repeat(usize::from(cols))
            } else {
                "two".to_string()
            };
            deltas.push(pane_delta(layout_pane.pane, cols, rows, &text));
        }
        view.layout = layout;
        (view, deltas)
    }

    fn assert_outside_workspace_matches(
        buf: &Buffer,
        baseline: &Buffer,
        snapshot: &layout::LayoutSnapshot,
    ) {
        let workspace = snapshot.workspace;
        for y in 0..snapshot.rows {
            for x in 0..snapshot.cols {
                if workspace.contains(x, y) {
                    continue;
                }
                assert_eq!(
                    buf[(x, y)],
                    baseline[(x, y)],
                    "cell outside the workspace changed at ({x}, {y})"
                );
            }
        }
    }

    /// Renders `view` without any floating panes to provide the untouched chrome/background
    /// reference for clipping assertions.
    fn render_without_floating(
        view: &SessionView,
        panes: &[PaneDelta],
        size: (u16, u16),
    ) -> Buffer {
        let mut baseline_view = view.clone();
        baseline_view.layout.panes.retain(|pane| !pane.floating);
        let baseline_app =
            ClientApp::new(baseline_view, panes.to_vec(), Box::new(NoopTransport), size);
        render(&baseline_app, size)
    }

    fn single_pane_state() -> PersistedState {
        PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        )
        .0
    }

    fn add_split_pane(
        state: &mut PersistedState,
        target: PaneId,
        axis: crate::model::Axis,
        ratio: u16,
        title: Option<&str>,
    ) -> PaneId {
        let pane = ops::alloc_id(state);
        let cwd = state
            .active_tab()
            .and_then(|tab| tab.panes.get(&target))
            .map(|pane| pane.cwd.clone())
            .unwrap_or_default();
        let tab = state.active_tab_mut().expect("active tab");
        tab.panes.insert(
            pane,
            crate::model::Pane {
                id: pane,
                cwd,
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: title.map(str::to_string),
            },
        );
        assert!(ops::split_leaf(&mut tab.root, target, axis, pane, ratio));
        pane
    }

    fn session_view_for(
        state: PersistedState,
        focused: Option<PaneId>,
        size: (u16, u16),
    ) -> SessionView {
        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        SessionView {
            config,
            config_warning: None,
            state,
            runtime: Vec::new(),
            running_workspaces: Vec::new(),
            focused,
            layout,
        }
    }

    #[test]
    fn floating_pane_draws_cleared_frame_title_and_content_without_buttons() {
        let size = (90, 24);
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        assert!(floating.buttons.is_none());
        // Workspace is (24,2,66,21); the floating pane sits at workspace-relative (2,0).
        assert_eq!(floating.outer, layout::Rect::new(26, 2, 30, 10));
        assert_eq!(floating.content, layout::Rect::new(27, 3, 28, 8));

        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Top border: corners, title and no close/minimize button artifacts.
        let top = row_string(&buf, 2, size.0);
        assert!(top.contains("Shell"), "title missing: {top:?}");
        for forbidden in ["[×]", "[−]", "×", "−", "[", "]"] {
            assert!(
                !top.contains(forbidden),
                "button artifact {forbidden:?} found: {top:?}"
            );
        }
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].symbol(), "╭");
        assert_eq!(
            buf[(floating.outer.x + floating.outer.w - 1, floating.outer.y)].symbol(),
            "╮"
        );
        assert_eq!(buf[(floating.outer.x, floating.outer.y + 9)].symbol(), "╰");
        let title_span =
            layout::pane_title_span(floating.outer, "Shell", None).expect("title span");
        assert_eq!(title_span, layout::Rect::new(28, 2, 5, 1));
        assert_eq!(span_row_string(&buf, title_span), "Shell");
        // The right end of the top border is plain border, not a button area.
        for x in floating.outer.right() - 4..floating.outer.right() - 1 {
            assert_eq!(buf[(x, 2)].symbol(), "─", "cell {x}: {top:?}");
        }
        // Focused floating pane uses the accent border color for frame and title.
        let accent = app.theme.border_focused;
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].fg, accent);
        assert_eq!(buf[(title_span.x, title_span.y)].fg, accent);

        // The tiled row under the floating pane is cleared, not overwritten by old 'x' cells.
        // Column 25 is still the tiled pane content (outside the floating outer rect).
        assert_eq!(buf[(25, 3)].symbol(), "x");
        assert_eq!(buf[(26, 3)].symbol(), "│");
        let content_row: String = (27..56).map(|x| buf[(x, 3)].symbol().to_string()).collect();
        assert!(
            content_row.starts_with("floaty"),
            "content: {content_row:?}"
        );
        assert!(
            !content_row.contains('x'),
            "tiled cells bled through: {content_row:?}"
        );
        assert_eq!(buf[(33, 3)].symbol(), " ");
        assert_eq!(buf[(33, 3)].bg, Color::Reset);
    }

    #[test]
    fn clipped_floating_pane_left_draws_only_visible_workspace_slice() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, -5, 2, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let frame = floating.frame.expect("clipped pane carries signed frame");
        // Workspace starts at x=24; the frame begins five columns to its left in the sidebar.
        assert_eq!(layout.workspace, layout::Rect::new(24, 2, 66, 21));
        assert_eq!(frame, layout::SignedRect::new(19, 4, 22, 8));
        assert_eq!(floating.outer, layout::Rect::new(24, 4, 17, 8));
        assert_eq!(floating.content, layout::Rect::new(24, 5, 16, 6));

        let baseline = render_without_floating(&view, &panes, size);
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        // The true left border/title start offscreen, so the visible clip edge at x=24 shows
        // the middle of the title ("ll") with no fake corner or border at the clip column.
        let title_span = layout::signed_pane_title_span(frame, "Shell", None).expect("title");
        assert_eq!(title_span, layout::SignedRect::new(21, 4, 5, 1));
        assert_eq!(buf[(24, 4)].symbol(), "l");
        assert_eq!(buf[(25, 4)].symbol(), "l");
        assert_eq!(buf[(26, 4)].symbol(), " ");
        assert_ne!(buf[(24, 4)].symbol(), "╭");
        assert_eq!(buf[(27, 4)].symbol(), "─");
        assert_eq!(buf[(39, 4)].symbol(), "─");
        assert_eq!(buf[(40, 4)].symbol(), "╮");

        // Content glyphs keep their full-frame offsets: visible column 24 is content col 4.
        assert_eq!(buf[(24, 5)].symbol(), "t");
        assert_eq!(buf[(25, 5)].symbol(), "y");
        assert_eq!(buf[(26, 5)].symbol(), " ");
        assert_eq!(buf[(40, 5)].symbol(), "│");
        assert_eq!(buf[(24, 6)].symbol(), " ");
        assert_eq!(buf[(24, 11)].symbol(), "─");
        assert_eq!(buf[(40, 11)].symbol(), "╯");
        assert_ne!(buf[(24, 11)].symbol(), "╰");
    }

    #[test]
    fn clipped_floating_pane_right_and_bottom_draw_only_visible_workspace_slice() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, 55, 15, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let frame = floating.frame.expect("clipped pane carries signed frame");
        // Workspace ends at (90, 23); the frame extends 9 columns past the right edge and two
        // rows past the bottom edge into the hint bar.
        assert_eq!(frame, layout::SignedRect::new(79, 17, 22, 8));
        assert_eq!(floating.outer, layout::Rect::new(79, 17, 11, 6));
        assert_eq!(floating.content, layout::Rect::new(80, 18, 10, 5));

        let baseline = render_without_floating(&view, &panes, size);
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        let top: String = (79..90)
            .map(|x| buf[(x, 17)].symbol().to_string())
            .collect();
        assert_eq!(top, "╭ Shell ───");
        assert_ne!(buf[(89, 17)].symbol(), "╮");
        // Content at the visible clip edge continues without a fake right border.
        assert_eq!(buf[(79, 18)].symbol(), "│");
        assert_eq!(buf[(80, 18)].symbol(), "f");
        assert_eq!(buf[(85, 18)].symbol(), "y");
        assert_eq!(buf[(89, 18)].symbol(), " ");
        assert_ne!(buf[(89, 18)].symbol(), "│");
        // Bottom border lies outside the workspace so the last visible row is still content.
        assert_eq!(buf[(79, 22)].symbol(), "│");
        assert_eq!(buf[(89, 22)].symbol(), " ");
        assert_ne!(buf[(89, 22)].symbol(), "╯");
    }

    #[test]
    fn clipped_floating_pane_wide_glyph_at_visible_right_edge_is_blanked() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, 55, 15, 22, 8);
        let floating = view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        {
            let vp = app
                .viewports
                .get_mut(&floating.pane)
                .expect("floating viewport");
            // Content column 9 maps to screen column 89, the last visible workspace column.
            vp.lines[0][9] = CellWire("中".to_string(), 0xFF0000, 0x00FF00, 0);
            vp.lines[0][10] = CellWire(String::new(), 0xFF0000, 0x00FF00, 0);
        }
        let buf = render(&app, size);
        let cell = &buf[(89, 18)];
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.fg, Color::Rgb(0xFF, 0x00, 0x00));
        assert_eq!(cell.bg, Color::Rgb(0x00, 0xFF, 0x00));
    }

    #[test]
    fn clipped_floating_pane_top_keeps_tab_bar_and_content_source_offset() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, 2, -2, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let frame = floating.frame.expect("clipped pane carries signed frame");
        // The frame starts at screen row 0; its top border/title and first content row lie in
        // the tab bar rows and are clipped to the workspace starting at row 2.
        assert_eq!(frame, layout::SignedRect::new(26, 0, 22, 8));
        assert_eq!(floating.outer, layout::Rect::new(26, 2, 22, 6));
        assert_eq!(floating.content, layout::Rect::new(27, 2, 20, 5));

        let baseline = render_without_floating(&view, &panes, size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        {
            let vp = app
                .viewports
                .get_mut(&floating.pane)
                .expect("floating viewport");
            // Viewport row 1 is the first visible content row (local frame row 2 at screen y=2).
            vp.lines[1][0] = CellWire("V".to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0);
            vp.lines[1][1] = CellWire("E".to_string(), DEFAULT_COLOR, DEFAULT_COLOR, 0);
        }
        let buf = render(&app, size);
        assert_outside_workspace_matches(&buf, &baseline, &layout);
        assert!(!row_string(&buf, 0, size.0).contains("Shell"));
        assert!(!row_string(&buf, 1, size.0).contains("Shell"));
        // No fake top border at the workspace clip edge; content row 1 starts at (27, 2).
        assert_eq!(buf[(26, 2)].symbol(), "│");
        assert_eq!(buf[(27, 2)].symbol(), "V");
        assert_eq!(buf[(28, 2)].symbol(), "E");
        assert_eq!(buf[(47, 2)].symbol(), "│");
        assert_ne!(buf[(27, 2)].symbol(), "─");
        // The true bottom border is visible inside the workspace.
        assert_eq!(buf[(26, 7)].symbol(), "╰");
        assert_eq!(buf[(27, 7)].symbol(), "─");
        assert_eq!(buf[(47, 7)].symbol(), "╯");
    }

    #[test]
    fn fully_offscreen_floating_pane_draws_nothing() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, -100, 2, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let frame = floating
            .frame
            .expect("signed frame retained when fully outside");
        assert_eq!(frame, layout::SignedRect::new(-76, 4, 22, 8));
        assert_eq!(floating.outer, layout::Rect::new(24, 2, 0, 0));
        assert_eq!(floating.content, layout::Rect::new(24, 2, 0, 0));

        let baseline = render_without_floating(&view, &panes, size);
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        for y in 0..size.1 {
            for x in 0..size.0 {
                assert_eq!(
                    buf[(x, y)],
                    baseline[(x, y)],
                    "fully offscreen floating pane wrote ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn minimized_floating_pane_draws_only_in_the_right_side_of_the_hint_bar() {
        let size = (90, 24);
        let (mut view, panes) = floating_sample(size);
        let tab = view.state.active_tab_mut().unwrap();
        tab.floating[0].minimized = true;
        tab.active_pane = crate::model::ops::last_leaf(&tab.root);
        view.focused = tab.active_pane;
        view.layout = layout::compute_layout(&view.state, &view.config, size.0, size.1);
        let item = view.layout.minimized_panes[0].rect;
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let bottom = row_string(&buf, size.1 - 1, size.0);
        assert!(bottom.contains("[Shell]"), "bottom bar: {bottom:?}");
        assert_eq!(buf[(item.right() - 1, item.y)].symbol(), "]");
        let top = row_string(&buf, 2, size.0);
        assert!(
            !top.contains("[−]"),
            "minimized pane draws no button: {top:?}"
        );
        assert!(
            !top.contains("[×]"),
            "minimized pane draws no button: {top:?}"
        );
        assert!(!row_string(&buf, 3, size.0).contains("floaty"));
    }

    #[test]
    fn zoomed_pane_draws_localized_badge_in_top_right_and_hides_other_panes() {
        let size = (90, 24);
        for (lang, badge_text) in [(Lang::En, " ZOOM "), (Lang::Ru, " ЗУМ ")] {
            let (mut view, _) = sample_view(size);
            view.config.language = lang;
            let pane = view
                .layout
                .panes
                .iter()
                .find(|pane| !pane.floating)
                .expect("tiled pane")
                .pane;
            let zoomed = layout::compute_layout_with(
                &view.state,
                &view.config,
                size.0,
                size.1,
                Some(pane),
                None,
            );
            assert_eq!(zoomed.zoomed_pane, Some(pane));
            assert_eq!(zoomed.panes.len(), 1);
            let content = zoomed.panes[0].content;
            let delta = pane_delta(pane, content.w.max(2), content.h.max(1), "zoomed");
            view.layout = zoomed.clone();
            view.focused = Some(pane);
            let app = ClientApp::new(view, vec![delta], Box::new(NoopTransport), size);
            let buf = render(&app, size);
            let outer = zoomed.panes[0].outer;
            let top = row_string(&buf, outer.y, size.0);
            assert!(
                top.contains(badge_text),
                "badge ({lang:?}) missing from top border: {top:?}"
            );
            let badge_width = layout::display_width(badge_text) as u16;
            let badge_x = outer.right() - 2 - badge_width;
            let badge = &buf[(badge_x, outer.y)];
            assert_eq!(badge.symbol(), " ");
            assert_eq!(badge.fg, app.theme.text_accent);
            assert!(badge.modifier.contains(Modifier::BOLD));
            assert_eq!(
                buf[(outer.right() - 1, outer.y)].symbol(),
                "╮",
                "badge sits just left of the top-right corner"
            );
            assert_eq!(buf[(outer.right() - 2, outer.y)].symbol(), "─");
            // The zoomed pane fills the workspace and no other pane frame is drawn.
            assert_eq!(buf[(outer.x, outer.y)].symbol(), "╭");
            assert_eq!(outer, zoomed.workspace);
        }
    }

    #[test]
    fn zoomed_floating_pane_fills_workspace_with_badge_and_no_controls() {
        let size = (90, 24);
        for (lang, badge_text) in [(Lang::En, " ZOOM "), (Lang::Ru, " ЗУМ ")] {
            let (mut view, _) = floating_sample(size);
            view.config.language = lang;
            let pane = view
                .layout
                .panes
                .iter()
                .find(|pane| pane.floating)
                .expect("floating pane")
                .pane;
            let zoomed = layout::compute_layout_with(
                &view.state,
                &view.config,
                size.0,
                size.1,
                Some(pane),
                None,
            );
            assert_eq!(zoomed.zoomed_pane, Some(pane));
            assert_eq!(zoomed.panes.len(), 1);
            let zoomed_pane = zoomed.panes[0].clone();
            assert!(zoomed_pane.floating);
            assert_eq!(zoomed_pane.outer, zoomed.workspace);
            assert!(zoomed_pane.buttons.is_none());
            let content = zoomed_pane.content;
            let delta = pane_delta(pane, content.w.max(2), content.h.max(1), "zoomed");
            view.layout = zoomed.clone();
            view.focused = Some(pane);
            let app = ClientApp::new(view, vec![delta], Box::new(NoopTransport), size);
            let buf = render(&app, size);
            let outer = zoomed_pane.outer;
            let top = row_string(&buf, outer.y, size.0);
            assert!(
                top.contains(badge_text),
                "badge ({lang:?}) missing from top border: {top:?}"
            );
            let title = if lang == Lang::En {
                "Shell"
            } else {
                "Оболочка"
            };
            assert!(top.contains(title), "title missing: {top:?}");
            for forbidden in ["[−]", "[×]", "×", "−", "[", "]"] {
                assert!(
                    !top.contains(forbidden),
                    "button artifact {forbidden:?} found: {top:?}"
                );
            }
            let badge = layout::zoom_badge_rect(outer, badge_text).expect("badge rect");
            assert_eq!(badge.right(), outer.right() - 2, "badge is right-aligned");
            let badge_cell = &buf[(badge.x, outer.y)];
            assert_eq!(badge_cell.fg, app.theme.text_accent);
            assert!(badge_cell.modifier.contains(Modifier::BOLD));
            assert_eq!(buf[(outer.right() - 2, outer.y)].symbol(), "─");
            assert_eq!(buf[(outer.x, outer.y)].symbol(), "╭");
            assert_eq!(buf[(outer.right() - 1, outer.y)].symbol(), "╮");
        }
    }

    #[test]
    fn multiple_minimized_floating_chips_are_compact_with_single_cell_gap() {
        let size = (90, 24);
        let (mut view, _) = floating_sample(size);
        let first = view
            .state
            .active_tab()
            .and_then(|tab| tab.floating.first())
            .map(|entry| entry.pane)
            .expect("first floating pane");
        let second = ops::alloc_id(&mut view.state);
        {
            let tab = view.state.active_tab_mut().expect("active tab");
            let meta = crate::model::Pane {
                id: second,
                cwd: PathBuf::from("/work/proj"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: Some("logs".to_string()),
            };
            tab.panes.insert(second, meta);
            tab.panes.get_mut(&first).expect("first pane").title = Some("api".to_string());
            for entry in &mut tab.floating {
                entry.minimized = true;
            }
            tab.floating.push(crate::model::FloatingPane {
                pane: second,
                x: 4,
                y: 2,
                w: 24,
                h: 8,
                z: 2,
                minimized: true,
            });
        }
        view.layout = layout::compute_layout(&view.state, &view.config, size.0, size.1);
        let items = view.layout.minimized_panes.clone();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].rect.w, 5, "[api]");
        assert_eq!(items[1].rect.w, 6, "[logs]");
        assert_eq!(items[1].rect.x, items[0].rect.right() + 1);
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let bottom = row_string(&buf, size.1 - 1, size.0);
        assert!(
            bottom.contains("[api] [logs]"),
            "compact minimized chips: {bottom:?}"
        );
        let gap_x = items[0].rect.right();
        assert_eq!(buf[(gap_x, items[0].rect.y)].symbol(), " ");
        assert!(
            !bottom.contains("[1]") && !bottom.contains("[2]"),
            "chips show titles, not fixed index slots: {bottom:?}"
        );
    }

    #[test]
    fn inactive_floating_pane_uses_the_inactive_border_color() {
        let size = (90, 24);
        let (mut view, panes) = floating_sample(size);
        // Focus a tiled pane instead of the floating pane.
        let tiled_focus = view
            .layout
            .panes
            .iter()
            .find(|pane| !pane.floating && pane.pane != view.layout.panes[0].pane)
            .map(|pane| pane.pane)
            .expect("right tiled pane");
        view.focused = Some(tiled_focus);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating")
            .clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_eq!(
            buf[(floating.outer.x, floating.outer.y)].fg,
            app.theme.border_unfocused
        );
        let title_span =
            layout::pane_title_span(floating.outer, "Shell", None).expect("title span");
        assert_eq!(
            buf[(title_span.x, title_span.y)].fg,
            app.theme.border_unfocused
        );
        // The focused tiled pane keeps the accent color.
        let focused_outer = layout
            .panes
            .iter()
            .find(|pane| pane.pane == tiled_focus)
            .expect("focused pane")
            .outer;
        assert_eq!(
            buf[(focused_outer.x, focused_outer.y)].fg,
            app.theme.border_focused
        );

        // Hovering the inactive floating pane title glyphs lightens only its title span with its
        // own base border color, never the accent or the focused-border hover.
        app.pointer = Some((title_span.x, title_span.y));
        let buf = render(&app, size);
        for x in title_span.x..title_span.right() {
            assert_eq!(buf[(x, title_span.y)].fg, app.theme.border_hover);
        }
        assert_eq!(
            buf[(floating.outer.x, floating.outer.y)].fg,
            app.theme.border_unfocused
        );
        assert_ne!(app.theme.border_hover, app.theme.border_focused_hover);
        assert_ne!(app.theme.border_hover, app.theme.accent);

        // Hovering the inactive left edge highlights that whole side with the same token.
        let edge_at = (floating.outer.x, floating.outer.y + 3);
        app.pointer = Some(edge_at);
        let buf = render(&app, size);
        assert_eq!(buf[edge_at].fg, app.theme.border_hover);
        assert_eq!(
            buf[(floating.outer.right() - 1, floating.outer.y + 3)].fg,
            app.theme.border_unfocused
        );
    }
    #[test]
    fn hint_bar_is_contextual_styled_and_localized() {
        use crate::client::hints::FocusArea;
        use crate::layout::Hit;

        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let hint_y = layout.hint_bar.y;
        assert_eq!(layout.hint_bar, layout::Rect::new(0, 23, 90, 1));
        let buf = render(&app, size);
        let row = row_string(&buf, hint_y, size.0);
        assert!(row.contains("Ctrl+b c"), "pane hints: {row:?}");
        assert!(row.contains("New tab"), "pane hints: {row:?}");
        assert!(row.contains("Split right"), "pane hints: {row:?}");
        assert_eq!(buf[(0, hint_y)].fg, app.theme.hint_bar_key_fg);
        assert_eq!(buf[(0, hint_y)].bg, Color::Reset);
        // The label after "Ctrl+b c " uses the label token.
        assert_eq!(buf[(9, hint_y)].fg, app.theme.hint_bar_fg);

        // Without a focused pane, the last clicked area selects the hint list.
        app.view.focused = None;
        app.focus_area = FocusArea::Sidebar;
        let buf = render(&app, size);
        let row = row_string(&buf, hint_y, size.0);
        assert!(row.contains("New workspace"), "sidebar hints: {row:?}");
        assert!(row.contains("New tab"), "sidebar hints: {row:?}");
        assert!(!row.contains("Right-click"), "mouse hints removed: {row:?}");
        assert!(!row.contains("Drag"), "mouse hints removed: {row:?}");

        // Menu and dialog overlays override the area hints.
        app.open_menu(
            MenuKind::PaneBorder { pane: 3 },
            crate::model::Pos { x: 4, y: 4 },
        );
        let buf = render(&app, size);
        let row = row_string(&buf, hint_y, size.0);
        assert!(row.contains("Select"), "menu hints: {row:?}");
        assert!(row.contains("Run"), "menu hints: {row:?}");
        assert!(row.contains("Close"), "menu hints: {row:?}");

        app.menu = None;
        app.open_settings();
        let buf = render(&app, size);
        // While a dialog is open the bottom bar no longer shows the contextual workspace hints;
        // the dialog's own hint line lives directly under the dialog border.
        let bottom_row = row_string(&buf, hint_y, size.0);
        assert!(
            !bottom_row.contains("Split right"),
            "bottom bar: {bottom_row:?}"
        );
        assert!(
            !bottom_row.contains("Right-click"),
            "bottom bar: {bottom_row:?}"
        );
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        assert_eq!(dialog_layout.hint.y, dialog_layout.rect.bottom());
        assert_eq!(dialog_layout.hint.x, dialog_layout.rect.x + 1);
        assert_eq!(dialog_layout.hint.width, dialog_layout.rect.width - 2);
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("Field"), "dialog hints: {row:?}");
        assert!(row.contains("List"), "dialog hints: {row:?}");
        assert!(row.contains("Save"), "dialog hints: {row:?}");
        assert!(row.contains("Cancel"), "dialog hints: {row:?}");
        assert!(row.contains("…"), "overflow ellipsis: {row:?}");
        assert!(
            !row.contains("Shift+? Hint"),
            "hidden fifth hint is on the next page: {row:?}"
        );
        let leading = row.chars().take_while(|c| *c == ' ').count();
        let trailing = row.chars().rev().take_while(|c| *c == ' ').count();
        assert!(leading > 0, "dialog hints are left-aligned: {row:?}");
        assert!(
            leading.abs_diff(trailing) <= 1,
            "dialog hints not centered: leading {leading}, trailing {trailing}: {row:?}"
        );
        let key_x = (0..size.0)
            .find(|&x| buf[(x, dialog_layout.hint.y)].fg == app.theme.hint_bar_key_fg)
            .expect("dialog hint key cell");
        assert_eq!(
            buf[(key_x, dialog_layout.hint.y)].fg,
            app.theme.hint_bar_key_fg
        );

        // Clicking the ellipsis navigates to the hint that did not fit.
        let ellipsis_x = (dialog_layout.hint.x..dialog_layout.hint.x + dialog_layout.hint.width)
            .find(|&x| buf[(x, dialog_layout.hint.y)].symbol() == "…")
            .expect("dialog ellipsis cell");
        app.handle_term(crossterm::event::Event::Mouse(
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: ellipsis_x,
                row: dialog_layout.hint.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        ));
        let buf = render(&app, size);
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("…"), "back ellipsis: {row:?}");
        assert!(row.contains("Shift+? Hint"), "dialog hints: {row:?}");

        // Russian hints are localized too (under the dialog) and paginate the same way.
        app.view.config.language = Lang::Ru;
        let buf = render(&app, size);
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::Ru, size);
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("Сохранить"), "RU dialog hints: {row:?}");
        assert!(row.contains("Отмена"), "RU dialog hints: {row:?}");
        assert!(row.contains("…"), "RU overflow ellipsis: {row:?}");
        assert!(
            !row.contains("Подсказка"),
            "RU description hint is on the next page: {row:?}"
        );
        let ellipsis_x = (dialog_layout.hint.x..dialog_layout.hint.x + dialog_layout.hint.width)
            .find(|&x| buf[(x, dialog_layout.hint.y)].symbol() == "…")
            .expect("RU dialog ellipsis cell");
        app.handle_term(crossterm::event::Event::Mouse(
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: ellipsis_x,
                row: dialog_layout.hint.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        ));
        let buf = render(&app, size);
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("…"), "RU back ellipsis: {row:?}");
        assert!(row.contains("Подсказка"), "RU dialog hints: {row:?}");
        assert!(row.contains("Shift+?"), "RU dialog hints: {row:?}");
        app.dialog = None;
        app.focus_area = FocusArea::Sidebar;
        let buf = render(&app, size);
        let row = row_string(&buf, hint_y, size.0);
        assert!(
            !row.contains("Правый клик"),
            "RU mouse hints removed: {row:?}"
        );
        assert!(!row.contains("Тянуть"), "RU mouse hints removed: {row:?}");
        assert!(row.contains("Новый воркспейс"), "RU sidebar hints: {row:?}");

        // Narrow screens truncate the line instead of overflowing.
        let small = (20, 5);
        let app = ClientApp::new(
            session_view_small(small),
            Vec::new(),
            Box::new(NoopTransport),
            small,
        );
        let buf = render(&app, small);
        let row = row_string(&buf, 4, 20);
        assert!(!row.trim().is_empty());
        assert_eq!(row.chars().count(), 20);

        // Clicking the hint bar is its own hit region.
        let hit = layout::hit_test(&layout, 0, hint_y);
        assert_eq!(hit, Hit::HintBar);
    }

    #[test]
    fn hover_highlights_chrome_without_touching_state() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let active_tab = view.state.active_workspace().and_then(|ws| ws.active_tab);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        // Hover an inactive tab title.
        let inactive_tab = layout
            .tab_items
            .iter()
            .find(|item| Some(item.tab) != active_tab)
            .expect("inactive tab")
            .clone();
        app.pointer = Some((inactive_tab.rect.x + 1, inactive_tab.rect.y));
        let buf = render(&app, size);
        let cell = &buf[(inactive_tab.rect.x + 3, inactive_tab.rect.y)];
        assert_eq!(cell.fg, app.theme.tab_hover_fg);
        assert_eq!(cell.bg, Color::Reset);
        assert_eq!(
            buf[(inactive_tab.rect.x, inactive_tab.rect.y)].fg,
            app.theme.tab_hover_border
        );

        // Hover the tab close button (the glyph is centered in the 3-cell close hit rect).
        let close_glyph = (inactive_tab.close.x + 1, inactive_tab.close.y);
        app.pointer = Some(close_glyph);
        let buf = render(&app, size);
        assert_eq!(buf[close_glyph].fg, app.theme.tab_close_hover_fg);

        // Hover the add-tab button.
        let add = layout.add_tab_button.expect("add button");
        app.pointer = Some((add.x + 1, add.y));
        let buf = render(&app, size);
        assert_eq!(buf[(add.x + 1, add.y)].fg, app.theme.tab_add_hover_fg);

        // The help button sits at the right end of the tab bar and highlights on hover.
        let help = layout.help_button.expect("help button");
        assert_eq!(
            help.x + help.w,
            layout.tab_bar.x + layout.tab_bar.w,
            "help button is anchored to the right edge of the tab bar"
        );
        let help_text: String = (0..help.w)
            .map(|dx| buf[(help.x + dx, help.y)].symbol().to_string())
            .collect();
        assert_eq!(help_text, " ? ");
        assert_eq!(buf[(help.x + 1, help.y)].fg, app.theme.tab_add_fg);
        app.pointer = Some((help.x + 1, help.y));
        let buf = render(&app, size);
        assert_eq!(buf[(help.x + 1, help.y)].fg, app.theme.tab_add_hover_fg);
        assert_eq!(buf[(help.x + 1, help.y)].bg, Color::Reset);

        // Hover a split divider adjacent to the focused pane: the full drag line uses the
        // focused border hover (lighter accent), not the inactive border hover.
        let divider = layout.dividers.first().expect("divider").clone();
        let divider_at = (divider.band.x, divider.band.y + 2);
        app.pointer = Some(divider_at);
        let buf = render(&app, size);
        assert_eq!(buf[divider_at].fg, app.theme.border_focused_hover);
        assert_ne!(buf[divider_at].fg, app.theme.border_drag_hover);

        // Hover the sidebar resize edge.
        let resize_at = (layout.sidebar.right() - 1, 5);
        app.pointer = Some(resize_at);
        let buf = render(&app, size);
        assert_eq!(buf[resize_at].fg, app.theme.border_drag_hover);

        // Hover the collapsed-sidebar expand arrow.
        let (mut view, panes) = sample_view(size);
        view.state.sidebar_collapsed = true;
        view.layout = compute_layout(&view.state, &view.config, size.0, size.1);
        let toggle = view.layout.sidebar_toggle.expect("expand toggle");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.pointer = Some((toggle.x, toggle.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(toggle.x, toggle.y)].fg,
            app.theme.sidebar_toggle_hover_fg
        );
        // The toggle glyph points right when the sidebar is collapsed and left when it is open.
        let (view, panes) = sample_view(size);
        let toggle = view.layout.sidebar_toggle.expect("collapse toggle");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.pointer = Some((toggle.x + 1, toggle.y));
        let buf = render(&app, size);
        assert_eq!(buf[(toggle.x + 1, toggle.y)].symbol(), "‹");
        assert_eq!(
            buf[(toggle.x + 1, toggle.y)].fg,
            app.theme.sidebar_toggle_hover_fg
        );
    }

    #[test]
    fn tiled_title_hover_highlights_only_title_text_cells() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let focused = layout
            .panes
            .iter()
            .find(|pane| pane.pane == view.focused.expect("focused"))
            .expect("focused layout")
            .clone();
        let label = "editor";
        let span = layout::pane_title_span(focused.outer, label, None).expect("title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        // Hovering the focused pane's title glyphs lightens only the title span.
        app.pointer = Some((span.x, span.y));
        let buf = render(&app, size);
        for x in span.x..span.right() {
            assert_eq!(
                buf[(x, span.y)].fg,
                app.theme.border_focused_hover,
                "title glyph at {x}"
            );
        }
        assert_eq!(
            buf[(focused.outer.x, focused.outer.y)].fg,
            app.theme.border_focused
        );
        assert_eq!(
            buf[(focused.outer.x + 1, focused.outer.y)].fg,
            app.theme.border_focused,
            "leading title padding is not part of the title glyph span"
        );
        assert_eq!(
            buf[(span.right() + 2, span.y)].fg,
            app.theme.border_focused,
            "border dashes are not highlighted by title hover"
        );

        // Hovering a non-title top border cell of the focused pane does nothing when it is not
        // the lower row of a vertical split above a divider.
        app.pointer = Some((focused.outer.x + 1, focused.outer.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(focused.outer.x + 1, focused.outer.y)].fg,
            app.theme.border_focused
        );
        assert_eq!(buf[(span.x, span.y)].fg, app.theme.border_focused);

        // Hovering content inside the focused pane never recolors its border.
        let content_at = (focused.content.x + 1, focused.content.y + 1);
        app.pointer = Some(content_at);
        let buf = render(&app, size);
        assert_eq!(
            buf[(focused.outer.x, focused.outer.y)].fg,
            app.theme.border_focused
        );
        assert_eq!(
            buf[(focused.outer.x + 1, focused.outer.y)].fg,
            app.theme.border_focused
        );
    }

    #[test]
    fn floating_hover_highlights_exact_sides_corners_title_and_zoom() {
        let size = (90, 24);
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let outer = floating.outer;
        let title_span =
            layout::pane_title_span(outer, "Shell", None).expect("floating title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let base = app.theme.border_focused;
        let hover = app.theme.border_focused_hover;
        assert_ne!(base, hover);

        // Pointer on a top border non-title cell highlights the whole top edge line only.
        app.pointer = Some((outer.x + 1, outer.y));
        let buf = render(&app, size);
        for x in outer.x..outer.right() {
            assert_eq!(buf[(x, outer.y)].fg, hover, "top edge ({x})");
        }
        assert_eq!(buf[(outer.x, outer.y + 3)].fg, base);
        assert_eq!(buf[(outer.right() - 1, outer.y + 3)].fg, base);
        assert_eq!(buf[(outer.x + 5, outer.bottom() - 1)].fg, base);

        // Title glyph hover highlights only the rendered title glyphs, not the ring.
        app.pointer = Some((title_span.x, title_span.y));
        let buf = render(&app, size);
        for x in title_span.x..title_span.right() {
            assert_eq!(buf[(x, title_span.y)].fg, hover, "title glyph ({x})");
        }
        assert_eq!(buf[(outer.x, outer.y)].fg, base, "top-left corner");
        assert_eq!(buf[(outer.x + 1, outer.y)].fg, base, "leading padding");
        assert_eq!(
            buf[(outer.right() - 2, outer.y)].fg,
            base,
            "border dash at the right end"
        );
        assert_eq!(buf[(outer.x, outer.y + 3)].fg, base);

        // Each non-corner side highlights only its own full line.
        let cases: [((u16, u16), Edge); 4] = [
            ((outer.x + 10, outer.y), Edge::Top),
            ((outer.x + 10, outer.bottom() - 1), Edge::Bottom),
            ((outer.x, outer.y + 4), Edge::Left),
            ((outer.right() - 1, outer.y + 4), Edge::Right),
        ];
        for ((col, row), edge) in cases {
            app.pointer = Some((col, row));
            let buf = render(&app, size);
            let edge_coords: Vec<(u16, u16)> = match edge {
                Edge::Top => (outer.x..outer.right()).map(|x| (x, outer.y)).collect(),
                Edge::Bottom => (outer.x..outer.right())
                    .map(|x| (x, outer.bottom() - 1))
                    .collect(),
                Edge::Left => (outer.y..outer.bottom()).map(|y| (outer.x, y)).collect(),
                Edge::Right => (outer.y..outer.bottom())
                    .map(|y| (outer.right() - 1, y))
                    .collect(),
            };
            for (x, y) in &edge_coords {
                assert_eq!(buf[(*x, *y)].fg, hover, "{edge:?} cell ({x},{y})");
            }
            // A cell on the opposite side (never a corner) stays at the base color.
            let opposite = match edge {
                Edge::Top => (outer.x + 5, outer.bottom() - 1),
                Edge::Bottom => (outer.x + 5, outer.y),
                Edge::Left => (outer.right() - 1, outer.y + 4),
                Edge::Right => (outer.x, outer.y + 4),
            };
            assert_eq!(
                buf[(opposite.0, opposite.1)].fg,
                base,
                "opposite side after hovering {edge:?}"
            );
            // Sideways cells not on the highlighted line stay base too.
            match edge {
                Edge::Top | Edge::Bottom => {
                    assert_eq!(buf[(outer.x, outer.y + 4)].fg, base);
                    assert_eq!(buf[(outer.right() - 1, outer.y + 4)].fg, base);
                }
                Edge::Left | Edge::Right => {
                    assert_eq!(buf[(outer.x + 5, outer.y)].fg, base);
                    assert_eq!(buf[(outer.x + 5, outer.bottom() - 1)].fg, base);
                }
            }
        }

        // Each corner highlights both touching lines and no others.
        let corner_cases: [((u16, u16), bool, bool); 4] = [
            ((outer.x, outer.y), true, false),
            ((outer.right() - 1, outer.y), true, true),
            ((outer.x, outer.bottom() - 1), false, false),
            ((outer.right() - 1, outer.bottom() - 1), false, true),
        ];
        for ((col, row), top, right_side) in corner_cases {
            app.pointer = Some((col, row));
            let buf = render(&app, size);
            let top_y = if top { outer.y } else { outer.bottom() - 1 };
            for x in outer.x..outer.right() {
                assert_eq!(
                    buf[(x, top_y)].fg,
                    hover,
                    "corner ({col},{row}) horizontal line"
                );
            }
            let side_x = if right_side {
                outer.right() - 1
            } else {
                outer.x
            };
            for y in outer.y..outer.bottom() {
                assert_eq!(
                    buf[(side_x, y)].fg,
                    hover,
                    "corner ({col},{row}) vertical line"
                );
            }
            // The opposite horizontal line away from the vertical side stays base.
            let other_y = if top { outer.bottom() - 1 } else { outer.y };
            let other_x = if right_side {
                outer.x + 5
            } else {
                outer.right() - 5
            };
            assert_eq!(
                buf[(other_x, other_y)].fg,
                base,
                "opposite line after corner ({col},{row})"
            );
        }

        // Content hover highlights nothing.
        app.pointer = Some((floating.content.x + 1, floating.content.y + 1));
        let buf = render(&app, size);
        assert_eq!(buf[(outer.x, outer.y)].fg, base);
        assert_eq!(buf[(title_span.x, title_span.y)].fg, base);

        // Zoomed floating pane: edges are a resize no-op so they never highlight, while the
        // title still highlights and can toggle zoom back.
        let (mut view, _) = floating_sample(size);
        let pane_id = view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        let zoomed = layout::compute_layout_with(
            &view.state,
            &view.config,
            size.0,
            size.1,
            Some(pane_id),
            None,
        );
        let zoomed_pane = zoomed.panes[0].clone();
        let zoomed_outer = zoomed_pane.outer;
        let badge_text = i18n::t(Lang::En, "pane.zoomed_badge");
        let badge = layout::zoom_badge_rect(zoomed_outer, badge_text).expect("badge rect");
        let zoomed_span =
            layout::pane_title_span(zoomed_outer, "Shell", Some(badge.w)).expect("title span");
        view.layout = zoomed;
        view.focused = Some(pane_id);
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let base = app.theme.border_focused;
        let hover = app.theme.border_focused_hover;

        app.pointer = Some((zoomed_outer.x, zoomed_outer.y + 5));
        let buf = render(&app, size);
        assert_eq!(buf[(zoomed_outer.x, zoomed_outer.y + 5)].fg, base);
        assert_eq!(
            buf[(zoomed_outer.x + 5, zoomed_outer.bottom() - 1)].fg,
            base
        );
        assert_eq!(buf[(badge.x, badge.y)].fg, app.theme.text_accent);

        app.pointer = Some((zoomed_span.x, zoomed_span.y));
        let buf = render(&app, size);
        for x in zoomed_span.x..zoomed_span.right() {
            assert_eq!(buf[(x, zoomed_span.y)].fg, hover, "zoomed title ({x})");
        }
        assert_eq!(buf[(zoomed_outer.x, zoomed_outer.y)].fg, base);
        assert_eq!(buf[(badge.x, badge.y)].fg, app.theme.text_accent);
        assert_eq!(buf[(zoomed_outer.x, zoomed_outer.y + 5)].fg, base);
    }

    #[test]
    fn dialog_buttons_and_menu_items_highlight_on_hover() {
        use crate::client::dialogs::dialog_layout;

        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.open_settings();
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let layout = dialog_layout(&dialog, Lang::En, size);
        app.pointer = Some((layout.save.x, layout.save.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(layout.save.x, layout.save.y)].fg,
            app.theme.dialog_button_hover_fg
        );
        assert_eq!(
            buf[(layout.cancel.x, layout.cancel.y)].fg,
            app.theme.dialog_button_fg
        );

        app.pointer = Some((layout.cancel.x, layout.cancel.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(layout.cancel.x, layout.cancel.y)].fg,
            app.theme.dialog_button_hover_fg
        );
        assert_eq!(
            buf[(layout.save.x, layout.save.y)].fg,
            app.theme.dialog_button_primary_fg
        );

        // Hovered menu rows use the selected style.
        app.dialog = None;
        app.open_menu(
            MenuKind::PaneBorder { pane: 3 },
            crate::model::Pos { x: 10, y: 5 },
        );
        let (hover_index, row) = {
            let menu = app.menu.as_mut().expect("menu");
            let index = menu
                .entries
                .iter()
                .position(|entry| matches!(entry, crate::client::menu::MenuEntry::Item(item) if item.enabled))
                .expect("enabled item");
            menu.hover = Some(index);
            (index, menu.item_rect(index))
        };
        assert_eq!(Some(hover_index), app.menu.as_ref().expect("menu").hover);
        let buf = render(&app, size);
        assert_eq!(buf[(row.x, row.y)].fg, app.theme.menu_selected_fg);
        assert_eq!(buf[(row.x, row.y)].bg, app.theme.menu_selected_bg);
        assert!(buf[(row.x, row.y)].modifier.contains(Modifier::BOLD));
        assert!(!buf[(row.x, row.y)].modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn pane_borders_are_static_until_interactive_hover_and_titles_use_pane_tokens() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let focused = layout
            .panes
            .iter()
            .find(|pane| pane.pane == view.focused.expect("focused"))
            .expect("focused layout pane")
            .clone();
        let inactive = layout
            .panes
            .iter()
            .find(|pane| pane.pane != focused.pane)
            .expect("inactive layout pane")
            .clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        // Normal state: focused accent border and configured base border for the inactive pane.
        let buf = render(&app, size);
        assert_eq!(
            buf[(focused.outer.x, focused.outer.y)].fg,
            app.theme.border_focused
        );
        assert_eq!(
            buf[(inactive.outer.x, inactive.outer.y)].fg,
            app.theme.border_unfocused
        );

        // Non-interactive tiled borders (outer sides) and content never lighten any border.
        for point in [
            (focused.outer.x + focused.outer.w - 1, focused.outer.y + 3),
            (inactive.outer.x, inactive.outer.y + 3),
            (focused.content.x + 1, focused.content.y + 1),
        ] {
            app.pointer = Some(point);
            let buf = render(&app, size);
            assert_eq!(
                buf[(focused.outer.x, focused.outer.y)].fg,
                app.theme.border_focused
            );
            assert_eq!(
                buf[(inactive.outer.x, inactive.outer.y)].fg,
                app.theme.border_unfocused
            );
        }

        // Focused title glyph hover lightens the accent itself.
        let focused_span =
            layout::pane_title_span(focused.outer, "editor", None).expect("focused title span");
        app.pointer = Some((focused_span.x, focused_span.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(focused_span.x, focused_span.y)].fg,
            app.theme.border_focused_hover
        );
        assert_ne!(
            buf[(focused_span.x, focused_span.y)].fg,
            app.theme.border_focused
        );

        // Inactive title glyph hover lightens its own base border, never the accent.
        let inactive_span =
            layout::pane_title_span(inactive.outer, "Shell", None).expect("inactive title span");
        app.pointer = Some((inactive_span.x, inactive_span.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(inactive_span.x, inactive_span.y)].fg,
            app.theme.border_hover
        );
        assert_ne!(buf[(inactive_span.x, inactive_span.y)].fg, app.theme.accent);
        assert_ne!(
            buf[(inactive_span.x, inactive_span.y)].fg,
            app.theme.border_focused_hover
        );
        assert_ne!(app.theme.border_hover, app.theme.border_focused_hover);

        // Changing the accent leaves the inactive base/hover tokens untouched.
        let (mut view, panes) = sample_view(size);
        view.config.accent_color = "#ff0000".to_string();
        let changed_layout = view.layout.clone();
        let changed_inactive = changed_layout
            .panes
            .iter()
            .find(|pane| pane.pane != focused.pane)
            .expect("inactive layout pane")
            .clone();
        let changed_inactive_span = layout::pane_title_span(changed_inactive.outer, "Shell", None)
            .expect("inactive title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.pointer = Some((changed_inactive_span.x, changed_inactive_span.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(changed_inactive_span.x, changed_inactive_span.y)].fg,
            app.theme.border_hover
        );
        assert_eq!(
            app.theme.border_hover,
            crate::theme::DEFAULT_THEME.border_hover
        );
        assert_eq!(
            app.theme.border_unfocused,
            crate::theme::DEFAULT_THEME.border_unfocused
        );
        assert_ne!(app.theme.accent, crate::theme::DEFAULT_THEME.accent);

        // Changing the border base changes both the inactive border and its hover step while
        // leaving the focused border/hover token untouched.
        let (mut view, panes) = sample_view(size);
        view.config.border_color = "blue".to_string();
        let changed_layout = view.layout.clone();
        let changed_focused = changed_layout
            .panes
            .iter()
            .find(|pane| pane.pane == focused.pane)
            .expect("focused layout pane")
            .clone();
        let changed_inactive = changed_layout
            .panes
            .iter()
            .find(|pane| pane.pane != focused.pane)
            .expect("inactive layout pane")
            .clone();
        let changed_focused_span = layout::pane_title_span(changed_focused.outer, "editor", None)
            .expect("focused title span");
        let changed_inactive_span = layout::pane_title_span(changed_inactive.outer, "Shell", None)
            .expect("inactive title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.pointer = Some((changed_focused_span.x, changed_focused_span.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(changed_focused_span.x, changed_focused_span.y)].fg,
            app.theme.border_focused_hover
        );
        assert_eq!(
            app.theme.border_focused_hover,
            crate::theme::DEFAULT_THEME.border_focused_hover
        );
        app.pointer = Some((changed_inactive_span.x, changed_inactive_span.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(changed_inactive_span.x, changed_inactive_span.y)].fg,
            app.theme.border_hover
        );
        assert_ne!(
            app.theme.border_hover,
            crate::theme::DEFAULT_THEME.border_hover
        );
    }

    #[test]
    fn divider_hover_uses_border_hover_when_it_does_not_border_the_focused_pane() {
        let size = (90, 24);
        let (mut view, _) = sample_view(size);
        let mut state = view.state.clone();
        let new_pane = ops::alloc_id(&mut state);
        // Split the left tiled pane again so a divider exists away from the focused right pane.
        let left_pane = view.layout.panes[0].pane;
        let tab = &mut state.workspaces[0].tabs[0];
        assert!(ops::split_leaf(
            &mut tab.root,
            left_pane,
            crate::model::Axis::Horizontal,
            new_pane,
            500
        ));
        tab.panes.insert(
            new_pane,
            crate::model::Pane {
                id: new_pane,
                cwd: PathBuf::from("/work/proj"),
                argv: Vec::new(),
                startup_command: None,
                startup_command_delay_ms: 0,
                title: None,
            },
        );
        view.state = state;
        view.layout = compute_layout(&view.state, &view.config, size.0, size.1);
        let layout = view.layout.clone();
        let focused = layout
            .panes
            .iter()
            .find(|pane| pane.pane == view.focused.expect("focused"))
            .expect("focused pane")
            .clone();
        let inactive_divider = layout
            .dividers
            .iter()
            .find(|divider| !divider.band.intersects(&focused.outer))
            .expect("divider away from focused pane")
            .clone();
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let at = (inactive_divider.band.x, inactive_divider.band.y + 2);
        app.pointer = Some(at);
        let buf = render(&app, size);
        assert_eq!(buf[at].fg, app.theme.border_hover);
        assert_ne!(buf[at].fg, app.theme.border_focused_hover);
        assert_ne!(buf[at].fg, app.theme.accent);

        // The shared divider bordering the focused pane uses the focused accent hover.
        let focused_divider = layout
            .dividers
            .iter()
            .find(|divider| divider.band.intersects(&focused.outer))
            .expect("focused divider")
            .clone();
        let at = (focused_divider.band.x, focused_divider.band.y + 2);
        app.pointer = Some(at);
        let buf = render(&app, size);
        assert_eq!(buf[at].fg, app.theme.border_focused_hover);
    }

    #[test]
    fn tab_top_border_always_has_space_dash_and_close_after_title() {
        let size = (150, 24);
        let (mut state, _) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let titles: [Option<&str>; 3] = [
            Some("ru"),
            Some("Вкладка"),
            Some("a very long tab title that is clipped"),
        ];
        for title in titles {
            let pane = ops::alloc_id(&mut state);
            let tab_id = ops::alloc_id(&mut state);
            let ws = state.active_workspace_mut().expect("ws");
            ops::new_tab(ws, tab_id, title.map(str::to_string), pane);
        }
        let config = Config::default();
        let layout = compute_layout(&state, &config, size.0, size.1);
        let view = SessionView {
            config: config.clone(),
            config_warning: None,
            state,
            runtime: Vec::new(),
            running_workspaces: Vec::new(),
            focused: None,
            layout: layout.clone(),
        };
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);

        let full_titles = [
            "Tab",
            "ru",
            "Вкладка",
            "a very long tab title that is clipped",
        ];
        assert_eq!(layout.tab_items.len(), full_titles.len());
        for (index, item) in layout.tab_items.iter().enumerate() {
            let rect = item.rect;
            let title_cell = &buf[(rect.x, rect.y)];
            assert_eq!(title_cell.symbol(), "╭");
            assert_eq!(buf[(rect.x + rect.w - 1, rect.y)].symbol(), "╮");
            assert_eq!(buf[(rect.x, rect.y + 1)].symbol(), "╰");
            let close_glyph_x = item.close.x + 1;
            assert_eq!(
                buf[(close_glyph_x, rect.y)].symbol(),
                layout::TAB_CLOSE_GLYPH
            );
            // Space immediately before and after the close glyph, and a border dash before
            // that space (mandatory ` ` + `─` between title and close).
            assert_eq!(buf[(close_glyph_x - 1, rect.y)].symbol(), " ");
            assert_eq!(buf[(close_glyph_x - 2, rect.y)].symbol(), "─");
            assert_eq!(buf[(close_glyph_x + 1, rect.y)].symbol(), " ");
            assert_eq!(buf[(close_glyph_x + 2, rect.y)].symbol(), "─");
            // The title starts at x+3 and is clipped to its slot; the very next cell is always
            // a space followed by a border dash, even for a max-length clipped title.
            let title_slot = rect.w - layout::TAB_OVERHEAD;
            assert!(title_slot >= layout::TAB_MIN_TITLE_COLS);
            let clipped = layout::truncate_to_width(full_titles[index], usize::from(title_slot));
            let title_text: String = (rect.x + 3
                ..rect.x + 3 + layout::display_width(&clipped) as u16)
                .map(|x| buf[(x, rect.y)].symbol().to_string())
                .collect();
            assert_eq!(title_text, clipped, "rendered tab title {index}");
            assert!(!clipped.is_empty());
            let title_end = rect.x + 3 + layout::display_width(&clipped) as u16;
            assert!(title_end + 2 < close_glyph_x);
            assert_eq!(
                buf[(title_end, rect.y)].symbol(),
                " ",
                "cell after title must be a space: {title_text:?}"
            );
            assert_eq!(
                buf[(title_end + 1, rect.y)].symbol(),
                "─",
                "a border dash must follow the space after the title: {title_text:?}"
            );
        }
    }

    #[test]
    fn add_tab_button_is_neutral_until_hovered() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let add = layout.add_tab_button.expect("add button");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        let normal = &buf[(add.x + 1, add.y)];
        assert_eq!(normal.symbol(), "+");
        assert_eq!(normal.fg, app.theme.tab_add_fg);
        assert_eq!(normal.fg, app.theme.tab_close_fg);
        assert_ne!(normal.fg, app.theme.accent);

        app.pointer = Some((add.x + 1, add.y));
        let buf = render(&app, size);
        assert_eq!(buf[(add.x + 1, add.y)].fg, app.theme.tab_add_hover_fg);
        assert_eq!(buf[(add.x + 1, add.y)].fg, app.theme.accent);
    }

    #[test]
    fn square_border_style_switches_all_frame_corners() {
        let size = (90, 24);
        let (mut view, panes) = floating_sample(size);
        view.config.border_style = crate::config::BorderStyle::Square;
        view.layout = compute_layout(&view.state, &view.config, size.0, size.1);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Tiled pane frame and floating pane frame use square corners.
        for pane in &layout.panes {
            assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "┌");
            assert_eq!(
                buf[(pane.outer.x + pane.outer.w - 1, pane.outer.y)].symbol(),
                "┐"
            );
            assert_eq!(
                buf[(pane.outer.x, pane.outer.y + pane.outer.h - 1)].symbol(),
                "└"
            );
            assert_eq!(
                buf[(
                    pane.outer.x + pane.outer.w - 1,
                    pane.outer.y + pane.outer.h - 1
                )]
                    .symbol(),
                "┘"
            );
        }
        // Tab widget corners are square too.
        let tab = layout.tab_items[0].rect;
        assert_eq!(buf[(tab.x, tab.y)].symbol(), "┌");
        assert_eq!(buf[(tab.x + tab.w - 1, tab.y)].symbol(), "┐");
        assert_eq!(buf[(tab.x, tab.y + 1)].symbol(), "└");
        assert_eq!(buf[(tab.x + tab.w - 1, tab.y + 1)].symbol(), "┘");

        // Settings dialog and its select dropdown popup use square corners.
        app.open_settings();
        if let Some(crate::client::dialogs::DialogState::Settings(form)) = app.dialog.as_mut() {
            assert!(form.open_active_select());
        }
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);
        let r = dialog_layout.rect;
        assert_eq!(buf[(r.x, r.y)].symbol(), "┌");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "┐");
        assert_eq!(buf[(r.x, r.y + r.height - 1)].symbol(), "└");
        assert_eq!(buf[(r.x + r.width - 1, r.y + r.height - 1)].symbol(), "┘");
        if let crate::client::dialogs::DialogState::Settings(form) = &dialog
            && let Some(popup) =
                crate::client::dialogs::select_popup_layout(form, &dialog_layout, Lang::En, size)
        {
            assert_eq!(buf[(popup.rect.x, popup.rect.y)].symbol(), "┌");
            assert_eq!(
                buf[(popup.rect.x + popup.rect.width - 1, popup.rect.y)].symbol(),
                "┐"
            );
        }
    }

    #[test]
    fn square_border_style_renders_menu_dialog_and_toast_with_square_corners() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        view.config.border_style = crate::config::BorderStyle::Square;
        view.layout = compute_layout(&view.state, &view.config, size.0, size.1);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        app.open_menu(
            MenuKind::PaneBorder { pane: 3 },
            crate::model::Pos { x: 10, y: 5 },
        );
        app.toasts.push(ToastEntry {
            toast: Toast {
                level: ToastLevel::Info,
                message: "ok".to_string(),
            },
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        let buf = render(&app, size);
        let menu = app.menu.as_ref().expect("menu");
        let menu_rect = menu.rect;
        assert_eq!(buf[(menu_rect.x, menu_rect.y)].symbol(), "┌");
        assert_eq!(
            buf[(menu_rect.x + menu_rect.width - 1, menu_rect.y)].symbol(),
            "┐"
        );
        assert_eq!(
            buf[(menu_rect.x, menu_rect.y + menu_rect.height - 1)].symbol(),
            "└"
        );
        let toast_area = Rect::new(0, 0, size.0, size.1);
        let hits = crate::client::overlays::toast_layout(toast_area, &app.toasts);
        let toast = hits[0].rect;
        assert_eq!(buf[(toast.x, toast.y)].symbol(), "┌");
        assert_eq!(buf[(toast.x + toast.width - 1, toast.y)].symbol(), "┐");
        assert_eq!(buf[(toast.x, toast.y + toast.height - 1)].symbol(), "└");

        app.toasts.clear();
        app.menu = None;
        app.open_dialog(crate::client::menu::DialogKind::NewWorkspace);
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);
        let r = layout.rect;
        assert_eq!(buf[(r.x, r.y)].symbol(), "┌");
        assert_eq!(buf[(r.x + r.width - 1, r.y)].symbol(), "┐");
        assert_eq!(buf[(r.x, r.y + r.height - 1)].symbol(), "└");
        assert_eq!(buf[(r.x + r.width - 1, r.y + r.height - 1)].symbol(), "┘");
    }

    fn color_sum(color: Color) -> u32 {
        match color {
            Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
            _ => 0,
        }
    }

    #[test]
    fn modal_backdrop_dims_background_and_keeps_dialog_popup_hint_and_toast_bright() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let plain = render(&app, size);

        // Background cells: sidebar active workspace (row 0, outside every dialog) and the
        // focused right pane's top-right border (outside the settings dialog on the right).
        let sidebar_at = (
            layout.sidebar_items[0].rect.x + 3,
            layout.sidebar_items[0].rect.y,
        );
        let right_pane = &layout.panes[1];
        let pane_border_at = (
            right_pane.outer.x + right_pane.outer.w - 1,
            right_pane.outer.y + 3,
        );
        let blank_at = (layout.sidebar.x + 1, layout.sidebar.y + 6);
        let plain_sidebar_fg = plain[sidebar_at].fg;
        let plain_border_fg = plain[pane_border_at].fg;
        assert_eq!(plain_sidebar_fg, app.theme.sidebar_active_fg);
        assert_eq!(plain_border_fg, app.theme.border_focused);
        assert_eq!(plain[sidebar_at].bg, Color::Reset);
        assert_eq!(plain[blank_at].bg, Color::Reset);
        assert_eq!(plain[blank_at].symbol(), " ");

        // Settings dialog plus a toast: dialog, hint line and dropdown stay full brightness,
        // toasts stay undimmed, background cells are scaled and marked DIM.
        app.open_settings();
        app.toasts.push(ToastEntry {
            toast: Toast {
                level: ToastLevel::Info,
                message: "ok".to_string(),
            },
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);

        let sidebar_cell = &buf[sidebar_at];
        assert_eq!(sidebar_cell.bg, Color::Reset);
        assert!(sidebar_cell.modifier.contains(Modifier::DIM));
        assert_eq!(sidebar_cell.fg, dim_color(plain_sidebar_fg));
        assert!(color_sum(sidebar_cell.fg) < color_sum(plain_sidebar_fg));
        let border_cell = &buf[pane_border_at];
        assert_eq!(border_cell.bg, Color::Reset);
        assert!(border_cell.modifier.contains(Modifier::DIM));
        assert_eq!(border_cell.fg, dim_color(plain_border_fg));
        assert!(color_sum(border_cell.fg) < color_sum(plain_border_fg));
        // Blank cells keep a transparent background and still get the DIM fallback.
        assert_eq!(buf[blank_at].bg, Color::Reset);
        assert!(buf[blank_at].modifier.contains(Modifier::DIM));

        // Dialog border, title, padding row, buttons and hint line use full theme colors.
        let rect = dialog_layout.rect;
        let border = &buf[(rect.x, rect.y)];
        assert_eq!(border.symbol(), "╭");
        assert_eq!(border.fg, app.theme.dialog_border);
        assert_eq!(border.bg, Color::Reset);
        assert!(!border.modifier.contains(Modifier::DIM));
        let title = &buf[(rect.x + 3, rect.y)];
        assert_eq!(title.fg, app.theme.dialog_title);
        assert!(!title.modifier.contains(Modifier::DIM));
        let top_pad_y = rect.y + 1;
        let pad_cell = &buf[(rect.x + 1, top_pad_y)];
        assert_eq!(pad_cell.symbol(), " ");
        assert_eq!(pad_cell.fg, app.theme.dialog_fg);
        assert!(!pad_cell.modifier.contains(Modifier::DIM));
        let save = &buf[(dialog_layout.save.x, dialog_layout.save.y)];
        assert_eq!(save.symbol(), "S");
        assert_eq!(save.fg, app.theme.dialog_button_primary_fg);
        assert!(!save.modifier.contains(Modifier::DIM));
        let hint_x = (0..size.0)
            .find(|&x| buf[(x, dialog_layout.hint.y)].fg == app.theme.hint_bar_key_fg)
            .expect("settings hint key cell");
        let hint_cell = &buf[(hint_x, dialog_layout.hint.y)];
        assert_eq!(hint_cell.fg, app.theme.hint_bar_key_fg);
        assert_eq!(hint_cell.fg, app.theme.text);
        assert!(!hint_cell.modifier.contains(Modifier::DIM));

        // Toast right border stays full accent, undimmed above the dialog backdrop.
        let toast_corner = (size.0 - 1, 0);
        assert_eq!(buf[toast_corner].fg, app.theme.accent);
        assert_eq!(buf[toast_corner].bg, Color::Reset);
        assert!(!buf[toast_corner].modifier.contains(Modifier::DIM));

        // Open dropdown popup paints full colors over the dimmed backdrop.
        if let Some(crate::client::dialogs::DialogState::Settings(form)) = app.dialog.as_mut() {
            assert!(form.open_active_select());
        }
        let dialog = app.dialog.as_ref().expect("settings dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let crate::client::dialogs::DialogState::Settings(form) = &dialog else {
            panic!("expected settings");
        };
        let popup =
            crate::client::dialogs::select_popup_layout(form, &dialog_layout, Lang::En, size)
                .expect("language popup");
        let buf = render(&app, size);
        let popup_border = &buf[(popup.rect.x, popup.rect.y)];
        assert_eq!(popup_border.symbol(), "╭");
        assert_eq!(popup_border.fg, app.theme.select_border);
        assert_eq!(popup_border.bg, Color::Reset);
        assert!(!popup_border.modifier.contains(Modifier::DIM));
        let option_row = popup.option_rect(0);
        let option_label = &buf[(option_row.x + 3, option_row.y)];
        assert_eq!(option_label.symbol(), "E");
        assert_eq!(option_label.fg, app.theme.select_hover_fg);
        assert!(!option_label.modifier.contains(Modifier::DIM));
        assert!(buf[sidebar_at].modifier.contains(Modifier::DIM));

        // New workspace and rename dialogs dim the backdrop the same way.
        app.toasts.clear();
        app.dialog = None;
        app.open_dialog(crate::client::menu::DialogKind::NewWorkspace);
        let dialog = app.dialog.as_ref().expect("new workspace").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);
        assert!(buf[sidebar_at].modifier.contains(Modifier::DIM));
        assert_eq!(buf[sidebar_at].fg, dim_color(plain_sidebar_fg));
        assert!(
            !buf[(dialog_layout.rect.x, dialog_layout.rect.y)]
                .modifier
                .contains(Modifier::DIM)
        );
        assert_eq!(
            buf[(dialog_layout.rect.x, dialog_layout.rect.y)].fg,
            app.theme.dialog_border
        );
        assert_eq!(
            buf[(dialog_layout.hint.x, dialog_layout.hint.y)].fg,
            app.theme.hint_bar_key_fg
        );
        assert!(
            !buf[(dialog_layout.hint.x, dialog_layout.hint.y)]
                .modifier
                .contains(Modifier::DIM)
        );

        app.dialog = None;
        let pane_id = layout.panes[0].pane;
        app.open_dialog(crate::client::menu::DialogKind::RenamePane(pane_id));
        let dialog = app.dialog.as_ref().expect("rename pane").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        let buf = render(&app, size);
        assert!(buf[sidebar_at].modifier.contains(Modifier::DIM));
        assert_eq!(buf[sidebar_at].fg, dim_color(plain_sidebar_fg));
        assert!(
            !buf[(dialog_layout.rect.x, dialog_layout.rect.y)]
                .modifier
                .contains(Modifier::DIM)
        );
        let field = dialog_layout.field_title.expect("rename field");
        assert_eq!(buf[(field.x + 1, field.y)].bg, Color::Reset);
        assert!(!buf[(field.x + 1, field.y)].modifier.contains(Modifier::DIM));
    }

    #[test]
    fn dock_preview_glyphs_are_single_cell_width() {
        assert_eq!(DASHED_HORIZONTAL, "┄");
        assert_eq!(DASHED_VERTICAL, "┆");
        assert_eq!(layout::display_width(DASHED_HORIZONTAL), 1);
        assert_eq!(layout::display_width(DASHED_VERTICAL), 1);
    }

    #[test]
    fn dock_preview_draws_empty_dashed_frame_in_theme_color_above_tiled_panes() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        let preview_rect = layout::Rect::new(24, 2, 16, 8);
        let existing_panes: Vec<_> = view
            .layout
            .panes
            .iter()
            .filter(|pane| !pane.floating)
            .cloned()
            .collect();
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Right,
            rect: preview_rect,
            panes: existing_panes,
        });
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Rounded corners follow the configured border style; edges are dashed glyphs.
        assert_eq!(buf[(24, 2)].symbol(), "╭");
        assert_eq!(buf[(39, 2)].symbol(), "╮");
        assert_eq!(buf[(24, 9)].symbol(), "╰");
        assert_eq!(buf[(39, 9)].symbol(), "╯");
        assert_eq!(buf[(25, 2)].symbol(), "┄");
        assert_eq!(buf[(38, 2)].symbol(), "┄");
        assert_eq!(buf[(25, 9)].symbol(), "┄");
        assert_eq!(buf[(24, 3)].symbol(), "┆");
        assert_eq!(buf[(39, 3)].symbol(), "┆");
        assert_eq!(buf[(24, 8)].symbol(), "┆");
        // Outline uses the derived preview token with a transparent background.
        for (x, y) in [(24, 2), (25, 2), (24, 3), (39, 4)] {
            let cell = &buf[(x, y)];
            assert_eq!(cell.fg, app.theme.dock_preview_border);
            assert_eq!(cell.bg, Color::Reset);
        }
        // Interior is cleared to empty transparent spaces, erasing the tiled content below.
        for y in 3..9 {
            for x in 25..39 {
                let cell = &buf[(x, y)];
                assert_eq!(cell.symbol(), " ", "interior ({x},{y})");
                assert_eq!(cell.bg, Color::Reset, "interior bg ({x},{y})");
            }
        }
        // Tiled pane content outside the preview is unaffected.
        let outside = &buf[(58, 3)];
        assert_eq!(outside.symbol(), "t");
    }

    #[test]
    fn dock_preview_square_corners_and_floating_pane_above_preview() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        view.config.border_style = BorderStyle::Square;
        let preview_rect = layout::Rect::new(26, 4, 14, 6);
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Bottom,
            rect: preview_rect,
            panes: Vec::new(),
        });
        // A floating pane overlapping the preview is drawn above it.
        view.layout.panes.push(layout::PaneLayout {
            pane: 999,
            outer: layout::Rect::new(28, 5, 8, 3),
            content: layout::Rect::new(29, 6, 6, 1),
            frame: None,
            floating: true,
            z: 1,
            buttons: None,
        });
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        assert_eq!(buf[(26, 4)].symbol(), "┌");
        assert_eq!(buf[(39, 4)].symbol(), "┐");
        assert_eq!(buf[(26, 9)].symbol(), "└");
        assert_eq!(buf[(39, 9)].symbol(), "┘");
        assert_eq!(buf[(27, 4)].symbol(), "┄");
        assert_eq!(buf[(26, 5)].symbol(), "┆");
        // Floating pane corner sits inside the otherwise empty preview interior (same square
        // border style, drawn above the cleared preview cell).
        assert_eq!(buf[(28, 5)].symbol(), "┌");
        assert_eq!(buf[(28, 5)].fg, app.theme.border_unfocused);
        // Preview border away from the floating pane stays dashed in the preview token.
        let preview_corner = &buf[(26, 4)];
        assert_eq!(preview_corner.fg, app.theme.dock_preview_border);
        assert_eq!(preview_corner.bg, Color::Reset);
    }

    #[test]
    fn dock_preview_handles_tiny_and_clipped_rects_safely() {
        let size = (20, 6);
        let mut view = session_view_small(size);
        // Mostly off-screen to the right; only a 2-cell-wide strip inside the workspace is
        // visible.
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Right,
            rect: layout::Rect::new(18, 2, 10, 10),
            panes: Vec::new(),
        });
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_eq!(buf[(18, 2)].symbol(), "╭");
        assert_eq!(buf[(19, 2)].symbol(), "┄");
        assert_eq!(buf[(18, 3)].symbol(), "┆");

        // 1x1 and empty previews do not panic or write outside the buffer.
        let mut view = session_view_small(size);
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Top,
            rect: layout::Rect::new(0, 0, 1, 1),
            panes: Vec::new(),
        });
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_eq!(buf[(0, 0)].symbol(), "┄");

        let mut view = session_view_small(size);
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Left,
            rect: layout::Rect::new(0, 0, 0, 0),
            panes: Vec::new(),
        });
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let _ = render(&app, size);
    }

    #[test]
    fn dock_preview_reflows_side_by_side_panes_and_keeps_floating_on_top() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        let original: Vec<layout::PaneLayout> = view
            .layout
            .panes
            .iter()
            .filter(|pane| !pane.floating)
            .cloned()
            .collect();
        let left_pane = original[0].clone();
        let right_pane = original[1].clone();
        // Mock a Right dock at workspace (24,2,66,21): the existing side-by-side panes shrink
        // into the left half and the incoming pane gets the dashed right-half frame.
        let preview_rect = layout::Rect::new(57, 2, 33, 21);
        let preview_panes = vec![
            layout::PaneLayout {
                pane: left_pane.pane,
                outer: layout::Rect::new(24, 2, 16, 21),
                content: layout::Rect::new(25, 3, 14, 19),
                frame: None,
                floating: false,
                z: 0,
                buttons: None,
            },
            layout::PaneLayout {
                pane: right_pane.pane,
                outer: layout::Rect::new(40, 2, 17, 21),
                content: layout::Rect::new(41, 3, 15, 19),
                frame: None,
                floating: false,
                z: 0,
                buttons: None,
            },
        ];
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Right,
            rect: preview_rect,
            panes: preview_panes,
        });
        // A floating pane overlapping the preview is still drawn above it.
        view.layout.panes.push(layout::PaneLayout {
            pane: 999,
            outer: layout::Rect::new(62, 4, 10, 3),
            content: layout::Rect::new(63, 5, 8, 1),
            frame: None,
            floating: true,
            z: 1,
            buttons: None,
        });
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Existing panes are drawn at their reflowed frames, including the focused right pane.
        assert_eq!(buf[(24, 2)].symbol(), "╭");
        assert_eq!(buf[(40, 2)].symbol(), "╭");
        assert_eq!(buf[(40, 2)].fg, app.theme.border_focused);
        // The right pane's title followed its frame: " editor " starts at new x=41 (42='e').
        assert_eq!(buf[(42, 2)].symbol(), "e");
        // Its old top-left corner / title area now belongs to the dashed preview frame.
        assert_eq!(buf[(57, 2)].symbol(), "╭");
        assert_eq!(buf[(57, 2)].fg, app.theme.dock_preview_border);
        assert_eq!(buf[(59, 2)].symbol(), "┄");
        assert_eq!(buf[(59, 2)].fg, app.theme.dock_preview_border);
        // Old right-pane content inside the incoming slot was cleared to blank preview interior.
        assert_eq!(buf[(58, 3)].symbol(), " ");
        assert_eq!(buf[(58, 3)].bg, Color::Reset);
        // Dashed preview edges and transparent background.
        assert_eq!(buf[(89, 2)].symbol(), "╮");
        assert_eq!(buf[(57, 22)].symbol(), "╰");
        assert_eq!(buf[(57, 5)].symbol(), "┆");
        assert_eq!(buf[(58, 5)].bg, Color::Reset);
        // Floating pane stays on top of the preview.
        assert_eq!(buf[(62, 4)].symbol(), "╭");
    }

    #[test]
    fn dock_preview_draws_stacked_and_grown_panes_without_ghosting() {
        let size = (90, 24);
        let (mut view, panes) = sample_view(size);
        let original: Vec<layout::PaneLayout> = view
            .layout
            .panes
            .iter()
            .filter(|pane| !pane.floating)
            .cloned()
            .collect();
        let left_pane = original[0].clone();
        let right_pane = original[1].clone();
        // Stacked preview panes spanning the full workspace width (grown compared to the actual
        // side-by-side 33-column panes), plus a small dashed incoming frame.
        let preview_rect = layout::Rect::new(80, 18, 8, 4);
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Left,
            rect: preview_rect,
            panes: vec![
                layout::PaneLayout {
                    pane: left_pane.pane,
                    outer: layout::Rect::new(24, 2, 66, 10),
                    content: layout::Rect::new(25, 3, 64, 8),
                    frame: None,
                    floating: false,
                    z: 0,
                    buttons: None,
                },
                layout::PaneLayout {
                    pane: right_pane.pane,
                    outer: layout::Rect::new(24, 12, 66, 11),
                    content: layout::Rect::new(25, 13, 64, 9),
                    frame: None,
                    floating: false,
                    z: 0,
                    buttons: None,
                },
            ],
        });
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Top pane frame runs the full workspace width at y=2.
        assert_eq!(buf[(24, 2)].symbol(), "╭");
        assert_eq!(buf[(89, 2)].symbol(), "╮");
        assert_eq!(buf[(57, 2)].symbol(), "─");
        // Old right pane's top-left corner at (57,2) is no longer a pane corner or title.
        assert_ne!(buf[(57, 2)].symbol(), "╭");
        // Stacked bottom pane starts at row 12 with its title moved there.
        assert_eq!(buf[(24, 12)].symbol(), "╭");
        assert_eq!(buf[(26, 12)].symbol(), "e");
        assert_eq!(buf[(24, 22)].symbol(), "╰");
        // The dashed incoming frame is drawn over the lower-right corner in the preview token.
        assert_eq!(buf[(80, 18)].symbol(), "╭");
        assert_eq!(buf[(80, 18)].fg, app.theme.dock_preview_border);
        assert_eq!(buf[(87, 18)].symbol(), "╮");
        assert_eq!(buf[(80, 19)].symbol(), "┆");
        assert_eq!(buf[(81, 18)].symbol(), "┄");
    }

    #[test]
    fn floating_title_truncates_around_zoomed_badge_and_badge_stays_right_aligned() {
        let size = (90, 24);
        let long_title = "a very long floating pane title that needs truncation everywhere";
        for zoomed in [false, true] {
            let (mut view, _) = floating_sample(size);
            let pane_id = view
                .layout
                .panes
                .iter()
                .find(|pane| pane.floating)
                .expect("floating pane")
                .pane;
            view.state
                .active_tab_mut()
                .expect("active tab")
                .panes
                .get_mut(&pane_id)
                .expect("floating pane metadata")
                .title = Some(long_title.to_string());
            let layout_snapshot = if zoomed {
                layout::compute_layout_with(
                    &view.state,
                    &view.config,
                    size.0,
                    size.1,
                    Some(pane_id),
                    None,
                )
            } else {
                compute_layout(&view.state, &view.config, size.0, size.1)
            };
            let pane_layout = layout_snapshot
                .panes
                .iter()
                .find(|pane| pane.pane == pane_id)
                .expect("floating layout pane")
                .clone();
            let outer = pane_layout.outer;
            let badge = if zoomed {
                let text = i18n::t(Lang::En, "pane.zoomed_badge");
                layout::zoom_badge_rect(outer, text).map(|rect| (rect, text))
            } else {
                None
            };
            let badge_width = badge.as_ref().map(|(rect, _)| rect.w);
            let span = layout::pane_title_span(outer, long_title, badge_width).expect("title span");
            assert_eq!(span.x, outer.x + 2);
            assert!(
                span.w < layout::display_width(long_title) as u16,
                "the long title is clipped"
            );
            if let Some((badge, _)) = badge {
                assert_eq!(badge.right(), outer.right() - 2, "badge right-aligned");
                assert!(span.right() <= badge.x, "title stops before the badge");
                assert!(
                    span.right() < badge.x,
                    "a gap cell stays between the title and badge"
                );
            }
            view.layout = layout_snapshot;
            view.focused = Some(pane_id);
            let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
            let buf = render(&app, size);
            let top = row_string(&buf, outer.y, size.0);
            for forbidden in ["[×]", "[−]", "×", "−", "[", "]"] {
                assert!(
                    !top.contains(forbidden),
                    "button artifact {forbidden:?} on floating top border: {top:?}"
                );
            }
            let expected = layout::truncate_to_width(long_title, usize::from(span.w));
            assert_eq!(span_row_string(&buf, span), expected);
            assert_eq!(buf[(outer.right() - 1, outer.y)].symbol(), "╮");
            if let Some((badge, text)) = badge {
                let rendered: String = (badge.x..badge.right())
                    .map(|x| buf[(x, badge.y)].symbol().to_string())
                    .collect();
                assert_eq!(rendered, text);
                assert_eq!(
                    buf[(badge.x - 1, badge.y)].symbol(),
                    "─",
                    "dash gap between the clipped title and badge"
                );
                for x in badge.x..badge.right() {
                    assert_eq!(buf[(x, badge.y)].fg, app.theme.text_accent);
                    assert!(buf[(x, badge.y)].modifier.contains(Modifier::BOLD));
                }
            }
        }
    }

    #[test]
    fn tiled_hover_highlights_only_interactive_titles_and_dividers() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let focused = layout
            .panes
            .iter()
            .find(|pane| pane.pane == view.focused.expect("focused"))
            .expect("focused layout pane")
            .clone();
        let inactive = layout
            .panes
            .iter()
            .find(|pane| pane.pane != focused.pane)
            .expect("inactive layout pane")
            .clone();
        let divider = layout.dividers.first().expect("divider").clone();
        assert_eq!(divider.axis, crate::model::Axis::Horizontal);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let focused_base = app.theme.border_focused;
        let inactive_base = app.theme.border_unfocused;
        let focused_hover = app.theme.border_focused_hover;
        let inactive_hover = app.theme.border_hover;
        assert_ne!(focused_base, focused_hover);
        assert_ne!(inactive_base, inactive_hover);

        // Non-interactive outer edges and corners (rightmost right, leftmost left, topmost top,
        // bottommost bottom) produce no highlight.
        let outer_points = [
            ((inactive.outer.x, inactive.outer.y + 3), inactive_base),
            ((inactive.outer.x, inactive.outer.y), inactive_base),
            ((inactive.outer.x + 10, inactive.outer.y), inactive_base),
            (
                (inactive.outer.x + 10, inactive.outer.bottom() - 1),
                inactive_base,
            ),
            (
                (focused.outer.x + focused.outer.w - 1, focused.outer.y + 3),
                focused_base,
            ),
            (
                (focused.outer.x + focused.outer.w - 1, focused.outer.y),
                focused_base,
            ),
            (
                (
                    focused.outer.x + focused.outer.w - 1,
                    focused.outer.bottom() - 1,
                ),
                focused_base,
            ),
        ];
        for (point, expected) in outer_points {
            app.pointer = Some(point);
            let buf = render(&app, size);
            assert_eq!(
                buf[point].fg, expected,
                "non-interactive border at {point:?} must not highlight"
            );
        }

        // Hovering a shared divider highlights its entire 2-cell band across the split span.
        let divider_at = (divider.band.x, divider.band.y + 3);
        app.pointer = Some(divider_at);
        let buf = render(&app, size);
        for y in divider.band.y..divider.band.bottom() {
            for x in divider.band.x..divider.band.right() {
                assert_eq!(buf[(x, y)].fg, focused_hover, "divider band cell ({x},{y})");
            }
        }
        assert_ne!(
            buf[(divider.band.x - 1, divider.band.y + 3)].fg,
            focused_hover
        );
        assert_ne!(
            buf[(divider.band.right(), divider.band.y + 3)].fg,
            focused_hover
        );

        // Hovering focused title glyphs highlights only the title span.
        let focused_span =
            layout::pane_title_span(focused.outer, "editor", None).expect("focused title span");
        app.pointer = Some((focused_span.x, focused_span.y));
        let buf = render(&app, size);
        for x in focused_span.x..focused_span.right() {
            assert_eq!(buf[(x, focused_span.y)].fg, focused_hover);
        }
        assert_eq!(buf[(focused.outer.x, focused.outer.y)].fg, focused_base);
        assert_eq!(buf[(focused.outer.x + 1, focused.outer.y)].fg, focused_base);
        assert_eq!(
            buf[(focused_span.right() + 2, focused_span.y)].fg,
            focused_base
        );

        // Hovering inactive title glyphs uses the inactive hover token.
        let inactive_span =
            layout::pane_title_span(inactive.outer, "Shell", None).expect("inactive title span");
        app.pointer = Some((inactive_span.x, inactive_span.y));
        let buf = render(&app, size);
        for x in inactive_span.x..inactive_span.right() {
            assert_eq!(buf[(x, inactive_span.y)].fg, inactive_hover);
        }
        assert_eq!(buf[(inactive.outer.x, inactive.outer.y)].fg, inactive_base);

        // A single-pane tiled tab has a non-interactive title: hovering it does nothing.
        let small = (60, 12);
        let single_view = session_view_small(small);
        let single_pane = single_view.layout.panes[0].clone();
        let single_span =
            layout::pane_title_span(single_pane.outer, "Shell", None).expect("single title span");
        let mut single_app =
            ClientApp::new(single_view, Vec::new(), Box::new(NoopTransport), small);
        single_app.pointer = Some((single_span.x, single_span.y));
        let single_buf = render(&single_app, small);
        for x in single_span.x..single_span.right() {
            assert_eq!(
                single_buf[(x, single_span.y)].fg,
                single_app.theme.border_focused,
                "single-pane tiled title must not highlight"
            );
        }
        assert_ne!(
            single_app.theme.border_focused,
            single_app.theme.border_focused_hover
        );

        // Vertical split: the lower pane's non-title top border highlights the full horizontal
        // divider band; its title glyph cells highlight the title span instead.
        let mut state = single_pane_state();
        let top = state
            .active_tab()
            .and_then(|tab| tab.active_pane)
            .expect("top pane");
        let bottom = add_split_pane(
            &mut state,
            top,
            crate::model::Axis::Vertical,
            500,
            Some("bottom"),
        );
        let split_view = session_view_for(state, Some(bottom), size);
        let split_layout = split_view.layout.clone();
        let bottom_layout = split_layout
            .panes
            .iter()
            .find(|pane| pane.pane == bottom)
            .expect("bottom pane")
            .clone();
        let vertical_divider = split_layout
            .dividers
            .iter()
            .find(|divider| divider.axis == crate::model::Axis::Vertical)
            .expect("vertical divider")
            .clone();
        assert_eq!(bottom_layout.outer.y, vertical_divider.band.y + 1);
        let mut split_app = ClientApp::new(split_view, Vec::new(), Box::new(NoopTransport), size);
        let split_hover = split_app.theme.border_focused_hover;
        let upper_base = split_app.theme.border_unfocused;
        let lower_base = split_app.theme.border_focused;
        let non_title_col = bottom_layout.outer.x + 10;
        split_app.pointer = Some((non_title_col, bottom_layout.outer.y));
        let buf = render(&split_app, size);
        for y in vertical_divider.band.y..vertical_divider.band.bottom() {
            for x in vertical_divider.band.x..vertical_divider.band.right() {
                assert_eq!(
                    buf[(x, y)].fg,
                    split_hover,
                    "vertical divider band ({x},{y})"
                );
            }
        }
        let bottom_span = layout::pane_title_span(bottom_layout.outer, "bottom", None)
            .expect("bottom title span");
        split_app.pointer = Some((bottom_span.x, bottom_span.y));
        let buf = render(&split_app, size);
        for x in bottom_span.x..bottom_span.right() {
            assert_eq!(buf[(x, bottom_span.y)].fg, split_hover);
        }
        assert_eq!(
            buf[(vertical_divider.band.x, vertical_divider.band.y)].fg,
            upper_base,
            "the other divider band row must not highlight on title hover"
        );
        assert_eq!(
            buf[(non_title_col, bottom_layout.outer.y)].fg,
            lower_base,
            "non-title lower-row border stays base on title hover"
        );
    }

    #[test]
    fn divider_junction_hover_highlights_incident_lines_and_title_wins() {
        let size = (90, 24);
        let (mut state, top_left) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let right = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Horizontal,
            500,
            Some("right-top"),
        );
        let long_title = "bottom left very long title reaching the intersection";
        let bottom_left = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Vertical,
            400,
            Some(long_title),
        );
        let _bottom_right = add_split_pane(
            &mut state,
            right,
            crate::model::Axis::Vertical,
            600,
            Some("right-bottom"),
        );
        let view = session_view_for(state, Some(top_left), size);
        let layout = view.layout.clone();
        let root = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Horizontal && divider.path.0.is_empty()
            })
            .expect("root horizontal divider")
            .clone();
        let left_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![false])
            })
            .expect("left vertical divider")
            .clone();
        let right_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![true])
            })
            .expect("right vertical divider")
            .clone();
        assert_ne!(
            left_row.band.y, right_row.band.y,
            "the two columns have different horizontal divider spans"
        );
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let focused_hover = app.theme.border_focused_hover;
        let focused_base = app.theme.border_focused;
        let inactive_hover = app.theme.border_hover;
        let inactive_base = app.theme.border_unfocused;

        // Left column junction: both incident full divider bands highlight with the focused
        // hover color because both border the focused top-left pane.
        let left_intersection = (root.band.x, left_row.band.y);
        assert!(matches!(
            layout::hit_test(&layout, left_intersection.0, left_intersection.1),
            Hit::DividerJunction { .. }
        ));
        app.pointer = Some(left_intersection);
        let buf = render(&app, size);
        for y in root.band.y..root.band.bottom() {
            for x in root.band.x..root.band.right() {
                assert_eq!(buf[(x, y)].fg, focused_hover, "root divider band ({x},{y})");
            }
        }
        for y in left_row.band.y..left_row.band.bottom() {
            for x in left_row.band.x..left_row.band.right() {
                assert_eq!(
                    buf[(x, y)].fg,
                    focused_hover,
                    "left nested divider band ({x},{y})"
                );
            }
        }
        assert_ne!(
            buf[(right_row.band.x + 5, right_row.band.y)].fg,
            focused_hover
        );
        assert_eq!(
            buf[(left_row.band.x, left_row.band.y + 3)].fg,
            inactive_base
        );

        // Right column junction: the root divider borders the focused pane, so every incident
        // band (including the right nested divider away from the focused pane) shares the focused
        // hover color uniformly.
        let right_intersection = (root.band.x + 1, right_row.band.y);
        assert!(matches!(
            layout::hit_test(&layout, right_intersection.0, right_intersection.1),
            Hit::DividerJunction { .. }
        ));
        app.pointer = Some(right_intersection);
        let buf = render(&app, size);
        for y in root.band.y..root.band.bottom() {
            for x in root.band.x..root.band.right() {
                assert_eq!(buf[(x, y)].fg, focused_hover, "root band cell ({x},{y})");
            }
        }
        for y in right_row.band.y..right_row.band.bottom() {
            for x in right_row.band.x..right_row.band.right() {
                assert_eq!(
                    buf[(x, y)].fg,
                    focused_hover,
                    "right nested divider band ({x},{y})"
                );
            }
        }
        assert_eq!(
            buf[(left_row.band.x + 5, left_row.band.y)].fg,
            focused_base,
            "the unrelated left nested divider band is not highlighted"
        );

        // Hovering a nested divider away from the crossing highlights only that one full line.
        let nested_only = (right_row.band.x + 5, right_row.band.y);
        app.pointer = Some(nested_only);
        let buf = render(&app, size);
        for y in right_row.band.y..right_row.band.bottom() {
            for x in right_row.band.x..right_row.band.right() {
                assert_eq!(
                    buf[(x, y)].fg,
                    inactive_hover,
                    "right nested divider band ({x},{y})"
                );
            }
        }
        assert_eq!(
            buf[(root.band.x, root.band.y + 2)].fg,
            focused_base,
            "root divider band is not highlighted away from the nested divider"
        );
        assert_eq!(buf[(left_row.band.x + 5, left_row.band.y)].fg, focused_base);

        // A title cell at a junction prioritizes the title span over both divider bands.
        let (mut view, _) = {
            let (mut state, top_left) = PersistedState::single_pane(
                "ws",
                std::path::Path::new("/tmp/ws"),
                std::path::Path::new("/tmp/ws"),
            );
            let right = add_split_pane(
                &mut state,
                top_left,
                crate::model::Axis::Horizontal,
                500,
                Some("right-top"),
            );
            let bottom_left = add_split_pane(
                &mut state,
                top_left,
                crate::model::Axis::Vertical,
                400,
                Some(long_title),
            );
            let _bottom_right = add_split_pane(
                &mut state,
                right,
                crate::model::Axis::Vertical,
                600,
                Some("right-bottom"),
            );
            let view = session_view_for(state, Some(top_left), size);
            (view, bottom_left)
        };
        let bottom_left_pane = view
            .layout
            .panes
            .iter()
            .find(|pane| pane.pane == bottom_left)
            .expect("bottom-left pane")
            .clone();
        // Extend the pane's title geometry so its rendered title reaches the crossing column.
        let index = view
            .layout
            .panes
            .iter()
            .position(|pane| pane.pane == bottom_left)
            .expect("bottom-left pane index");
        view.layout.panes[index].outer.w = bottom_left_pane.outer.w.saturating_add(3);
        let title_layout = view.layout.clone();
        let extended_outer = title_layout.panes[index].outer;
        let title_span =
            layout::pane_title_span(extended_outer, long_title, None).expect("title span");
        let title_cell = (root.band.x, left_row.band.y + 1);
        assert_eq!(left_row.band.y + 1, extended_outer.y);
        assert!(
            title_cell.0 >= title_span.x && title_cell.0 < title_span.right(),
            "pointer cell lies on the rendered title span"
        );
        assert!(matches!(
            layout::hit_test(&title_layout, title_cell.0, title_cell.1),
            Hit::DividerJunction { .. }
        ));
        let mut title_app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        title_app.pointer = Some(title_cell);
        let buf = render(&title_app, size);
        for x in title_span.x..title_span.right() {
            assert_eq!(
                buf[(x, title_span.y)].fg,
                title_app.theme.border_hover,
                "title span cell ({x})"
            );
        }
        assert_eq!(
            buf[(root.band.x, root.band.y + 2)].fg,
            title_app.theme.border_focused,
            "root divider band stays base because title hover wins"
        );
        assert_eq!(
            buf[(left_row.band.x + 5, left_row.band.y)].fg,
            title_app.theme.border_focused,
            "nested divider band stays base because title hover wins"
        );
    }

    #[test]
    fn divider_junction_t_hover_covers_all_four_band_cells() {
        let size = (90, 24);
        let (mut state, top_left) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let _right = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Horizontal,
            500,
            Some("right"),
        );
        let _bottom_left = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Vertical,
            400,
            Some("bottom-left"),
        );
        let view = session_view_for(state, Some(top_left), size);
        let layout = view.layout.clone();
        let root = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Horizontal && divider.path.0.is_empty()
            })
            .expect("root horizontal divider")
            .clone();
        let left_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![false])
            })
            .expect("left vertical divider")
            .clone();
        let expected = Hit::DividerJunction {
            dividers: vec![
                layout::DividerTarget {
                    path: root.path.clone(),
                    axis: root.axis,
                },
                layout::DividerTarget {
                    path: left_row.path.clone(),
                    axis: left_row.axis,
                },
            ],
        };
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let focused_hover = app.theme.border_focused_hover;
        let focused_base = app.theme.border_focused;
        for col in root.band.x..root.band.right() {
            for row in left_row.band.y..left_row.band.bottom() {
                assert_eq!(
                    layout::hit_test(&layout, col, row),
                    expected,
                    "junction cell ({col},{row})"
                );
                app.pointer = Some((col, row));
                let buf = render(&app, size);
                for y in root.band.y..root.band.bottom() {
                    for x in root.band.x..root.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            focused_hover,
                            "root band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
                for y in left_row.band.y..left_row.band.bottom() {
                    for x in left_row.band.x..left_row.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            focused_hover,
                            "left row band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
            }
        }
        // With no incident divider bordering a focused pane, all four junction cells and both
        // full bands share the inactive border hover color uniformly.
        let inactive_hover = app.theme.border_hover;
        let drag_color = app.theme.border_drag_hover;
        app.view.focused = None;
        for col in root.band.x..root.band.right() {
            for row in left_row.band.y..left_row.band.bottom() {
                app.pointer = Some((col, row));
                let buf = render(&app, size);
                for y in root.band.y..root.band.bottom() {
                    for x in root.band.x..root.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            inactive_hover,
                            "inactive root band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
                for y in left_row.band.y..left_row.band.bottom() {
                    for x in left_row.band.x..left_row.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            inactive_hover,
                            "inactive left row band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
            }
        }
        // Active junction drag still highlights every incident band uniformly.
        app.view.focused = Some(top_left);
        app.pointer = Some((0, 0));
        app.view.layout.active_drag = Some(layout::ActiveDrag::DividerJunction {
            dividers: vec![
                layout::DividerTarget {
                    path: root.path.clone(),
                    axis: root.axis,
                },
                layout::DividerTarget {
                    path: left_row.path.clone(),
                    axis: left_row.axis,
                },
            ],
        });
        let buf = render(&app, size);
        for divider in [&root, &left_row] {
            for y in divider.band.y..divider.band.bottom() {
                for x in divider.band.x..divider.band.right() {
                    assert_eq!(buf[(x, y)].fg, drag_color, "drag band ({x},{y})");
                }
            }
        }
        app.view.layout.active_drag = None;
        // A single divider segment away from the junction highlights only that band.
        let root_only = (root.band.x, root.band.y + 3);
        assert!(matches!(
            layout::hit_test(&layout, root_only.0, root_only.1),
            Hit::Divider {
                axis: crate::model::Axis::Horizontal,
                ..
            }
        ));
        app.pointer = Some(root_only);
        let buf = render(&app, size);
        assert_eq!(
            buf[(root.band.x, root.band.y + 3)].fg,
            focused_hover,
            "root divider highlights alone"
        );
        assert_eq!(
            buf[(left_row.band.x + 5, left_row.band.y)].fg,
            focused_base,
            "left row divider is not highlighted away from the junction"
        );
        let row_only = (left_row.band.x + 5, left_row.band.y);
        assert!(matches!(
            layout::hit_test(&layout, row_only.0, row_only.1),
            Hit::Divider {
                axis: crate::model::Axis::Vertical,
                ..
            }
        ));
        app.pointer = Some(row_only);
        let buf = render(&app, size);
        assert_eq!(
            buf[(left_row.band.x + 5, left_row.band.y)].fg,
            focused_hover,
            "left row divider highlights alone"
        );
        assert_eq!(
            buf[(root.band.x, root.band.y + 3)].fg,
            focused_base,
            "root divider is not highlighted away from the junction"
        );
    }

    #[test]
    fn aligned_four_pane_junction_hover_and_drag_highlight_all_three_bands() {
        let size = (90, 24);
        let (mut state, top_left) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let right = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Horizontal,
            500,
            Some("top-right"),
        );
        let _bottom_left = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Vertical,
            500,
            Some("bottom-left"),
        );
        let _bottom_right = add_split_pane(
            &mut state,
            right,
            crate::model::Axis::Vertical,
            500,
            Some("bottom-right"),
        );
        let view = session_view_for(state, Some(top_left), size);
        let layout = view.layout.clone();
        let root = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Horizontal && divider.path.0.is_empty()
            })
            .expect("root horizontal divider")
            .clone();
        let left_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![false])
            })
            .expect("left vertical divider")
            .clone();
        let right_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![true])
            })
            .expect("right vertical divider")
            .clone();
        let divider_targets = vec![
            layout::DividerTarget {
                path: root.path.clone(),
                axis: root.axis,
            },
            layout::DividerTarget {
                path: left_row.path.clone(),
                axis: left_row.axis,
            },
            layout::DividerTarget {
                path: right_row.path.clone(),
                axis: right_row.axis,
            },
        ];
        let expected = Hit::DividerJunction {
            dividers: divider_targets.clone(),
        };
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let focused_hover = app.theme.border_focused_hover;
        let inactive_hover = app.theme.border_hover;
        let drag_color = app.theme.border_drag_hover;
        for col in root.band.x..root.band.right() {
            for row in left_row.band.y..left_row.band.bottom() {
                assert_eq!(
                    layout::hit_test(&layout, col, row),
                    expected,
                    "center cell ({col},{row})"
                );
                app.pointer = Some((col, row));
                let buf = render(&app, size);
                for y in root.band.y..root.band.bottom() {
                    for x in root.band.x..root.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            focused_hover,
                            "root band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
                for y in left_row.band.y..left_row.band.bottom() {
                    for x in left_row.band.x..left_row.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            focused_hover,
                            "left row band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
                for y in right_row.band.y..right_row.band.bottom() {
                    for x in right_row.band.x..right_row.band.right() {
                        assert_eq!(
                            buf[(x, y)].fg,
                            focused_hover,
                            "right row band ({x},{y}) at pointer ({col},{row})"
                        );
                    }
                }
            }
        }

        // Without an incident divider bordering a focused pane, every band and junction corner
        // shares the inactive border hover color uniformly.
        app.view.focused = None;
        for col in root.band.x..root.band.right() {
            for row in left_row.band.y..left_row.band.bottom() {
                app.pointer = Some((col, row));
                let buf = render(&app, size);
                for divider in [&root, &left_row, &right_row] {
                    for y in divider.band.y..divider.band.bottom() {
                        for x in divider.band.x..divider.band.right() {
                            assert_eq!(
                                buf[(x, y)].fg,
                                inactive_hover,
                                "inactive band ({x},{y}) at pointer ({col},{row})"
                            );
                        }
                    }
                }
            }
        }
        app.view.focused = Some(top_left);

        app.pointer = Some((0, 0));
        app.view.layout.active_drag = Some(layout::ActiveDrag::DividerJunction {
            dividers: divider_targets,
        });
        let buf = render(&app, size);
        for divider in [&root, &left_row, &right_row] {
            for y in divider.band.y..divider.band.bottom() {
                for x in divider.band.x..divider.band.right() {
                    assert_eq!(buf[(x, y)].fg, drag_color, "active drag band ({x},{y})");
                }
            }
        }
        let moved = layout::Rect::new(30, 4, 20, 2);
        for divider in &mut app.view.layout.dividers {
            if divider.path == right_row.path && divider.axis == right_row.axis {
                divider.band = moved;
            }
        }
        let buf = render(&app, size);
        for y in moved.y..moved.bottom() {
            for x in moved.x..moved.right() {
                assert_eq!(buf[(x, y)].fg, drag_color, "moved band ({x},{y})");
            }
        }
        assert_ne!(
            buf[(right_row.band.x + 5, right_row.band.y)].fg,
            drag_color,
            "old right row geometry is no longer highlighted"
        );
        app.view.layout.active_drag = None;
        app.pointer = None;
        let buf = render(&app, size);
        for divider in [&root, &left_row, &right_row] {
            assert_ne!(
                buf[(divider.band.x, divider.band.y)].fg,
                drag_color,
                "cleared drag band at ({},{})",
                divider.band.x,
                divider.band.y
            );
        }
        assert_ne!(buf[(30, 4)].fg, drag_color);
    }

    #[test]
    fn active_drag_highlights_dividers_persistently_and_follows_geometry() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let divider = layout.dividers.first().expect("divider").clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        assert_ne!(drag_color, app.theme.border_focused_hover);
        app.view.layout.active_drag = Some(layout::ActiveDrag::Divider {
            path: divider.path.clone(),
            axis: divider.axis,
        });

        for pointer in [
            None,
            Some((0, 0)),
            Some((size.0, size.1)),
            Some((layout.sidebar.x + 3, layout.sidebar.y)),
        ] {
            app.pointer = pointer;
            let buf = render(&app, size);
            for y in divider.band.y..divider.band.bottom() {
                for x in divider.band.x..divider.band.right() {
                    assert_eq!(
                        buf[(x, y)].fg,
                        drag_color,
                        "active divider band ({x},{y}) with pointer {pointer:?}"
                    );
                }
            }
        }

        // The highlight follows the divider's current geometry.
        let moved = layout::Rect::new(60, 5, 2, 4);
        app.view.layout.dividers[0].band = moved;
        app.pointer = None;
        let buf = render(&app, size);
        for y in moved.y..moved.bottom() {
            for x in moved.x..moved.right() {
                assert_eq!(buf[(x, y)].fg, drag_color, "moved divider ({x},{y})");
            }
        }
        assert_ne!(
            buf[(divider.band.x, divider.band.y + 3)].fg,
            drag_color,
            "old divider geometry is no longer highlighted"
        );

        // Clearing the active drag removes the persistent highlight.
        app.view.layout.active_drag = None;
        let buf = render(&app, size);
        assert_ne!(buf[(60, 5)].fg, drag_color);

        // DividerJunction highlights all incident lines and follows moved geometry too.
        let (mut state, top_left) = PersistedState::single_pane(
            "ws",
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/ws"),
        );
        let right = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Horizontal,
            500,
            Some("right-top"),
        );
        let _bottom_left = add_split_pane(
            &mut state,
            top_left,
            crate::model::Axis::Vertical,
            400,
            Some("left-bottom"),
        );
        let _bottom_right = add_split_pane(
            &mut state,
            right,
            crate::model::Axis::Vertical,
            600,
            Some("right-bottom"),
        );
        let view = session_view_for(state, Some(top_left), size);
        let layout = view.layout.clone();
        let root = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Horizontal && divider.path.0.is_empty()
            })
            .expect("root divider")
            .clone();
        let left_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![false])
            })
            .expect("left row divider")
            .clone();
        let right_row = layout
            .dividers
            .iter()
            .find(|divider| {
                divider.axis == crate::model::Axis::Vertical
                    && divider.path == crate::model::SplitPath(vec![true])
            })
            .expect("right row divider")
            .clone();
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        app.view.layout.active_drag = Some(layout::ActiveDrag::DividerJunction {
            dividers: vec![
                layout::DividerTarget {
                    path: root.path.clone(),
                    axis: root.axis,
                },
                layout::DividerTarget {
                    path: left_row.path.clone(),
                    axis: left_row.axis,
                },
            ],
        });
        app.pointer = Some((0, 0));
        let buf = render(&app, size);
        for y in root.band.y..root.band.bottom() {
            for x in root.band.x..root.band.right() {
                assert_eq!(buf[(x, y)].fg, drag_color, "root band ({x},{y})");
            }
        }
        for y in left_row.band.y..left_row.band.bottom() {
            for x in left_row.band.x..left_row.band.right() {
                assert_eq!(buf[(x, y)].fg, drag_color, "left row band ({x},{y})");
            }
        }
        assert_ne!(
            buf[(right_row.band.x + 5, right_row.band.y)].fg,
            drag_color,
            "the right nested divider is not part of this junction drag"
        );

        let moved = layout::Rect::new(30, 4, 20, 2);
        for divider in &mut app.view.layout.dividers {
            if divider.axis == crate::model::Axis::Vertical
                && divider.path == crate::model::SplitPath(vec![false])
            {
                divider.band = moved;
            }
        }
        let buf = render(&app, size);
        for y in moved.y..moved.bottom() {
            for x in moved.x..moved.right() {
                assert_eq!(buf[(x, y)].fg, drag_color, "moved nested band ({x},{y})");
            }
        }
        assert_ne!(
            buf[(left_row.band.x + 5, left_row.band.y)].fg,
            drag_color,
            "old nested band geometry is no longer highlighted"
        );

        app.view.layout.active_drag = None;
        app.pointer = None;
        let buf = render(&app, size);
        assert_ne!(buf[(30, 4)].fg, drag_color);
    }

    #[test]
    fn active_drag_highlights_floating_edges_titles_and_sidebar() {
        let size = (90, 24);
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let outer = floating.outer;
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        let base = app.theme.border_focused;
        app.view.layout.active_drag = Some(layout::ActiveDrag::FloatingResize {
            pane: floating.pane,
            edges: edge_mask(&[Edge::Top, Edge::Left]),
        });
        app.pointer = None;
        let buf = render(&app, size);
        for x in outer.x..outer.right() {
            assert_eq!(buf[(x, outer.y)].fg, drag_color, "top edge ({x})");
        }
        for y in outer.y..outer.bottom() {
            assert_eq!(buf[(outer.x, y)].fg, drag_color, "left edge ({y})");
        }
        assert_eq!(buf[(outer.right() - 1, outer.y + 3)].fg, base);
        assert_eq!(buf[(outer.x + 5, outer.bottom() - 1)].fg, base);

        // Switching the dragged edge mask updates the highlighted sides.
        app.view.layout.active_drag = Some(layout::ActiveDrag::FloatingResize {
            pane: floating.pane,
            edges: edge_mask(&[Edge::Bottom]),
        });
        let buf = render(&app, size);
        for x in outer.x..outer.right() {
            assert_eq!(buf[(x, outer.bottom() - 1)].fg, drag_color);
        }
        assert_eq!(buf[(outer.x, outer.y + 3)].fg, base);
        assert_eq!(buf[(outer.right() - 1, outer.y + 3)].fg, base);

        // A zoomed floating pane ignores resize highlighting entirely.
        let (mut view, _) = floating_sample(size);
        let pane_id = view
            .layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .pane;
        let zoomed = layout::compute_layout_with(
            &view.state,
            &view.config,
            size.0,
            size.1,
            Some(pane_id),
            None,
        );
        let zoomed_outer = zoomed.panes[0].outer;
        view.layout = zoomed;
        view.focused = Some(pane_id);
        let mut app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let zoomed_base = app.theme.border_focused;
        app.view.layout.active_drag = Some(layout::ActiveDrag::FloatingResize {
            pane: pane_id,
            edges: edge_mask(&[Edge::Left]),
        });
        app.pointer = None;
        let buf = render(&app, size);
        assert_eq!(buf[(zoomed_outer.x, zoomed_outer.y + 3)].fg, zoomed_base);
        assert_ne!(zoomed_base, app.theme.border_drag_hover);

        // A tiled title drag highlights its current title span and follows title changes.
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let focused = layout
            .panes
            .iter()
            .find(|pane| pane.pane == view.focused.expect("focused"))
            .expect("focused pane")
            .clone();
        let span =
            layout::pane_title_span(focused.outer, "editor", None).expect("focused title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        let base = app.theme.border_focused;
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle { pane: focused.pane });
        app.pointer = Some((0, 0));
        let buf = render(&app, size);
        for x in span.x..span.right() {
            assert_eq!(buf[(x, span.y)].fg, drag_color, "active tiled title ({x})");
        }
        assert_eq!(buf[(focused.outer.x, focused.outer.y)].fg, base);

        app.view
            .state
            .active_tab_mut()
            .expect("active tab")
            .panes
            .get_mut(&focused.pane)
            .expect("pane metadata")
            .title = Some("x".to_string());
        let changed_span =
            layout::pane_title_span(focused.outer, "x", None).expect("changed title span");
        let buf = render(&app, size);
        assert_eq!(buf[(changed_span.x, changed_span.y)].fg, drag_color);
        assert_ne!(
            buf[(changed_span.x + 2, changed_span.y)].fg,
            drag_color,
            "the shortened title no longer highlights its old glyph cells"
        );

        // A floating title drag highlights the floating title span too.
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let title_span =
            layout::pane_title_span(floating.outer, "Shell", None).expect("floating title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle {
            pane: floating.pane,
        });
        app.pointer = None;
        let buf = render(&app, size);
        for x in title_span.x..title_span.right() {
            assert_eq!(
                buf[(x, title_span.y)].fg,
                drag_color,
                "active floating title ({x})"
            );
        }
        assert_eq!(
            buf[(floating.outer.x, floating.outer.y)].fg,
            app.theme.border_focused
        );

        // Sidebar resize drag highlights the sidebar's rightmost column with the drag token.
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let drag_color = app.theme.border_drag_hover;
        app.view.layout.active_drag = Some(layout::ActiveDrag::SidebarResize);
        app.pointer = None;
        let buf = render(&app, size);
        let resize_x = layout.sidebar.right() - 1;
        for y in layout.sidebar.y..layout.sidebar.bottom() {
            assert_eq!(
                buf[(resize_x, y)].fg,
                drag_color,
                "sidebar resize column row {y}"
            );
        }
        assert_ne!(buf[(layout.sidebar.x + 5, 5)].fg, drag_color);
        app.view.layout.active_drag = None;
        let buf = render(&app, size);
        assert_ne!(buf[(resize_x, 5)].fg, drag_color);
    }

    #[test]
    fn clipped_floating_hover_and_active_highlights_stay_within_visible_workspace() {
        let size = (90, 24);
        let (view, panes) = floating_sample_at(size, -5, 2, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let frame = floating.frame.expect("signed frame");
        let baseline = render_without_floating(&view, &panes, size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let plain = render(&app, size);
        let hover = app.theme.border_focused_hover;
        let base = app.theme.border_focused;
        let drag = app.theme.border_drag_hover;

        // Hovering a visible top-border cell highlights only the clipped top edge.
        app.pointer = Some((30, 4));
        let buf = render(&app, size);
        for x in 24..41 {
            assert_eq!(buf[(x, 4)].fg, hover, "hovered top edge ({x})");
        }
        assert_eq!(buf[(41, 4)], plain[(41, 4)]);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        // Hovering the visible part of the title highlights only its visible glyph cells; the
        // offscreen title cells lie in the sidebar and are never painted.
        let title_span = layout::signed_pane_title_span(frame, "Shell", None).expect("title span");
        assert_eq!(title_span, layout::SignedRect::new(21, 4, 5, 1));
        app.pointer = Some((24, 4));
        let buf = render(&app, size);
        assert_eq!(buf[(24, 4)].fg, hover);
        assert_eq!(buf[(25, 4)].fg, hover);
        assert_eq!(buf[(26, 4)].fg, base);
        assert_eq!(buf[(27, 4)].fg, base);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        // Active resize clips each edge strip to the workspace: the top strip is visible while
        // the offscreen left strip (in sidebar columns) paints nothing.
        app.pointer = None;
        app.view.layout.active_drag = Some(layout::ActiveDrag::FloatingResize {
            pane: floating.pane,
            edges: edge_mask(&[Edge::Top, Edge::Left]),
        });
        let buf = render(&app, size);
        for x in 24..41 {
            assert_eq!(buf[(x, 4)].fg, drag, "dragged top edge ({x})");
        }
        assert_eq!(buf[(40, 5)].fg, base);
        assert_eq!(buf[(24, 5)], plain[(24, 5)]);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        // Active title drag highlights only the clipped visible title span.
        app.view.layout.active_drag = Some(layout::ActiveDrag::PaneTitle {
            pane: floating.pane,
        });
        let buf = render(&app, size);
        assert_eq!(buf[(24, 4)].fg, drag);
        assert_eq!(buf[(25, 4)].fg, drag);
        assert_eq!(buf[(26, 4)].fg, base);
        assert_eq!(buf[(27, 4)].fg, base);
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        // Right/bottom clipped pane: top-edge hover clips to the visible workspace width and
        // offscreen right/bottom resize edges change no cells (including the hint bar).
        let (view, panes) = floating_sample_at(size, 55, 15, 22, 8);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let baseline = render_without_floating(&view, &panes, size);
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let plain = render(&app, size);
        let hover = app.theme.border_focused_hover;
        app.pointer = Some((88, 17));
        let buf = render(&app, size);
        for x in 79..90 {
            assert_eq!(buf[(x, 17)].fg, hover, "hovered clipped top edge ({x})");
        }
        assert_outside_workspace_matches(&buf, &baseline, &layout);

        app.pointer = None;
        app.view.layout.active_drag = Some(layout::ActiveDrag::FloatingResize {
            pane: floating.pane,
            edges: edge_mask(&[Edge::Right, Edge::Bottom]),
        });
        let buf = render(&app, size);
        for y in 0..size.1 {
            for x in 0..size.0 {
                assert_eq!(
                    buf[(x, y)],
                    plain[(x, y)],
                    "offscreen resize highlight wrote ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn dock_preview_skips_stale_tiled_hover_and_keeps_floating_and_chrome_hover() {
        let size = (90, 24);
        let (mut view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let left_tiled = layout
            .panes
            .iter()
            .find(|pane| !pane.floating)
            .expect("tiled pane")
            .clone();
        let divider = layout.dividers.first().expect("divider").clone();
        let preview_panes: Vec<_> = layout
            .panes
            .iter()
            .filter(|pane| !pane.floating)
            .cloned()
            .collect();
        view.layout.dock_preview = Some(layout::DockPreview {
            edge: Edge::Right,
            rect: layout::Rect::new(70, 16, 8, 5),
            panes: preview_panes,
        });
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let inactive_base = app.theme.border_unfocused;
        let inactive_hover = app.theme.border_hover;
        let floating_hover = app.theme.border_focused_hover;
        let drag_color = app.theme.border_drag_hover;
        assert_ne!(inactive_base, inactive_hover);

        // Stale pre-dock divider and tiled border hover are skipped during the preview.
        let divider_at = (divider.band.x, divider.band.y + 3);
        app.pointer = Some(divider_at);
        let buf = render(&app, size);
        assert_eq!(buf[divider_at].fg, inactive_base);

        let tiled_at = (left_tiled.outer.x + 1, left_tiled.outer.y);
        app.pointer = Some(tiled_at);
        let buf = render(&app, size);
        assert_eq!(buf[tiled_at].fg, inactive_base);

        // Floating pane hover still works.
        let floating_at = (floating.outer.x, floating.outer.y + 3);
        app.pointer = Some(floating_at);
        let buf = render(&app, size);
        assert_eq!(buf[floating_at].fg, floating_hover);

        // Chrome hover (sidebar resize) still works as before.
        let resize_at = (app.view.layout.sidebar.right() - 1, 5);
        app.pointer = Some(resize_at);
        let buf = render(&app, size);
        assert_eq!(buf[resize_at].fg, drag_color);
    }
}
