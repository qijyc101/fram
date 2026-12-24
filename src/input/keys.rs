//! Key event translation (crossterm → wire chord) and xterm key encoding.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::protocol::{KeyChord, KeyCodeDto, Mods};

const ESC: u8 = 0x1b;
const BACKSPACE_DEL: u8 = 0x7f;
const BACKSPACE_BS: u8 = 0x08;

/// Converts a crossterm key event into the protocol chord.
///
/// The character carried by `KeyCode::Char` is kept exactly as reported by the terminal (so
/// Shift+a arrives as `Char('A')` with the Shift modifier).
pub fn key_event_to_chord(event: &KeyEvent) -> KeyChord {
    let code = match event.code {
        KeyCode::Char(c) => KeyCodeDto::Char(c),
        KeyCode::Enter => KeyCodeDto::Enter,
        KeyCode::Tab => KeyCodeDto::Tab,
        KeyCode::BackTab => KeyCodeDto::BackTab,
        KeyCode::Backspace => KeyCodeDto::Backspace,
        KeyCode::Esc => KeyCodeDto::Esc,
        KeyCode::Delete => KeyCodeDto::Delete,
        KeyCode::Insert => KeyCodeDto::Insert,
        KeyCode::Up => KeyCodeDto::Up,
        KeyCode::Down => KeyCodeDto::Down,
        KeyCode::Left => KeyCodeDto::Left,
        KeyCode::Right => KeyCodeDto::Right,
        KeyCode::Home => KeyCodeDto::Home,
        KeyCode::End => KeyCodeDto::End,
        KeyCode::PageUp => KeyCodeDto::PageUp,
        KeyCode::PageDown => KeyCodeDto::PageDown,
        KeyCode::F(number) => KeyCodeDto::F(number),
        _ => KeyCodeDto::Unknown,
    };

    let mods = Mods {
        shift: event.modifiers.contains(KeyModifiers::SHIFT),
        ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
        alt: event.modifiers.contains(KeyModifiers::ALT),
        super_key: event.modifiers.contains(KeyModifiers::SUPER),
    };

    KeyChord { code, mods }
}

/// Maps a Cyrillic letter typed on the standard Russian (ЙЦУКЕН) layout to the Latin letter
/// on the same physical key of the US (QWERTY) layout. Non-Cyrillic characters are returned
/// unchanged.
pub fn cyrillic_to_latin_key(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    let latin = match lower {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' => ']',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'ж' => ';',
        'э' => '\'',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        'ё' => '`',
        _ => return c,
    };
    if c.is_uppercase() {
        latin.to_ascii_uppercase()
    } else {
        latin
    }
}

/// Translates a shortcut chord typed with a Russian keyboard layout into the Latin chord
/// produced by the same physical keys on a US layout.
///
/// Only chords with a command modifier (`Ctrl`, `Alt` or `Super`) are translated so plain
/// Cyrillic text typing and `Shift`-only input stay untouched. For example `Ctrl+ч` becomes
/// `Ctrl+x`.
pub fn translate_hotkey_chord(chord: &KeyChord) -> KeyChord {
    if !(chord.mods.ctrl || chord.mods.alt || chord.mods.super_key) {
        return chord.clone();
    }

    let code = match &chord.code {
        KeyCodeDto::Char(c) => KeyCodeDto::Char(cyrillic_to_latin_key(*c)),
        other => other.clone(),
    };

    KeyChord {
        code,
        mods: chord.mods,
    }
}

/// Encodes a key chord into the byte sequence an xterm-compatible application expects.
///
/// `app_cursor` selects SS3 cursor keys (`ESC O A`) instead of CSI (`ESC [ A`) for unmodified
/// cursor/Home/End keys. Returns `None` for keys that cannot be encoded (`Unknown`, unsupported
/// Ctrl+symbol combinations, function keys outside `F1..=F24`).
pub fn encode_key(chord: &KeyChord, app_cursor: bool) -> Option<Vec<u8>> {
    encode_key_with_kitty(chord, app_cursor, false)
}

