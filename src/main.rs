//! `fram` executable entry point. All logic lives in the library crate (`fram`).

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

fn main() {
    std::process::exit(fram::cli::run());
}
