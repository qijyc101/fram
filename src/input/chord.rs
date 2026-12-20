//! Key chord parsing and matching (for example `C-b`, `A-Space`, `F2`).

use crate::protocol::{KeyChord, KeyCodeDto, Mods};

/// Parses a chord description such as `C-b`, `C-Space`, `A-Enter`, `F2` or `C-,`.
///
/// Grammar: zero or more modifiers (`C`/`Ctrl`, `A`/`Alt`, `S`/`Shift`, case-insensitive)
/// separated by `-`, followed by either a single character or a key name (`Space`, `Tab`,
/// `Enter`, `Esc`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`,
/// `PageDown`, `Insert`, `Delete`, `F1`..`F12`).
pub fn parse_chord(s: &str) -> Option<KeyChord> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut mods = Mods::default();
    let mut rest = trimmed;
    while let Some((head, tail)) = rest.split_once('-') {
        if tail.is_empty() {
            break;
        }
        if !apply_modifier(head, &mut mods) {
            break;
        }
        rest = tail;
    }

    let code = parse_key_code(rest, &mods)?;
    Some(KeyChord { code, mods })
}

fn apply_modifier(token: &str, mods: &mut Mods) -> bool {
    if token.eq_ignore_ascii_case("c") || token.eq_ignore_ascii_case("ctrl") {
        mods.ctrl = true;
        true
    } else if token.eq_ignore_ascii_case("a") || token.eq_ignore_ascii_case("alt") {
        mods.alt = true;
        true
    } else if token.eq_ignore_ascii_case("s") || token.eq_ignore_ascii_case("shift") {
        mods.shift = true;
        true
    } else {
        false
    }
}

fn parse_key_code(token: &str, mods: &Mods) -> Option<KeyCodeDto> {
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            // With Shift (and without Ctrl/Alt) a letter binding is stored uppercase; otherwise
            // letters are normalized to lowercase. Digits and symbols are kept as-is.
            let keep_upper = mods.shift && !mods.ctrl && !mods.alt;
            let normalized = if keep_upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            return Some(KeyCodeDto::Char(normalized));
        }
        return Some(KeyCodeDto::Char(c));
    }

    let lower = token.to_ascii_lowercase();
    let code = match lower.as_str() {
        "space" => KeyCodeDto::Char(' '),
        "tab" => KeyCodeDto::Tab,
        "backtab" => KeyCodeDto::BackTab,
        "enter" | "return" => KeyCodeDto::Enter,
        "esc" | "escape" => KeyCodeDto::Esc,
        "backspace" => KeyCodeDto::Backspace,
        "up" => KeyCodeDto::Up,
        "down" => KeyCodeDto::Down,
        "left" => KeyCodeDto::Left,
        "right" => KeyCodeDto::Right,
        "home" => KeyCodeDto::Home,
        "end" => KeyCodeDto::End,
        "pageup" => KeyCodeDto::PageUp,
        "pagedown" => KeyCodeDto::PageDown,
        "insert" => KeyCodeDto::Insert,
        "delete" => KeyCodeDto::Delete,
        _ => parse_function_key(&lower)?,
    };
    Some(code)
}

fn parse_function_key(lower: &str) -> Option<KeyCodeDto> {
    const MAX_FUNCTION_KEY_DIGITS: usize = 2;

    let digits = lower.strip_prefix('f')?;
    if digits.is_empty()
        || digits.len() > MAX_FUNCTION_KEY_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let number: u8 = digits.parse().ok()?;
    if (1..=12).contains(&number) {
        Some(KeyCodeDto::F(number))
    } else {
        None
    }
}

/// Formats a configured prefix chord for display in menus (for example `C-b` → `Ctrl+b`,
/// `A-Space` → `Alt+Space`). Unrecognized or empty input falls back to the trimmed raw string.
pub fn prefix_display(prefix: &str) -> String {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut tokens: Vec<&str> = trimmed.split('-').collect();
    let Some(key) = tokens.pop() else {
        return trimmed.to_string();
    };
    if key.is_empty() {
        return trimmed.to_string();
    }

    let mut parts: Vec<String> = Vec::with_capacity(tokens.len() + 1);
    for token in tokens {
        let mapped = if token.eq_ignore_ascii_case("c") || token.eq_ignore_ascii_case("ctrl") {
            "Ctrl"
        } else if token.eq_ignore_ascii_case("a") || token.eq_ignore_ascii_case("alt") {
            "Alt"
        } else if token.eq_ignore_ascii_case("s") || token.eq_ignore_ascii_case("shift") {
            "Shift"
        } else {
            return trimmed.to_string();
        };
        parts.push(mapped.to_string());
    }
    parts.push(key.to_string());
    parts.join("+")
}

