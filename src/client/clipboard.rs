//! OS clipboard access for the client.
//!
//! `ServerMsg::ClipboardSet` is copied to the system clipboard and the content menu's Paste item
//! reads it back. The client calls these functions only from its main thread; tests replace the
//! function pointers in [`ClipboardOps`] with fakes.

use arboard::{Clipboard, Error as ArboardError};

/// Copies text to the OS clipboard.
pub type ClipboardCopy = fn(&str) -> Result<(), String>;
/// Reads text from the OS clipboard (`Ok(None)` when the clipboard holds no text).
pub type ClipboardPaste = fn() -> Result<Option<String>, String>;

/// Clipboard operations used by the client.
#[derive(Clone, Copy)]
pub struct ClipboardOps {
    pub copy: ClipboardCopy,
    pub paste: ClipboardPaste,
}

impl Default for ClipboardOps {
    fn default() -> Self {
        ClipboardOps {
            copy: copy_text,
            paste: read_text,
        }
    }
}

/// Copies `text` to the OS clipboard.
pub fn copy_text(text: &str) -> Result<(), String> {
    let mut clipboard = Clipboard::new().map_err(|e| format!("failed to open clipboard: {e}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("failed to copy to clipboard: {e}"))
}

/// Reads text from the OS clipboard. An empty or non-text clipboard is `Ok(None)`.
pub fn read_text() -> Result<Option<String>, String> {
    let mut clipboard = Clipboard::new().map_err(|e| format!("failed to open clipboard: {e}"))?;
    match clipboard.get_text() {
        Ok(text) => Ok(Some(text)),
        Err(ArboardError::ContentNotAvailable) => Ok(None),
        Err(error) => Err(format!("failed to read clipboard: {error}")),
    }
}
