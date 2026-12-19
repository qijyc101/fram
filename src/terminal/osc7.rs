//! Portable OSC 7 (`file://host/path`) working-directory sniffer.
//!
//! Shells report their current directory with `ESC ] 7 ; file://<host><path> (BEL | ST)` where
//! `ST` is `ESC \`. The sniffer is an incremental byte state machine: it accepts arbitrary
//! chunk boundaries, ignores every other escape sequence and returns the last valid directory
//! found in a chunk. Payloads longer than [`MAX_OSC7_PAYLOAD`] are discarded without growing
//! memory.

use std::path::PathBuf;

/// Maximum payload length (bytes after `OSC 7;`) kept for one sequence.
pub const MAX_OSC7_PAYLOAD: usize = 4096;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const OSC_INTRODUCER: u8 = b']';
const OSC7_CODE: &[u8] = b"7;";
const FILE_SCHEME: &[u8] = b"file://";

/// Incremental OSC 7 parser state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum ParseState {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
}

/// Streaming sniffer for OSC 7 working-directory sequences.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Osc7Sniffer {
    state: ParseState,
    payload: Vec<u8>,
    overflow: bool,
}

impl Osc7Sniffer {
    pub fn new() -> Osc7Sniffer {
        Osc7Sniffer::default()
    }

    /// Feeds a chunk of terminal output and returns the last valid cwd reported in this chunk.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<PathBuf> {
        let mut latest = None;
        for &byte in bytes {
            match self.state {
                ParseState::Ground => {
                    if byte == ESC {
                        self.state = ParseState::Esc;
                    }
                }
                ParseState::Esc => match byte {
                    OSC_INTRODUCER => self.begin_osc(),
                    ESC => self.state = ParseState::Esc,
                    _ => self.state = ParseState::Ground,
                },
                ParseState::Osc => match byte {
                    BEL => {
                        if let Some(path) = self.finish_osc() {
                            latest = Some(path);
                        }
                    }
                    ESC => self.state = ParseState::OscEsc,
                    _ => self.push_payload_byte(byte),
                },
                ParseState::OscEsc => match byte {
                    b'\\' => {
                        if let Some(path) = self.finish_osc() {
                            latest = Some(path);
                        }
                    }
                    ESC => {
                        // `ESC ESC` keeps waiting for the string terminator.
                        self.state = ParseState::OscEsc;
                    }
                    OSC_INTRODUCER => {
                        // An unterminated OSC was interrupted by a new one.
                        self.begin_osc();
                    }
                    _ => self.state = ParseState::Ground,
                },
            }
        }
        latest
    }

    fn begin_osc(&mut self) {
        self.payload.clear();
        self.overflow = false;
        self.state = ParseState::Osc;
    }

    fn push_payload_byte(&mut self, byte: u8) {
        if self.overflow {
            return;
        }
        if self.payload.len() >= MAX_OSC7_PAYLOAD {
            self.overflow = true;
            self.payload.clear();
            return;
        }
        self.payload.push(byte);
    }

    fn finish_osc(&mut self) -> Option<PathBuf> {
        let overflow = self.overflow;
        let result = if overflow {
            None
        } else if let Some(rest) = self.payload.strip_prefix(OSC7_CODE) {
            parse_osc7_payload(rest)
        } else {
            None
        };
        self.payload.clear();
        self.overflow = false;
        self.state = ParseState::Ground;
        result
    }
}

/// Parses the payload of an OSC 7 sequence (the bytes after `7;`: `file://<host><path>`).
pub fn parse_osc7_payload(payload: &[u8]) -> Option<PathBuf> {
    if payload.len() < FILE_SCHEME.len()
        || !payload[..FILE_SCHEME.len()].eq_ignore_ascii_case(FILE_SCHEME)
    {
        return None;
    }
    let rest = &payload[FILE_SCHEME.len()..];
    // `<host>` runs until the first `/`; it is accepted (and ignored) whether empty or not.
    let slash = rest.iter().position(|&b| b == b'/')?;
    let encoded_path = &rest[slash..];
    let decoded = percent_decode(encoded_path);
    if decoded.is_empty() || decoded.contains(&0) {
        return None;
    }

    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        if decoded.first() != Some(&b'/') {
            return None;
        }
        Some(PathBuf::from(OsString::from_vec(decoded)))
    }

    #[cfg(not(unix))]
    {
        let text = String::from_utf8_lossy(&decoded);
        normalize_file_uri_path(&text, cfg!(windows))
    }
}

/// Normalizes the decoded path part of a `file://` URI into a platform path.
///
/// `path` must start with `/`. On Unix it is returned unchanged. On Windows a leading
/// `/<drive>:` (for example `/C:/Users/x`) loses the slash and forward slashes become
/// backslashes (`C:\Users\x`); the host part is not passed to this function at all.
pub fn normalize_file_uri_path(path: &str, windows: bool) -> Option<PathBuf> {
    if path.is_empty() || path.contains('\0') || !path.starts_with('/') {
        return None;
    }
    if !windows {
        return Some(PathBuf::from(path));
    }

    let bytes = path.as_bytes();
    let has_drive =
        bytes.len() >= 4 && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && bytes[3] == b'/';
    let trimmed = if has_drive { &path[1..] } else { path };
    let converted: String = trimmed
        .chars()
        .map(|c| if c == '/' { '\\' } else { c })
        .collect();
    Some(PathBuf::from(converted))
}

