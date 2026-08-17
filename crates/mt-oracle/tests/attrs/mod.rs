//! **The attribute readers, shared by `tests/oracle.rs` and `tests/semantics.rs`.**
//!
//! Backlog row **R4-02**: `semantics.rs`'s readers return text, the attribute machinery lives
//! in `oracle.rs`, and group G is fifteen rows of rendition. The row names the failure mode it
//! exists to prevent — *"two copies of a reader drift, and a drifted reader is a false
//! witness"* — so the readers move here rather than being copied.
//!
//! **What is deliberately *not* here: geometry and constructors.** `SWEEP_ROWS` is 8 in
//! `oracle.rs` and 6 in `semantics.rs`, and the two files build wezterm differently on
//! purpose — `oracle.rs`'s `wez_term` injects `?7h` as an equaliser, `semantics.rs`'s
//! `wez_term_raw` does not, because half of what that file measures has autowrap as its
//! variable. Every function below takes a terminal (or a cell) that the caller built, so
//! neither choice can leak into the other file. Each file keeps its own grid walker.
//!
//! `Attrs`' doc comment below is moved **verbatim** from `oracle.rs`. It is the recorded
//! rationale for every axis this struct leaves out, and session R4a's group-G verdicts are
//! built directly on top of those exclusions.
//!
//! A file in `tests/` **subdirectory** is not a test target of its own — cargo auto-discovers
//! `tests/*.rs` and `tests/*/main.rs` — so this compiles only into the two binaries that
//! declare `mod attrs;`.

use mt_core::{GridSource, Term};
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::pos::{Column, Line};
use rio_vt::event::VoidListener;

/// The attribute axes all three engines store **as flags**, and deliberately nothing else.
///
/// Colour is absent on purpose, and so is SGR 7. `mt-core` resolves both at write time: a
/// cell holds `fg: u32`/`bg: u32` already looked up through the active theme
/// (`SourceCell`), and SGR 7 is applied by swapping those two as the cell is written
/// (`term.rs`, "Set by SGR 7; swaps fg and bg at write time"). rio and wezterm store the
/// instruction instead — a logical `AnsiColor`/`ColorAttribute` plus an INVERSE/reverse bit
/// — and resolve it at draw time against their own palettes.
///
/// So a colour comparison across the three would measure whose default palette is whose,
/// not whose engine is right, and an inverse comparison would report `false` from us
/// against `true` from both witnesses on every SGR 7 cell while all three agree about what
/// the cell actually looks like. Both are recorded in `oracle-divergences.md` as
/// differences in kind. The six axes below are palette-independent and mean the same thing
/// in all three engines.
///
/// Two more are left out because a witness cannot represent them: rio's `StyleFlags` has no
/// overline bit (SGR 53) and no blink bit (SGR 5), where `mt-core` carries both and wezterm
/// exposes `overline()`/`blink()`. Including them would manufacture a permanent one-sided
/// divergence that says nothing after the first time it is seen.
///
/// **Session R4a's addition, because the paragraph above is now load-bearing for a verdict.**
/// Those exclusions are correct as engineering and they are the reason eight of group G's
/// fifteen rows are reached by no comparison in this repository: G7 blink and G11 overline
/// (excluded above by name), G8 inverse (SGR 7, excluded above by name), and G13/G14/G15/G16
/// plus G19's background claim (colour, excluded above). `Attrs` is not widened to fix that —
/// widening it would reintroduce exactly the palette artifact and the permanent one-sided
/// divergence this comment records. R4a's probes measure those axes **aimed and cell-local**
/// instead, in `semantics.rs`, where a comparison can be built that is palette-independent
/// per row rather than per grid.
#[derive(PartialEq, Eq, Debug, Clone, Copy, Default)]
pub struct Attrs {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub hidden: bool,
}

pub fn our_attrs(term: &Term, col: u16, row: u16) -> Attrs {
    use mt_core::screen::{ext_flags, flags};
    let Some(cell) = term.cell(col, row) else {
        return Attrs::default();
    };
    Attrs {
        bold: cell.flags & flags::BOLD != 0,
        dim: cell.flags & flags::DIM != 0,
        italic: cell.flags & flags::ITALIC != 0,
        underline: cell.flags & flags::UNDERLINE != 0,
        strike: cell.flags & flags::STRIKE != 0,
        hidden: cell.ext & ext_flags::HIDDEN != 0,
    }
}

pub fn rio_attrs(term: &Crosswords<VoidListener>, col: usize, row: usize) -> Attrs {
    use rio_vt::crosswords::style::StyleFlags;
    let square = term.grid[Line(row as i32)][Column(col)];
    let styles = term.grid.style_set.styles();
    let Some(style) = styles.get(square.style_id() as usize) else {
        return Attrs::default();
    };
    Attrs {
        bold: style.flags.contains(StyleFlags::BOLD),
        dim: style.flags.contains(StyleFlags::DIM),
        italic: style.flags.contains(StyleFlags::ITALIC),
        underline: style.flags.intersects(StyleFlags::ALL_UNDERLINES),
        strike: style.flags.contains(StyleFlags::STRIKEOUT),
        hidden: style.flags.contains(StyleFlags::HIDDEN),
    }
}

pub fn wez_attrs(cell: &wezterm_term::Cell) -> Attrs {
    use wezterm_term::{Intensity, Underline};
    let a = cell.attrs();
    Attrs {
        bold: a.intensity() == Intensity::Bold,
        dim: a.intensity() == Intensity::Half,
        italic: a.italic(),
        underline: a.underline() != Underline::None,
        strike: a.strikethrough(),
        hidden: a.invisible(),
    }
}
