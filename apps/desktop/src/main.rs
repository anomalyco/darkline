//! The desktop reader: a thin binary entry point over `reader-desktop`'s library.
//!
//! The app itself (its state, view and Rune wiring) is in lib.rs, so tear's native host can drive
//! the very same `App` through Rune's headless runtime.
// A Windows GUI program, so opening the app shows no console window (the CLI is the console one).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "alloc-stats")]
#[global_allocator]
static COUNTING: reader_core::memtag::Counting = reader_core::memtag::Counting;

fn main() {
    reader_desktop::run();
}
