//! Prefix key state machine and the default prefix binding table.
//!
//! The prefix chord (by default `Ctrl+b`) is the only keyboard combination intercepted by the
//! application; every other key is forwarded to the focused pane. After the prefix, the next
//! key selects one of the actions below. Pressing the prefix twice sends it literally to the
//! focused pane; `Esc` cancels the pending prefix.

use crate::model::Dir;
use crate::protocol::{KeyChord, KeyCodeDto};

/// Action triggered by the key following the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixAction {
    NewTab,
    NewWorkspace,
    SplitRight,
    SplitDown,
    /// Make the focused pane floating, tile a floating pane back, or create a floating pane
    /// when no pane is focused.
    ToggleFloating,
    /// Minimize the focused floating pane, or restore it when it is already minimized; does
    /// nothing when the focused pane is tiled or there is no focused pane.
    ToggleFloatingMinimized,
    /// Toggle the transient workspace-filling zoom for the focused tiled pane.
    ToggleZoom,
    ClosePane,
    FocusDir(Dir),
    PrevTab,
    NextTab,
    /// Select a tab by zero-based index (`prefix 1` selects index 0).
    SelectTabIndex(usize),
    Detach,
    /// Open the settings screen.
    OpenSettings,
    /// Send the prefix chord literally to the terminal.
    Literal,
    Unknown,
}

/// Maps the key pressed after the prefix to an action.
///
/// Ctrl, Alt and Super are not allowed on the second key. Shift is ignored for character keys
/// (layouts need Shift to type `%`, `"`, ... and terminals report shifted letters in upper
/// case); for non-character keys Shift must not be held.
pub fn action_for(chord: &KeyChord) -> PrefixAction {
    if chord.mods.ctrl || chord.mods.alt || chord.mods.super_key {
        return PrefixAction::Unknown;
    }

    match &chord.code {
        KeyCodeDto::Char(c) => match c.to_ascii_lowercase() {
            'c' => PrefixAction::NewTab,
            'w' => PrefixAction::NewWorkspace,
            '%' => PrefixAction::SplitRight,
            '"' => PrefixAction::SplitDown,
            'f' => PrefixAction::ToggleFloating,
            'm' => PrefixAction::ToggleFloatingMinimized,
            'z' => PrefixAction::ToggleZoom,
            'x' => PrefixAction::ClosePane,
            '[' => PrefixAction::PrevTab,
            ']' => PrefixAction::NextTab,
            '1'..='9' => PrefixAction::SelectTabIndex(usize::from(*c as u8 - b'1')),
            'd' => PrefixAction::Detach,
            's' => PrefixAction::OpenSettings,
            _ => PrefixAction::Unknown,
        },
        KeyCodeDto::Left | KeyCodeDto::Right | KeyCodeDto::Up | KeyCodeDto::Down
            if !chord.mods.shift =>
        {
            match chord.code {
                KeyCodeDto::Left => PrefixAction::FocusDir(Dir::Left),
                KeyCodeDto::Right => PrefixAction::FocusDir(Dir::Right),
                KeyCodeDto::Up => PrefixAction::FocusDir(Dir::Up),
                KeyCodeDto::Down => PrefixAction::FocusDir(Dir::Down),
                _ => PrefixAction::Unknown,
            }
        }
        _ => PrefixAction::Unknown,
    }
}

/// Result of feeding one key press to the prefix state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixOutcome {
    /// No prefix pending: forward the key to the focused pane.
    ForwardToTerminal,
    /// The prefix key was pressed; the machine is now armed.
    PrefixPressed,
    /// The pending prefix was followed by a bound key.
    Action(PrefixAction),
    /// The prefix was pressed twice: send the prefix chord literally to the pane.
    Literal,
    /// The pending prefix was cancelled with `Esc` (consumed, not forwarded).
    Cancelled,
}

/// Two-state prefix machine: idle, or armed waiting for the command key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixMachine {
    pending: bool,
    prefix: KeyChord,
}

impl PrefixMachine {
    pub fn new(prefix: KeyChord) -> PrefixMachine {
        PrefixMachine {
            pending: false,
            prefix,
        }
    }

    /// Replaces the prefix chord (cancels a pending prefix).
    pub fn set_prefix(&mut self, prefix: KeyChord) {
        self.prefix = prefix;
        self.pending = false;
    }

