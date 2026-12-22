//! Grapheme-cluster terminal input for modern ConPTY output.
//!
//! Modern Windows ConPTY (and the inner applications it renders) lays out text by Unicode
//! grapheme cluster: combining marks, variation selectors, zero-width joiners, skin-tone
//! modifiers, keycap sequences, regional-indicator flags and kana marks belong to the cell of
//! their base cluster. The parser delivers scalar values one at a time, so this wrapper holds
//! printable characters in a pending buffer until the next cluster boundary and then calls
//! [`Term::input_cluster`] with the cluster's display width (clamped to at most two cells).
//!
//! Every non-input [`Handler`] call flushes the pending cluster first so control sequences,
//! cursor movement, SGR attributes and replies never reorder relative to pending text.
//! Each [`advance`] and [`stop_sync`] call flushes at the end of its chunk; a cluster split
//! across two chunks is therefore written as separate pieces (ConPTY emits complete clusters
//! within row chunks, so this is rare).

use alacritty_terminal::event::EventListener;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, PrivateMode, Processor, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Maximum number of grid cells a single grapheme cluster may occupy.
const MAX_CLUSTER_WIDTH: usize = 2;

/// Pending grapheme cluster input for a [`Term`].
struct GraphemeInput<'a, T: EventListener> {
    term: &'a mut Term<T>,
    pending: String,
}

impl<'a, T: EventListener> GraphemeInput<'a, T> {
    fn new(term: &'a mut Term<T>) -> Self {
        Self {
            term,
            pending: String::new(),
        }
    }

    fn finish(&mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }

        let width = UnicodeWidthStr::width(self.pending.as_str()).min(MAX_CLUSTER_WIDTH);
        let cluster = std::mem::take(&mut self.pending);
        self.term.input_cluster(&cluster, width);
        self.pending = cluster;
        self.pending.clear();
    }
}

fn is_printable_ascii_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() || byte == b' '
}

fn is_single_printable_ascii(text: &str) -> bool {
    text.len() == 1
        && text
            .as_bytes()
            .first()
            .is_some_and(|byte| is_printable_ascii_byte(*byte))
}

fn is_printable_ascii(c: char) -> bool {
    c.is_ascii_graphic() || c == ' '
}

