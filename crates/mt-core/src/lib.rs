//! Terminal model: PTY, VT parsing, grid, damage, command blocks, reflow, search.
//!
//! This crate has **no Apple dependencies** by design (spec §3), so its tests run
//! anywhere and run fast. The real `Term` lands at S4; what exists now is the seam it
//! will plug into.

pub mod screen;
pub mod source;

pub use screen::{Screen, ScreenMode, flags};
pub use source::{GridSource, SourceCell, StaticGrid};
