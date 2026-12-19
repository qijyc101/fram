//! Conversion of crossterm mouse events into protocol [`MouseInput`] values and encoding of
//! those events for applications that enabled mouse reporting.

use crossterm::event::{
    KeyModifiers, MouseButton as CtButton, MouseEvent, MouseEventKind as CtKind,
};

use crate::protocol::{Mods, MouseButtonDto, MouseInput, MouseKindDto, MouseReporting, PaneModes};

const SGR_MOUSE_PREFIX: &[u8] = b"\x1b[<";
const X10_MOUSE_PREFIX: &[u8] = b"\x1b[M";
/// 1-based coordinate limit of the legacy X10 encoding (223 + 32 = 255).
const X10_COORD_LIMIT: u16 = 223;
/// 1-based coordinate limit of the UTF-8 (1005) encoding.
const UTF8_COORD_LIMIT: u16 = 2015;
/// X10 button code used for button releases.
const X10_RELEASE_CODE: u16 = 3;
/// Motion indicator added for drag and move events.
const MOTION_FLAG: u16 = 32;
/// Offset added to button codes in X10/UTF-8 encodings.
const BUTTON_OFFSET: u16 = 32;
const LEFT_BUTTON_CODE: u16 = 0;
const MIDDLE_BUTTON_CODE: u16 = 1;
const RIGHT_BUTTON_CODE: u16 = 2;
const WHEEL_UP_CODE: u16 = 64;
const WHEEL_DOWN_CODE: u16 = 65;
const WHEEL_LEFT_CODE: u16 = 66;
const WHEEL_RIGHT_CODE: u16 = 67;
const MOD_SHIFT: u16 = 4;
const MOD_ALT: u16 = 8;
const MOD_CTRL: u16 = 16;
const ARROW_UP: &[u8] = b"\x1b[A";
const ARROW_DOWN: &[u8] = b"\x1b[B";
const SS3_UP: &[u8] = b"\x1bOA";
const SS3_DOWN: &[u8] = b"\x1bOB";

fn button_code(button: MouseButtonDto) -> u16 {
    match button {
        MouseButtonDto::Left => LEFT_BUTTON_CODE,
        MouseButtonDto::Middle => MIDDLE_BUTTON_CODE,
        MouseButtonDto::Right => RIGHT_BUTTON_CODE,
    }
}

fn modifier_bits(mods: Mods) -> u16 {
    let mut bits = 0;
    if mods.shift {
        bits |= MOD_SHIFT;
    }
    if mods.alt {
        bits |= MOD_ALT;
    }
    if mods.ctrl {
        bits |= MOD_CTRL;
    }
    bits
}

/// Returns `true` when `kind` is reported under the given mouse reporting mode.
fn allowed_by_reporting(
    kind: MouseKindDto,
    button: Option<MouseButtonDto>,
    reporting: MouseReporting,
) -> bool {
    if reporting == MouseReporting::Off {
        return false;
    }
    match kind {
        MouseKindDto::Down | MouseKindDto::Up => button.is_some(),
        // A drag without a held button cannot be reported as a button drag and behaves like
        // motion, which requires the Motion mode.
        MouseKindDto::Drag => matches!(
            (reporting, button),
            (MouseReporting::Drag, Some(_)) | (MouseReporting::Motion, _)
        ),
        MouseKindDto::Move => reporting == MouseReporting::Motion,
        MouseKindDto::WheelUp
        | MouseKindDto::WheelDown
        | MouseKindDto::WheelLeft
        | MouseKindDto::WheelRight => true,
    }
}

