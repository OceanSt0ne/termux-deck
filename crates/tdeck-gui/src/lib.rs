//! Native `imgui-rs` frontend for TermuxDeck.
//!
//! The UI itself is always compiled; the window backend is optional so that
//! `cargo build --release` works on a plain Termux without SDL2 installed.
//! Build with `--features sdl2` (after `pkg install sdl2`) for the real window.

#![forbid(unsafe_code)]
