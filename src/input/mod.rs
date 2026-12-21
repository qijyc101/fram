//! Input handling: key chords, chord matching, xterm key encoding, the prefix state machine
//! and mouse routing.

pub mod chord;
pub mod keys;
pub mod mouse;
pub mod prefix;
pub mod route;

pub use chord::{matches_chord, parse_chord, prefix_display};
pub use keys::{
    cyrillic_to_latin_key, encode_key, encode_key_for_pane, encode_key_with_kitty,
    key_event_to_chord, translate_hotkey_chord,
};
pub use mouse::{encode_mouse, mouse_event_to_input, wheel_arrow_bytes};
pub use prefix::{PrefixAction, PrefixMachine, PrefixOutcome, action_for};
pub use route::{Route, route_mouse};
