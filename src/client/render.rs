//! Top-level frame rendering: workspace sidebar, tab bar, tiled pane frames and content, and
//! overlays (context menu, modal dialogs, toasts).

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::config::Lang;
use crate::i18n;
use crate::layout::{self, Hit};
use crate::model::view::{pane_title_custom, tab_custom_title};
use crate::model::{Edge, PaneId};
use crate::model::{Tab, Workspace};
use crate::protocol::SessionView;

use super::app::ClientApp;
use super::hints::hints_for;
use super::menu::MenuKind;
use super::overlays::{
    clamp_rect_to, draw_box, draw_dialog, draw_hint_line, draw_menu, draw_text, draw_toasts,
    fill_rect, put_cell,
};
use super::terminal_view::{CursorRender, render_viewport};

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
    draw_panes(buf, area, app, chrome_pointer);
    draw_hint_bar(buf, area, app);
    apply_hover_highlights(buf, app, chrome_pointer);

    if let Some(menu) = &app.menu {
        draw_menu(buf, menu, &app.theme);
    }
    if let Some(dialog) = &app.dialog {
        draw_dialog(
            buf,
            dialog,
            app.lang(),
            (area.width, area.height),
            &app.theme,
            app.pointer,
        );
    }
    draw_toasts(buf, area, &app.toasts, &app.theme);
}

fn to_ui(rect: layout::Rect) -> Rect {
    Rect::new(rect.x, rect.y, rect.w, rect.h)
}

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
        let text_x = rect.x.saturating_add(1);
        let available = usize::from(rect.width.saturating_sub(2));
        if available == 0 {
            continue;
        }
        let name = layout::truncate_to_width(&ws.name, available);
        draw_text(buf, text_x, rect.y, &name, available, name_style);

        if item.show_path && rect.height > 1 {
            let path_text = ws.path.display().to_string();
            let path = layout::truncate_to_width(&path_text, available);
            let path_style = base_style().fg(app.theme.sidebar_dim);
            draw_text(
                buf,
                text_x,
                rect.y.saturating_add(1),
                &path,
                available,
                path_style,
            );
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

    // Expand arrow when the sidebar is collapsed (3x2 hit region, glyph on its top row).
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
            draw_text(
                buf,
                toggle.x,
                toggle.y,
                " › ",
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
            draw_tab_widget(buf, rect, &title, fg, border_fg, close_fg, active);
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
}

/// Draws one bordered 2-row tab widget: rounded outline, title embedded in the top border and a
/// close `×` near the right end of that same border. All cells keep a transparent background.
fn draw_tab_widget(
    buf: &mut Buffer,
    rect: Rect,
    title: &str,
    fg: ratatui::style::Color,
    border_fg: ratatui::style::Color,
    close_fg: ratatui::style::Color,
    active: bool,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    fill_rect(buf, rect, base_style());
    let border_style = base_style().fg(border_fg);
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
                ("╭", "╰")
            } else if x == right {
                ("╮", "╯")
            } else {
                ("─", "─")
            };
            put_cell(buf, x, rect.y, top, border_style);
            put_cell(buf, x, bottom, low, border_style);
        }
    } else {
        for x in rect.x..=right {
            put_cell(buf, x, rect.y, "─", border_style);
        }
    }

    if rect.width > layout::TAB_OVERHEAD {
        put_cell(buf, rect.x.saturating_add(2), rect.y, " ", border_style);
        let title_x = rect.x.saturating_add(3);
        let title_width = rect.width.saturating_sub(layout::TAB_OVERHEAD);
        if title_x < right && title_width > 0 {
            let clipped = layout::truncate_to_width(title, usize::from(title_width));
            draw_text(
                buf,
                title_x,
                rect.y,
                &clipped,
                usize::from(title_width),
                title_style,
            );
        }
        let space_after_x = rect.x.saturating_add(rect.width.saturating_sub(3));
        let close_x = rect.x.saturating_add(rect.width.saturating_sub(4));
        if rect.width >= 5 {
            put_cell(buf, close_x.saturating_sub(1), rect.y, " ", border_style);
            put_cell(buf, space_after_x, rect.y, " ", border_style);
        }
        if rect.width >= 4 {
            put_cell(buf, close_x, rect.y, layout::TAB_CLOSE_GLYPH, close_style);
        }
    }
}

/// Label drawn on floating pane title bars; each glyph is one cell wide.
pub const FLOAT_CLOSE_LABEL: &str = "[×]";