/// Encodes a mouse event for the application inside a pane.
///
/// `local_col` and `local_row` are zero-based content-local cell coordinates. Encoding prefers
/// SGR (1006), then UTF-8 (1005), and falls back to legacy X10. Returns `None` when the pane has
/// mouse reporting disabled or the event is not reported in the active reporting mode.
pub fn encode_mouse(
    m: &MouseInput,
    local_col: u16,
    local_row: u16,
    modes: &PaneModes,
) -> Option<Vec<u8>> {
    if !allowed_by_reporting(m.kind, m.button, modes.mouse_reporting) {
        return None;
    }
    let mods = modifier_bits(m.mods);
    let (code, release) = match m.kind {
        MouseKindDto::Down => (button_code(m.button?), false),
        MouseKindDto::Up => (button_code(m.button?), true),
        MouseKindDto::Drag => {
            let base = match m.button {
                Some(button) => button_code(button),
                None => X10_RELEASE_CODE,
            };
            (base + MOTION_FLAG, false)
        }
        MouseKindDto::Move => (X10_RELEASE_CODE + MOTION_FLAG, false),
        MouseKindDto::WheelUp => (WHEEL_UP_CODE, false),
        MouseKindDto::WheelDown => (WHEEL_DOWN_CODE, false),
        MouseKindDto::WheelLeft => (WHEEL_LEFT_CODE, false),
        MouseKindDto::WheelRight => (WHEEL_RIGHT_CODE, false),
    };

    if modes.mouse_sgr {
        let cb = code + mods;
        let x = local_col.saturating_add(1);
        let y = local_row.saturating_add(1);
        let final_byte = if release { 'm' } else { 'M' };
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(SGR_MOUSE_PREFIX);
        out.extend_from_slice(format!("{cb};{x};{y}{final_byte}").as_bytes());
        return Some(out);
    }

    let x10_cb = if release { X10_RELEASE_CODE } else { code } + mods;
    let cb_byte = u8::try_from(x10_cb.saturating_add(BUTTON_OFFSET)).unwrap_or(u8::MAX);
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(X10_MOUSE_PREFIX);
    out.push(cb_byte);
    if modes.mouse_utf8 {
        let x = local_col
            .saturating_add(1)
            .min(UTF8_COORD_LIMIT)
            .saturating_add(BUTTON_OFFSET);
        let y = local_row
            .saturating_add(1)
            .min(UTF8_COORD_LIMIT)
            .saturating_add(BUTTON_OFFSET);
        let mut buf = [0u8; 4];
        let x_char = char::from_u32(u32::from(x)).unwrap_or(char::REPLACEMENT_CHARACTER);
        out.extend_from_slice(x_char.encode_utf8(&mut buf).as_bytes());
        let y_char = char::from_u32(u32::from(y)).unwrap_or(char::REPLACEMENT_CHARACTER);
        out.extend_from_slice(y_char.encode_utf8(&mut buf).as_bytes());
        return Some(out);
    }

    let x = u8::try_from(
        local_col
            .saturating_add(1)
            .min(X10_COORD_LIMIT)
            .saturating_add(BUTTON_OFFSET),
    )
    .unwrap_or(u8::MAX);
    let y = u8::try_from(
        local_row
            .saturating_add(1)
            .min(X10_COORD_LIMIT)
            .saturating_add(BUTTON_OFFSET),
    )
    .unwrap_or(u8::MAX);
    out.push(x);
    out.push(y);
    Some(out)
}

/// Arrow-key bytes used for alternate-screen scrolling (`count` presses).
pub fn wheel_arrow_bytes(scroll_up: bool, count: u16, app_cursor: bool) -> Vec<u8> {
    let sequence: &[u8] = match (scroll_up, app_cursor) {
        (true, false) => ARROW_UP,
        (false, false) => ARROW_DOWN,
        (true, true) => SS3_UP,
        (false, true) => SS3_DOWN,
    };
    let mut out = Vec::with_capacity(sequence.len().saturating_mul(usize::from(count)));
    for _ in 0..count {
        out.extend_from_slice(sequence);
    }
    out
}

fn map_button(button: CtButton) -> MouseButtonDto {
    match button {
        CtButton::Left => MouseButtonDto::Left,
        CtButton::Right => MouseButtonDto::Right,
        CtButton::Middle => MouseButtonDto::Middle,
    }
}

