//! fram — a cross-platform (macOS + Windows) terminal multiplexer.
//!
//! The crate is split into a small set of shared modules (model, protocol, input, terminal
//! emulation, server, client) and a thin platform adapter layer in [`platform`]. Everything that
//! is OS specific lives in `platform::unix` or `platform::windows`.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod cli;
pub mod client;
pub mod config;
pub mod i18n;
pub mod input;
pub mod layout;
mod logging;
pub mod model;
pub mod paths;
pub mod platform;
pub mod protocol;
pub mod server;
pub mod terminal;
pub mod theme;

/// Crate version, taken from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
