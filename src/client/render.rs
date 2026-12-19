//! Top-level frame rendering: workspace sidebar, tab bar, tiled pane frames and content, and
//! overlays (context menu, modal dialogs, toasts).

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::config::Lang;
use crate::i18n;
use crate::layout;
use crate::model::PaneId;
use crate::model::view::{pane_title_custom, tab_custom_title};
use crate::model::{Tab, Workspace};
use crate::protocol::SessionView;
use crate::terminal::extract::{DEFAULT_BG, DEFAULT_FG};

use super::app::ClientApp;
use super::menu::MenuKind;
use super::overlays::{
    clamp_rect_to, draw_box, draw_dialog, draw_menu, draw_text, draw_toasts, fill_rect,
};
use super::terminal_view::{render_viewport, rgb_color};

const CHROME_DIM_FG: Color = Color::Rgb(0x88, 0x88, 0x88);
const TAB_INACTIVE_FG: Color = Color::Rgb(0xB0, 0xB0, 0xB0);
const TAB_CLOSE_FG: Color = Color::Rgb(0x90, 0x90, 0x90);

/// Default terminal foreground/background style used for the whole screen.
pub fn base_style() -> Style {
    Style::default()
        .fg(rgb_color(DEFAULT_FG))
        .bg(rgb_color(DEFAULT_BG))
}

/// Draws one complete frame.
pub fn draw(frame: &mut Frame, app: &ClientApp) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, base_style());
    if area.width == 0 || area.height == 0 {
        return;
    }

    draw_sidebar(buf, area, app);
    draw_tab_bar(buf, area, app);
    draw_panes(buf, area, app);

    if let Some(menu) = &app.menu {
        draw_menu(buf, menu);
    }
    if let Some(dialog) = &app.dialog {
        draw_dialog(
            buf,
            dialog,
            app.lang(),
            (area.width, area.height),
            app.theme.active_border,
        );
    }
    draw_toasts(buf, area, &app.toasts);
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
                .fg(app.theme.active_border)
                .add_modifier(Modifier::BOLD)
        } else {
            base_style()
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
            let path_style = base_style().fg(CHROME_DIM_FG);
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

fn draw_tab_bar(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    let tab_bar = to_ui(app.view.layout.tab_bar);
    let Some(tab_bar) = clamp_rect_to(tab_bar, area) else {
        return;
    };
    fill_rect(buf, tab_bar, base_style());
    let lang = app.lang();
    let Some(ws) = app.view.state.active_workspace() else {
        return;
    };

    for item in &app.view.layout.tab_items {
        let Some(tab) = ws.tabs.iter().find(|tab| tab.id == item.tab) else {
            continue;
        };
        let rect = to_ui(item.rect);
        let Some(rect) = clamp_rect_to(rect, tab_bar) else {
            continue;
        };
        let active = ws.active_tab == Some(tab.id);
        let style = if active {
            base_style()
                .fg(app.theme.active_border)
                .add_modifier(Modifier::BOLD)
        } else {
            base_style().fg(TAB_INACTIVE_FG)
        };
        fill_rect(buf, rect, style);

        if rect.width >= 4 {
            let title_width = usize::from(rect.width.saturating_sub(3));
            let title = tab_display_title(&app.view, tab, lang);
            let clipped = layout::truncate_to_width(&title, title_width);
            draw_text(
                buf,
                rect.x.saturating_add(1),
                rect.y,
                &clipped,
                title_width,
                style,
            );
        }
        if rect.width >= 2 {
            let close_style = base_style().fg(TAB_CLOSE_FG);
            draw_text(
                buf,
                rect.x.saturating_add(rect.width).saturating_sub(2),
                rect.y,
                " ×",
                2,
                close_style,
            );
        } else {
            draw_text(buf, rect.x, rect.y, " ", 1, style);
        }
    }

    if let Some(add) = app.view.layout.add_tab_button {
        let add = to_ui(add);
        if let Some(add) = clamp_rect_to(add, tab_bar) {
            let menu_open = app
                .menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, MenuKind::TabsAdd));
            let style = if menu_open {
                base_style()
                    .fg(app.theme.active_border)
                    .add_modifier(Modifier::BOLD)
            } else {
                base_style().add_modifier(Modifier::BOLD)
            };
            fill_rect(buf, add, style);
            draw_text(buf, add.x, add.y, " + ", usize::from(add.width), style);
        }
    }
}