    pub fn prefix(&self) -> &KeyChord {
        &self.prefix
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Disarms the machine without emitting any action.
    pub fn cancel(&mut self) {
        self.pending = false;
    }

    /// Feeds one key press (already filtered for key releases).
    pub fn on_key(&mut self, chord: &KeyChord) -> PrefixOutcome {
        if !self.pending {
            if crate::input::matches_chord(chord, &self.prefix) {
                self.pending = true;
                return PrefixOutcome::PrefixPressed;
            }
            return PrefixOutcome::ForwardToTerminal;
        }

        self.pending = false;
        if crate::input::matches_chord(chord, &self.prefix) {
            return PrefixOutcome::Literal;
        }
        if is_plain_escape(chord) {
            return PrefixOutcome::Cancelled;
        }
        PrefixOutcome::Action(action_for(chord))
    }
}

fn is_plain_escape(chord: &KeyChord) -> bool {
    chord.code == KeyCodeDto::Esc
        && !chord.mods.shift
        && !chord.mods.ctrl
        && !chord.mods.alt
        && !chord.mods.super_key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::parse_chord;
    use crate::protocol::Mods;

    fn chord(code: KeyCodeDto, shift: bool) -> KeyChord {
        KeyChord {
            code,
            mods: Mods {
                shift,
                ..Mods::default()
            },
        }
    }

    fn with_mods(code: KeyCodeDto, shift: bool, ctrl: bool, alt: bool, sup: bool) -> KeyChord {
        KeyChord {
            code,
            mods: Mods {
                shift,
                ctrl,
                alt,
                super_key: sup,
            },
        }
    }

    #[test]
    fn actions_cover_the_documented_bindings() {
        let cases: &[(KeyCodeDto, PrefixAction)] = &[
            (KeyCodeDto::Char('c'), PrefixAction::NewTab),
            (KeyCodeDto::Char('w'), PrefixAction::NewWorkspace),
            (KeyCodeDto::Char('%'), PrefixAction::SplitRight),
            (KeyCodeDto::Char('"'), PrefixAction::SplitDown),
            (KeyCodeDto::Char('f'), PrefixAction::ToggleFloating),
            (KeyCodeDto::Char('F'), PrefixAction::ToggleFloating),
            (KeyCodeDto::Char('m'), PrefixAction::ToggleFloatingMinimized),
            (KeyCodeDto::Char('M'), PrefixAction::ToggleFloatingMinimized),
            (KeyCodeDto::Char('z'), PrefixAction::ToggleZoom),
            (KeyCodeDto::Char('x'), PrefixAction::ClosePane),
            (KeyCodeDto::Left, PrefixAction::FocusDir(Dir::Left)),
            (KeyCodeDto::Right, PrefixAction::FocusDir(Dir::Right)),
            (KeyCodeDto::Up, PrefixAction::FocusDir(Dir::Up)),
            (KeyCodeDto::Down, PrefixAction::FocusDir(Dir::Down)),
            (KeyCodeDto::Char('['), PrefixAction::PrevTab),
            (KeyCodeDto::Char(']'), PrefixAction::NextTab),
            (KeyCodeDto::Char('1'), PrefixAction::SelectTabIndex(0)),
            (KeyCodeDto::Char('9'), PrefixAction::SelectTabIndex(8)),
            (KeyCodeDto::Char('d'), PrefixAction::Detach),
            (KeyCodeDto::Char('s'), PrefixAction::OpenSettings),
        ];
        for (code, expected) in cases {
            assert_eq!(
                action_for(&chord(code.clone(), false)),
                *expected,
                "{code:?}"
            );
        }
    }

    #[test]
    fn shift_is_ignored_for_character_keys() {
        assert_eq!(
            action_for(&chord(KeyCodeDto::Char('%'), true)),
            PrefixAction::SplitRight
        );
        assert_eq!(
            action_for(&chord(KeyCodeDto::Char('"'), true)),
            PrefixAction::SplitDown
        );
        assert_eq!(
            action_for(&chord(KeyCodeDto::Char('C'), true)),
            PrefixAction::NewTab
        );
        assert_eq!(
            action_for(&chord(KeyCodeDto::Char('D'), true)),
            PrefixAction::Detach
        );
    }

    #[test]
    fn modifiers_on_the_second_key_are_rejected() {
        for chord in [
            with_mods(KeyCodeDto::Char('c'), false, true, false, false),
            with_mods(KeyCodeDto::Char('c'), false, false, true, false),
            with_mods(KeyCodeDto::Char('c'), false, false, false, true),
            with_mods(KeyCodeDto::Char('m'), false, true, false, false),
            with_mods(KeyCodeDto::Char('m'), false, false, true, false),
            with_mods(KeyCodeDto::Char('m'), false, false, false, true),
        ] {
            assert_eq!(action_for(&chord), PrefixAction::Unknown);
        }
        // Shift+Arrow is not a focus movement.
        assert_eq!(
            action_for(&chord(KeyCodeDto::Left, true)),
            PrefixAction::Unknown
        );
        assert_eq!(
            action_for(&with_mods(KeyCodeDto::Left, false, true, false, false)),
            PrefixAction::Unknown
        );
    }

    #[test]
    fn unbound_keys_are_unknown() {
        for code in [
            KeyCodeDto::Char('0'),
            KeyCodeDto::Char('y'),
            KeyCodeDto::Esc,
            KeyCodeDto::Enter,
            KeyCodeDto::F(5),
            KeyCodeDto::Unknown,
        ] {
            assert_eq!(
                action_for(&chord(code.clone(), false)),
                PrefixAction::Unknown,
                "{code:?}"
            );
        }
    }

    #[test]
    fn machine_forwards_normal_keys() {
        let prefix = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(prefix.clone());
        let key = parse_chord("a").expect("chord");

        assert_eq!(machine.on_key(&key), PrefixOutcome::ForwardToTerminal);
        assert!(!machine.pending());
        assert_eq!(machine.prefix(), &prefix);
    }

    #[test]
    fn machine_arms_on_prefix_and_dispatches_action() {
        let prefix = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(prefix.clone());

        assert_eq!(machine.on_key(&prefix), PrefixOutcome::PrefixPressed);
        assert!(machine.pending());
        assert_eq!(
            machine.on_key(&parse_chord("%").expect("chord")),
            PrefixOutcome::Action(PrefixAction::SplitRight)
        );
        assert!(!machine.pending());

        // Without Ctrl is not the prefix.
        let plain_b = parse_chord("b").expect("chord");
        assert_eq!(machine.on_key(&plain_b), PrefixOutcome::ForwardToTerminal);
    }

    #[test]
    fn machine_prefix_twice_is_literal() {
        let prefix = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(prefix.clone());
        assert_eq!(machine.on_key(&prefix), PrefixOutcome::PrefixPressed);
        assert_eq!(machine.on_key(&prefix), PrefixOutcome::Literal);
        assert!(!machine.pending());
    }

    #[test]
    fn machine_escape_cancels() {
        let prefix = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(prefix.clone());
        let esc = chord(KeyCodeDto::Esc, false);

        assert_eq!(machine.on_key(&prefix), PrefixOutcome::PrefixPressed);
        assert_eq!(machine.on_key(&esc), PrefixOutcome::Cancelled);
        assert!(!machine.pending());

        // Shift+Esc is not the plain cancel key.
        assert_eq!(machine.on_key(&prefix), PrefixOutcome::PrefixPressed);
        assert_eq!(
            machine.on_key(&chord(KeyCodeDto::Esc, true)),
            PrefixOutcome::Action(PrefixAction::Unknown)
        );
    }

    #[test]
    fn machine_reports_unknown_actions_after_prefix() {
        let prefix = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(prefix.clone());
        assert_eq!(machine.on_key(&prefix), PrefixOutcome::PrefixPressed);
        assert_eq!(
            machine.on_key(&chord(KeyCodeDto::Char('y'), false)),
            PrefixOutcome::Action(PrefixAction::Unknown)
        );
        assert!(!machine.pending());
    }

    #[test]
    fn custom_prefix_and_reset() {
        let ctrl_a = parse_chord("C-a").expect("chord");
        let ctrl_b = parse_chord("C-b").expect("chord");
        let mut machine = PrefixMachine::new(ctrl_a.clone());
        assert_eq!(machine.on_key(&ctrl_b), PrefixOutcome::ForwardToTerminal);
        assert_eq!(machine.on_key(&ctrl_a), PrefixOutcome::PrefixPressed);

        // Changing the prefix cancels pending state.
        machine.set_prefix(ctrl_b.clone());
        assert!(!machine.pending());
        assert_eq!(machine.prefix(), &ctrl_b);

        assert_eq!(machine.on_key(&ctrl_b), PrefixOutcome::PrefixPressed);
        machine.cancel();
        assert!(!machine.pending());
        assert_eq!(machine.on_key(&ctrl_b), PrefixOutcome::PrefixPressed);
    }
}
