//! `⌘,` — the settings screen on AppKit (`SETTINGS.md`).
//!
//! An `NSScrollView` over a flipped document. The framework owns the scrolling, the
//! clipping and the reflow on resize; what this module owns is the layout arithmetic and
//! five controls that have no themeable native equivalent.

pub(crate) mod palette;
