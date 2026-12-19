//! Input handling: key chords, chord matching and xterm key encoding.

pub mod chord;
pub mod keys;

pub use chord::{matches_chord, parse_chord};
pub use keys::{encode_key, key_event_to_chord};
