//! Top-level frame rendering: the focused pane viewport filling the terminal and toast overlays.
//!
//! M0 has no sidebar, tab bar or pane frames — the single pane occupies the whole screen.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::i18n;
use crate::protocol::ToastLevel;
use crate::terminal::extract::{DEFAULT_BG, DEFAULT_FG};

use super::app::{ClientApp, MAX_TOASTS};
use super::terminal_view::{render_viewport, rgb_color};

/// Default foreground/background style of the terminal area.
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

    match app.focused_viewport() {
        Some(viewport) => render_viewport(buf, area, viewport, true),
        None => draw_placeholder(buf, area, i18n::t(app.lang(), "client.connecting")),
    }

    draw_toasts(buf, area, app);
}

fn draw_placeholder(buf: &mut Buffer, area: Rect, text: &str) {
    let width = UnicodeWidthStr::width(text) as u16;
    if width == 0 || width > area.width {
        return;
    }
    let x = area.x + (area.width - width) / 2;
    let y = area.y + area.height / 2;
    let style = base_style().add_modifier(Modifier::DIM);
    buf.set_stringn(x, y, text, width as usize, style);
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

fn draw_toasts(buf: &mut Buffer, area: Rect, app: &ClientApp) {
    let visible: Vec<_> = app.toasts.iter().rev().take(MAX_TOASTS).collect();
    for (index, entry) in visible.iter().enumerate() {
        let offset = index as u16;
        if offset >= area.height {
            break;
        }
        let y = area.y + area.height - 1 - offset;
        let style = toast_style(entry.toast.level);
        let text = format!(" {} ", entry.toast.message);
        let width = UnicodeWidthStr::width(text.as_str()).min(area.width as usize) as u16;
        if width == 0 {
            continue;
        }
        let x = area.x + area.width - width;

        // Clear the area under the toast so terminal content does not bleed through.
        for cx in x..area.x + area.width {
            if let Some(cell) = buf.cell_mut((cx, y)) {
                cell.reset();
                cell.set_symbol(" ");
                cell.set_style(style);
            }
        }
        buf.set_stringn(x, y, text.as_str(), width as usize, style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::app::ToastEntry;
    use crate::config::Config;
    use crate::model::PersistedState;
    use crate::protocol::{
        CellWire, ClientMsg, CursorView, DeltaBody, LineView, PaneDelta, PaneModes,
        PaneRuntimeView, SessionView, Toast,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::path::Path;
    use std::time::{Duration, Instant};

    struct NoopTransport;

    impl super::super::app::ClientTransport for NoopTransport {
        fn send_message(&self, _message: &ClientMsg) -> Result<(), String> {
            Ok(())
        }
    }

    fn test_view() -> SessionView {
        let (state, _) =
            PersistedState::single_pane("ws", Path::new("/tmp/ws"), Path::new("/tmp/ws"));
        SessionView {
            config: Config::default(),
            config_warning: None,
            state,
            runtime: vec![PaneRuntimeView {
                pane: 3,
                osc_title: None,
                exited: None,
            }],
            focused: Some(3),
        }
    }

    fn full_delta(text: &str, cols: u16, rows: u16) -> PaneDelta {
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
            pane: 3,
            rev: 1,
            cols,
            rows,
            body: DeltaBody::Full { lines },
            cursor: CursorView::default(),
            modes: PaneModes::default(),
            display_offset: 0,
        }
    }

    fn row_string(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn toast_overlay_is_drawn_at_the_bottom_right() {
        let area = Rect::new(0, 0, 20, 4);
        let mut buf = Buffer::empty(area);
        let mut app = ClientApp::new(test_view(), Vec::new(), Box::new(NoopTransport), (20, 4));
        app.toasts.push(ToastEntry {
            toast: Toast {
                level: ToastLevel::Error,
                message: "boom".to_string(),
            },
            expires_at: Instant::now() + Duration::from_secs(60),
        });

        draw_toasts(&mut buf, area, &app);

        let last_row = row_string(&buf, 3, 20);
        assert!(
            last_row.ends_with(" boom "),
            "unexpected last row: {last_row:?}"
        );
        assert_eq!(buf[(15, 3)].bg, Color::Rgb(190, 40, 40));
        assert_eq!(row_string(&buf, 2, 20).trim(), "");
    }

    #[test]
    fn draw_renders_viewport_into_frame_buffer() {
        let app = ClientApp::new(
            test_view(),
            vec![full_delta("hello", 10, 3)],
            Box::new(NoopTransport),
            (10, 3),
        );
        let mut terminal = Terminal::new(TestBackend::new(10, 3)).expect("test terminal");

        terminal.draw(|frame| draw(frame, &app)).expect("draw");

        let buffer = terminal.backend().buffer();
        assert_eq!(row_string(buffer, 0, 10), "hello     ");
    }

    #[test]
    fn draw_without_viewport_shows_placeholder() {
        let app = ClientApp::new(test_view(), Vec::new(), Box::new(NoopTransport), (40, 5));
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).expect("test terminal");

        terminal.draw(|frame| draw(frame, &app)).expect("draw");

        let buffer = terminal.backend().buffer();
        let row = row_string(buffer, 2, 40);
        assert!(
            row.contains("Connecting"),
            "unexpected placeholder row: {row:?}"
        );
    }
}
