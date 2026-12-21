//! Client clipboard inspection used to detect image-only clipboard pastes.
//!
//! Windows Terminal consumes `Ctrl+V` before the application sees the key press. When the
//! clipboard contains an image and no text, the terminal only lets the matching key release
//! reach the client. The client then checks the clipboard itself and sends an empty
//! bracketed-paste packet to the focused pane, which is how bracketed-paste-aware applications
//! (for example opencode) know to read an image from the system clipboard.
//!
//! Only the clipboard shape is inspected here: no text or image bytes are ever read into the
//! client or written to logs.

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
