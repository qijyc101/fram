//! Display-width measurement and truncation for chrome text (titles, labels, menus).

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Display width of `text` in terminal cells.
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Truncates `text` to at most `max_width` cells, appending `…` when it does not fit.
///
/// Whole grapheme clusters are kept; a cluster that would overflow is dropped. Wide characters
/// count as two cells. A width of `0` yields an empty string.
pub fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_string();
    }

    let limit = max_width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for grapheme in text.graphemes(true) {
        let width = display_width(grapheme);
        if used + width > limit {
            break;
        }
        out.push_str(grapheme);
        used += width;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_ascii_and_wide_text() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("中文"), 4);
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn returns_text_that_fits_unchanged() {
        assert_eq!(truncate_to_width("hello", 5), "hello");
        assert_eq!(truncate_to_width("hello", 10), "hello");
        assert_eq!(truncate_to_width("", 4), "");
    }

    #[test]
    fn truncates_with_ellipsis() {
        assert_eq!(truncate_to_width("hello", 4), "hel…");
        assert_eq!(truncate_to_width("hello", 1), "…");
        assert_eq!(truncate_to_width("hello", 0), "");
    }

    #[test]
    fn respects_wide_characters() {
        assert_eq!(truncate_to_width("中文字", 4), "中…");
        assert_eq!(truncate_to_width("中文字", 5), "中文…");
        assert_eq!(truncate_to_width("a中文", 3), "a…");
        assert_eq!(display_width(&truncate_to_width("a中文", 4)), 4);
        let truncated = truncate_to_width("a中文字b", 4);
        assert!(display_width(&truncated) <= 4);
    }

    #[test]
    fn keeps_grapheme_clusters_together() {
        let family = "a\u{0301}bc";
        assert_eq!(truncate_to_width(family, 1), "…");
        assert_eq!(truncate_to_width(family, 2), "a\u{0301}…");
        // A combining sequence that already fits is returned untouched.
        assert_eq!(truncate_to_width("a\u{0301}b", 2), "a\u{0301}b");
    }
}
