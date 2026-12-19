//! Conversion of crossterm mouse events into protocol [`MouseInput`] values.

use crossterm::event::{
    KeyModifiers, MouseButton as CtButton, MouseEvent, MouseEventKind as CtKind,
};

use crate::protocol::{Mods, MouseButtonDto, MouseInput, MouseKindDto};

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
}