/// Encodes a key chord for the focused pane. On Windows ConPTY panes whose console has
/// `ENABLE_VIRTUAL_TERMINAL_INPUT`, Escape is sent as a kitty `CSI-u` key sequence because a raw
/// ESC byte reaches VT input applications as an incomplete escape sequence. Other panes keep the
/// legacy xterm encoding.
pub fn encode_key_for_pane(
    chord: &KeyChord,
    app_cursor: bool,
    kitty_disambiguate: bool,
    vt_input: bool,
) -> Option<Vec<u8>> {
    if vt_input && chord.code == KeyCodeDto::Esc {
        let param = modifier_param(&chord.mods);
        if param == 1 {
            return Some(b"\x1b[27u".to_vec());
        }
        return Some(format!("\x1b[27;{param}u").into_bytes());
    }
    encode_key_with_kitty(chord, app_cursor, kitty_disambiguate)
}

/// Like [`encode_key`], but when the inner application enabled kitty keyboard protocol
/// disambiguation, modified keys without a legacy encoding (such as `Shift+Enter`) are emitted as
/// `CSI u` sequences (`ESC [ 13 ; 2 u` for `Shift+Enter`).
pub fn encode_key_with_kitty(
    chord: &KeyChord,
    app_cursor: bool,
    kitty_disambiguate: bool,
) -> Option<Vec<u8>> {
    let mods = chord.mods;
    let modified = has_modifiers(&mods);
    let param = modifier_param(&mods);
    let mut out = Vec::new();

    match &chord.code {
        KeyCodeDto::Unknown => None,
        KeyCodeDto::Char(c) => {
            if mods.ctrl {
                if let Some(byte) = control_byte(*c) {
                    if mods.alt {
                        out.push(ESC);
                    }
                    out.push(byte);
                    return Some(out);
                }
                // Keys without a legacy control encoding (for example Ctrl+ч on a Russian
                // layout or Ctrl+symbol) still reach kitty-protocol applications as CSI u.
                if kitty_disambiguate {
                    return Some(csi_u_char(*c, param));
                }
                return None;
            }
            if mods.super_key && kitty_disambiguate {
                return Some(csi_u_char(*c, param));
            }
            if mods.alt {
                out.push(ESC);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            Some(out)
        }
        KeyCodeDto::Enter => {
            if kitty_disambiguate && modified {
                out.extend_from_slice(format!("\x1b[13;{param}u").as_bytes());
                return Some(out);
            }
            if mods.alt {
                out.push(ESC);
            }
            out.push(b'\r');
            Some(out)
        }
        KeyCodeDto::Tab => {
            if mods.alt {
                out.push(ESC);
            }
            out.push(b'\t');
            Some(out)
        }
        KeyCodeDto::BackTab => {
            out.extend_from_slice(b"\x1b[Z");
            Some(out)
        }
        KeyCodeDto::Backspace => {
            if mods.alt {
                out.push(ESC);
            }
            out.push(if mods.ctrl {
                BACKSPACE_BS
            } else {
                BACKSPACE_DEL
            });
            Some(out)
        }
        KeyCodeDto::Esc => {
            if mods.alt {
                out.push(ESC);
            }
            out.push(ESC);
            Some(out)
        }
        KeyCodeDto::Up => Some(cursor_key(b'A', app_cursor, modified, param)),
        KeyCodeDto::Down => Some(cursor_key(b'B', app_cursor, modified, param)),
        KeyCodeDto::Right => Some(cursor_key(b'C', app_cursor, modified, param)),
        KeyCodeDto::Left => Some(cursor_key(b'D', app_cursor, modified, param)),
        KeyCodeDto::Home => Some(home_end_key(b'H', app_cursor, modified, param)),
        KeyCodeDto::End => Some(home_end_key(b'F', app_cursor, modified, param)),
        KeyCodeDto::Insert => Some(tilde_key(2, modified, param)),
        KeyCodeDto::Delete => Some(tilde_key(3, modified, param)),
        KeyCodeDto::PageUp => Some(tilde_key(5, modified, param)),
        KeyCodeDto::PageDown => Some(tilde_key(6, modified, param)),
        KeyCodeDto::F(number) => encode_function_key(*number, modified, param),
    }
}

/// CSI n ~ for F1..F24. F1..F4 also accept these codes on input, but use SS3
/// (or modified CSI with a final letter) on output.
pub(crate) const FUNCTION_TILDE_CODES: [u8; 24] = [
    11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34, 42, 43, 44, 45,
];

fn encode_function_key(number: u8, modified: bool, param: u8) -> Option<Vec<u8>> {
    if (1..=4).contains(&number) {
        let final_byte = b'P' + (number - 1);
        let mut out = Vec::with_capacity(8);
        if modified {
            out.extend_from_slice(b"\x1b[1;");
            out.extend_from_slice(param.to_string().as_bytes());
            out.push(final_byte);
        } else {
            out.extend_from_slice(b"\x1bO");
            out.push(final_byte);
        }
        return Some(out);
    }

    let code = *FUNCTION_TILDE_CODES.get(usize::from(number.checked_sub(1)?))?;
    Some(tilde_key(code, modified, param))
}

fn cursor_key(final_byte: u8, app_cursor: bool, modified: bool, param: u8) -> Vec<u8> {
    if !modified {
        let mut out = vec![ESC];
        out.push(if app_cursor { b'O' } else { b'[' });
        out.push(final_byte);
        return out;
    }
    csi_param_key(1, param, final_byte)
}

fn home_end_key(final_byte: u8, app_cursor: bool, modified: bool, param: u8) -> Vec<u8> {
    if !modified {
        let mut out = vec![ESC];
        out.push(if app_cursor { b'O' } else { b'[' });
        out.push(final_byte);
        return out;
    }
    csi_param_key(1, param, final_byte)
}

fn tilde_key(code: u8, modified: bool, param: u8) -> Vec<u8> {
    if !modified {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{param}~").into_bytes()
    }
}

fn csi_param_key(code: u8, param: u8, final_byte: u8) -> Vec<u8> {
    let mut out = format!("\x1b[{code};{param}").into_bytes();
    out.push(final_byte);
    out
}

fn has_modifiers(mods: &Mods) -> bool {
    mods.shift || mods.alt || mods.ctrl || mods.super_key
}

/// xterm modifier parameter: `1 + Shift(1) + Alt(2) + Ctrl(4) + Super(8)`.
fn modifier_param(mods: &Mods) -> u8 {
    1 + u8::from(mods.shift)
        + 2 * u8::from(mods.alt)
        + 4 * u8::from(mods.ctrl)
        + 8 * u8::from(mods.super_key)
}

/// Kitty keyboard protocol `CSI codepoint ; modifiers u` encoding for a character chord.
fn csi_u_char(c: char, param: u8) -> Vec<u8> {
    format!("\x1b[{};{param}u", c as u32).into_bytes()
}

fn control_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some((c as u8) - b'a' + 1),
        'A'..='Z' => Some((c as u8) - b'A' + 1),
        '@' | ' ' | '2' => Some(0x00),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' | '-' | '/' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(code: KeyCodeDto, shift: bool, ctrl: bool, alt: bool) -> KeyChord {
        KeyChord {
            code,
            mods: Mods {
                shift,
                ctrl,
                alt,
                super_key: false,
            },
        }
    }

    fn plain(code: KeyCodeDto) -> KeyChord {
        chord(code, false, false, false)
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn encodes_characters() {
        let cases: &[(KeyChord, Option<&[u8]>)] = &[
            (plain(KeyCodeDto::Char('a')), Some(b"a")),
            (chord(KeyCodeDto::Char('A'), true, false, false), Some(b"A")),
            (plain(KeyCodeDto::Char('1')), Some(b"1")),
            (plain(KeyCodeDto::Char(',')), Some(b",")),
            (plain(KeyCodeDto::Char('é')), Some("é".as_bytes())),
            (plain(KeyCodeDto::Char('中')), Some("中".as_bytes())),
            (
                chord(KeyCodeDto::Char('a'), false, true, false),
                Some(&[0x01]),
            ),
            (
                chord(KeyCodeDto::Char('c'), false, true, false),
                Some(&[0x03]),
            ),
            (
                chord(KeyCodeDto::Char('z'), false, true, false),
                Some(&[0x1a]),
            ),
            (
                chord(KeyCodeDto::Char('A'), false, true, false),
                Some(&[0x01]),
            ),
            (
                chord(KeyCodeDto::Char('Z'), true, true, false),
                Some(&[0x1a]),
            ),
            (
                chord(KeyCodeDto::Char('@'), false, true, false),
                Some(&[0x00]),
            ),
            (
                chord(KeyCodeDto::Char(' '), false, true, false),
                Some(&[0x00]),
            ),
            (
                chord(KeyCodeDto::Char('2'), false, true, false),
                Some(&[0x00]),
            ),
            (
                chord(KeyCodeDto::Char('3'), false, true, false),
                Some(&[0x1b]),
            ),
            (
                chord(KeyCodeDto::Char('4'), false, true, false),
                Some(&[0x1c]),
            ),
            (
                chord(KeyCodeDto::Char('5'), false, true, false),
                Some(&[0x1d]),
            ),
            (
                chord(KeyCodeDto::Char('6'), false, true, false),
                Some(&[0x1e]),
            ),
            (
                chord(KeyCodeDto::Char('7'), false, true, false),
                Some(&[0x1f]),
            ),
            (
                chord(KeyCodeDto::Char('['), false, true, false),
                Some(&[0x1b]),
            ),
            (
                chord(KeyCodeDto::Char('\\'), false, true, false),
                Some(&[0x1c]),
            ),
            (
                chord(KeyCodeDto::Char(']'), false, true, false),
                Some(&[0x1d]),
            ),
            (
                chord(KeyCodeDto::Char('^'), false, true, false),
                Some(&[0x1e]),
            ),
            (
                chord(KeyCodeDto::Char('_'), false, true, false),
                Some(&[0x1f]),
            ),
            (
                chord(KeyCodeDto::Char('?'), false, true, false),
                Some(&[0x7f]),
            ),
            (chord(KeyCodeDto::Char('1'), false, true, false), None),
            (chord(KeyCodeDto::Char('0'), false, true, false), None),
            (chord(KeyCodeDto::Char('8'), false, true, false), None),
            (chord(KeyCodeDto::Char('.'), false, true, false), None),
            (
                chord(KeyCodeDto::Char('a'), false, false, true),
                Some(b"\x1ba"),
            ),
            (
                chord(KeyCodeDto::Char('a'), false, true, true),
                Some(&[0x1b, 0x01]),
            ),
            (
                chord(KeyCodeDto::Char('é'), false, false, true),
                Some("\x1bé".as_bytes()),
            ),
            (
                KeyChord {
                    code: KeyCodeDto::Char('a'),
                    mods: Mods {
                        super_key: true,
                        ..Mods::default()
                    },
                },
                Some(b"a"),
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(
                encode_key(input, false).as_deref(),
                *expected,
                "chord {input:?}"
            );
        }
    }

    #[test]
    fn encodes_modified_enter_with_kitty_keyboard_protocol() {
        let shift_enter = chord(KeyCodeDto::Enter, true, false, false);
        let ctrl_enter = chord(KeyCodeDto::Enter, false, true, false);
        let alt_enter = chord(KeyCodeDto::Enter, false, false, true);
        let plain_enter = plain(KeyCodeDto::Enter);

        // Without kitty disambiguation the legacy encodings are unchanged.
        assert_eq!(encode_key(&shift_enter, false).as_deref(), Some(&b"\r"[..]));
        assert_eq!(encode_key(&ctrl_enter, false).as_deref(), Some(&b"\r"[..]));
        assert_eq!(
            encode_key(&alt_enter, false).as_deref(),
            Some(&b"\x1b\r"[..])
        );

        // Kitty `CSI u` encodes modified keys unambiguously; plain Enter stays CR.
        assert_eq!(
            encode_key_with_kitty(&shift_enter, false, true).as_deref(),
            Some(&b"\x1b[13;2u"[..])
        );
        assert_eq!(
            encode_key_with_kitty(&ctrl_enter, false, true).as_deref(),
            Some(&b"\x1b[13;5u"[..])
        );
        assert_eq!(
            encode_key_with_kitty(&alt_enter, false, true).as_deref(),
            Some(&b"\x1b[13;3u"[..])
        );
        assert_eq!(
            encode_key_with_kitty(&plain_enter, false, true).as_deref(),
            Some(&b"\r"[..])
        );
    }

    #[test]
    fn encodes_control_keys() {
        let cases: &[(KeyChord, Option<&[u8]>)] = &[
            (plain(KeyCodeDto::Enter), Some(b"\r")),
            (
                chord(KeyCodeDto::Enter, false, false, true),
                Some(b"\x1b\r"),
            ),
            (plain(KeyCodeDto::Tab), Some(b"\t")),
            (chord(KeyCodeDto::Tab, false, false, true), Some(b"\x1b\t")),
            (plain(KeyCodeDto::BackTab), Some(b"\x1b[Z")),
            (
                chord(KeyCodeDto::BackTab, true, false, false),
                Some(b"\x1b[Z"),
            ),
            (plain(KeyCodeDto::Backspace), Some(&[0x7f])),
            (
                chord(KeyCodeDto::Backspace, false, false, true),
                Some(&[0x1b, 0x7f]),
            ),
            (
                chord(KeyCodeDto::Backspace, false, true, false),
                Some(&[0x08]),
            ),
            (
                chord(KeyCodeDto::Backspace, false, true, true),
                Some(&[0x1b, 0x08]),
            ),
            (plain(KeyCodeDto::Esc), Some(&[0x1b])),
            (
                chord(KeyCodeDto::Esc, false, false, true),
                Some(&[0x1b, 0x1b]),
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(
                encode_key(input, false).as_deref(),
                *expected,
                "chord {input:?}"
            );
        }
    }

    #[test]
    fn encodes_arrow_keys() {
        let cases: &[(KeyChord, bool, &[u8])] = &[
            (plain(KeyCodeDto::Up), false, b"\x1b[A"),
            (plain(KeyCodeDto::Up), true, b"\x1bOA"),
            (plain(KeyCodeDto::Down), false, b"\x1b[B"),
            (plain(KeyCodeDto::Down), true, b"\x1bOB"),
            (plain(KeyCodeDto::Right), false, b"\x1b[C"),
            (plain(KeyCodeDto::Right), true, b"\x1bOC"),
            (plain(KeyCodeDto::Left), false, b"\x1b[D"),
            (plain(KeyCodeDto::Left), true, b"\x1bOD"),
            (
                chord(KeyCodeDto::Up, true, false, false),
                false,
                b"\x1b[1;2A",
            ),
            (
                chord(KeyCodeDto::Up, false, false, true),
                false,
                b"\x1b[1;3A",
            ),
            (
                chord(KeyCodeDto::Up, false, true, false),
                false,
                b"\x1b[1;5A",
            ),
            (
                chord(KeyCodeDto::Up, true, true, false),
                false,
                b"\x1b[1;6A",
            ),
            (
                chord(KeyCodeDto::Up, false, true, true),
                false,
                b"\x1b[1;7A",
            ),
            (chord(KeyCodeDto::Up, true, true, true), false, b"\x1b[1;8A"),
            (
                chord(KeyCodeDto::Up, true, false, false),
                true,
                b"\x1b[1;2A",
            ),
            (
                chord(KeyCodeDto::Down, false, true, false),
                false,
                b"\x1b[1;5B",
            ),
            (
                chord(KeyCodeDto::Right, false, false, true),
                false,
                b"\x1b[1;3C",
            ),
            (
                chord(KeyCodeDto::Left, false, false, true),
                false,
                b"\x1b[1;3D",
            ),
            (
                chord(KeyCodeDto::Left, false, true, false),
                true,
                b"\x1b[1;5D",
            ),
        ];

        for (input, app_cursor, expected) in cases {
            assert_eq!(
                encode_key(input, *app_cursor).as_deref(),
                Some(*expected),
                "chord {input:?} app_cursor={app_cursor}"
            );
        }
    }

    #[test]
    fn encodes_home_end_and_tilde_keys() {
        let cases: &[(KeyChord, bool, &[u8])] = &[
            (plain(KeyCodeDto::Home), false, b"\x1b[H"),
            (plain(KeyCodeDto::Home), true, b"\x1bOH"),
            (plain(KeyCodeDto::End), false, b"\x1b[F"),
            (plain(KeyCodeDto::End), true, b"\x1bOF"),
            (
                chord(KeyCodeDto::Home, false, true, false),
                false,
                b"\x1b[1;5H",
            ),
            (
                chord(KeyCodeDto::End, false, false, true),
                true,
                b"\x1b[1;3F",
            ),
            (plain(KeyCodeDto::Insert), false, b"\x1b[2~"),
            (plain(KeyCodeDto::Delete), false, b"\x1b[3~"),
            (plain(KeyCodeDto::PageUp), false, b"\x1b[5~"),
            (plain(KeyCodeDto::PageDown), false, b"\x1b[6~"),
            (
                chord(KeyCodeDto::Delete, false, true, false),
                false,
                b"\x1b[3;5~",
            ),
            (
                chord(KeyCodeDto::PageUp, true, false, false),
                false,
                b"\x1b[5;2~",
            ),
            (
                chord(KeyCodeDto::Insert, false, false, true),
                true,
                b"\x1b[2;3~",
            ),
            (
                chord(KeyCodeDto::PageDown, false, true, true),
                false,
                b"\x1b[6;7~",
            ),
        ];

        for (input, app_cursor, expected) in cases {
            assert_eq!(
                encode_key(input, *app_cursor).as_deref(),
                Some(*expected),
                "chord {input:?}"
            );
        }
    }

    #[test]
    fn encodes_function_keys() {
        let cases: &[(KeyChord, &[u8])] = &[
            (plain(KeyCodeDto::F(1)), b"\x1bOP"),
            (plain(KeyCodeDto::F(2)), b"\x1bOQ"),
            (plain(KeyCodeDto::F(3)), b"\x1bOR"),
            (plain(KeyCodeDto::F(4)), b"\x1bOS"),
            (chord(KeyCodeDto::F(1), true, false, false), b"\x1b[1;2P"),
            (chord(KeyCodeDto::F(4), false, true, false), b"\x1b[1;5S"),
            (plain(KeyCodeDto::F(5)), b"\x1b[15~"),
            (plain(KeyCodeDto::F(6)), b"\x1b[17~"),
            (plain(KeyCodeDto::F(7)), b"\x1b[18~"),
            (plain(KeyCodeDto::F(8)), b"\x1b[19~"),
            (plain(KeyCodeDto::F(9)), b"\x1b[20~"),
            (plain(KeyCodeDto::F(10)), b"\x1b[21~"),
            (plain(KeyCodeDto::F(11)), b"\x1b[23~"),
            (plain(KeyCodeDto::F(12)), b"\x1b[24~"),
            (plain(KeyCodeDto::F(13)), b"\x1b[25~"),
            (plain(KeyCodeDto::F(14)), b"\x1b[26~"),
            (plain(KeyCodeDto::F(15)), b"\x1b[28~"),
            (plain(KeyCodeDto::F(16)), b"\x1b[29~"),
            (plain(KeyCodeDto::F(17)), b"\x1b[31~"),
            (plain(KeyCodeDto::F(18)), b"\x1b[32~"),
            (plain(KeyCodeDto::F(19)), b"\x1b[33~"),
            (plain(KeyCodeDto::F(20)), b"\x1b[34~"),
            (plain(KeyCodeDto::F(21)), b"\x1b[42~"),
            (plain(KeyCodeDto::F(22)), b"\x1b[43~"),
            (plain(KeyCodeDto::F(23)), b"\x1b[44~"),
            (plain(KeyCodeDto::F(24)), b"\x1b[45~"),
            (chord(KeyCodeDto::F(24), false, true, false), b"\x1b[45;5~"),
            (chord(KeyCodeDto::F(5), false, true, false), b"\x1b[15;5~"),
            (chord(KeyCodeDto::F(12), false, false, true), b"\x1b[24;3~"),
        ];

        for (input, expected) in cases {
            assert_eq!(
                encode_key(input, false).as_deref(),
                Some(*expected),
                "chord {input:?}"
            );
            assert_eq!(
                encode_key(input, true).as_deref(),
                Some(*expected),
                "chord {input:?} app"
            );
        }
    }

    #[test]
    fn unencodable_keys_return_none() {
        assert_eq!(encode_key(&plain(KeyCodeDto::F(0)), false), None);
        assert_eq!(
            encode_key(&plain(KeyCodeDto::F(13)), false),
            Some(b"\x1b[25~".to_vec())
        );
        assert_eq!(
            encode_key(&plain(KeyCodeDto::F(24)), false),
            Some(b"\x1b[45~".to_vec())
        );
        assert_eq!(encode_key(&plain(KeyCodeDto::F(25)), false), None);
        assert_eq!(encode_key(&plain(KeyCodeDto::F(255)), false), None);
        assert_eq!(encode_key(&plain(KeyCodeDto::Unknown), false), None);
        assert_eq!(
            encode_key(&chord(KeyCodeDto::Unknown, false, true, false), true),
            None
        );
    }

    #[test]
    fn key_events_map_to_chords() {
        assert_eq!(
            key_event_to_chord(&key(KeyCode::Char('b'), KeyModifiers::CONTROL)),
            chord(KeyCodeDto::Char('b'), false, true, false)
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::Char('B'), KeyModifiers::SHIFT)),
            chord(KeyCodeDto::Char('B'), true, false, false)
        );
        assert_eq!(
            key_event_to_chord(&key(
                KeyCode::Char('X'),
                KeyModifiers::ALT | KeyModifiers::SHIFT
            )),
            chord(KeyCodeDto::Char('X'), true, false, true)
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::F(5), KeyModifiers::NONE)),
            plain(KeyCodeDto::F(5))
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            chord(KeyCodeDto::BackTab, true, false, false)
        );
        assert_eq!(
            key_event_to_chord(&key(
                KeyCode::PageDown,
                KeyModifiers::CONTROL | KeyModifiers::ALT
            )),
            chord(KeyCodeDto::PageDown, false, true, true)
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::Enter, KeyModifiers::NONE)),
            plain(KeyCodeDto::Enter)
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::Enter, KeyModifiers::SHIFT)),
            chord(KeyCodeDto::Enter, true, false, false)
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::Char(' '), KeyModifiers::SUPER)),
            KeyChord {
                code: KeyCodeDto::Char(' '),
                mods: Mods {
                    super_key: true,
                    ..Mods::default()
                },
            }
        );
        assert_eq!(
            key_event_to_chord(&key(KeyCode::CapsLock, KeyModifiers::NONE)),
            plain(KeyCodeDto::Unknown)
        );
    }

    #[test]
    fn parse_then_encode_roundtrip_for_common_bindings() {
        let cases = [
            ("C-b", &[0x02][..]),
            ("C-c", &[0x03][..]),
            ("Tab", b"\t"),
            ("BackTab", b"\x1b[Z"),
            ("Enter", b"\r"),
            ("Esc", &[0x1b][..]),
            ("A-x", b"\x1bx"),
        ];

        for (text, expected) in cases {
            let parsed = super::super::parse_chord(text).expect("parse");
            assert_eq!(
                encode_key(&parsed, false).as_deref(),
                Some(expected),
                "{text}"
            );
        }
    }

    #[test]
    fn vt_input_escape_uses_csi_u_while_legacy_panes_keep_raw_esc() {
        let esc = plain(KeyCodeDto::Esc);
        assert_eq!(
            encode_key_for_pane(&esc, false, false, false).as_deref(),
            Some(&b"\x1b"[..])
        );
        assert_eq!(
            encode_key_for_pane(&esc, false, false, true).as_deref(),
            Some(&b"\x1b[27u"[..])
        );
        assert_eq!(
            encode_key_for_pane(
                &chord(KeyCodeDto::Esc, false, false, true),
                false,
                false,
                true
            )
            .as_deref(),
            Some(&b"\x1b[27;3u"[..])
        );
        assert_eq!(
            encode_key_for_pane(
                &chord(KeyCodeDto::Esc, false, true, false),
                false,
                false,
                true
            )
            .as_deref(),
            Some(&b"\x1b[27;5u"[..])
        );
        let letter = plain(KeyCodeDto::Char('a'));
        assert_eq!(
            encode_key_for_pane(&letter, false, false, true).as_deref(),
            Some(&b"a"[..])
        );
    }

    #[test]
    fn kitty_disambiguation_forwards_unencodable_modified_characters() {
        let ctrl_cyrillic = chord(KeyCodeDto::Char('ч'), false, true, false);
        assert_eq!(encode_key_with_kitty(&ctrl_cyrillic, false, false), None);
        assert_eq!(
            encode_key_with_kitty(&ctrl_cyrillic, false, true).as_deref(),
            Some(&b"\x1b[1095;5u"[..])
        );

        let super_v = KeyChord {
            code: KeyCodeDto::Char('v'),
            mods: Mods {
                super_key: true,
                ..Mods::default()
            },
        };
        assert_eq!(
            encode_key_with_kitty(&super_v, false, true).as_deref(),
            Some(&b"\x1b[118;9u"[..])
        );
        // Ctrl+/ and Ctrl+- have the conventional 0x1f control encoding in legacy mode too.
        for c in ['/', '-'] {
            assert_eq!(
                encode_key(&chord(KeyCodeDto::Char(c), false, true, false), false),
                Some(vec![0x1f])
            );
        }
    }

    #[test]
    fn cyrillic_shortcuts_translate_to_latin_layout_keys() {
        assert_eq!(cyrillic_to_latin_key('ч'), 'x');
        assert_eq!(cyrillic_to_latin_key('Ч'), 'X');
        assert_eq!(cyrillic_to_latin_key('и'), 'b');
        assert_eq!(cyrillic_to_latin_key('с'), 'c');
        assert_eq!(cyrillic_to_latin_key('в'), 'd');
        assert_eq!(cyrillic_to_latin_key('ж'), ';');
        assert_eq!(cyrillic_to_latin_key('ё'), '`');
        assert_eq!(cyrillic_to_latin_key('x'), 'x');

        // Ctrl + Cyrillic letter encodes exactly like the Latin key on the same physical key.
        let ru = chord(KeyCodeDto::Char('ч'), false, true, false);
        let translated = translate_hotkey_chord(&ru);
        assert_eq!(translated, chord(KeyCodeDto::Char('x'), false, true, false));
        assert_eq!(encode_key(&translated, false), Some(vec![0x18]));
        assert_eq!(
            encode_key(
                &translate_hotkey_chord(&chord(KeyCodeDto::Char('с'), false, true, false)),
                false
            ),
            Some(vec![0x03])
        );

        // Plain Cyrillic typing and Shift-only input are never translated.
        let plain = chord(KeyCodeDto::Char('ч'), false, false, false);
        assert_eq!(translate_hotkey_chord(&plain), plain);
        let shifted = chord(KeyCodeDto::Char('Ч'), true, false, false);
        assert_eq!(translate_hotkey_chord(&shifted), shifted);
        // Non-character chords pass through untouched.
        let arrow = chord(KeyCodeDto::Left, false, true, false);
        assert_eq!(translate_hotkey_chord(&arrow), arrow);
    }
}
