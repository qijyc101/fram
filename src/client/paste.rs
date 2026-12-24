//! Client clipboard paste fallback for legacy Windows consoles.
//!
//! Windows Terminal (and other terminals that honor `ENABLE_VIRTUAL_TERMINAL_INPUT` and Win32
//! input mode) delivers bracketed paste as raw VT bytes, including an empty `ESC [ 200 ~` ...
//! `ESC [ 201 ~` packet when the clipboard holds an image without text; [`super::win_input`]
//! parses those markers into ordinary [`crossterm::event::Event::Paste`] events, so image-only
//! pastes reach bracketed-paste-aware applications (for example opencode) without any clipboard
//! inspection here.
//!
//! In a legacy Windows console (raw input mode on conhost) `Ctrl+V` is not consumed by the
//! terminal and arrives as a key chord. For bracketed-paste panes the client then reads the
//! system clipboard text and forwards it as a paste; otherwise the chord is forwarded unchanged.
//! Clipboard text is never written to logs. Shortcut-layout translation is controlled solely by
//! the `translate_hotkeys` setting in [`super::app`] before the chord reaches this fallback.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Returns `true` when `key` is a paste chord forwarded as a key event by a legacy console:
/// `Ctrl+V` or `Ctrl+Shift+V` without Alt or Super.
///
/// Only the Latin `v`/`V` chord is matched here. When `translate_hotkeys` is enabled the client
/// translates a Ctrl+Russian-layout chord to its Latin equivalent before this check; when it is
/// disabled the chord is forwarded unchanged like in a normal terminal.
pub fn is_paste_key(key: &KeyEvent) -> bool {
    let modifiers = key.modifiers;
    let allowed = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    if !modifiers.contains(KeyModifiers::CONTROL) || !modifiers.difference(allowed).is_empty() {
        return false;
    }
    matches!(key.code, KeyCode::Char('v' | 'V'))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn paste_key_accepts_ctrl_v_and_ctrl_shift_v_in_latin_layout() {
        for c in ['v', 'V'] {
            assert!(is_paste_key(&key(KeyCode::Char(c), KeyModifiers::CONTROL)));
            assert!(is_paste_key(&key(
                KeyCode::Char(c),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )));
        }
    }

    #[test]
    fn paste_key_ignores_cyrillic_layout_without_hotkey_translation() {
        // Layout translation is the `translate_hotkeys` setting's job, not a hardcoded list.
        for c in ['м', 'М'] {
            assert!(!is_paste_key(&key(KeyCode::Char(c), KeyModifiers::CONTROL)));
            assert!(!is_paste_key(&key(
                KeyCode::Char(c),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )));
        }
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
        assert_eq!(
            paste_text_for_key(&paste, false, || {
                called = true;
                Some("unused".to_string())
            }),
            None
        );
        assert_eq!(
            paste_text_for_key(
                &key(KeyCode::Char('x'), KeyModifiers::CONTROL),
                true,
                || {
                    called = true;
                    Some("unused".to_string())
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