/// Labels drawn on floating pane title bars; each glyph is one cell wide.
pub const FLOAT_TILE_LABEL: &str = "[⇱]";
pub const FLOAT_CLOSE_LABEL: &str = "[×]";

fn draw_panes(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    let lang = app.lang();
    let focused = app.view.focused;
    let active_tab = app.view.state.active_tab();

    for pane in app.view.layout.panes.iter().filter(|pane| !pane.floating) {
        draw_pane(buf, area, app, pane, lang, focused, active_tab, false);
    }
    // Floating panes sit on top of the tiled grid: clear the outer rect first so frames and
    // terminal cells underneath never bleed through, then draw the frame, title, buttons and
    // content in ascending z order.
    for pane in app.view.layout.panes.iter().filter(|pane| pane.floating) {
        let outer = to_ui(pane.outer);
        fill_rect(buf, outer, base_style());
        draw_pane(buf, area, app, pane, lang, focused, active_tab, true);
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
) {
    let full_outer = to_ui(pane.outer);
    let Some(outer) = clamp_rect_to(full_outer, area) else {
        return;
    };
    let is_focused = focused == Some(pane.pane);
    let border_color = if is_focused {
        app.theme.active_border
    } else {
        app.theme.inactive_border
    };
    draw_box(buf, outer, base_style().fg(border_color), false);

    // Title on the top border: " title " or " title (exited) ".
    let title = pane_title_from(&app.view, active_tab, pane.pane, lang);
    let exited = app
        .view
        .runtime
        .iter()
        .find(|runtime| runtime.pane == pane.pane)
        .is_some_and(|runtime| runtime.exited.is_some());
    let title_text = if exited {
        format!(" {} {} ", title, i18n::t(lang, "pane.exited"))
    } else {
        format!(" {title} ")
    };
    let mut title_style = base_style().fg(border_color);
    if is_focused {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    // Tiled titles use the whole top border; floating titles stop left of the buttons.
    let title_width = match (&pane.buttons, floating) {
        (Some(buttons), true) => usize::from(
            buttons
                .tile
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
        let tile = to_ui(buttons.tile);
        draw_text(
            buf,
            tile.x,
            tile.y,
            FLOAT_TILE_LABEL,
            usize::from(tile.width),
            title_style,
        );
        let close = to_ui(buttons.close);
        draw_text(
            buf,
            close.x,
            close.y,
            FLOAT_CLOSE_LABEL,
            usize::from(close.width),
            title_style,
        );
    }

    // Terminal content inside the frame.
    let content = to_ui(pane.content);
    if let Some(content) = clamp_rect_to(content, area) {
        fill_rect(buf, content, base_style());
        if let Some(viewport) = app.viewports.get(&pane.pane) {
            render_viewport(buf, content, viewport, is_focused);
        }
    }
}

fn pane_title_from(view: &SessionView, tab: Option<&Tab>, pane: PaneId, lang: Lang) -> String {
    if let Some(meta) = tab.and_then(|tab| tab.panes.get(&pane))
        && let Some(custom) = pane_title_custom(meta)
    {
        return custom.to_string();
    }
    if let Some(runtime) = view.runtime.iter().find(|runtime| runtime.pane == pane)
        && let Some(osc) = runtime
            .osc_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
    {
        return osc.to_string();
    }
    i18n::t(lang, "pane.default_title").to_string()
}

/// Display title of a tab: its custom title, else the active pane's title, else the default.
pub fn tab_display_title(view: &SessionView, tab: &Tab, lang: Lang) -> String {
    if let Some(custom) = tab_custom_title(tab) {
        return custom.to_string();
    }
    match tab.active_pane {
        Some(pane) => pane_title_from(view, Some(tab), pane, lang),
        None => i18n::t(lang, "tab.default_title").to_string(),
    }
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
        CellWire, ClientMsg, CursorView, DeltaBody, LineView, PaneDelta, PaneModes,
        PaneRuntimeView, SessionView, Toast, ToastLevel,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    struct NoopTransport;

    impl super::super::app::ClientTransport for NoopTransport {
        fn send_message(&self, _message: &ClientMsg) -> Result<(), String> {
            Ok(())
        }
    }

    fn pane_delta(pane: PaneId, cols: u16, rows: u16, text: &str) -> PaneDelta {
        let blank = || CellWire(" ".to_string(), DEFAULT_FG, DEFAULT_BG, 0);
        let mut cells: Vec<CellWire> = text
            .chars()
            .map(|c| CellWire(c.to_string(), DEFAULT_FG, DEFAULT_BG, 0))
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
            has_selection: false,
        }
    }

    /// Two workspaces, two tabs and two tiled panes (split horizontally) at 90x24.
    fn sample_view(size: (u16, u16)) -> (SessionView, Vec<PaneDelta>) {
        let mut state = PersistedState {
            schema_version: crate::model::STATE_SCHEMA_VERSION,
            next_id: 1,
            workspaces: Vec::new(),
            active_workspace: None,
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

        // Sidebar shows both workspace names and the active one is highlighted.
        let sidebar = layout.sidebar;
        assert_eq!(sidebar.w, 24);
        let first_item = layout.sidebar_items[0].rect;
        let name_row = row_string(&buf, first_item.y, sidebar.w);
        assert!(name_row.contains("proj"), "sidebar row: {name_row:?}");
        let path_row = row_string(&buf, first_item.y + 1, sidebar.w);
        assert!(path_row.contains("/work/proj"), "path row: {path_row:?}");
        // Active workspace name uses the accent color; inactive uses the default foreground.
        let active_fg = buf[(first_item.x + 1, first_item.y)].fg;
        assert_eq!(active_fg, rgb_color(DEFAULT_ACTIVE_FOR_TESTS));
        let second_item = layout.sidebar_items[1].rect;
        let other_row = row_string(&buf, second_item.y, sidebar.w);
        assert!(other_row.contains("other"), "sidebar row: {other_row:?}");
        assert_ne!(buf[(second_item.x + 1, second_item.y)].fg, active_fg);

        // Tab bar: untitled tab has width 4 (" … ×" style with truncated title), the "logs" tab
        // shows its title, and the "+" button is at the right end.
        let tab_bar = layout.tab_bar;
        let add = layout.add_tab_button.expect("add button");
        let add_row = row_string(&buf, add.y, tab_bar.x + tab_bar.w);
        assert!(add_row.ends_with(" + "), "tab bar: {add_row:?}");
        let tabs_row: String = layout
            .tab_items
            .iter()
            .map(|item| {
                (0..item.rect.w)
                    .map(|x| buf[(item.rect.x + x, item.rect.y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        assert!(tabs_row.contains("logs"), "tabs row: {tabs_row:?}");
        assert!(tabs_row.contains("×"), "tabs row: {tabs_row:?}");
        // Active tab text uses the accent color.
        let first_tab = layout.tab_items[0].rect;
        assert_eq!(
            buf[(first_tab.x + 1, first_tab.y)].fg,
            rgb_color(DEFAULT_ACTIVE_FOR_TESTS)
        );

        // Pane frames: corners on the outer rects, title on the top border.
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
        }
        let left = &layout.panes[0];
        let right = &layout.panes[1];
        let left_top = row_string(&buf, left.outer.y, 90);
        assert!(left_top.contains("Shell"), "left title: {left_top:?}");
        assert_eq!(right.pane, layout.panes[1].pane);
        let right_top = row_string(&buf, right.outer.y, 90);
        assert!(right_top.contains("editor"), "right title: {right_top:?}");

        // Focused pane border uses the active color, unfocused uses the inactive color.
        assert_eq!(
            buf[(left.outer.x, left.outer.y)].fg,
            Color::Rgb(0x7F, 0x7F, 0x7F)
        );
        assert_eq!(
            buf[(right.outer.x, right.outer.y)].fg,
            Color::Rgb(0x00, 0xCD, 0xCD)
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

    const DEFAULT_ACTIVE_FOR_TESTS: u32 = 0x00CDCD;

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
    fn open_pane_menu_is_drawn_inside_the_screen_and_off_content() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let left = layout.panes[0].outer;
        app.open_menu(
            MenuKind::PaneBorder {
                pane: layout.panes[0].pane,
            },
            crate::model::Pos {
                x: left.x,
                y: left.y,
            },
        );
        let rect = app.menu.as_ref().expect("menu").rect;
        assert!(rect.x + rect.width <= size.0 && rect.y + rect.height <= size.1);
        for pane in &layout.panes {
            let content = Rect::new(
                pane.content.x,
                pane.content.y,
                pane.content.w,
                pane.content.h,
            );
            assert!(
                !(rect.x < content.x + content.width
                    && content.x < rect.x + rect.width
                    && rect.y < content.y + content.height
                    && content.y < rect.y + rect.height),
                "menu {rect:?} overlaps content {content:?}"
            );
        }
        let buf = render(&app, size);
        let menu_row = row_string(&buf, rect.y, size.0);
        assert!(menu_row.contains("┌"), "menu border missing: {menu_row:?}");
        let first_item_row: String = (0..rect.width)
            .map(|x| buf[(rect.x + x, rect.y + 1)].symbol().to_string())
            .collect();
        assert!(
            first_item_row.contains("Split right"),
            "menu row: {first_item_row:?}"
        );
        // Content is still rendered outside the menu.
        let left_content_row = row_string(&buf, layout.panes[0].content.y, size.0);
        assert!(left_content_row.contains("one"));
    }

    #[test]
    fn open_content_menu_is_drawn_inside_the_screen_and_off_all_content() {
        let size = (90, 24);
        let (view, panes) = sample_view(size);
        let layout = view.layout.clone();
        let mut app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let content = layout.panes[0].content;
        app.open_menu(
            MenuKind::PaneContent {
                pane: layout.panes[0].pane,
            },
            crate::model::Pos {
                x: content.x + 1,
                y: content.y + 1,
            },
        );
        let menu = app.menu.as_ref().expect("content menu");
        let rect = menu.rect;
        assert!(rect.x + rect.width <= size.0 && rect.y + rect.height <= size.1);
        for pane in &layout.panes {
            let content = Rect::new(
                pane.content.x,
                pane.content.y,
                pane.content.w,
                pane.content.h,
            );
            assert!(
                !(rect.x < content.x + content.width
                    && content.x < rect.x + rect.width
                    && rect.y < content.y + content.height
                    && content.y < rect.y + rect.height),
                "content menu {rect:?} overlaps pane content {content:?}"
            );
        }
        let buf = render(&app, size);
        let first_item_row: String = (0..rect.width)
            .map(|x| buf[(rect.x + x, rect.y + 1)].symbol().to_string())
            .collect();
        let second_item_row: String = (0..rect.width)
            .map(|x| buf[(rect.x + x, rect.y + 2)].symbol().to_string())
            .collect();
        assert!(first_item_row.contains("Copy"), "row: {first_item_row:?}");
        assert!(
            second_item_row.contains("Paste"),
            "row: {second_item_row:?}"
        );
        // Pane content outside the menu is still rendered.
        let left_content_row = row_string(&buf, layout.panes[0].content.y, size.0);
        assert!(left_content_row.contains("one"));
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
        assert!(buttons_row.contains("[ Save ]"), "buttons: {buttons_row:?}");
        assert!(
            buttons_row.contains("[ Cancel ]"),
            "buttons: {buttons_row:?}"
        );
        let path_row = row_string(&buf, layout.field_path.expect("path").y, size.0);
        assert!(path_row.contains("/work/proj"), "path row: {path_row:?}");
        // Dialog background covers the pane content underneath it.
        let inner = &buf[(layout.rect.x + 1, layout.rect.y + 1)];
        assert_eq!(inner.bg, Color::Rgb(0x1F, 0x24, 0x2C));
    }

    #[test]
    fn toast_overlay_is_drawn_at_the_bottom_right() {
        let area = Rect::new(0, 0, 20, 4);
        let mut buf = Buffer::empty(area);
        let app = ClientApp::new(
            session_view_small((20, 4)),
            Vec::new(),
            Box::new(NoopTransport),
            (20, 4),
        );
        let mut app = app;
        app.toasts.push(ToastEntry {
            toast: Toast {
                level: ToastLevel::Error,
                message: "boom".to_string(),
            },
            expires_at: Instant::now() + Duration::from_secs(60),
        });

        draw_toasts(&mut buf, area, &app.toasts);

        let last_row = row_string(&buf, 3, 20);
        assert!(
            last_row.ends_with(" boom "),
            "unexpected last row: {last_row:?}"
        );
        assert_eq!(buf[(15, 3)].bg, Color::Rgb(190, 40, 40));
        assert_eq!(row_string(&buf, 2, 20).trim(), "");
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
        assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "┌");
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
            rgb_color(DEFAULT_BG)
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
        // One of them is the configured active border color.
        assert!(colors.contains(&Color::Rgb(0x00, 0xCD, 0xCD)));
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
        assert_eq!(settings.rows.len(), 10);
        let en_values = [
            Some("English"),
            None,
            Some("C-b"),
            Some("20"),
            Some("5"),
            Some("24"),
            Some("Yes"),
            Some("cyan"),
            Some("darkgray"),
            Some("Detach"),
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
        let hint_row = row_string(&buf, layout.hint.y, size.0);
        for key in [
            "settings.hint_navigate",
            "settings.hint_toggle",
            "settings.hint_save",
            "settings.hint_cancel",
        ] {
            assert!(
                hint_row.contains(i18n::t(Lang::En, key)),
                "hint row missing {key}: {hint_row:?}"
            );
        }
        let buttons = row_string(&buf, layout.save.y, size.0);
        assert!(buttons.contains("[ Save ]"), "buttons: {buttons:?}");
        assert!(buttons.contains("[ Cancel ]"), "buttons: {buttons:?}");

        // Russian UI: every label, toggle value, hint and button is localized.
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
            None,
            None,
            None,
            Some("Да"),
            None,
            None,
            Some("Отсоединить"),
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
        assert!(hint_row.contains(i18n::t(Lang::Ru, "settings.hint_save")));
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
        assert_eq!(buf[(pane.outer.x, pane.outer.y)].symbol(), "┌");
        let tabs = row_string(&buf, 0, size.0);
        assert!(tabs.contains("+") || tabs.contains("…"));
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

        assert_eq!(UnicodeWidthStr::width(FLOAT_TILE_LABEL), 3);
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
        // Workspace is (24,1,66,23); the floating pane sits at workspace-relative (2,0).
        assert_eq!(floating.outer, layout::Rect::new(26, 1, 30, 10));
        assert_eq!(floating.content, layout::Rect::new(27, 2, 28, 8));
        assert_eq!(buttons.tile, layout::Rect::new(49, 1, 3, 1));
        assert_eq!(buttons.close, layout::Rect::new(52, 1, 3, 1));

        let app = ClientApp::new(view, panes, Box::new(NoopTransport), size);
        let buf = render(&app, size);

        // Top border: corners, title left of the buttons, button labels, right corner.
        let top = row_string(&buf, 1, size.0);
        assert!(top.contains("Shell"), "title missing: {top:?}");
        assert!(top.contains("[⇱][×]"), "buttons missing: {top:?}");
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].symbol(), "┌");
        assert_eq!(
            buf[(floating.outer.x + floating.outer.w - 1, floating.outer.y)].symbol(),
            "┐"
        );
        assert_eq!(buf[(floating.outer.x, floating.outer.y + 9)].symbol(), "└");
        // The title never runs into the button area.
        let title_and_buttons: String = (floating.outer.x + 1..buttons.tile.x)
            .map(|x| buf[(x, 1)].symbol().to_string())
            .collect();
        assert!(title_and_buttons.contains("Shell"));
        assert!(!title_and_buttons.contains('['));
        // Focused floating pane uses the accent border color for frame, title and buttons.
        let accent = rgb_color(DEFAULT_ACTIVE_FOR_TESTS);
        assert_eq!(buf[(floating.outer.x, floating.outer.y)].fg, accent);
        assert_eq!(buf[(buttons.tile.x, buttons.tile.y)].fg, accent);
        assert_eq!(buf[(buttons.close.x, buttons.close.y)].fg, accent);

        // The tiled row under the floating pane is cleared, not overwritten by old 'x' cells.
        // Column 25 is still the tiled pane content (outside the floating outer rect).
        assert_eq!(buf[(25, 2)].symbol(), "x");
        assert_eq!(buf[(26, 2)].symbol(), "│");
        let content_row: String = (27..56).map(|x| buf[(x, 2)].symbol().to_string()).collect();
        assert!(
            content_row.starts_with("floaty"),
            "content: {content_row:?}"
        );
        assert!(
            !content_row.contains('x'),
            "tiled cells bled through: {content_row:?}"
        );
        assert_eq!(buf[(33, 2)].symbol(), " ");
        assert_eq!(buf[(33, 2)].bg, rgb_color(DEFAULT_BG));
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
            Color::Rgb(0x7F, 0x7F, 0x7F)
        );
        let tile_x = floating.buttons.as_ref().expect("buttons").tile.x;
        assert_eq!(
            buf[(tile_x, floating.outer.y)].fg,
            Color::Rgb(0x7F, 0x7F, 0x7F)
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
            rgb_color(DEFAULT_ACTIVE_FOR_TESTS)
        );
    }
}