macro_rules! forward_after_flush {
    ($(fn $name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(
            fn $name(&mut self $(, $arg: $ty)*) {
                self.flush();
                self.term.$name($($arg),*);
            }
        )*
    };
}

impl<T: EventListener> Handler for GraphemeInput<'_, T> {
    fn input(&mut self, c: char) {
        if is_single_printable_ascii(&self.pending) && is_printable_ascii(c) {
            self.flush();
            self.pending.push(c);
            return;
        }

        self.pending.push(c);
        if self.pending.graphemes(true).nth(1).is_some() {
            self.pending.pop();
            self.flush();
            self.pending.push(c);
        }
    }

    forward_after_flush! {
        fn set_title(title: Option<String>);
        fn set_cursor_style(style: Option<CursorStyle>);
        fn set_cursor_shape(shape: CursorShape);
        fn goto(line: i32, col: usize);
        fn goto_line(line: i32);
        fn goto_col(col: usize);
        fn insert_blank(count: usize);
        fn move_up(rows: usize);
        fn move_down(rows: usize);
        fn identify_terminal(intermediate: Option<char>);
        fn device_status(arg: usize);
        fn move_forward(col: usize);
        fn move_backward(col: usize);
        fn move_down_and_cr(row: usize);
        fn move_up_and_cr(row: usize);
        fn put_tab(count: u16);
        fn backspace();
        fn carriage_return();
        fn linefeed();
        fn bell();
        fn substitute();
        fn newline();
        fn set_horizontal_tabstop();
        fn scroll_up(rows: usize);
        fn scroll_down(rows: usize);
        fn insert_blank_lines(count: usize);
        fn delete_lines(count: usize);
        fn erase_chars(count: usize);
        fn delete_chars(count: usize);
        fn move_backward_tabs(count: u16);
        fn move_forward_tabs(count: u16);
        fn save_cursor_position();
        fn restore_cursor_position();
        fn clear_line(mode: LineClearMode);
        fn clear_screen(mode: ClearMode);
        fn clear_tabs(mode: TabulationClearMode);
        fn set_tabs(interval: u16);
        fn reset_state();
        fn reverse_index();
        fn terminal_attribute(attr: Attr);
        fn set_mode(mode: Mode);
        fn unset_mode(mode: Mode);
        fn report_mode(mode: Mode);
        fn set_private_mode(mode: PrivateMode);
        fn unset_private_mode(mode: PrivateMode);
        fn report_private_mode(mode: PrivateMode);
        fn set_scrolling_region(top: usize, bottom: Option<usize>);
        fn set_keypad_application_mode();
        fn unset_keypad_application_mode();
        fn set_active_charset(index: CharsetIndex);
        fn configure_charset(index: CharsetIndex, charset: StandardCharset);
        fn set_color(index: usize, color: Rgb);
        fn dynamic_color_sequence(prefix: String, index: usize, suffix: &str);
        fn reset_color(index: usize);
        fn clipboard_store(store: u8, data: &[u8]);
        fn clipboard_load(load: u8, format: &str);
        fn decaln();
        fn push_title();
        fn pop_title();
        fn text_area_size_pixels();
        fn text_area_size_chars();
        fn set_hyperlink(hyperlink: Option<Hyperlink>);
        // `set_mouse_cursor_icon` is intentionally left at the default no-op: its parameter
        // type (`cursor_icon::CursorIcon`) is private in `vte`, and `Term` does not implement
        // the method either, so forwarding would also do nothing.
        fn report_keyboard_mode();
        fn push_keyboard_mode(mode: KeyboardModes);
        fn pop_keyboard_modes(to_pop: u16);
        fn set_keyboard_mode(mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        fn set_modify_other_keys(mode: ModifyOtherKeys);
        fn report_modify_other_keys();
        fn set_scp(char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}

/// Feeds a PTY output chunk into `term`, coalescing printable characters into grapheme
/// clusters and flushing the final cluster at the end of the chunk.
pub fn advance<T: EventListener>(term: &mut Term<T>, parser: &mut Processor, bytes: &[u8]) {
    let mut handler = GraphemeInput::new(term);
    parser.advance(&mut handler, bytes);
    handler.finish();
}

/// Finishes a pending synchronized update through the grapheme-cluster input pipeline and
/// flushes the final pending cluster.
pub fn stop_sync<T: EventListener>(term: &mut Term<T>, parser: &mut Processor) {
    let mut handler = GraphemeInput::new(term);
    parser.stop_sync(&mut handler);
    handler.finish();
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use alacritty_terminal::event::Event;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::{Config as TermConfig, TermMode};
    use alacritty_terminal::vte::ansi::{Color, NamedColor};

    use super::*;
    use crate::terminal::PaneSize;

    const TEST_COLS: usize = 10;
    const TEST_ROWS: usize = 4;

    #[derive(Clone, Default)]
    struct RecordingListener {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl EventListener for RecordingListener {
        fn send_event(&self, event: Event) {
            let text = match event {
                Event::Title(title) => format!("title:{title}"),
                Event::ResetTitle => "reset-title".to_string(),
                Event::PtyWrite(text) => format!("pty:{text}"),
                Event::ClipboardStore(kind, text) => format!("clipboard:{kind:?}:{text}"),
                _ => return,
            };
            if let Ok(mut events) = self.events.lock() {
                events.push(text);
            }
        }
    }

    fn test_term() -> (Term<RecordingListener>, Processor, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let config = TermConfig {
            scrolling_history: 100,
            kitty_keyboard: true,
            ..TermConfig::default()
        };
        let term = Term::new(
            config,
            &PaneSize {
                cols: TEST_COLS,
                rows: TEST_ROWS,
            },
            RecordingListener {
                events: Arc::clone(&events),
            },
        );
        (term, Processor::new(), events)
    }

    fn events_snapshot(events: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        events.lock().expect("events lock").clone()
    }

    fn cell_char(term: &Term<RecordingListener>, line: i32, col: usize) -> char {
        term.grid()[Line(line)][Column(col)].c
    }

    #[test]
    fn forwards_cursor_movement_and_goto() {
        let (mut term, mut parser, _events) = test_term();

        advance(&mut term, &mut parser, b"\x1b[3;5H");
        assert_eq!(
            (
                term.grid().cursor.point.line.0,
                term.grid().cursor.point.column.0
            ),
            (2, 4)
        );

        advance(
            &mut term,
            &mut parser,
            b"\x1b[2A\x1b[1B\x1b[2C\x1b[1D\x1b[3G\x1b[2d\r\n",
        );
        let point = term.grid().cursor.point;
        assert_eq!((point.line.0, point.column.0), (2, 0));

        advance(&mut term, &mut parser, b"\x1b[4;1HX");
        assert_eq!(cell_char(&term, 3, 0), 'X');
    }

    #[test]
    fn flushes_pending_cluster_before_sgr_attributes() {
        let (mut term, mut parser, _events) = test_term();

        advance(&mut term, &mut parser, "e\x1b[31m\u{0301}a".as_bytes());

        let base = &term.grid()[Line(0)][Column(0)];
        assert_eq!(base.c, 'e');
        assert_eq!(base.zerowidth(), Some(&['\u{0301}'][..]));
        assert_eq!(base.fg, Color::Named(NamedColor::Foreground));
        let next = &term.grid()[Line(0)][Column(1)];
        assert_eq!(next.c, 'a');
        assert_eq!(next.fg, Color::Named(NamedColor::Red));
    }

    #[test]
    fn forwards_attributes_and_erase_sequences() {
        let (mut term, mut parser, _events) = test_term();

        advance(&mut term, &mut parser, b"\x1b[1;4;31mabcd");
        let first = &term.grid()[Line(0)][Column(0)];
        assert_eq!(first.c, 'a');
        assert!(first.flags.contains(Flags::BOLD));
        assert!(first.flags.contains(Flags::UNDERLINE));
        assert_eq!(first.fg, Color::Named(NamedColor::Red));

        advance(&mut term, &mut parser, b"\x1b[1;1H\x1b[2X");
        assert_eq!(cell_char(&term, 0, 0), ' ');
        assert_eq!(cell_char(&term, 0, 1), ' ');
        assert_eq!(cell_char(&term, 0, 2), 'c');
        assert_eq!(cell_char(&term, 0, 3), 'd');
        assert!(term.grid()[Line(0)][Column(2)].flags.contains(Flags::BOLD));

        advance(&mut term, &mut parser, b"\x1b[2K");
        assert!((0..TEST_COLS).all(|col| cell_char(&term, 0, col) == ' '));

        advance(
            &mut term,
            &mut parser,
            b"\x1b[1;1Htop\x1b[2;1Hbottom\x1b[2J",
        );
        for line in 0..TEST_ROWS as i32 {
            assert!((0..TEST_COLS).all(|col| cell_char(&term, line, col) == ' '));
        }
    }

    #[test]
    fn forwards_scrolling_region() {
        let (mut term, mut parser, _events) = test_term();

        advance(
            &mut term,
            &mut parser,
            b"r0\x1b[2;1Hr1\x1b[3;1Hr2\x1b[4;1Hr3",
        );
        advance(&mut term, &mut parser, b"\x1b[2;3r");
        assert_eq!(
            (
                term.grid().cursor.point.line.0,
                term.grid().cursor.point.column.0
            ),
            (0, 0)
        );

        advance(&mut term, &mut parser, b"\x1b[3;1H\n");
        assert_eq!(cell_char(&term, 0, 0), 'r');
        assert_eq!(cell_char(&term, 0, 1), '0');
        assert_eq!(cell_char(&term, 1, 0), 'r');
        assert_eq!(cell_char(&term, 1, 1), '2');
        assert_eq!(cell_char(&term, 3, 0), 'r');
        assert_eq!(cell_char(&term, 3, 1), '3');
    }

    #[test]
    fn forwards_public_and_private_mode_changes() {
        let (mut term, mut parser, _events) = test_term();

        advance(
            &mut term,
            &mut parser,
            b"\x1b[4h\x1b[?1049h\x1b[?2004h\x1b[?1006h",
        );
        let mode = *term.mode();
        assert!(mode.contains(TermMode::INSERT));
        assert!(mode.contains(TermMode::ALT_SCREEN));
        assert!(mode.contains(TermMode::BRACKETED_PASTE));
        assert!(mode.contains(TermMode::SGR_MOUSE));

        advance(
            &mut term,
            &mut parser,
            b"\x1b[4l\x1b[?1049l\x1b[?2004l\x1b[?1006l",
        );
        let mode = *term.mode();
        assert!(!mode.contains(TermMode::INSERT));
        assert!(!mode.contains(TermMode::ALT_SCREEN));
        assert!(!mode.contains(TermMode::BRACKETED_PASTE));
        assert!(!mode.contains(TermMode::SGR_MOUSE));
    }

    #[test]
    fn forwards_title_os2c_replies_and_keyboard_mode() {
        let (mut term, mut parser, events) = test_term();

        advance(
            &mut term,
            &mut parser,
            b"\x1b]0;fram demo\x07\x1b[c\x1b[>c\x1b[5n\x1b[6n",
        );

        let captured = events_snapshot(&events);
        for expected in [
            "title:fram demo".to_string(),
            "pty:\x1b[?6c".to_string(),
            "pty:\x1b[0n".to_string(),
            "pty:\x1b[1;1R".to_string(),
        ] {
            assert!(
                captured.contains(&expected),
                "missing {expected:?} in {captured:?}"
            );
        }
        assert!(
            captured
                .iter()
                .any(|event| event.starts_with("pty:\x1b[>0;")),
            "missing secondary device attributes in {captured:?}"
        );

        advance(&mut term, &mut parser, b"\x1b[>1u\x1b[?u");
        assert!(
            events_snapshot(&events)
                .iter()
                .any(|event| event.starts_with("pty:\x1b[?")),
            "keyboard mode report was not forwarded"
        );
        assert!(term.mode().contains(TermMode::DISAMBIGUATE_ESC_CODES));
    }

    #[test]
    fn forwards_osc52_clipboard_store() {
        let (mut term, mut parser, events) = test_term();

        // "hi" in base64 is "aGk=".
        advance(&mut term, &mut parser, b"\x1b]52;c;aGk=\x07");

        assert!(
            events_snapshot(&events)
                .iter()
                .any(|event| event == "clipboard:Clipboard:hi"),
            "missing clipboard store event in {:?}",
            events_snapshot(&events)
        );
    }

    #[test]
    fn forwards_hyperlinks() {
        let (mut term, mut parser, _events) = test_term();

        advance(
            &mut term,
            &mut parser,
            b"\x1b]8;;https://example.com\x1b\\x\x1b]8;;\x1b\\",
        );

        let link = term.grid()[Line(0)][Column(0)]
            .hyperlink()
            .expect("cell hyperlink");
        assert_eq!(link.uri(), "https://example.com");
    }

    #[test]
    fn synchronized_update_and_stop_sync_flush_final_cluster() {
        let (mut term, mut parser, _events) = test_term();

        advance(&mut term, &mut parser, b"\x1b[?2026h");
        advance(&mut term, &mut parser, "\u{2764}\u{FE0F}".as_bytes());
        assert!(parser.sync_bytes_count() > 0);
        assert_eq!(cell_char(&term, 0, 0), ' ');

        stop_sync(&mut term, &mut parser);
        assert_eq!(parser.sync_bytes_count(), 0);
        let wide = &term.grid()[Line(0)][Column(0)];
        assert_eq!(wide.c, '\u{2764}');
        assert!(wide.flags.contains(Flags::WIDE_CHAR));
        assert_eq!(wide.zerowidth(), Some(&['\u{FE0F}'][..]));
        assert!(
            term.grid()[Line(0)][Column(1)]
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
        );
        assert_eq!(term.grid().cursor.point.column, Column(2));
    }
}
