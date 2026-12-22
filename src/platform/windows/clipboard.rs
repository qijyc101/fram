//! Win32 clipboard text access (`CF_UNICODETEXT`).
//!
//! The clipboard is opened without an owner window, accessed on the calling thread and closed
//! before returning. Clipboard text is never logged.

use std::ptr;

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

/// Win32 `CF_UNICODETEXT` clipboard format.
const CF_UNICODETEXT: u32 = 13;

/// Reads the clipboard's Unicode text.
///
/// Returns `None` when the clipboard cannot be opened, has no `CF_UNICODETEXT` data, or the text
/// is empty.
pub fn get_text() -> Option<String> {
    // SAFETY: no pointer arguments; associates the clipboard with the calling thread on success.
    if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
        return None;
    }
    let text = read_unicode_text();
    // SAFETY: the matching OpenClipboard above succeeded on this thread.
    unsafe {
        CloseClipboard();
    }
    text
}

/// Writes `text` to the clipboard as `CF_UNICODETEXT`.
///
/// Returns `true` when the clipboard accepted the data. On failure any allocated global memory
/// is freed and the clipboard stays open only until this function closes it.
pub fn set_text(text: &str) -> bool {
    // SAFETY: no pointer arguments; associates the clipboard with the calling thread on success.
    if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
        return false;
    }
    let stored = write_unicode_text(text);
    // SAFETY: the matching OpenClipboard above succeeded on this thread.
    unsafe {
        CloseClipboard();
    }
    stored
}

fn read_unicode_text() -> Option<String> {
    // SAFETY: the clipboard is open on the calling thread and the format query takes no pointers.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
        return None;
    }
    // SAFETY: the clipboard is open; GetClipboardData returns a clipboard-owned handle or null.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: `handle` is a valid global memory handle owned by the clipboard.
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        return None;
    }
    // SAFETY: `pointer` is locked and valid until GlobalUnlock; GlobalSize reports its byte size.
    let size = unsafe { GlobalSize(handle) };
    let units: &[u16] = if size >= std::mem::size_of::<u16>() {
        // SAFETY: the locked block is at least `size` bytes and aligned for `u16` units.
        unsafe {
            std::slice::from_raw_parts(pointer.cast::<u16>(), size / std::mem::size_of::<u16>())
        }
    } else {
        &[]
    };
    let text = decode_utf16_until_nul(units);
    // SAFETY: matches the GlobalLock above on the same handle.
    unsafe {
        GlobalUnlock(handle);
    }
    text
}

fn write_unicode_text(text: &str) -> bool {
    // SAFETY: the clipboard is open on the calling thread.
    if unsafe { EmptyClipboard() } == 0 {
        return false;
    }
    let wide = encode_utf16_with_nul(text);
    let byte_len = wide.len().saturating_mul(std::mem::size_of::<u16>());
    // SAFETY: GMEM_MOVEABLE allocation with a valid byte length; returns null on failure.
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: `handle` is a valid global memory handle allocated above.
    let pointer = unsafe { GlobalLock(handle) };
    if pointer.is_null() {
        // SAFETY: `handle` is still owned by this function and not shared with the clipboard.
        unsafe {
            GlobalFree(handle);
        }
        return false;
    }
    // SAFETY: the block is at least `byte_len` bytes, locked, and aligned for `u16`.
    unsafe {
        ptr::copy_nonoverlapping(wide.as_ptr(), pointer.cast::<u16>(), wide.len());
        GlobalUnlock(handle);
    }
    // SAFETY: the clipboard is open; on success it takes ownership of `handle`.
    let stored: HGLOBAL = unsafe { SetClipboardData(CF_UNICODETEXT, handle) };
    if stored.is_null() {
        // SAFETY: SetClipboardData failed, so `handle` is still owned by this function.
        unsafe {
            GlobalFree(handle);
        }
        return false;
    }
    true
}

/// Encodes `text` as UTF-16 with a trailing NUL terminator.
fn encode_utf16_with_nul(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

/// Decodes UTF-16 units up to the first NUL, returning `None` when the result is empty.
fn decode_utf16_until_nul(units: &[u16]) -> Option<String> {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]);
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_appends_nul_terminator() {
        assert_eq!(encode_utf16_with_nul("a#"), vec![0x61, 0x23, 0]);
        assert_eq!(encode_utf16_with_nul(""), vec![0]);
    }

    #[test]
    fn decode_stops_at_nul_and_rejects_empty_text() {
        assert_eq!(
            decode_utf16_until_nul(&[0x41, 0x42, 0, 0x43]),
            Some("AB".to_string())
        );
        assert_eq!(
            decode_utf16_until_nul(&[0x41, 0x42]),
            Some("AB".to_string())
        );
        assert_eq!(decode_utf16_until_nul(&[0]), None);
        assert_eq!(decode_utf16_until_nul(&[]), None);
        assert_eq!(
            decode_utf16_until_nul(&[0xD83D, 0xDE00, 0]),
            Some("😀".to_string())
        );
    }
}