fn draw_panes(buf: &mut Buffer, area: Rect, app: &ClientApp, pointer: Option<(u16, u16)>) {
    let lang = app.lang();
    let focused = app.view.focused;
    let active_tab = app.view.state.active_tab();

    for pane in app.view.layout.panes.iter().filter(|pane| !pane.floating) {
        draw_pane(
            buf, area, app, pane, lang, focused, active_tab, false, pointer,
        );
    }
    // Floating panes sit on top of the tiled grid: clear the outer rect first so frames and
    // terminal cells underneath never bleed through, then draw the frame, title, buttons and
    // content in ascending z order.
    for pane in app.view.layout.panes.iter().filter(|pane| pane.floating) {
        let outer = to_ui(pane.outer);
        fill_rect(buf, outer, base_style());
        draw_pane(
            buf, area, app, pane, lang, focused, active_tab, true, pointer,
        );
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
    floating: bool,
    pointer: Option<(u16, u16)>,
) {
    let full_outer = to_ui(pane.outer);
    let Some(outer) = clamp_rect_to(full_outer, area) else {
        return;
    };
    let is_focused = focused == Some(pane.pane);
    let hovered = !is_focused && pointer_in(pointer, pane.outer);
    let border_color = if is_focused {
        app.theme.border_focused
    } else if hovered {
        app.theme.border_hover
    } else {
        app.theme.border_unfocused
    };
    let border_style = base_style().fg(border_color);
    draw_box(buf, outer, border_style);

    // Title on the top border: " title " or " title (exited) ".
    let title = pane_display_title_for(&app.view, active_tab, pane.pane, lang);
    let title_text = format!(" {title} ");
    let mut title_style = base_style().fg(border_color);
    if is_focused {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    // Tiled titles use the whole top border; floating titles stop left of the buttons.
    let title_width = match (&pane.buttons, floating) {
        (Some(buttons), true) => usize::from(
            buttons
                .close
                .x
                .saturating_sub(full_outer.x.saturating_add(1)),
        ),
        _ => usize::from(full_outer.width.saturating_sub(2)),
    };
    if title_width > 0 {
        let clipped = layout::truncate_to_width(&title_text, title_width);
        draw_text(
            buf,
            full_outer.x.saturating_add(1),
            full_outer.y,
            &clipped,
            title_width,
            title_style,
        );
    }
    if floating && let Some(buttons) = &pane.buttons {
        let close = to_ui(buttons.close);
        let close_hover = pointer_in(pointer, buttons.close);
        let close_style = if close_hover {
            base_style().fg(app.theme.floating_close_hover_fg)
        } else {
            title_style
        };
        draw_text(
            buf,
            close.x,
            close.y,
            FLOAT_CLOSE_LABEL,
            usize::from(close.width),
            close_style,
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
                is_focused,
                CursorRender {
                    style: app.view.config.cursor_style,
                    color: app.theme.cursor,
                    blink_on: app.blink_visible,
                },
            );
        }
    }
}

/// Draws the contextual key-hint bar on the bottom row of `area`.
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
    let prefix = crate::input::prefix_display(&app.view.config.prefix);
    let hints = hints_for(app.hint_context(), app.lang(), &prefix);
    draw_hint_line(buf, row, &hints, &app.theme);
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

fn highlight_edges(
    buf: &mut Buffer,
    outer: layout::Rect,
    edges: layout::EdgeMask,
    color: ratatui::style::Color,
) {
    if edges.contains(Edge::Top) {
        recolor_cells(
            buf,
            outer.x,
            outer.right(),
            outer.y,
            outer.y.saturating_add(1),
            color,
        );
    }
    if edges.contains(Edge::Bottom) {
        let y = outer.bottom().saturating_sub(1);
        recolor_cells(buf, outer.x, outer.right(), y, y.saturating_add(1), color);
    }
    if edges.contains(Edge::Left) {
        recolor_cells(
            buf,
            outer.x,
            outer.x.saturating_add(1),
            outer.y,
            outer.bottom(),
            color,
        );
    }
    if edges.contains(Edge::Right) {
        let x = outer.right().saturating_sub(1);
        recolor_cells(buf, x, x.saturating_add(1), outer.y, outer.bottom(), color);
    }
}

/// Recolors draggable borders/edges under the pointer (and the floating close button) so the
/// user can see what a drag will grab.
fn apply_hover_highlights(buf: &mut Buffer, app: &ClientApp, pointer: Option<(u16, u16)>) {
    let Some((col, row)) = pointer else {
        return;
    };
    let snapshot = &app.view.layout;
    if col >= snapshot.cols || row >= snapshot.rows {
        return;
    }
    let color = app.theme.border_drag_hover;
    let hit = layout::hit_test(snapshot, col, row);
    match hit {
        Hit::Divider { path, axis } => {
            if let Some(divider) = snapshot
                .dividers
                .iter()
                .find(|divider| divider.path == path && divider.axis == axis)
            {
                let rect = divider.split_rect;
                match axis {
                    crate::model::Axis::Horizontal => {
                        recolor_cells(
                            buf,
                            col,
                            col.saturating_add(1),
                            rect.y,
                            rect.bottom(),
                            color,
                        );
                    }
                    crate::model::Axis::Vertical => {
                        recolor_cells(buf, rect.x, rect.right(), row, row.saturating_add(1), color);
                    }
                }
            }
        }
        Hit::PaneBorder {
            pane,
            floating: false,
            ..
        } => {
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == pane && !layout_pane.floating)
                && row == layout_pane.outer.y
            {
                let outer = layout_pane.outer;
                let lang = app.lang();
                let active_tab = app.view.state.active_tab();
                let label = pane_display_title_for(&app.view, active_tab, pane, lang);
                let title_span = layout::tiled_title_span(outer, &label);
                if let Some(span) = title_span
                    && col >= span.x
                    && col < span.right()
                {
                    // Title text is the drag-to-float handle.
                    recolor_cells(
                        buf,
                        span.x,
                        span.right(),
                        span.y,
                        span.y.saturating_add(1),
                        color,
                    );
                } else {
                    // Non-title border behaves like a normal subtle border hover; only the
                    // title text cells keep the drag-to-float accent.
                    let hover = app.theme.border_hover;
                    let y1 = outer.y.saturating_add(1);
                    match title_span {
                        Some(span) => {
                            recolor_cells(buf, outer.x, span.x, outer.y, y1, hover);
                            recolor_cells(buf, span.right(), outer.right(), outer.y, y1, hover);
                        }
                        None => {
                            recolor_cells(buf, outer.x, outer.right(), outer.y, y1, hover);
                        }
                    }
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
                highlight_edges(buf, layout_pane.outer, edges, color);
            }
        }
        Hit::FloatingHeader { pane } => {
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == pane && layout_pane.floating)
            {
                let outer = layout_pane.outer;
                let x0 = outer.x.saturating_add(1);
                let x1 = match &layout_pane.buttons {
                    Some(buttons) => buttons.close.x,
                    None => outer.right().saturating_sub(1),
                };
                recolor_cells(buf, x0, x1, outer.y, outer.y.saturating_add(1), color);
            }
        }
        Hit::FloatingButton { pane, .. } => {
            if let Some(layout_pane) = snapshot
                .panes
                .iter()
                .find(|layout_pane| layout_pane.pane == pane && layout_pane.floating)
                && let Some(buttons) = &layout_pane.buttons
            {
                let close = buttons.close;
                recolor_cells(
                    buf,
                    close.x,
                    close.right(),
                    close.y,
                    close.bottom(),
                    app.theme.floating_close_hover_fg,
                );
            }
        }
        Hit::SidebarResize => {
            let sidebar = snapshot.sidebar;
            if !sidebar.is_empty() {
                let x = sidebar.right().saturating_sub(1);
                recolored_sidebar(buf, x, sidebar, color);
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
    use crate::model::ops;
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
        fn send_message(&self, _message: &ClientMsg) -> Result<(), String> {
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
        let active_fg = buf[(first_item.x + 1, first_item.y)].fg;
        assert_eq!(active_fg, app.theme.sidebar_active_fg);
        assert_eq!(buf[(first_item.x + 1, first_item.y)].bg, Color::Reset);
        let second_item = layout.sidebar_items[1].rect;
        let other_row = row_string(&buf, second_item.y, sidebar.w);
        assert!(other_row.contains("other"), "sidebar row: {other_row:?}");
        assert_ne!(buf[(second_item.x + 1, second_item.y)].fg, active_fg);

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
    }

    #[test]
    fn untitled_tab_shows_default_title_border_close_and_add_button() {
        let size = (60, 12);
        let view = session_view_small(size);
        let layout = view.layout.clone();
        assert_eq!(layout.tab_items.len(), 1);
        let tab = layout.tab_items[0].rect;
        // "Tab" (3 cells) is clamped to the minimum title slot of 8 -> width 8 + 8 = 16.
        assert_eq!(tab, layout::Rect::new(24, 0, 16, 2));
        assert_eq!(layout.tab_items[0].close, layout::Rect::new(35, 0, 3, 1));
        assert_eq!(layout.add_tab_button, Some(layout::Rect::new(40, 0, 3, 2)));
        let app = ClientApp::new(view, Vec::new(), Box::new(NoopTransport), size);
        let buf = render(&app, size);

        let title: String = (3..11)
            .map(|dx| buf[(tab.x + dx, tab.y)].symbol().to_string())
            .collect();
        assert_eq!(title.trim_end_matches('─').trim_end(), "Tab");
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
                pane: layout.panes[0].pane,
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
        // The last row is the Settings item with its F2 hint.
        let settings_row: String = (0..rect.width)
            .map(|x| {
                buf[(rect.x + x, rect.y + rect.height - 2)]
                    .symbol()
                    .to_string()
            })
            .collect();
        assert!(
            settings_row.contains("Settings") && settings_row.contains("F2"),
            "settings row: {settings_row:?}"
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
        assert_eq!(settings.rows.len(), 12);
        let en_values = [
            Some("English"),
            None,
            Some("C-b"),
            Some("Detach"),
            Some("20"),
            Some("5"),
            Some("24"),
            Some("Yes"),
            Some("White"),
            Some("Gray"),
            Some("Cyan"),
            Some("Block"),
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
        // Hints are drawn below the dialog border, outside the box.
        assert_eq!(layout.hint.y, layout.rect.bottom());
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        for key in [
            "hint.dialog.field",
            "hint.dialog.open_list",
            "hint.dialog.save",
            "hint.dialog.cancel",
        ] {
            assert!(
                hint_row.contains(i18n::t(Lang::En, key)),
                "hint row missing {key}: {hint_row:?}"
            );
        }
        assert_eq!(
            buf[(layout.hint.x, layout.hint.y)].fg,
            app.theme.hint_bar_key_fg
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
            Some("Да"),
            Some("Белый"),
            Some("Серый"),
            Some("Голубой"),
            Some("Блок"),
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
        assert!(hint_row.contains(i18n::t(Lang::Ru, "hint.dialog.save")));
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

    fn floating_sample(size: (u16, u16)) -> (SessionView, Vec<PaneDelta>) {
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
                    title: None,
                },
            );
            tab.floating.push(crate::model::FloatingPane {
                pane,
                x: 2,
                y: 0,
                w: 30,
                h: 10,
                z: 1,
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
            let cols = layout_pane.content.w.max(2);
            let rows = layout_pane.content.h.max(1);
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

    #[test]
    fn floating_pane_draws_cleared_frame_title_buttons_and_content() {
        use unicode_width::UnicodeWidthStr;

        assert_eq!(UnicodeWidthStr::width(FLOAT_CLOSE_LABEL), 3);

        let size = (90, 24);
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let buttons = floating.buttons.as_ref().expect("floating buttons");
        // Workspace is (24,2,66,21); the floating pane sits at workspace-relative (2,0).
        assert_eq!(floating.outer, layout::Rect::new(26, 2, 30, 10));
        assert_eq!(floating.content, layout::Rect::new(27, 3, 28, 8));
        assert_eq!(buttons.close, layout::Rect::new(52, 2, 3, 1));

        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Top border: corners, title left of the close button, close label, right corner.
        let top = row_string(&buf, 2, size.0);
        assert!(top.contains("Shell"), "title missing: {top:?}");
        assert!(top.contains("[×]"), "close button missing: {top:?}");
        assert!(
            !top.contains("[⇱]"),
            "tile-back button must be gone: {top:?}"
        );
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].symbol(), "╭");
        assert_eq!(
            buf[(floating.outer.x + floating.outer.w - 1, floating.outer.y)].symbol(),
            "╮"
        );
        assert_eq!(buf[(floating.outer.x, floating.outer.y + 9)].symbol(), "╰");
        // The title never runs into the close button area.
        let title_and_buttons: String = (floating.outer.x + 1..buttons.close.x)
            .map(|x| buf[(x, 2)].symbol().to_string())
            .collect();
        assert!(title_and_buttons.contains("Shell"));
        assert!(!title_and_buttons.contains('['));
        // Focused floating pane uses the accent border color for frame, title and buttons.
        let accent = app.theme.border_focused;
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].fg, accent);
        assert_eq!(buf[(buttons.close.x, buttons.close.y)].fg, accent);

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
            .expect("floating");
        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);
        assert_eq!(
            buf[(floating.outer.x, floating.outer.y)].fg,
            app.theme.border_unfocused
        );
        let close_x = floating.buttons.as_ref().expect("buttons").close.x;
        assert_eq!(
            buf[(close_x, floating.outer.y)].fg,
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
        assert!(row.contains("Right-click"), "sidebar hints: {row:?}");
        assert!(row.contains("Drag"), "sidebar hints: {row:?}");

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
        // The bottom bar is empty while a dialog is open; hints live under the dialog border.
        assert!(
            row_string(&buf, hint_y, size.0).trim().is_empty(),
            "bottom hint bar must be empty with a dialog open"
        );
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::En, size);
        assert_eq!(dialog_layout.hint.y, dialog_layout.rect.bottom());
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("Field"), "dialog hints: {row:?}");
        assert!(row.contains("Open list"), "dialog hints: {row:?}");
        assert!(row.contains("Save / OK"), "dialog hints: {row:?}");
        assert!(row.contains("Cancel"), "dialog hints: {row:?}");
        assert_eq!(
            buf[(dialog_layout.hint.x, dialog_layout.hint.y)].fg,
            app.theme.hint_bar_key_fg
        );

        // Russian hints are localized too (under the dialog).
        app.view.config.language = Lang::Ru;
        let buf = render(&app, size);
        let dialog = app.dialog.as_ref().expect("dialog").clone();
        let dialog_layout = crate::client::dialogs::dialog_layout(&dialog, Lang::Ru, size);
        let row = row_string(&buf, dialog_layout.hint.y, size.0);
        assert!(row.contains("Сохранить / ОК"), "RU dialog hints: {row:?}");
        assert!(row.contains("Отмена"), "RU dialog hints: {row:?}");
        app.dialog = None;
        app.focus_area = FocusArea::Sidebar;
        let buf = render(&app, size);
        let row = row_string(&buf, hint_y, size.0);
        assert!(row.contains("Правый клик"), "RU sidebar hints: {row:?}");
        assert!(row.contains("Тянуть"), "RU sidebar hints: {row:?}");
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
        let focused = view.focused.expect("focused pane");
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

        // Hover an inactive pane border cell (not the draggable title row).
        let inactive_pane = layout
            .panes
            .iter()
            .find(|pane| !pane.floating && pane.pane != focused)
            .expect("inactive pane")
            .clone();
        let border_at = (inactive_pane.outer.x, inactive_pane.outer.y + 2);
        app.pointer = Some(border_at);
        let buf = render(&app, size);
        assert_eq!(buf[border_at].fg, app.theme.border_hover);

        // Hover a split divider: the full drag line is highlighted.
        let divider = layout.dividers.first().expect("divider").clone();
        let divider_at = (divider.band.x, divider.band.y + 2);
        app.pointer = Some(divider_at);
        let buf = render(&app, size);
        assert_eq!(buf[divider_at].fg, app.theme.border_drag_hover);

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
        let span = layout::tiled_title_span(focused.outer, label).expect("title span");
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        // Hovering the title text recolors only the title span with the drag highlight.
        app.pointer = Some((span.x, span.y));
        let buf = render(&app, size);
        for x in span.x..span.right() {
            assert_eq!(
                buf[(x, span.y)].fg,
                app.theme.border_drag_hover,
                "title glyph at {x}"
            );
        }
        assert_eq!(
            buf[(focused.outer.x, focused.outer.y)].fg,
            app.theme.border_focused
        );

        // Hovering a non-title border cell uses the subtle border hover and leaves the title
        // text without the drag highlight.
        app.pointer = Some((focused.outer.x + 1, focused.outer.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(focused.outer.x + 1, focused.outer.y)].fg,
            app.theme.border_hover
        );
        assert_ne!(buf[(span.x, span.y)].fg, app.theme.border_drag_hover);
    }

    #[test]
    fn floating_hover_highlights_close_header_and_edges() {
        let size = (90, 24);
        let (view, panes) = floating_sample(size);
        let layout = view.layout.clone();
        let floating = layout
            .panes
            .iter()
            .find(|pane| pane.floating)
            .expect("floating pane")
            .clone();
        let close = floating.buttons.expect("buttons").close;
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);

        app.pointer = Some((close.x, close.y));
        let buf = render(&app, size);
        assert_eq!(
            buf[(close.x, close.y)].fg,
            app.theme.floating_close_hover_fg
        );

        let header_at = (floating.outer.x + 1, floating.outer.y);
        app.pointer = Some(header_at);
        let buf = render(&app, size);
        assert_eq!(buf[header_at].fg, app.theme.border_drag_hover);

        let edge_at = (floating.outer.x, floating.outer.y + 3);
        app.pointer = Some(edge_at);
        let buf = render(&app, size);
        assert_eq!(buf[edge_at].fg, app.theme.border_drag_hover);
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
    }
}