/// Converts a crossterm mouse event into the wire representation.
pub fn mouse_event_to_input(event: &MouseEvent) -> MouseInput {
    let (kind, button) = match event.kind {
        CtKind::Down(button) => (MouseKindDto::Down, Some(map_button(button))),
        CtKind::Up(button) => (MouseKindDto::Up, Some(map_button(button))),
        CtKind::Drag(button) => (MouseKindDto::Drag, Some(map_button(button))),
        CtKind::Moved => (MouseKindDto::Move, None),
        CtKind::ScrollUp => (MouseKindDto::WheelUp, None),
        CtKind::ScrollDown => (MouseKindDto::WheelDown, None),
        CtKind::ScrollLeft => (MouseKindDto::WheelLeft, None),
        CtKind::ScrollRight => (MouseKindDto::WheelRight, None),
    };
    let mods = Mods {
        shift: event.modifiers.contains(KeyModifiers::SHIFT),
        ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
        alt: event.modifiers.contains(KeyModifiers::ALT),
        super_key: event.modifiers.contains(KeyModifiers::SUPER),
    };
    MouseInput {
        kind,
        button,
        col: event.column,
        row: event.row,
        mods,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: CtKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    #[test]
    fn maps_every_mouse_kind() {
        let cases: &[(CtKind, MouseKindDto, Option<MouseButtonDto>)] = &[
            (
                CtKind::Down(CtButton::Left),
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
            ),
            (
                CtKind::Down(CtButton::Right),
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
            ),
            (
                CtKind::Down(CtButton::Middle),
                MouseKindDto::Down,
                Some(MouseButtonDto::Middle),
            ),
            (
                CtKind::Up(CtButton::Left),
                MouseKindDto::Up,
                Some(MouseButtonDto::Left),
            ),
            (
                CtKind::Up(CtButton::Right),
                MouseKindDto::Up,
                Some(MouseButtonDto::Right),
            ),
            (
                CtKind::Up(CtButton::Middle),
                MouseKindDto::Up,
                Some(MouseButtonDto::Middle),
            ),
            (
                CtKind::Drag(CtButton::Left),
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
            ),
            (
                CtKind::Drag(CtButton::Middle),
                MouseKindDto::Drag,
                Some(MouseButtonDto::Middle),
            ),
            (CtKind::Moved, MouseKindDto::Move, None),
            (CtKind::ScrollUp, MouseKindDto::WheelUp, None),
            (CtKind::ScrollDown, MouseKindDto::WheelDown, None),
            (CtKind::ScrollLeft, MouseKindDto::WheelLeft, None),
            (CtKind::ScrollRight, MouseKindDto::WheelRight, None),
        ];
        for (kind, expected_kind, expected_button) in cases {
            let input = mouse_event_to_input(&event(*kind, 7, 9, KeyModifiers::NONE));
            assert_eq!(input.kind, *expected_kind, "{kind:?}");
            assert_eq!(input.button, *expected_button, "{kind:?}");
            assert_eq!((input.col, input.row), (7, 9));
            assert_eq!(input.mods, Mods::default());
        }
    }

    #[test]
    fn maps_modifiers() {
        let input = mouse_event_to_input(&event(
            CtKind::Down(CtButton::Left),
            1,
            2,
            KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
        ));
        assert_eq!(
            input.mods,
            Mods {
                shift: true,
                ctrl: true,
                alt: true,
                super_key: true,
            }
        );

        let alt_only = mouse_event_to_input(&event(CtKind::ScrollUp, 0, 0, KeyModifiers::ALT));
        assert_eq!(
            alt_only.mods,
            Mods {
                alt: true,
                ..Mods::default()
            }
        );
    }

    fn modes(reporting: MouseReporting, sgr: bool, utf8: bool) -> PaneModes {
        PaneModes {
            mouse_reporting: reporting,
            mouse_sgr: sgr,
            mouse_utf8: utf8,
            ..PaneModes::default()
        }
    }

    fn input(kind: MouseKindDto, button: Option<MouseButtonDto>, mods: Mods) -> MouseInput {
        MouseInput {
            kind,
            button,
            col: 0,
            row: 0,
            mods,
        }
    }

    fn encode(
        kind: MouseKindDto,
        button: Option<MouseButtonDto>,
        col: u16,
        row: u16,
        pane_modes: &PaneModes,
    ) -> Option<Vec<u8>> {
        encode_mouse(&input(kind, button, Mods::default()), col, row, pane_modes)
    }

    type MouseCase = (
        MouseKindDto,
        Option<MouseButtonDto>,
        u16,
        u16,
        &'static [u8],
    );

    #[test]
    fn sgr_encoding_covers_buttons_motion_and_wheel() {
        let m = modes(MouseReporting::Motion, true, false);
        let cases: &[MouseCase] = &[
            (
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                0,
                0,
                b"\x1b[<0;1;1M",
            ),
            (
                MouseKindDto::Up,
                Some(MouseButtonDto::Left),
                4,
                2,
                b"\x1b[<0;5;3m",
            ),
            (
                MouseKindDto::Down,
                Some(MouseButtonDto::Middle),
                1,
                1,
                b"\x1b[<1;2;2M",
            ),
            (
                MouseKindDto::Up,
                Some(MouseButtonDto::Middle),
                1,
                1,
                b"\x1b[<1;2;2m",
            ),
            (
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                2,
                3,
                b"\x1b[<2;3;4M",
            ),
            (
                MouseKindDto::Up,
                Some(MouseButtonDto::Right),
                2,
                3,
                b"\x1b[<2;3;4m",
            ),
            (
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                2,
                3,
                b"\x1b[<32;3;4M",
            ),
            (
                MouseKindDto::Drag,
                Some(MouseButtonDto::Middle),
                2,
                3,
                b"\x1b[<33;3;4M",
            ),
            (
                MouseKindDto::Drag,
                Some(MouseButtonDto::Right),
                2,
                3,
                b"\x1b[<34;3;4M",
            ),
            (MouseKindDto::Move, None, 1, 1, b"\x1b[<35;2;2M"),
            (MouseKindDto::WheelUp, None, 5, 6, b"\x1b[<64;6;7M"),
            (MouseKindDto::WheelDown, None, 5, 6, b"\x1b[<65;6;7M"),
            (MouseKindDto::WheelLeft, None, 5, 6, b"\x1b[<66;6;7M"),
            (MouseKindDto::WheelRight, None, 5, 6, b"\x1b[<67;6;7M"),
        ];
        for (kind, button, col, row, expected) in cases {
            assert_eq!(
                encode(*kind, *button, *col, *row, &m),
                Some(expected.to_vec()),
                "{kind:?} {button:?}"
            );
        }
    }

    #[test]
    fn modifiers_are_added_to_button_and_wheel_codes() {
        let m = modes(MouseReporting::Motion, true, false);
        let down = |mods: Mods| {
            encode_mouse(
                &input(MouseKindDto::Down, Some(MouseButtonDto::Left), mods),
                0,
                0,
                &m,
            )
        };
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let super_only = Mods {
            super_key: true,
            ..Mods::default()
        };
        assert_eq!(down(shift), Some(b"\x1b[<4;1;1M".to_vec()));
        assert_eq!(down(alt), Some(b"\x1b[<8;1;1M".to_vec()));
        assert_eq!(down(ctrl), Some(b"\x1b[<16;1;1M".to_vec()));
        assert_eq!(
            down(Mods {
                shift: true,
                alt: true,
                ctrl: true,
                super_key: true,
            }),
            Some(b"\x1b[<28;1;1M".to_vec()),
            "super is ignored"
        );
        assert_eq!(down(super_only), Some(b"\x1b[<0;1;1M".to_vec()));
        let wheel = encode_mouse(
            &input(
                MouseKindDto::WheelUp,
                None,
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Mods::default()
                },
            ),
            1,
            1,
            &m,
        );
        assert_eq!(wheel, Some(b"\x1b[<84;2;2M".to_vec()));
    }

    #[test]
    fn legacy_x10_encoding_uses_release_code_and_caps_coordinates() {
        let m = modes(MouseReporting::Click, false, false);
        assert_eq!(
            encode(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0, &m),
            Some(vec![0x1b, b'[', b'M', 32, 33, 33])
        );
        assert_eq!(
            encode(MouseKindDto::Down, Some(MouseButtonDto::Right), 1, 2, &m),
            Some(vec![0x1b, b'[', b'M', 34, 34, 35])
        );
        // X10 releases always report button 3 regardless of the released button.
        for button in [
            MouseButtonDto::Left,
            MouseButtonDto::Middle,
            MouseButtonDto::Right,
        ] {
            assert_eq!(
                encode(MouseKindDto::Up, Some(button), 0, 0, &m),
                Some(vec![0x1b, b'[', b'M', 35, 33, 33]),
                "{button:?}"
            );
        }
        // Coordinates are capped at 223 (+32 = 255).
        assert_eq!(
            encode(MouseKindDto::WheelDown, None, 500, 500, &m),
            Some(vec![0x1b, b'[', b'M', 97, 255, 255])
        );
        // Modifiers are added to the X10 code, including on release.
        let shifted_up = encode_mouse(
            &input(
                MouseKindDto::Up,
                Some(MouseButtonDto::Left),
                Mods {
                    shift: true,
                    ..Mods::default()
                },
            ),
            0,
            0,
            &m,
        );
        assert_eq!(shifted_up, Some(vec![0x1b, b'[', b'M', 39, 33, 33]));
    }

    #[test]
    fn utf8_encoding_uses_utf8_codepoints() {
        let m = modes(MouseReporting::Drag, false, true);
        let utf8 = |code: u32| {
            let mut buf = [0u8; 4];
            char::from_u32(code)
                .expect("valid codepoint")
                .encode_utf8(&mut buf)
                .as_bytes()
                .to_vec()
        };

        // (0,0) -> 1-based (1,1) -> codepoints 33, 33.
        let mut expected = vec![0x1b, b'[', b'M', 32];
        expected.extend_from_slice(&utf8(33));
        expected.extend_from_slice(&utf8(33));
        assert_eq!(
            encode(MouseKindDto::Down, Some(MouseButtonDto::Left), 0, 0, &m),
            Some(expected)
        );

        // Drag at (299, 1) -> 1-based (300, 2) -> codepoints 332, 34 (two-byte UTF-8 for 332).
        let mut expected = vec![0x1b, b'[', b'M', 32 + 32];
        expected.extend_from_slice(&utf8(332));
        expected.extend_from_slice(&utf8(34));
        assert_eq!(
            encode(MouseKindDto::Drag, Some(MouseButtonDto::Left), 299, 1, &m),
            Some(expected)
        );

        // Release uses the X10 release code (3 + 32 = 35) and SGR is not used.
        let mut expected = vec![0x1b, b'[', b'M', 35];
        expected.extend_from_slice(&utf8(33));
        expected.extend_from_slice(&utf8(33));
        assert_eq!(
            encode(MouseKindDto::Up, Some(MouseButtonDto::Right), 0, 0, &m),
            Some(expected)
        );

        // SGR takes priority over UTF-8 when both are enabled.
        let sgr_and_utf8 = modes(MouseReporting::Click, true, true);
        assert_eq!(
            encode(
                MouseKindDto::Down,
                Some(MouseButtonDto::Left),
                0,
                0,
                &sgr_and_utf8
            ),
            Some(b"\x1b[<0;1;1M".to_vec())
        );
    }

    #[test]
    fn events_are_filtered_by_reporting_mode() {
        let all = [
            (MouseKindDto::Down, Some(MouseButtonDto::Left)),
            (MouseKindDto::Up, Some(MouseButtonDto::Left)),
            (MouseKindDto::Down, Some(MouseButtonDto::Right)),
            (MouseKindDto::Down, Some(MouseButtonDto::Middle)),
            (MouseKindDto::Drag, Some(MouseButtonDto::Left)),
            (MouseKindDto::Move, None),
            (MouseKindDto::WheelUp, None),
            (MouseKindDto::WheelDown, None),
            (MouseKindDto::WheelLeft, None),
            (MouseKindDto::WheelRight, None),
        ];
        for (kind, button) in all {
            assert_eq!(
                encode(kind, button, 1, 1, &modes(MouseReporting::Off, true, false)),
                None,
                "off must drop {kind:?}"
            );
        }

        let click = modes(MouseReporting::Click, true, false);
        assert!(encode(MouseKindDto::Drag, Some(MouseButtonDto::Left), 0, 0, &click).is_none());
        assert!(encode(MouseKindDto::Move, None, 0, 0, &click).is_none());
        assert!(encode(MouseKindDto::WheelUp, None, 0, 0, &click).is_some());
        assert!(
            encode(
                MouseKindDto::Down,
                Some(MouseButtonDto::Right),
                0,
                0,
                &click
            )
            .is_some()
        );
        assert!(encode(MouseKindDto::Up, Some(MouseButtonDto::Middle), 0, 0, &click).is_some());

        let drag = modes(MouseReporting::Drag, true, false);
        assert!(encode(MouseKindDto::Drag, Some(MouseButtonDto::Right), 0, 0, &drag).is_some());
        assert!(encode(MouseKindDto::Move, None, 0, 0, &drag).is_none());
        assert!(encode(MouseKindDto::WheelDown, None, 0, 0, &drag).is_some());
        // A drag without a button behaves like motion and is only reported in Motion mode.
        assert!(encode(MouseKindDto::Drag, None, 0, 0, &drag).is_none());
        assert!(encode(MouseKindDto::Down, None, 0, 0, &drag).is_none());

        let motion = modes(MouseReporting::Motion, true, false);
        assert_eq!(
            encode(MouseKindDto::Move, None, 0, 0, &motion),
            Some(b"\x1b[<35;1;1M".to_vec())
        );
        assert_eq!(
            encode(MouseKindDto::Drag, None, 0, 0, &motion),
            Some(b"\x1b[<35;1;1M".to_vec())
        );
        // Filtering also applies before the encoding choice (X10 stays filtered too).
        let x10_drag = modes(MouseReporting::Drag, false, false);
        assert!(encode(MouseKindDto::Move, None, 0, 0, &x10_drag).is_none());
        assert!(
            encode(
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left),
                0,
                0,
                &x10_drag
            )
            .is_some()
        );
    }

    #[test]
    fn sgr_encoding_does_not_overflow_on_extreme_coordinates() {
        let m = modes(MouseReporting::Click, true, false);
        let encoded = encode(
            MouseKindDto::Down,
            Some(MouseButtonDto::Left),
            u16::MAX,
            u16::MAX,
            &m,
        )
        .expect("encoded");
        assert_eq!(encoded, b"\x1b[<0;65535;65535M".to_vec());
    }

    #[test]
    fn wheel_arrow_bytes_cover_both_cursor_modes() {
        assert_eq!(wheel_arrow_bytes(true, 1, false), b"\x1b[A".to_vec());
        assert_eq!(wheel_arrow_bytes(false, 1, false), b"\x1b[B".to_vec());
        assert_eq!(
            wheel_arrow_bytes(true, 3, false),
            b"\x1b[A\x1b[A\x1b[A".to_vec()
        );
        assert_eq!(
            wheel_arrow_bytes(false, 3, false),
            b"\x1b[B\x1b[B\x1b[B".to_vec()
        );
        assert_eq!(wheel_arrow_bytes(true, 1, true), b"\x1bOA".to_vec());
        assert_eq!(wheel_arrow_bytes(false, 1, true), b"\x1bOB".to_vec());
        assert_eq!(
            wheel_arrow_bytes(true, 3, true),
            b"\x1bOA\x1bOA\x1bOA".to_vec()
        );
        assert_eq!(
            wheel_arrow_bytes(false, 3, true),
            b"\x1bOB\x1bOB\x1bOB".to_vec()
        );
        assert!(wheel_arrow_bytes(true, 0, false).is_empty());
    }
}