/// Returns `true` if a pressed chord satisfies a binding.
///
/// The key code and Ctrl/Alt/Super must match. Shift is ignored when either side carries Ctrl or
/// Alt with a character key (terminals report different cases for such combinations), and
/// otherwise Shift must match exactly.
pub fn matches_chord(pressed: &KeyChord, binding: &KeyChord) -> bool {
    if pressed.mods.ctrl != binding.mods.ctrl
        || pressed.mods.alt != binding.mods.alt
        || pressed.mods.super_key != binding.mods.super_key
    {
        return false;
    }

    match (&pressed.code, &binding.code) {
        (KeyCodeDto::Char(a), KeyCodeDto::Char(b)) => {
            if pressed.mods.ctrl || pressed.mods.alt || binding.mods.ctrl || binding.mods.alt {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b && pressed.mods.shift == binding.mods.shift
            }
        }
        (a, b) => a == b && pressed.mods.shift == binding.mods.shift,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(shift: bool, ctrl: bool, alt: bool) -> Mods {
        Mods {
            shift,
            ctrl,
            alt,
            super_key: false,
        }
    }

    fn parse(s: &str) -> KeyChord {
        parse_chord(s).expect("chord should parse")
    }

    #[test]
    fn parses_simple_letter_and_ctrl_letter() {
        assert_eq!(
            parse("b"),
            KeyChord {
                code: KeyCodeDto::Char('b'),
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("C-b"),
            KeyChord {
                code: KeyCodeDto::Char('b'),
                mods: mods(false, true, false)
            }
        );
        assert_eq!(
            parse("ctrl-b"),
            KeyChord {
                code: KeyCodeDto::Char('b'),
                mods: mods(false, true, false)
            }
        );
        assert_eq!(
            parse("C-B"),
            KeyChord {
                code: KeyCodeDto::Char('b'),
                mods: mods(false, true, false)
            }
        );
    }

    #[test]
    fn parses_modifier_combinations() {
        assert_eq!(
            parse("C-A-x"),
            KeyChord {
                code: KeyCodeDto::Char('x'),
                mods: mods(false, true, true)
            }
        );
        assert_eq!(
            parse("C-S-b"),
            KeyChord {
                code: KeyCodeDto::Char('b'),
                mods: mods(true, true, false)
            }
        );
        assert_eq!(
            parse("S-b"),
            KeyChord {
                code: KeyCodeDto::Char('B'),
                mods: mods(true, false, false)
            }
        );
        assert_eq!(
            parse("S-F2"),
            KeyChord {
                code: KeyCodeDto::F(2),
                mods: mods(true, false, false)
            }
        );
    }

    #[test]
    fn parses_named_keys_and_symbols() {
        assert_eq!(
            parse("C-Space"),
            KeyChord {
                code: KeyCodeDto::Char(' '),
                mods: mods(false, true, false)
            }
        );
        assert_eq!(
            parse("A-Enter"),
            KeyChord {
                code: KeyCodeDto::Enter,
                mods: mods(false, false, true)
            }
        );
        assert_eq!(
            parse("F2"),
            KeyChord {
                code: KeyCodeDto::F(2),
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("f12"),
            KeyChord {
                code: KeyCodeDto::F(12),
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("C-,"),
            KeyChord {
                code: KeyCodeDto::Char(','),
                mods: mods(false, true, false)
            }
        );
        assert_eq!(
            parse("C--"),
            KeyChord {
                code: KeyCodeDto::Char('-'),
                mods: mods(false, true, false)
            }
        );
        assert_eq!(
            parse("PageUp"),
            KeyChord {
                code: KeyCodeDto::PageUp,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("pagedown"),
            KeyChord {
                code: KeyCodeDto::PageDown,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Esc"),
            KeyChord {
                code: KeyCodeDto::Esc,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Backspace"),
            KeyChord {
                code: KeyCodeDto::Backspace,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Insert"),
            KeyChord {
                code: KeyCodeDto::Insert,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Delete"),
            KeyChord {
                code: KeyCodeDto::Delete,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Home"),
            KeyChord {
                code: KeyCodeDto::Home,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("End"),
            KeyChord {
                code: KeyCodeDto::End,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Tab"),
            KeyChord {
                code: KeyCodeDto::Tab,
                mods: Mods::default()
            }
        );
        assert_eq!(
            parse("Left"),
            KeyChord {
                code: KeyCodeDto::Left,
                mods: Mods::default()
            }
        );
    }

    #[test]
    fn rejects_invalid_chords() {
        for bad in [
            "", " ", "C-", "Ctrl-", "Z-x", "F0", "F13", "F100", "SpaceX", "C--x-y",
        ] {
            assert!(parse_chord(bad).is_none(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn trailing_characters_after_key_name_are_not_modifiers() {
        // "C--x-y": first "C" is a modifier, the remaining key token is "-x-y" (not a key).
        assert!(parse_chord("C--x-y").is_none());
    }

    #[test]
    fn matches_exact_chords() {
        let ctrl_b = parse("C-b");

        assert!(matches_chord(&parse("C-b"), &ctrl_b));
        assert!(matches_chord(&parse("Ctrl-B"), &ctrl_b));
        assert!(!matches_chord(&parse("C-a"), &ctrl_b));
        assert!(!matches_chord(&parse("b"), &ctrl_b));
        assert!(!matches_chord(&parse("C-A-b"), &ctrl_b));
        // With Ctrl held, Shift is ignored for character keys (see `matches_chord`).
        assert!(matches_chord(&parse("C-S-b"), &ctrl_b));
    }

    #[test]
    fn ctrl_and_alt_ignore_shift_for_character_keys() {
        let ctrl_b = parse("C-b");
        let pressed = KeyChord {
            code: KeyCodeDto::Char('B'),
            mods: mods(true, true, false),
        };

        assert!(matches_chord(&pressed, &ctrl_b));
        assert!(matches_chord(&parse("C-S-b"), &parse("C-B")));
        assert!(!matches_chord(&parse("C-A-b"), &ctrl_b));
    }

    #[test]
    fn shift_matters_without_ctrl_or_alt() {
        assert!(matches_chord(&parse("S-b"), &parse("S-b")));
        assert!(!matches_chord(&parse("b"), &parse("S-b")));
        assert!(!matches_chord(&parse("S-b"), &parse("b")));
        assert!(matches_chord(&parse("F2"), &parse("F2")));
        assert!(!matches_chord(&parse("S-F2"), &parse("F2")));
    }

    #[test]
    fn ctrl_space_does_not_match_plain_space() {
        assert!(matches_chord(&parse("C-Space"), &parse("C-Space")));
        assert!(!matches_chord(&parse("Space"), &parse("C-Space")));
        assert!(!matches_chord(&parse("C-@"), &parse("C-Space")));
    }

    #[test]
    fn prefix_display_formats_modifiers_nicely() {
        assert_eq!(prefix_display("C-b"), "Ctrl+b");
        assert_eq!(prefix_display("C-S-a"), "Ctrl+Shift+a");
        assert_eq!(prefix_display("A-Space"), "Alt+Space");
        assert_eq!(prefix_display("Ctrl-b"), "Ctrl+b");
        assert_eq!(prefix_display("  c-x  "), "Ctrl+x");
        assert_eq!(prefix_display("F2"), "F2");
        assert_eq!(prefix_display("C-,"), "Ctrl+,");
    }

    #[test]
    fn prefix_display_falls_back_to_raw_for_unrecognized_input() {
        assert_eq!(prefix_display(""), "");
        assert_eq!(prefix_display("   "), "");
        assert_eq!(prefix_display("bogus-"), "bogus-");
        assert_eq!(prefix_display("Z-x"), "Z-x");
        assert_eq!(prefix_display("C-"), "C-");
    }
}
