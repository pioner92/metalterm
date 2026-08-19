
//!
//! The shared drawing kit and the chrome drawn with it: the input dock, the status bar,
//! the exit footer, and the braille ring `detect` puts over a program's own spinner.
//!
//! The catalogue of 31 output primitives this module was built for went on 2026-08-19 —
//! nothing could place one but a palette row that drew an invented sample. The plan it
//! came from, `docs/superpowers/plans/2026-08-09-output-elements.md`, describes work that
//! is no longer here.
pub mod activity;
pub mod place;
pub mod dock;
pub mod exit_footer;
pub mod kit;
pub mod statusbar;