/// Decodes `%XX` sequences; malformed escapes are kept as literal bytes.
fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        let byte = input[index];
        if byte == b'%'
            && index + 2 < input.len()
            && let (Some(high), Some(low)) =
                (hex_value(input[index + 1]), hex_value(input[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(byte);
        index += 1;
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn osc7(payload: &str, bel: bool) -> Vec<u8> {
        let mut out = vec![ESC, OSC_INTRODUCER];
        out.extend_from_slice(payload.as_bytes());
        if bel {
            out.push(BEL);
        } else {
            out.extend_from_slice(&[ESC, b'\\']);
        }
        out
    }

    #[test]
    fn parses_bel_and_st_terminated_sequences() {
        let mut sniffer = Osc7Sniffer::new();

        let bel = osc7("7;file://host/tmp", true);
        assert_eq!(sniffer.feed(&bel), Some(PathBuf::from("/tmp")));

        let st = osc7("7;file:///Users/me/proj", false);
        assert_eq!(sniffer.feed(&st), Some(PathBuf::from("/Users/me/proj")));
        assert_eq!(sniffer.feed(b"plain text"), None);
    }

    #[test]
    fn chunk_splits_at_every_position_yield_the_same_path() {
        let stream = osc7("7;file://myhost/work/some dir", false);
        for split in 0..=stream.len() {
            let mut sniffer = Osc7Sniffer::new();
            let first = sniffer.feed(&stream[..split]);
            let second = sniffer.feed(&stream[split..]);
            let collected = first.or(second);
            assert_eq!(
                collected.as_deref(),
                Some(std::path::Path::new("/work/some dir")),
                "split at byte {split}"
            );
        }
    }

    #[test]
    fn byte_by_byte_feeding_matches_whole_chunk() {
        let mut stream = b"noise\x1b[31mred".to_vec();
        stream.extend_from_slice(&osc7("7;file://h/first", true));
        stream.extend_from_slice(b" between ");
        stream.extend_from_slice(&osc7("7;file://h/second dir", false));
        stream.extend_from_slice(b" tail");

        let mut whole = Osc7Sniffer::new();
        assert_eq!(whole.feed(&stream), Some(PathBuf::from("/second dir")));

        let mut per_byte = Osc7Sniffer::new();
        let mut latest = None;
        for byte in &stream {
            if let Some(path) = per_byte.feed(std::slice::from_ref(byte)) {
                latest = Some(path);
            }
        }
        assert_eq!(latest, Some(PathBuf::from("/second dir")));
    }

    #[test]
    fn percent_decoding_handles_spaces_and_utf8() {
        let mut sniffer = Osc7Sniffer::new();
        let stream = osc7(
            "7;file://host/tmp/my%20dir/%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82",
            true,
        );

        assert_eq!(
            sniffer.feed(&stream),
            Some(PathBuf::from("/tmp/my dir/привет"))
        );
    }

    #[test]
    fn host_is_ignored() {
        let mut sniffer = Osc7Sniffer::new();
        let stream = osc7("7;file://some-workstation.local/var/log", true);

        assert_eq!(sniffer.feed(&stream), Some(PathBuf::from("/var/log")));

        let empty_host = osc7("7;file:///var/log", true);
        assert_eq!(sniffer.feed(&empty_host), Some(PathBuf::from("/var/log")));
    }

    #[test]
    fn windows_drive_paths_are_mapped() {
        assert_eq!(
            normalize_file_uri_path("/C:/Users/x", true),
            Some(PathBuf::from("C:\\Users\\x"))
        );
        assert_eq!(
            normalize_file_uri_path("/c:/work/proj", true),
            Some(PathBuf::from("c:\\work\\proj"))
        );
        assert_eq!(
            normalize_file_uri_path("/tmp/x", true),
            Some(PathBuf::from("\\tmp\\x"))
        );
        // Unix mode keeps the path verbatim.
        assert_eq!(
            normalize_file_uri_path("/C:/Users/x", false),
            Some(PathBuf::from("/C:/Users/x"))
        );
        assert_eq!(normalize_file_uri_path("C:/Users/x", true), None);
        assert_eq!(normalize_file_uri_path("", true), None);
        assert_eq!(normalize_file_uri_path("/bad\0path", true), None);
    }

    #[test]
    fn uri_path_from_windows_like_payload_decodes_percent_escapes() {
        // On non-Unix targets this runs the Windows mapping inside `parse_osc7_payload`;
        // on Unix it still validates percent-decoding of the drive-style path.
        let payload = b"file://host/C:/Users/me/My%20Docs";
        let parsed = parse_osc7_payload(payload).expect("valid uri");
        if cfg!(windows) {
            assert_eq!(parsed, PathBuf::from("C:\\Users\\me\\My Docs"));
        } else {
            assert_eq!(parsed, PathBuf::from("/C:/Users/me/My Docs"));
        }
    }

    #[test]
    fn multiple_osc_in_one_chunk_returns_last_valid_cwd() {
        let mut sniffer = Osc7Sniffer::new();
        let mut stream = osc7("7;file://h/one", true);
        stream.extend_from_slice(&osc7("7;file://h/two", false));
        stream.extend_from_slice(&osc7("7;file://h/three", true));

        assert_eq!(sniffer.feed(&stream), Some(PathBuf::from("/three")));
        // A later invalid sequence does not hide the valid one from the same chunk.
        let mut mixed = osc7("7;file://h/valid", true);
        mixed.extend_from_slice(&osc7("7;not-a-uri", true));
        assert_eq!(sniffer.feed(&mixed), Some(PathBuf::from("/valid")));
    }

    #[test]
    fn non_osc_data_and_other_osc_codes_are_ignored() {
        let mut sniffer = Osc7Sniffer::new();
        let mut stream = b"hello world\r\n".to_vec();
        stream.extend_from_slice(&osc7("0;window title", true));
        stream.extend_from_slice(&osc7("2;another title", false));
        stream.extend_from_slice(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\");
        stream.extend_from_slice(b"\x1b[?1049h");
        assert_eq!(sniffer.feed(&stream), None);
        // Partial introducer (lone ESC) does not confuse the parser.
        assert_eq!(sniffer.feed(b"\x1b"), None);
        assert_eq!(sniffer.feed(b"[31m"), None);
        let after = osc7("7;file://h/ok", true);
        assert_eq!(sniffer.feed(&after), Some(PathBuf::from("/ok")));
    }

    #[test]
    fn osc_string_inside_bel_is_not_treated_as_terminator() {
        let mut sniffer = Osc7Sniffer::new();
        // OSC 0 titles use BEL as terminator and may contain any text except control bytes.
        let stream = osc7("0;title with ] and 7;file://h/fake", true);
        assert_eq!(sniffer.feed(&stream), None);
        let mut combined = osc7("0;title", true);
        combined.extend_from_slice(&osc7("7;file://h/real", true));
        assert_eq!(sniffer.feed(&combined), Some(PathBuf::from("/real")));
    }

    #[test]
    fn oversize_payload_is_discarded_without_parsing() {
        let mut sniffer = Osc7Sniffer::new();
        let mut stream = vec![ESC, OSC_INTRODUCER];
        stream.extend_from_slice(b"7;file://host/");
        stream.extend(std::iter::repeat_n(b'a', MAX_OSC7_PAYLOAD + 100));
        stream.push(BEL);
        assert_eq!(sniffer.feed(&stream), None);

        // Trailing bytes recover cleanly and a later sequence still parses.
        let mut after = b"x".to_vec();
        after.extend_from_slice(&osc7("7;file://h/after", false));
        assert_eq!(sniffer.feed(&after), Some(PathBuf::from("/after")));
        assert!(sniffer.payload.len() <= MAX_OSC7_PAYLOAD);
    }

    #[test]
    fn oversize_split_across_chunks_still_discards() {
        let mut sniffer = Osc7Sniffer::new();
        let huge = vec![b'b'; MAX_OSC7_PAYLOAD + 10];
        let mut first = vec![ESC, OSC_INTRODUCER];
        first.extend_from_slice(b"7;file://h/");
        first.extend_from_slice(&huge);
        assert_eq!(sniffer.feed(&first), None);
        assert!(sniffer.feed(b"more").is_none());
        assert_eq!(sniffer.feed(&[BEL]), None);
        assert_eq!(
            sniffer.feed(&osc7("7;file://h/fresh", true)),
            Some(PathBuf::from("/fresh"))
        );
    }

    #[test]
    fn malformed_uris_are_rejected() {
        let mut sniffer = Osc7Sniffer::new();
        for payload in [
            "7;",
            "7;file://",
            "7;file://host",
            "7;http://host/tmp",
            "7;file:/tmp",
            "7;file://hostrelative",
            "7;/tmp",
        ] {
            let stream = osc7(payload, true);
            assert_eq!(sniffer.feed(&stream), None, "payload {payload:?}");
        }
        // Invalid UTF-8 / NUL are invalid paths.
        assert_eq!(parse_osc7_payload(b"file://h/bad%00path"), None);
        // Malformed percent escapes stay literal instead of failing the parse.
        let decoded = percent_decode(b"/tmp/%zz/%2");
        assert_eq!(decoded, b"/tmp/%zz/%2");
        let path = parse_osc7_payload(b"file://h/tmp/%zz").expect("lenient percent decoding");
        assert_eq!(path, PathBuf::from("/tmp/%zz"));
    }

    #[test]
    fn unicode_and_utf8_percent_bytes_decode() {
        assert_eq!(
            parse_osc7_payload("file://h/tmp/привет%20мир".as_bytes()),
            Some(PathBuf::from("/tmp/привет мир"))
        );
        // `%D0%BF` = Cyrillic "п".
        assert_eq!(
            parse_osc7_payload(b"file://h/tmp%2Fsub"),
            Some(PathBuf::from("/tmp/sub"))
        );
    }
}
