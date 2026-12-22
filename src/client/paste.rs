//! Client clipboard access for paste handling on Windows.
//!
//! Windows Terminal consumes `Ctrl+V` before the application sees the key press. When the
//! clipboard contains an image and no text, the terminal only lets the matching key release
//! reach the client. The client then checks the clipboard itself and sends an empty
//! bracketed-paste packet to the focused pane, which is how bracketed-paste-aware applications
//! (for example opencode) know to read an image from the system clipboard.
//!
//! In a legacy console (for example PowerShell in conhost with raw input mode), `Ctrl+V` is not
//! consumed by the terminal and arrives as a key chord. For bracketed-paste panes the client
//! then reads the system clipboard text and sends it as a paste; clipboard text is never written
//! to logs.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Returns `true` when `key` is a Windows console paste chord forwarded as a key event:
/// `Ctrl+V` or `Ctrl+Shift+V` without Alt or Super. Cyrillic `м`/`М` is accepted too so the
/// shortcut works on a Russian layout even when `translate_hotkeys` is disabled.
pub fn is_paste_key(key: &KeyEvent) -> bool {
    let modifiers = key.modifiers;
    let allowed = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    if !modifiers.contains(KeyModifiers::CONTROL) || !modifiers.difference(allowed).is_empty() {
        return false;
    }
    matches!(key.code, KeyCode::Char('v' | 'V' | 'м' | 'М'))
}

/// Decides whether a key forwarded to the focused pane should become a clipboard text paste.
///
/// `read_clipboard` is called only when the key is a paste chord and `bracketed_paste` is on, so
/// other keys and panes without bracketed paste never touch the clipboard. Empty clipboard text
/// yields `None`, leaving the key chord forwarded unchanged.
pub fn paste_text_for_key(
    key: &KeyEvent,
    bracketed_paste: bool,
    read_clipboard: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if !bracketed_paste || !is_paste_key(key) {
        return None;
    }
    let text = read_clipboard()?;
    if text.is_empty() { None } else { Some(text) }
}

/// Returns `true` when the system clipboard contains an image (bitmap/DIB/PNG) and no
/// non-empty text representation.
///
/// On non-Windows platforms this always returns `false`; outer terminals there deliver a
/// regular paste event instead.
pub fn clipboard_has_image_without_text() -> bool {
    #[cfg(windows)]
    {
        windows_clipboard::has_image_without_text()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
mod windows_clipboard {
    use std::ptr;

    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_TEXT: u32 = 1;
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIBV5: u32 = 17;
    const PNG_FORMAT_NAME: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];

    /// Returns `true` when the clipboard format `format` is present and holds non-empty text.
    ///
    /// # Safety
    /// The clipboard must be open on the calling thread.
    unsafe fn has_nonempty_text(format: u32, wide: bool) -> bool {
        if unsafe { IsClipboardFormatAvailable(format) } == 0 {
            return false;
        }
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return false;
        }
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            return false;
        }
        let size = unsafe { GlobalSize(handle) };
        let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) };
        let (wide_units, _) = bytes.as_chunks::<2>();
        let has_text = if wide {
            wide_units
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .take_while(|&unit| unit != 0)
                .any(|unit| unit != 0)
        } else {
            bytes
                .iter()
                .copied()
                .take_while(|&byte| byte != 0)
                .any(|byte| byte != 0)
        };
        unsafe {
            GlobalUnlock(handle);
        }
        has_text
    }

    pub(super) fn has_image_without_text() -> bool {
        let png = unsafe { RegisterClipboardFormatW(PNG_FORMAT_NAME.as_ptr()) };
        if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
            return false;
        }
        let result = unsafe {
            let has_text =
                has_nonempty_text(CF_UNICODETEXT, true) || has_nonempty_text(CF_TEXT, false);
            !has_text
                && [CF_DIB, CF_DIBV5, CF_BITMAP, png]
                    .into_iter()
                    .any(|format| format != 0 && IsClipboardFormatAvailable(format) != 0)
        };
        unsafe {
            CloseClipboard();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn paste_key_accepts_ctrl_v_and_ctrl_shift_v_in_both_layouts() {
        for c in ['v', 'V', 'м', 'М'] {
            assert!(is_paste_key(&key(KeyCode::Char(c), KeyModifiers::CONTROL)));
            assert!(is_paste_key(&key(
                KeyCode::Char(c),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )));
        }
        assert!(is_paste_key(&key(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
    }

    #[test]
    fn paste_key_rejects_other_modifiers_and_keys() {
        for (code, modifiers) in [
            (KeyCode::Char('v'), KeyModifiers::NONE),
            (KeyCode::Char('v'), KeyModifiers::SHIFT),
            (
                KeyCode::Char('v'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
            (
                KeyCode::Char('v'),
                KeyModifiers::CONTROL | KeyModifiers::SUPER,
            ),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Enter, KeyModifiers::CONTROL),
        ] {
            assert!(
                !is_paste_key(&key(code, modifiers)),
                "{code:?} {modifiers:?}"
            );
        }
    }

    #[test]
    fn paste_text_for_key_reads_clipboard_only_for_paste_chord_with_bracketed_paste() {
        let paste = key(KeyCode::Char('v'), KeyModifiers::CONTROL);
        let read = || Some("clipboard text".to_string());

        assert_eq!(
            paste_text_for_key(&paste, true, read),
            Some("clipboard text".to_string())
        );
        assert_eq!(paste_text_for_key(&paste, false, read), None);
        assert_eq!(
            paste_text_for_key(&key(KeyCode::Char('x'), KeyModifiers::CONTROL), true, read),
            None
        );
        // No clipboard call happens when the chord or pane does not qualify.
        let mut called = false;
        let mut tracking_read = || {
            called = true;
            Some("unused".to_string())
        };
        assert_eq!(
            paste_text_for_key(&paste, false, || {
                tracking_read();
                None
            }),
            None
        );
        assert_eq!(
            paste_text_for_key(
                &key(KeyCode::Char('x'), KeyModifiers::CONTROL),
                true,
                || {
                    tracking_read();
                    None
                }
            ),
            None
        );
        assert!(!called);
    }

    #[test]
    fn paste_text_for_key_ignores_missing_or_empty_clipboard_text() {
        let paste = key(KeyCode::Char('v'), KeyModifiers::CONTROL);

        assert_eq!(paste_text_for_key(&paste, true, || None), None);
        assert_eq!(
            paste_text_for_key(&paste, true, || Some(String::new())),
            None
        );
    }
}
