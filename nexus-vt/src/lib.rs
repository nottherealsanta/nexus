//! Headless terminal emulator for Nexus clients, wrapping `libghostty-vt`.
//!
//! This crate is the emulator only: it feeds VT bytes into Ghostty's terminal
//! core and extracts snapshots, selection, search and input encoding. It has no
//! transport, PTY ownership, Rune, or OpenCode dependencies.
//!
//! Ported from opencode-rune `crates/terminal` (MIT, commit `f52088d16`) and
//! Ghostty's `libghostty-vt` (MIT). See `NOTICE` for both licences.

#![allow(unsafe_code)]

pub mod core;
pub mod ffi;
mod ffi_fns;
mod find;
mod grapheme;
mod input;
mod marks;
mod render_extract;
mod selection;
pub mod theme;
pub mod types;

pub use core::VtCore;
pub use ffi::GhosttyKey;
pub use grapheme::Grapheme;
pub use marks::CommandMark;
pub use theme::{Rgb, TerminalTheme};
pub use types::{
    BgSpan, CellFlags, CursorShape, CursorSnapshot, FindHit, FindView, GridPoint, KeyAction,
    KeyInput, MouseBtn, MouseInput, MouseKind, RenderedCell, ScrollOp, ScrollbarSnapshot,
    SelectionOp, TerminalRow, TerminalSnapshot, UnderlineKind, VtEvent,
};

#[cfg(test)]
mod tests;
