//! Rust core for the Flutter mobile app: a whole dexd on the phone (`docs/spec/09-phone-swaps.md`).
//!
//! Private keys, signing and swap state live here and nowhere else. No gateway or other server is asked for anything.

pub mod api;
pub mod chains;
pub mod ffi;
pub mod outbox;
pub mod peers;
pub mod swaps;
