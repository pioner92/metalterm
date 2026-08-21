//! **Pass 2 — semantic correctness.** Differential probes for behaviours Pass 1 recorded as
//! implemented (`MT = YES` or `PARTIAL`) but never put under a runtime witness.
//!
//! Pass 1 answered "what appears to be implemented?" by reading dispatch surfaces. This file
//! answers a different question — *can the behaviour be proved correct?* — and the only
//! admissible evidence is observable terminal state after the same bytes, on more than one
//! engine.
//!
//! Three rules this file is built to obey, each from `audit/METHOD.md`:
//!
//! 1. **§6 — every new reader needs a positive control.** A comparison function stuck at
//!    "agree" is indistinguishable from agreement. Every reader below has a case where the
//!    engines genuinely differ, and that case is a `#[test]`, not a comment.
//! 2. **§6 — the oracle's silence is evidence only inside its alphabet.** Where an engine
//!    cannot observe a behaviour (rio and alacritty encode no input at all), it is not
//!    counted as a witness. That is recorded, not papered over.
//! 3. **§10 — an item without a command and its output is unverified.** Every verdict in
//!    `audit-correctness/passes/SEMANTIC-CORRECTNESS.md` traces to a test here.
//!
//! Nothing in this file changes production semantics: it constructs terminals, feeds bytes
//! and reads state back. The helper block is copied from `tests/oracle.rs` rather than
//! shared — a separate test binary cannot import it, and restructuring 3901 lines mid-audit
//! would put the existing evidence at risk.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use mt_core::screen::DEFAULT_SCROLLBACK_LIMIT;
use mt_core::{GridSource, Term};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::grid::Dimensions;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::event::{EventListener, RioEvent, VoidListener, WindowId};
use rio_vt::performer::handler::Processor;
use wezterm_term::{Terminal, TerminalConfiguration, TerminalSize};

// ============================================================ harness ===
// Copied from `tests/oracle.rs`; see the doc comments there for why each one is shaped the
// way it is. Behaviour must stay identical, or the two files would be measuring different
// terminals and their verdicts could not be read together.

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows + DEFAULT_SCROLLBACK_LIMIT
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug)]
struct OracleConfig;

impl TerminalConfiguration for OracleConfig {
    fn scrollback_size(&self) -> usize {
        DEFAULT_SCROLLBACK_LIMIT
    }
    fn color_palette(&self) -> wezterm_term::color::ColorPalette {
        wezterm_term::color::ColorPalette::default()
    }
}

/// A cell's full text: base character plus combining marks. A blank base folds to a space so
/// the three engines spell an untouched cell the same way.
fn ours(term: &Term, col: u16, row: u16) -> String {
    let mut out = String::new();
    match term.cell(col, row) {
        Some(cell) if cell.ch != '\0' => {
            out.push(cell.ch);
            out.extend(cell.marks.into_iter().filter(|&m| m != '\0'));
        }
        _ => out.push(' '),
    }
    out
}

fn rio_cell(term: &Crosswords<VoidListener>, col: usize, row: i32) -> String {
    let mut chars = term.grid.cell_text(Pos::new(Line(row), Column(col)));
    let mut out = String::new();
    match chars.next() {
        Some(c) if c != '\0' => out.push(c),
        _ => out.push(' '),
    }
    out.extend(chars);
    out
}

/// Our grid as one string per row — the shape every comparison below reads.
fn our_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    our_rows_of(&term, cols, rows)
}

fn our_rows_of(term: &Term, cols: u16, rows: u16) -> Vec<String> {
    (0..rows)
        .map(|row| (0..cols).map(|col| ours(term, col, row)).collect())
        .collect()
}

fn rio_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = rio_term(cols, rows);
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    rio_rows_of(&term, cols, rows)
}

fn rio_term(cols: u16, rows: u16) -> Crosswords<VoidListener> {
    Crosswords::new(
        Size {
            cols: cols as usize,
            rows: rows as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    )
}

fn rio_rows_of(term: &Crosswords<VoidListener>, cols: u16, rows: u16) -> Vec<String> {
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| rio_cell(term, col as usize, i32::from(row)))
                .collect()
        })
        .collect()
}

/// The bare wezterm constructor — **no `?7h` equaliser**. Every probe here builds through
/// this one rather than `oracle.rs`'s `wez_term`, because half of what this file measures
/// (editing at the last column, HT under a deferred wrap, alt-screen resize) has autowrap as
/// its variable, and injecting the mode first would make the harness's own byte the answer.
fn wez_term_raw(cols: u16, rows: u16, writer: Box<dyn std::io::Write + Send>) -> Terminal {
    Terminal::new(
        TerminalSize {
            rows: rows as usize,
            cols: cols as usize,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        },
        Arc::new(OracleConfig),
        "metalterm-oracle",
        "0",
        writer,
    )
}

fn wez_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    wez_rows_of(&mut term, cols, rows)
}

fn wez_rows_of(term: &mut Terminal, cols: u16, rows: u16) -> Vec<String> {
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
                    Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                    _ => " ".to_string(),
                })
                .collect()
        })
        .collect()
}

// --------------------------------------------------- the third lineage ---
// `oracle.rs` reaches for `qwertty-term-vt` only to break a tie, and this file needs it far
// more often. The reason is structural and it is the whole point of group A: **`mt-core` and
// `rio` are not independent witnesses of parser behaviour.** `mt-core` pins `vte` 0.14,
// `alacritty_terminal` 0.26 pins `vte` 0.15, and rio carries alacritty's architecture — the
// C1 ground-dispatch branch this file measures is byte-identical at `src/lib.rs:633` in both
// vte versions. Where the question is "what does the parser do", rio agreeing with us is the
// same engine agreeing with itself.
//
// `qwertty-term-vt` is a port of ghostty's terminal core: a third architecture with a parser
// of its own, and neither vte's nor wezterm's relative.

fn qw_stream(
    cols: u16,
    rows: u16,
) -> qwertty_term_vt::stream::Stream<qwertty_term_vt::stream::TerminalHandler> {
    qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
        qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
            cols: cols as _,
            rows: rows as _,
            ..Default::default()
        }),
    ))
}

/// qwertty's visible screen, one string per row.
///
/// Read through the engine's own `dump_string`, which trims trailing blanks and drops
/// blank rows at the end, so every row here is compared **trimmed** — see `trimmed`.
fn qw_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut stream = qw_stream(cols, rows);
    stream.feed(bytes);
    qw_rows_of(&stream.handler.terminal, rows)
}

fn qw_rows_of(term: &qwertty_term_vt::terminal::Terminal, rows: u16) -> Vec<String> {
    // `Tag::Active`, **not** `Tag::Screen`. In this engine's ghostty lineage `Screen` spans
    // history *and* the active page, so after anything scrolls the first rows of that dump
    // are scrollback and `resize` below keeps precisely those — the reader answers with the
    // oldest lines in the buffer and calls them the screen. Corrected by session R4b;
    // `control_the_qwertty_reader_reads_the_visible_screen_after_a_scroll` is the witness,
    // and it fails against `Tag::Screen`.
    let dump = term
        .screen()
        .dump_string(qwertty_term_vt::point::Tag::Active, false);
    let mut out: Vec<String> = dump.split('\n').map(str::to_string).collect();
    out.resize(rows as usize, String::new());
    out
}

fn qw_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut stream = qw_stream(cols, rows);
    stream.feed(bytes);
    let cursor = &stream.handler.terminal.screen().cursor;
    (cursor.x as u16, cursor.y as u16)
}

// -------------------------------------- the fourth lineage: libghostty ---
// Built by session R1e, decision **D-08**. `qwertty-term-vt` is a *port* of ghostty's core;
// this is ghostty's own VT, through its C ABI. It is the witness `BEHAVIOR-MATRIX.md:665-673`
// says the entire `G` column lacks — "no engine was built or run".
//
// Every reader here returns `Option`, and every one is `None` without `--features ghostty`.
// That is deliberate and it is the safe direction: a missing witness must never be able to
// read as an agreeing one. `crates/mt-oracle/tools/ghostty-toolchain.sh` provisions the
// toolchain (Zig exactly 0.15.2 plus the CommandLineTools 15.4 SDK shim).

/// A ghostty terminal with the bytes already fed to it.
#[cfg(feature = "ghostty")]
fn gh_term(
    cols: u16,
    rows: u16,
    bytes: &[u8],
) -> libghostty_vt::terminal::Terminal<'static, 'static> {
    let mut term = libghostty_vt::terminal::Terminal::new(libghostty_vt::terminal::Options {
        cols,
        rows,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    term.vt_write(bytes);
    term
}

/// ghostty's visible screen, one string per row, **padded to `cols`** — the shape
/// `our_rows`/`rio_rows`/`wez_rows` return. `four_rows` trims it alongside the others;
/// `three_rows` compares it padded. Padding here rather than trimming is what keeps
/// libghostty out of the class of reader artifacts qwertty's trimming dump created.
fn gh_rows(bytes: &[u8], cols: u16, rows: u16) -> Option<Vec<String>> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = (bytes, cols, rows);
        None
    }
    #[cfg(feature = "ghostty")]
    {
        use libghostty_vt::terminal::{Point, PointCoordinate};
        let term = gh_term(cols, rows, bytes);
        Some(
            (0..rows)
                .map(|row| {
                    (0..cols)
                        .map(|col| {
                            let cell = term
                                .grid_ref(Point::Active(PointCoordinate {
                                    x: col,
                                    y: u32::from(row),
                                }))
                                .and_then(|r| r.cell());
                            match cell.and_then(|c| c.codepoint()) {
                                Ok(0) | Err(_) => ' ',
                                Ok(cp) => char::from_u32(cp).unwrap_or(' '),
                            }
                        })
                        .collect::<String>()
                })
                .collect(),
        )
    }
}

fn gh_cursor(bytes: &[u8], cols: u16, rows: u16) -> Option<(u16, u16)> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = (bytes, cols, rows);
        None
    }
    #[cfg(feature = "ghostty")]
    {
        let term = gh_term(cols, rows, bytes);
        Some((term.cursor_x().ok()?, term.cursor_y().ok()?))
    }
}

/// Per-line wrap flags in the shape `three_wraps` compares — history first, oldest first,
/// then the live rows.
///
/// **`is_wrapped`, not `is_wrap_continuation`.** They are different bits: the first says "my
/// content continues onto the next row", the second says "I am the continuation". rio's
/// `WRAPLINE` on the row's final `Square` and wezterm's `last_cell_was_wrapped` are both the
/// first sense, so this reader has to be too, or the F12 comparison would be lining up two
/// different questions and calling the difference a divergence.
fn gh_wraps(bytes: &[u8], cols: u16, rows: u16) -> Option<Vec<bool>> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = (bytes, cols, rows);
        None
    }
    #[cfg(feature = "ghostty")]
    {
        use libghostty_vt::terminal::{Point, PointCoordinate};
        let term = gh_term(cols, rows, bytes);
        // `Point::Screen` spans history *and* the active area in this lineage — the same
        // shape `three_wraps` builds for the other three, and the same trap R4b hit on
        // qwertty's `Tag::Screen` in the opposite direction.
        let total = term.total_rows().ok()?;
        Some(
            (0..total)
                .map(|y| {
                    term.grid_ref(Point::Screen(PointCoordinate { x: 0, y: y as u32 }))
                        .and_then(|r| r.row())
                        .and_then(|r| r.is_wrapped())
                        .unwrap_or(false)
                })
                .collect(),
        )
    }
}

/// **Positive controls for the three ghostty readers, and none of their readings may be used
/// without them** (METHOD §6).
///
/// A witness answering a constant is indistinguishable from a witness that agrees, and on
/// this axis the constant would be silent: `gh_wraps` returning all-`false` would make
/// libghostty look like it "drops the continuation" on every case including the ones where it
/// does not, which is exactly the reading D-10 is waiting on. Each reader must say **both**
/// things about the same buffer.
#[cfg(feature = "ghostty")]
#[test]
fn control_the_ghostty_readers_can_say_both_things() {
    let wrapping: Vec<u8> = b"w".repeat(SWEEP_COLS as usize + 4);
    let short = b"short".to_vec();

    let wrapped = gh_wraps(&wrapping, SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    let flat = gh_wraps(&short, SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    println!("control gh wraps: wrapping {wrapped:?}\n                  short    {flat:?}");
    assert!(
        wrapped.iter().any(|&f| f),
        "the ghostty wrap reader never says true: {wrapped:?}"
    );
    assert!(
        !flat[0],
        "the ghostty wrap reader never says false: a five-character line reads wrapped"
    );

    let rows = gh_rows(b"hello", SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    assert_eq!(
        rows[0].trim_end(),
        "hello",
        "the ghostty row reader is not seeing plain text: {rows:?}"
    );
    let other = gh_rows(b"world", SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    assert_ne!(
        rows[0], other[0],
        "the ghostty row reader answers a constant"
    );

    assert_eq!(
        gh_cursor(b"", SWEEP_COLS, SWEEP_ROWS),
        Some((0, 0)),
        "ghostty cursor reader starts wrong"
    );
    assert_eq!(
        gh_cursor(b"\x1b[3;5H", SWEEP_COLS, SWEEP_ROWS),
        Some((4, 2)),
        "the ghostty cursor reader is not tracking CUP"
    );
}

/// Rows with trailing blanks removed — the only shape all four engines can be compared in,
/// because qwertty's dump trims and the other three pad.
fn trimmed(rows: &[String]) -> Vec<String> {
    rows.iter().map(|r| r.trim_end().to_string()).collect()
}

/// What four engines make of the same bytes, trimmed for comparison. Used wherever the
/// question is one rio cannot independently witness.
fn four_rows(bytes: &[u8], cols: u16, rows: u16) -> Four<Vec<String>> {
    Four {
        mt: trimmed(&our_rows(bytes, cols, rows)),
        rio: trimmed(&rio_rows(bytes, cols, rows)),
        wez: trimmed(&wez_rows(bytes, cols, rows)),
        qw: trimmed(&qw_rows(bytes, cols, rows)),
        gh: gh_rows(bytes, cols, rows).map(|r| trimmed(&r)),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Four<T> {
    mt: T,
    rio: T,
    wez: T,
    qw: T,
    /// libghostty's answer, when this axis has a ghostty reader **and** the crate was built
    /// with `--features ghostty`. `None` means "not witnessed here", never "agrees".
    gh: Option<T>,
}

impl<T: PartialEq + std::fmt::Debug> Four<T> {
    fn report(&self, label: &str) {
        println!(
            "{label}\n  mt   {:?}\n  rio  {:?}\n  wez  {:?}\n  qw   {:?}\n  gh   {:?}",
            self.mt, self.rio, self.wez, self.qw, self.gh
        );
    }
    /// Every witness that can observe this axis, in lineage order.
    fn witnesses(&self) -> Vec<&T> {
        let mut w = vec![&self.rio, &self.wez, &self.qw];
        w.extend(self.gh.iter());
        w
    }
    /// The witnesses agree with each other and we do not — the consensus rule, with the
    /// independent-lineage requirement actually met. Extended by R1e: where libghostty can
    /// see the axis it must agree too, so a fourth lineage can **withhold** a conviction the
    /// other three would have produced.
    fn ours_alone(&self) -> bool {
        self.witnesses().iter().all(|w| **w == self.rio) && self.mt != self.rio
    }
    /// All four agree. `Three` has carried this since Pass 2; `Four` needed it once the C and
    /// F probes started asserting agreement rather than only the absence of a conviction.
    fn unanimous(&self) -> bool {
        self.mt == self.rio && self.witnesses().iter().all(|w| **w == self.rio)
    }
    /// The witnesses disagree among themselves, so there is no consensus to be wrong about.
    fn witnesses_split(&self) -> bool {
        !self.witnesses().iter().all(|w| **w == self.rio)
    }
    /// See `Three::ours_against_the_majority` — same rule, one more witness.
    fn ours_against_the_majority(&self) -> Option<usize> {
        majority_against(&self.mt, &self.witnesses())
    }
}

/// **Every `ours_alone()` call site in this file, and what the fourth lineage does at each.**
/// Session R1e, `R1e-02`, which its block requires to visit all of them rather than wire the
/// convenient ones. Line numbers move; the axis names do not.
///
/// The container carries `gh` for *every* comparison, so nothing here needs a second
/// container — but a slot is only filled where a reader exists, and `None` is never read as
/// agreement. Four states, and only the first is "done":
///
/// | site (test / sweep) | axis | `gh` |
/// | --- | --- | --- |
/// | `f12_the_per_row_wrap_flag_after_r3cs_representation_change` | per-row wrap flag | **wired** — `gh_wraps` |
/// | `d10_the_fourth_witness_does_not_make_the_overwrite_case_unanimous` | per-row wrap flag | **wired** — the D-10 reading |
/// | `report_cursor_sweep`, `c7_…save_slot…`, `c13_the_deferred_wrap_cancellation_set` | cursor position | **wired** — `gh_cursor` via `cursor_case`/`three_cursor` |
/// | `report_sweep`, `e11_erase_right_at_the_deferred_wrap_column`, `f4_autowrap_off_pins_the_last_column`, `g19_…blanks_a_cell…` | grid text | **wired** — `gh_rows` via `four_rows`/`three_rows` |
/// | `d1_ht…`, `d2_d3_hts_and_tbc_zero`, `d3_tbc_one_and_two…`, `d4_d5_cht_and_cbt_boundaries`, `d3_clear_all_then_set_custom_stops` | tab landing | **no reader yet** — `tab_landing` is a cursor read after `HT`; `gh_cursor` covers the mechanism, so this is a wiring job, not a research one |
/// | `f7_what_scrolled_off…`, `f8_the_scrollback_limit…`, `f9_the_buffer_extent…` | scrollback contents | **no reader yet** — needs a `Point::History` walk; `gh_wraps` already proves `Point::Screen` spans history, so the shape is known |
/// | `g2_intensity…`, `c10_cursor_visibility…`, `c11_c12_cursor_shape_and_blink…` | attributes, `DECRQM` replies, cursor shape/blink | **not here, and deliberately** — `oracle.rs` already reads ghostty attributes (`ghostty_attrs`, `attribute_ties_are_broken_by_a_third_lineage`). Duplicating the reader in this file would make two witnesses out of one engine, which is the failure `wezterm-surface`'s pinned-rev comment in `Cargo.toml` names |
///
/// **What this narrows, precisely.** `BEHAVIOR-MATRIX.md:665-673` says the entire `G` column
/// is a capability reading because no engine was built. That is now false for **grid text,
/// cursor position and the per-row wrap flag**, and still true for everything else. The
/// honest statement is a narrowing, not a closure, and `R1e-02`'s row says so.
///
/// **The rule a fourth lineage actually adds, and the reason R1e is not just an extra
/// equality term.**
///
/// Every `ours_alone()` call site in this file asserts `!ours_alone()`. So a witness added to
/// a *unanimity* rule can only ever make a conviction rarer — it can withhold a verdict, it
/// can never produce one, and no test in this file could change colour because libghostty
/// answered. Wiring ghostty into `ours_alone` alone would close D-08 on paper while
/// `BEHAVIOR-MATRIX.md:665-673` stayed true.
///
/// Where a third lineage earns its keep is the case the consensus rule currently throws away:
/// **`witnesses_split()` means "no verdict"**, however lopsided the split. With enough
/// witnesses a *strict majority* is a verdict, and that is exactly what decision **D-10**
/// asks for — "follow the majority of the oracles that can witness the axis". Returns the
/// size of the majority holding an answer that is not ours, or `None` when no strict majority
/// exists or when we are in it.
///
/// Deliberately **not** wired into any existing assertion: it produces convictions the old
/// rule did not, so turning it on across the file would redden tests for reasons unrelated to
/// the code under test. It is read by the F12 measurement D-10 waits on, and it is the
/// mechanism a later session can adopt per axis.
fn majority_against<T: PartialEq>(mine: &T, witnesses: &[&T]) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None; // (count, index of the answer)
    for (i, candidate) in witnesses.iter().enumerate() {
        let n = witnesses.iter().filter(|w| **w == *candidate).count();
        if best.is_none_or(|(bn, _)| n > bn) {
            best = Some((n, i));
        }
    }
    let (n, i) = best?;
    // Strict majority of the witnesses that can see the axis, and it is not our answer.
    (n * 2 > witnesses.len() && *witnesses[i] != *mine).then_some(n)
}

/// Cursor position, in the one coordinate space all three can be read in: 0-based column and
/// 0-based visible row.
fn our_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    term.cursor()
}

fn rio_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = rio_term(cols, rows);
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    let pos = term.grid.cursor.pos;
    (pos.col.0 as u16, pos.row.0 as u16)
}

fn wez_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    let pos = term.cursor_pos();
    (pos.x as u16, pos.y as u16)
}

/// What three engines make of the same bytes, in one value, so a verdict can name the shape
/// of the disagreement rather than just its existence.
#[derive(Debug, PartialEq, Eq)]
struct Three<T> {
    mt: T,
    rio: T,
    wez: T,
    /// libghostty's answer, when this axis has a ghostty reader **and** the crate was built
    /// with `--features ghostty`. `None` means "not witnessed here", never "agrees".
    ///
    /// `Three` is where this matters most: it is the container used precisely on the axes
    /// **qwertty is structurally pinned on** — its `dump_string` returns text, so it cannot
    /// express a wrap flag, an attribute or a mode answer. On those axes the witness count
    /// has been two, which is the smallest number at which REMEDIATION §1.9's
    /// coincidence problem exists. ghostty takes that empty slot, which is the second of the
    /// two designs `R1e-02` offers and the one implemented.
    gh: Option<T>,
}

impl<T: PartialEq> Three<T> {
    /// Every witness that can observe this axis, in lineage order.
    fn witnesses(&self) -> Vec<&T> {
        let mut w = vec![&self.rio, &self.wez];
        w.extend(self.gh.iter());
        w
    }
    /// All three agree.
    fn unanimous(&self) -> bool {
        self.mt == self.rio && self.witnesses().iter().all(|w| **w == self.rio)
    }
    /// The consensus rule from `oracle.rs`: the witnesses agree with each other and we
    /// do not. That, and only that, makes the bug ours.
    fn ours_alone(&self) -> bool {
        self.witnesses().iter().all(|w| **w == self.rio) && self.mt != self.rio
    }
    /// The witnesses disagree with each other, so there is no consensus to be wrong about.
    fn witnesses_split(&self) -> bool {
        !self.witnesses().iter().all(|w| **w == self.rio)
    }
    /// How many witnesses can observe this axis at all — two without libghostty, three with
    /// a ghostty reader wired and the feature on.
    ///
    /// **`R4b-05`'s hook, and R1e owns the container change per its own block.** That row
    /// wants a comparison over an axis with fewer than two *live* witnesses to say so rather
    /// than pass silently. This counts readers present; it does **not** detect the harder
    /// case that row measured — a reader that is present but answers a constant, which needs
    /// two probe inputs and is R4e's to build on top of this. R4e reads this rather than
    /// re-deriving the container.
    #[allow(dead_code)]
    fn live_witnesses(&self) -> usize {
        self.witnesses().len()
    }
    /// A strict majority of the witnesses that can see this axis holds an answer that is not
    /// ours — a verdict where `witnesses_split()` produces none. See `majority_against`.
    fn ours_against_the_majority(&self) -> Option<usize> {
        majority_against(&self.mt, &self.witnesses())
    }
}

fn three_rows(bytes: &[u8], cols: u16, rows: u16) -> Three<Vec<String>> {
    Three {
        mt: our_rows(bytes, cols, rows),
        rio: rio_rows(bytes, cols, rows),
        wez: wez_rows(bytes, cols, rows),
        gh: gh_rows(bytes, cols, rows),
    }
}

fn three_cursor(bytes: &[u8], cols: u16, rows: u16) -> Three<(u16, u16)> {
    Three {
        mt: our_cursor(bytes, cols, rows),
        rio: rio_cursor(bytes, cols, rows),
        wez: wez_cursor(bytes, cols, rows),
        gh: gh_cursor(bytes, cols, rows),
    }
}

// ------------------------------------------------------------- replies ---

/// Collects what rio wants to write back to the child.
#[derive(Clone, Default)]
struct Collector(Rc<RefCell<Vec<u8>>>);

impl EventListener for Collector {
    fn send_event(&self, event: RioEvent, _id: WindowId) {
        match event {
            RioEvent::PtyWrite(_route, text) => {
                self.0.borrow_mut().extend_from_slice(text.as_bytes());
            }
            // **rio does not answer a colour query on the `PtyWrite` path**, and reading only
            // that path is a reader artifact this pass nearly published. alacritty's lineage
            // routes colour queries as a separate event carrying a *formatter* — the embedder
            // owns the palette, so the engine hands back "here is the index and here is how
            // to spell the answer" and expects the embedder to look the colour up.
            //
            // The first version of this collector handled only `PtyWrite`, saw nothing, and
            // concluded rio implements no OSC colour query at all. The reply positive control
            // did not catch it because CPR and DA1 are both CSI and both genuinely on the
            // `PtyWrite` path — the control was sound, it just never exercised this one.
            //
            // Standing in for the embedder here: rio's own default palette, resolved the way
            // its `Crosswords` would, then formatted by the closure the engine supplied.
            RioEvent::ColorRequest(_route, index, formatter) => {
                let colour = rio_default_colour(index);
                self.0
                    .borrow_mut()
                    .extend_from_slice(formatter(colour).as_bytes());
            }
            _ => {}
        }
    }
}

/// The colour an embedder would supply for `index`, from rio's own default table.
///
/// Only the shape of the answer is compared, never the colour itself — three engines with
/// three themes must differ there — so this needs to be *a* plausible palette, not a
/// specific one. What it must not be is a constant, which would make every index look alike.
fn rio_default_colour(index: usize) -> rio_vt::config::colors::ColorRgb {
    use rio_vt::config::colors::ColorRgb;
    match index {
        // The sixteen ANSI slots, spread so no two collide.
        0..=15 => {
            let n = index as u8;
            ColorRgb {
                r: n.wrapping_mul(17),
                g: n.wrapping_mul(9),
                b: n.wrapping_mul(5),
            }
        }
        // The 6×6×6 cube.
        16..=231 => {
            let i = (index - 16) as u8;
            ColorRgb {
                r: (i / 36) * 51,
                g: ((i / 6) % 6) * 51,
                b: (i % 6) * 51,
            }
        }
        // The greyscale ramp.
        232..=255 => {
            let level = 8 + (index as u8 - 232) * 10;
            ColorRgb {
                r: level,
                g: level,
                b: level,
            }
        }
        // Foreground, background, cursor and the rest of rio's named slots.
        _ => ColorRgb {
            r: 0x80,
            g: 0x80,
            b: 0x80,
        },
    }
}

fn our_reply(bytes: &[u8]) -> Vec<u8> {
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(bytes, 0);
    term.state.reply.clone()
}

fn rio_reply(bytes: &[u8]) -> Vec<u8> {
    let collector = Collector::default();
    let mut term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        collector.clone(),
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    let out = collector.0.borrow().clone();
    out
}

#[derive(Clone, Default)]
struct WezReplies(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WezReplies {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("the writer thread is the only other holder")
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What wezterm sent back, once it has actually sent it.
///
/// **wezterm's replies are asynchronous** — its writer is a `BufWriter<ThreadedWriter>` and
/// nothing joins that thread, so reading straight after `advance_bytes` usually returns
/// nothing. `oracle.rs` solves this with a DA1 sentinel; **this file cannot**, because DA1
/// is itself one of the things under test here (I1) and a sentinel that shares its final
/// byte would eat the answer it was sent to bracket.
///
/// **Choosing the sentinel is the whole difficulty, and the first two choices were wrong.**
///
/// `oracle.rs` uses DA1 and cuts at the last ESC. This file cannot: DA1 is itself under test
/// (I1), so that sentinel would eat the answer it was sent to bracket. The second attempt
/// used DSR 5 (`CSI 5 n` → `CSI 0 n`) and failed the same way for the same reason, one row
/// over — `i4_i5_positional_replies_are_byte_identical` probes DSR 5, the probe's answer and
/// the sentinel's answer were the identical four bytes, and stripping "the sentinel" removed
/// the real answer and reported wezterm silent. It was caught by an assertion rather than by
/// reading, which is the only reason it is not in the results.
///
/// The sentinel used now is a **CPR from a reserved cell**: `\x1b[?6l\x1b[4;17H\x1b[6n`,
/// whose answer is the unique suffix `\x1b[4;17R`.
///
/// - `?6l` first, so an origin mode a probe may have left set cannot move where the CUP
///   lands and change the sentinel's own reply into something the wait never sees.
/// - The cursor move happens **after** the probe has already produced its answer, so it
///   cannot alter what is being measured.
/// - **Row 4, column 17 is reserved.** No probe in this file may query CPR from that cell,
///   which is the invariant that keeps this sentinel unambiguous where the previous two were
///   not. `control_the_wez_sentinel_survives_a_probe_that_answers_like_it` guards it.
/// The reserved cell, and the two byte strings that bracket every wezterm reply.
const SENTINEL_REQUEST: &[u8] = b"\x1b[?6l\x1b[4;17H\x1b[6n";
const SENTINEL_ANSWER: &[u8] = b"\x1b[4;17R";

fn wez_reply(bytes: &[u8]) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(bytes);
    term.advance_bytes(SENTINEL_REQUEST);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.ends_with(SENTINEL_ANSWER) {
                return buf[..buf.len() - SENTINEL_ANSWER.len()].to_vec();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wezterm never answered the CPR sentinel — the reply thread is not running, or a \
             probe left the terminal unable to place the caret at the reserved cell"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn three_replies(bytes: &[u8]) -> Three<Vec<u8>> {
    Three {
        mt: our_reply(bytes),
        rio: rio_reply(bytes),
        wez: wez_reply(bytes),
        gh: None,
    }
}

fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\x1b', "\\e")
}

const SWEEP_COLS: u16 = 20;
const SWEEP_ROWS: u16 = 6;

// ==================================================== positive controls ===
// METHOD.md §6. Each reader below must be shown able to say **both** things before any of
// its "they agree" verdicts is worth reading. A reader stuck at "yes" passes as quietly as
// one stuck at "no".

/// The grid reader can see a difference. `MAX_MARKS = 3` is our own documented cap, so a
/// fourth combining mark is a divergence that exists by construction — if `three_rows`
/// reported unanimity here it would be reporting nothing at all.
#[test]
fn control_the_grid_reader_can_see_a_divergence() {
    let three = three_rows(
        "e\u{0300}\u{0301}\u{0302}\u{0303}".as_bytes(),
        SWEEP_COLS,
        SWEEP_ROWS,
    );
    assert!(
        !three.unanimous(),
        "the grid reader reported three engines identical past our own mark cap — it is \
         measuring nothing.\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        three.mt[0],
        three.rio[0],
        three.wez[0]
    );
    // And the other half of the control: on ordinary text it must *not* cry divergence.
    let plain = three_rows(b"hello", SWEEP_COLS, SWEEP_ROWS);
    assert!(
        plain.unanimous(),
        "the grid reader called plain ASCII a divergence: {plain:?}"
    );
}

/// The fourth reader is wired to a live engine and is not answering a constant. Two
/// different strings must read back differently, and ordinary text must read back as itself
/// — a `dump_string` pointed at the wrong tag would return empty for everything and quietly
/// turn every tie-break into "the witnesses agree".
#[test]
fn control_the_qwertty_reader_reads_a_live_screen() {
    let hello = qw_rows(b"hello", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        hello[0], "hello",
        "the qwertty reader is not seeing plain text: {hello:?}"
    );
    let other = qw_rows(b"world", SWEEP_COLS, SWEEP_ROWS);
    assert_ne!(hello[0], other[0], "the qwertty reader answers a constant");
    let placed = qw_cursor(b"\x1b[3;5H", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        placed,
        (4, 2),
        "the qwertty cursor reader is not tracking CUP: {placed:?}"
    );
}

/// The half of the control above that was missing, and the failure it did not catch.
///
/// Found by session R4b. The three assertions above all hold on a screen **nothing has
/// scrolled off**, and every one of them still held while the reader was returning the wrong
/// rows: `dump_string` was being asked for `Tag::Screen`, which in this engine's ghostty
/// lineage means *history **and** the active page*, not the visible screen. `qw_rows_of` then
/// `resize`s that list down to `rows` entries — keeping the **first** `rows`, which after any
/// scroll are the **oldest lines in scrollback** rather than what is on screen.
///
/// Why it stayed invisible: `Four::ours_alone` requires `rio == wez == qw`, so a qwertty
/// reader that answers with scrollback can only ever **suppress** a conviction, never
/// manufacture one. The failure mode is a silent loss of the fourth witness on every case
/// where something scrolls — exactly the cases E6/E7, C15, C16 and F1 exist to test — and it
/// presents as a green suite. METHOD §6: a reader stuck at "disagree" passes as quietly as
/// one stuck at "agree".
#[test]
fn control_the_qwertty_reader_reads_the_visible_screen_after_a_scroll() {
    // Five rows of canvas on a six-row screen, then three line feeds at the bottom: the top
    // three rows must have left the viewport on every engine.
    let bytes = [CANVAS, b"\x1b[6;1H\n\n\n"].concat();
    let four = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!(
        "control: the visible screen after three line feeds —\n  mt  {:?}\n  rio {:?}\n  wez {:?}\n  qw  {:?}",
        four.mt, four.rio, four.wez, four.qw
    );
    assert_eq!(
        four.mt[0], "klmnopqrst",
        "this control's own premise is wrong — our top visible row is not what it expects"
    );
    assert_eq!(
        four.qw[0], four.mt[0],
        "the qwertty reader is not reading the visible screen: its top row is {:?} where \
         every other engine has {:?}. `Tag::Screen` spans history *and* the active page in \
         this lineage, so after a scroll the first rows of that dump are scrollback",
        four.qw[0], four.mt[0]
    );
    assert!(
        four.unanimous(),
        "the four engines disagree about a plain scroll, which is not what this control is \
         for — read the rows before trusting anything below: {four:?}"
    );
}

/// The cursor reader can see a difference, and it is not stuck at (0,0). CUP to a known
/// place must read back as that place on all three; a deliberately out-of-range CUP is the
/// divergence half.
#[test]
fn control_the_cursor_reader_can_see_both_answers() {
    let placed = three_cursor(b"\x1b[3;5H", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        placed.mt,
        (4, 2),
        "our own CUP is not being read: {placed:?}"
    );
    assert!(
        placed.unanimous(),
        "CUP to an in-range cell disagreed: {placed:?}"
    );
    let moved = three_cursor(b"\x1b[1;1H", SWEEP_COLS, SWEEP_ROWS);
    assert_ne!(placed.mt, moved.mt, "the cursor reader answers a constant");
}

/// The reply reader can see a difference, and — the failure this control exists for — it is
/// not returning empty for everything. `oracle.rs` documents the exact bug: a first version
/// of the wezterm reader answered `Silent` to all 66 questions and the gate passed while
/// measuring nothing on a third of the evidence.
#[test]
fn control_the_reply_reader_sees_a_real_answer_from_each_engine() {
    let three = three_replies(b"\x1b[6n");
    for (name, reply) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
        assert!(
            !reply.is_empty(),
            "{name} answered CPR with nothing — the reader is blind"
        );
        assert!(
            reply.ends_with(b"R"),
            "{name} answered CPR with {:?}, which is not a CPR",
            show(reply)
        );
    }
    // The divergence half: DA1's answer is an identity and the three do not share one.
    let da1 = three_replies(b"\x1b[c");
    assert!(
        !da1.unanimous(),
        "three engines returned byte-identical DA1 answers — the reply reader is \
         collapsing them.\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        show(&da1.mt),
        show(&da1.rio),
        show(&da1.wez)
    );
}

/// The wezterm sentinel does not eat the answer it brackets. This is the specific trap the
/// DSR-5 choice exists for: `oracle.rs`'s DA1 sentinel cuts at the last ESC, which would
/// silently swallow a DA1 answer under test.
#[test]
fn control_the_wez_sentinel_does_not_swallow_a_da1_answer() {
    let da1 = wez_reply(b"\x1b[c");
    assert!(
        !da1.is_empty() && da1.ends_with(b"c"),
        "the sentinel ate wezterm's DA1 answer: {:?}",
        show(&da1)
    );
    // Nothing asked, nothing answered — the sentinel's own reply must not leak through.
    assert!(
        wez_reply(b"").is_empty(),
        "the sentinel's own answer leaked into the result"
    );
}

/// **The guard for the reserved cell**, and for the failure that already happened twice.
///
/// A sentinel whose answer a probe can also produce silently deletes that probe's answer and
/// reports the engine silent. DA1 did it (which is why `oracle.rs`'s sentinel is unusable
/// here) and DSR 5 did it again on I4. This test asks the two queries whose answers are
/// closest in shape to the sentinel's and requires both to survive.
#[test]
fn control_the_wez_sentinel_survives_a_probe_that_answers_like_it() {
    // A DSR 5 — the sentinel that failed — must now come back whole.
    let dsr = wez_reply(b"\x1b[5n");
    assert_eq!(dsr, b"\x1b[0n", "the DSR 5 answer was eaten again");
    // A CPR from a cell that is *not* the reserved one must come back whole.
    let cpr = wez_reply(b"\x1b[2;3H\x1b[6n");
    assert_eq!(
        cpr, b"\x1b[2;3R",
        "an ordinary CPR was eaten by the CPR sentinel"
    );
    // And two answers in one batch must both survive, in order.
    let both = wez_reply(b"\x1b[5n\x1b[2;3H\x1b[6n");
    assert_eq!(
        both, b"\x1b[0n\x1b[2;3R",
        "the sentinel truncated a multi-answer batch"
    );
}

// ======================================================= A. parser layer ===
// The four rows Pass 1 left UNKNOWN. All of them belong to `vte` 0.14's DFA rather than to
// `mt-core`, which is why reading `term.rs` could not settle them; each is settled here by
// what comes out the other side.

/// **A4 — C1 8-bit controls (0x80–0x9F).**
///
/// Read from `vte` 0.14.1 `src/lib.rs:633` before the probe was written, so the probe is
/// confirming a mechanism rather than fishing:
///
/// ```text
/// // Execute C1 escapes or emit replacement character.
/// if len == 1 && bytes[valid_bytes] <= 0x9F {
///     performer.execute(bytes[valid_bytes]);
/// } else {
///     performer.print('\u{fffd}');
/// }
/// ```
///
/// So 0.14 delivers a raw C1 byte to `Perform::execute` — it does **not** enter the CSI/OSC/
/// DCS state a C1 introducer names, for any byte in the range. `mt-core`'s `execute` had no
/// arm above 0x1B, so `0x9B` was dropped and the bytes that followed it printed as literal
/// text; since R3-03 the byte prints U+FFFD and the rest still prints as text.
///
/// The observable question is therefore: does `\x9b31m` set SGR red, or paint `31m`?
#[test]
fn a4_eight_bit_csi_is_not_a_csi_introducer() {
    // Both spellings of "SGR 31, then a letter".
    let seven_bit = b"\x1b[31mX";
    let eight_bit = b"\x9b31mX";

    let seven = three_rows(seven_bit, SWEEP_COLS, SWEEP_ROWS);
    assert!(
        seven.unanimous(),
        "the 7-bit control case must agree first: {:?}",
        seven.mt[0]
    );
    assert_eq!(
        seven.mt[0].trim_end(),
        "X",
        "7-bit CSI should consume the parameters"
    );

    // Four engines, because rio cannot witness this one: it carries the same vte ground
    // dispatch we do, so its agreement is our own parser agreeing with itself.
    let eight = four_rows(eight_bit, SWEEP_COLS, SWEEP_ROWS);
    eight.report("A4 8-bit CSI \\x9b31mX — \"X\" iff 0x9b introduces a CSI");

    // **Measured 2026-08-16, and the witnesses split three ways** — this is not the shape
    // the row was expected to have, and the assertions below pin the real one so a change
    // in any engine reddens instead of passing.
    //
    // The split is along a real fault line, not noise. In a UTF-8 terminal 0x80–0x9F are
    // invalid standalone bytes, not controls; vte and ghostty both take that position and
    // wezterm keeps the legacy ECMA-48 8-bit reading. So the substantive question — *is a
    // raw C1 byte a control introducer* — is settled **against** wezterm by two independent
    // lineages, and we are with the majority.
    assert_eq!(
        eight.wez[0], "X",
        "wezterm should honour 0x9B as an 8-bit CSI introducer"
    );
    for (name, rows) in [("mt", &eight.mt), ("qw", &eight.qw)] {
        assert_eq!(
            rows[0], "\u{fffd}31mX",
            "{name}: 0x9B is invalid UTF-8 — neither a control introducer nor a glyph"
        );
    }

    // **A4's residue half, closed by R3-03 on 2026-08-17.** What was left after the
    // substantive question was a residue with no consensus behind it: the byte *vanished* on
    // our side and painted U+FFFD on ghostty's, one lineage each, wezterm abstaining because
    // it had consumed the byte as a control. `execute`'s new `0x80..=0x9f` arm puts the
    // residue on the same lineage we already agreed with, and the two rows are now identical
    // — which is why `mt` is asserted in the loop above rather than on a line of its own.
    //
    // rio is what makes this a residue question rather than a dispatch one: it carries the
    // same vte ground dispatch we do, so 0x9B is not a CSI introducer there either, and its
    // own `Perform` still drops the byte — the state we have just left.
    assert_eq!(
        eight.rio[0], "31mX",
        "rio drops the byte vte handed it, as we used to"
    );
}

/// **A2 — invalid UTF-8 → U+FFFD**, the row A4 turned out to constrain.
///
/// Pass 1 recorded A2 as `FULL` at MEDIUM confidence with the note "delegated to `vte`'s
/// DFA; not separately asserted". The C1 branch measured above shows the delegation is not
/// uniform: `vte` 0.14 emits U+FFFD for an invalid byte **except** in `0x80..=0x9F`, where
/// it calls `execute()` instead — and `mt-core` has no `execute` arm there, so those thirty-
/// two bytes are the one invalid-UTF-8 range that leaves no replacement character.
///
/// This probe separates the two ranges so the row can be graded on what actually happens.
///
/// **Fixed 2026-08-17 (R3-03).** `execute` now has an arm for `0x80..=0x9f`, so the exception
/// the old name recorded is gone — hence the rename from
/// `a2_invalid_utf8_yields_fffd_except_in_the_c1_range`. The sweep at the end is the control
/// METHOD §6 asks for: it shows the new arm answers for the *whole* range rather than for the
/// one byte the defect was measured on — all thirty-two, with no byte reaching anything else.
#[test]
fn a2_invalid_utf8_yields_fffd_in_and_out_of_the_c1_range() {
    // Outside the C1 range: a lone 0xFF is invalid under any reading.
    let outside = four_rows(b"a\xffb", SWEEP_COLS, SWEEP_ROWS);
    outside.report("A2 lone 0xFF");
    assert_eq!(
        outside.mt[0], "a\u{fffd}b",
        "invalid UTF-8 outside C1 must give U+FFFD"
    );
    assert_eq!(
        outside.qw[0], outside.mt[0],
        "the independent lineage agrees on the ordinary case"
    );

    // Inside it: the same question, and now the same answer — on both engines.
    let inside = four_rows(b"a\x9bb", SWEEP_COLS, SWEEP_ROWS);
    inside.report("A2 lone 0x9B");
    for (name, rows) in [("mt", &inside.mt), ("qw", &inside.qw)] {
        assert_eq!(
            rows[0], "a\u{fffd}b",
            "{name}: a raw C1 byte is invalid UTF-8 like any other byte"
        );
    }

    // The whole range, byte by byte — measured, not assumed. **All thirty-two answer**, and
    // the vte source quoted above `a4_eight_bit_csi_is_not_a_csi_introducer` is why: in UTF-8
    // mode a single invalid byte `<= 0x9F` goes to `execute` unconditionally, so none of these
    // opens the DCS/SOS/PM/APC string state its 8-bit reading would name. Written as a sweep
    // rather than the one measured byte because "the arm is not reached for this value" and
    // "the arm is wrong" are opposite results, and only a sweep can tell them apart.
    let mut answered = Vec::new();
    for byte in 0x80u8..=0x9f {
        let row = four_rows(&[b'a', byte, b'b'], SWEEP_COLS, SWEEP_ROWS).mt[0].clone();
        if row == "a\u{fffd}b" {
            answered.push(byte);
        } else {
            panic!("0x{byte:02x} produced {row:?} — a byte in the range reached something else");
        }
    }
    println!("A2 C1 sweep: {} of 32 answer U+FFFD", answered.len());
    assert_eq!(
        answered.len(),
        32,
        "every byte in the C1 range must announce itself"
    );
}

/// **A4, the other five introducers.** If the mechanism above is what governs, every 8-bit
/// C1 spelling collapses to the same answer: the byte is executed (and ignored), and the
/// payload that followed lands on screen as text. Measured for DCS/OSC/APC/PM/SOS so the
/// verdict covers the family and not one member of it.
#[test]
fn a4_every_eight_bit_c1_introducer_measured() {
    for (name, intro) in [
        ("DCS 0x90", 0x90u8),
        ("SOS 0x98", 0x98),
        ("CSI 0x9b", 0x9b),
        ("OSC 0x9d", 0x9d),
        ("PM  0x9e", 0x9e),
        ("APC 0x9f", 0x9f),
    ] {
        // A payload with no bytes that would be special in ground state, then a marker.
        // `w` and `z` are deliberately not CSI final bytes, so the CSI row measures the
        // introducer rather than an accidental dispatch inside the payload.
        let mut bytes = vec![intro];
        bytes.extend_from_slice(b"www\x1b\\Z");
        let four = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "A4 {name}: mt {:?} | rio {:?} | wez {:?} | qw {:?}",
            four.mt[0], four.rio[0], four.wez[0], four.qw[0]
        );
    }
}

/// **A10 / A11 / K7 — APC, PM and SOS strings.**
///
/// Settled at the source first: `vte` 0.14.1's `Perform` trait (`src/lib.rs:761-825`) has
/// exactly seven methods — `print`, `execute`, `hook`, `put`, `unhook`, `osc_dispatch`,
/// `csi_dispatch`, `esc_dispatch` — and **no APC, PM or SOS hook of any kind**. There is
/// therefore nothing for `mt-core` to implement or to have omitted: if the DFA recognises
/// these strings it consumes them silently, and if it does not, their bytes reach `print`.
///
/// That is the observable question, and the one this probe asks: after a complete
/// `ESC _ … ST`, does a following `Z` land at column 0 with no payload painted?
#[test]
fn a10_a11_k7_apc_pm_sos_are_consumed_not_painted() {
    for (row_id, name, opener) in [
        ("A10", "APC", &b"\x1b_"[..]),
        ("A11", "PM", &b"\x1b^"[..]),
        ("A11", "SOS", &b"\x1bX"[..]),
    ] {
        let mut bytes = opener.to_vec();
        bytes.extend_from_slice(b"payload\x1b\\Z");
        let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let cursors = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "{row_id} {name} terminated: mt {:?}@{:?} | rio {:?}@{:?} | wez {:?}@{:?}",
            three.mt[0].trim_end(),
            cursors.mt,
            three.rio[0].trim_end(),
            cursors.rio,
            three.wez[0].trim_end(),
            cursors.wez
        );
        assert_eq!(
            three.mt[0].trim_end(),
            "Z",
            "{name} payload leaked onto our screen — the string was not consumed"
        );
    }
}

/// **K7 — the unterminated case, which is where a real defect could live.** A string opened
/// and never closed swallows everything after it. That is correct behaviour, but only if
/// every engine does it: an engine that gives up and starts painting would show text a
/// program never meant to display, and one that swallows where others recover would look
/// hung.
#[test]
fn k7_unterminated_apc_pm_sos_swallow_the_rest() {
    for (name, opener) in [
        ("APC", &b"\x1b_"[..]),
        ("PM", &b"\x1b^"[..]),
        ("SOS", &b"\x1bX"[..]),
        ("DCS", &b"\x1bP"[..]),
    ] {
        let mut bytes = opener.to_vec();
        bytes.extend_from_slice(b"payload with no terminator and then VISIBLE");
        let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "K7 {name} unterminated: mt {:?} | rio {:?} | wez {:?}",
            three.mt[0].trim_end(),
            three.rio[0].trim_end(),
            three.wez[0].trim_end()
        );
    }
}

/// **A10's payload half, at the boundary.** A DCS payload is capped in `mt-core`
/// (`DCS_PAYLOAD_LIMIT`); an APC one is not ours to cap, since `vte` never hands it over.
/// The probe that matters for a long-running session is whether a very long unterminated
/// string costs anything observable — and whether the engines still agree once it ends.
#[test]
fn a10_a_long_apc_string_still_ends_cleanly() {
    let mut bytes = b"\x1b_".to_vec();
    bytes.extend(std::iter::repeat(b'x').take(100_000));
    bytes.extend_from_slice(b"\x1b\\OK");
    let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!(
        "A10 100k APC: mt {:?} | rio {:?} | wez {:?}",
        three.mt[0].trim_end(),
        three.rio[0].trim_end(),
        three.wez[0].trim_end()
    );
    assert_eq!(
        three.mt[0].trim_end(),
        "OK",
        "a long APC string left residue on our screen"
    );
}

// ============================================================== D. tabs ===
// Pass 1 recorded D1–D5 as `FULL` and D3 as `PARTIAL`, all from reading `next_tab_stop` and
// the `'g'` arm. §6 of the matrix names tabs as a family with no differential witness at
// all. These are the cases where implementations classically part company.

/// A tab's landing column, read on all four engines. Cursor position is the whole
/// observable here — the grid says nothing, since HT paints nothing.
fn tab_landing(bytes: &[u8]) -> Four<(u16, u16)> {
    Four {
        mt: our_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        rio: rio_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        wez: wez_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        qw: qw_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        gh: None,
    }
}

/// Positive control for the tab reader specifically: two different tab counts must land in
/// two different columns, on every engine. Without this, a reader pinned at column 0 would
/// report perfect agreement across the whole family.
#[test]
fn control_the_tab_reader_moves_with_the_tab_count() {
    let one = tab_landing(b"\t");
    let two = tab_landing(b"\t\t");
    for (name, a, b) in [
        ("mt", one.mt, two.mt),
        ("rio", one.rio, two.rio),
        ("wez", one.wez, two.wez),
        ("qw", one.qw, two.qw),
    ] {
        assert_ne!(
            a, b,
            "{name}: one tab and two tabs landed in the same column — reader is stuck"
        );
    }
    assert_eq!(one.mt, (8, 0), "our first tab stop should be column 8");
}

/// **D1 — HT advances to the next stop**, at the ordinary places and the awkward ones.
#[test]
fn d1_ht_landing_columns_agree() {
    let cases: &[(&str, &[u8])] = &[
        ("from column 0", b"\t"),
        ("from mid-field", b"abc\t"),
        ("exactly on a stop", b"12345678\t"),
        ("two in a row", b"\t\t"),
        ("past the last stop", b"\t\t\t"),
        ("to the last column", b"\t\t\t\t"),
        ("beyond the last column", b"\t\t\t\t\t"),
    ];
    let mut divergent = Vec::new();
    for (name, bytes) in cases {
        let four = tab_landing(bytes);
        println!(
            "D1 {name:>24}: mt {:?} rio {:?} wez {:?} qw {:?}",
            four.mt, four.rio, four.wez, four.qw
        );
        if four.mt != four.rio || four.mt != four.wez || four.mt != four.qw {
            divergent.push(format!("{name}: {four:?}"));
        }
    }
    assert!(
        divergent.is_empty(),
        "D1 tab landings diverged:\n  {}",
        divergent.join("\n  ")
    );
}

/// **D1, the deferred-wrap interaction.** A tab arriving while `wrap_pending` is set is one
/// of the two classic tab divergences: the cursor is visually at the last column but
/// logically past it, and engines differ on whether HT cancels the pending wrap, wraps
/// first, or does nothing.
#[test]
fn d1_ht_at_the_deferred_wrap_column() {
    // 20 columns: fill the row exactly, which arms the deferred wrap, then tab.
    let filled = b"12345678901234567890";
    let mut bytes = filled.to_vec();
    bytes.push(b'\t');
    bytes.push(b'X');
    let cursors = tab_landing(&bytes);
    let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!("D1 HT at deferred wrap: cursors {cursors:?}");
    rows.report("D1 HT at deferred wrap — grid");

    // **DEFECT D1-a, fixed 2026-08-17 (row R3-01).** Until the fix, `term.rs`'s `'I'` arm and
    // `execute`'s HT both cleared `wrap_pending`, and this test asserted that measured state:
    // `mt` wrote `1234567890123456789X` with the caret at `(19, 0)`, destroying the `0` at
    // column 19 that all three oracles keep. HT no longer touches the flag, so `mt` is now
    // asserted in the same loop as the three witnesses — one expectation, no separate `mt`
    // arm left to drift away from them.
    for (name, row, cursor) in [
        ("mt", &rows.mt, cursors.mt),
        ("rio", &rows.rio, cursors.rio),
        ("wez", &rows.wez, cursors.wez),
        ("qw", &rows.qw, cursors.qw),
    ] {
        assert_eq!(
            row[0], "12345678901234567890",
            "{name} must keep the whole first row"
        );
        assert_eq!(row[1], "X", "{name} must put the character on the next row");
        assert_eq!(
            cursor,
            (1, 1),
            "{name} caret lands after the wrapped character"
        );
    }
}

/// **D1's hardest case — HT with no tab stops at all.** `CSI 3 g` clears every stop; where
/// does the next HT land? xterm and the DEC spec say the last column. An engine that
/// searches a stop table and falls off the end can land at column 0, not move at all, or
/// walk one column.
#[test]
fn d1_ht_with_no_stops_left() {
    let bytes = b"\x1b[3g\t";
    let four = tab_landing(bytes);
    println!(
        "D1 HT with all stops cleared: mt {:?} rio {:?} wez {:?} qw {:?}",
        four.mt, four.rio, four.wez, four.qw
    );
    // And twice, in case the first one is a special case of "already at the end".
    let twice = tab_landing(b"\x1b[3g\t\t");
    println!(
        "D1 HT twice, no stops:        mt {:?} rio {:?} wez {:?} qw {:?}",
        twice.mt, twice.rio, twice.wez, twice.qw
    );
    assert!(
        !four.ours_alone(),
        "three independent witnesses agree on where HT lands with no stops and we differ: {four:?}"
    );
}

/// **D2 — HTS sets a stop**, including one that is not on the default 8-column grid, and
/// **D3's Ps 0 half** — `CSI 0 g` clears the stop under the cursor and nothing else.
#[test]
fn d2_d3_hts_and_tbc_zero() {
    // Set a stop at column 3 (1-based 4), then tab to it from column 0.
    let set = tab_landing(b"\x1b[1;4H\x1bH\x1b[1;1H\t");
    println!(
        "D2 HTS at col 3, then HT: mt {:?} rio {:?} wez {:?} qw {:?}",
        set.mt, set.rio, set.wez, set.qw
    );
    assert!(
        !set.ours_alone(),
        "HTS diverged from three agreeing witnesses: {set:?}"
    );

    // Clear the default stop at column 8 with TBC 0 while sitting on it, then tab from 0:
    // the cursor should skip past 8 to the next surviving stop.
    let cleared = tab_landing(b"\x1b[1;9H\x1b[0g\x1b[1;1H\t");
    println!(
        "D3 TBC 0 at col 8, then HT: mt {:?} rio {:?} wez {:?} qw {:?}",
        cleared.mt, cleared.rio, cleared.wez, cleared.qw
    );

    // **DEFECT D3-a, fixed 2026-08-17 (row R3-02).** This asserted `mt == (8, 0)`: `TBC 0`
    // was `tab_stops.retain(|&c| c != t.col)`, which could only remove an *explicit* `HTS`
    // stop, and column 8 was an implicit stop from the every-8 grid that was never in that
    // list — so nothing was removed and the stop survived a sequence sent to clear it.
    // `mt-core` now keeps the dense table the oracles do, where a default stop is an
    // ordinary bit and clears like any other.
    for (name, got) in [
        ("mt", cleared.mt),
        ("rio", cleared.rio),
        ("wez", cleared.wez),
        ("qw", cleared.qw),
    ] {
        assert_eq!(
            got,
            (16, 0),
            "{name} clears the default stop and tabs on to 16"
        );
    }
}

/// **D3 — TBC parameters 1 and 2, the reason the row is `PARTIAL`.**
///
/// `mt-core` ignores Ps 1 and Ps 2 deliberately: they are vertical-tab senses (clear the
/// line tabulation stop / clear all line tabulation stops) and this terminal has no vertical
/// tab stops to clear. The question this pass must answer is whether *ignoring* them is what
/// the ecosystem does, or whether the oracles treat them as a horizontal clear — in which
/// case the row is a real divergence rather than a documented simplification.
///
/// The discriminating probe: clear with Ps 1 / Ps 2, then tab. If the stops survive, the
/// parameter was ignored.
#[test]
fn d3_tbc_one_and_two_are_ignored_by_everyone() {
    for ps in [1u16, 2] {
        let bytes = format!("\x1b[1;9H\x1b[{ps}g\x1b[1;1H\t").into_bytes();
        let four = tab_landing(&bytes);
        println!(
            "D3 TBC {ps}, then HT from col 0: mt {:?} rio {:?} wez {:?} qw {:?}",
            four.mt, four.rio, four.wez, four.qw
        );
        assert_eq!(
            four.mt,
            (8, 0),
            "TBC {ps} should leave the horizontal stops alone on our side"
        );
        assert!(
            !four.ours_alone(),
            "TBC {ps}: three independent witnesses agree against us — the row is a defect, \
             not a simplification: {four:?}"
        );
    }
}

/// **D4 — CHT forward tabs** and **D5 — CBT backward tabs**, at their boundaries: parameter
/// 0 (which must mean 1), a large parameter that runs off the end, and CBT at column 0 with
/// nowhere to go.
#[test]
fn d4_d5_cht_and_cbt_boundaries() {
    let cases: &[(&str, &[u8])] = &[
        ("CHT default", b"\x1b[I"),
        ("CHT 0", b"\x1b[0I"),
        ("CHT 1", b"\x1b[1I"),
        ("CHT 3", b"\x1b[3I"),
        ("CHT 99 (off the end)", b"\x1b[99I"),
        ("CBT from col 0", b"\x1b[Z"),
        ("CBT 0 from col 0", b"\x1b[0Z"),
        ("CBT from col 10", b"\x1b[1;11H\x1b[Z"),
        ("CBT 2 from col 19", b"\x1b[1;20H\x1b[2Z"),
        ("CBT 99 (off the front)", b"\x1b[1;20H\x1b[99Z"),
    ];
    let mut divergent = Vec::new();
    for (name, bytes) in cases {
        let four = tab_landing(bytes);
        println!(
            "D4/D5 {name:>22}: mt {:?} rio {:?} wez {:?} qw {:?}",
            four.mt, four.rio, four.wez, four.qw
        );
        if four.ours_alone() {
            divergent.push(format!("{name}: {four:?}"));
        }
    }
    assert!(
        divergent.is_empty(),
        "CHT/CBT: three independent witnesses agree against us:\n  {}",
        divergent.join("\n  ")
    );
}

/// **Tab stops after a resize**, the case no single-width probe reaches. A narrower screen
/// must not leave stops beyond its last column reachable, and a wider one is where an engine
/// that stores stops as a fixed-width bitmap silently loses them.
#[test]
fn d_tab_stops_survive_a_resize() {
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(b"\t", 0);
    assert_eq!(term.cursor(), (8, 0), "baseline stop at 8");
    term.resize(40, SWEEP_ROWS);
    term.advance(b"\r\t\t\t\t", 0);
    let wide = term.cursor();
    term.resize(SWEEP_COLS, SWEEP_ROWS);
    term.advance(b"\r\t", 0);
    let narrow = term.cursor();
    println!("D tab stops after 20→40→20: at 40 cols {wide:?}, back at 20 cols {narrow:?}");
    assert_eq!(
        wide.0, 32,
        "the widened screen should have stops every 8 columns out to 32"
    );
    assert_eq!(narrow, (8, 0), "the first stop must survive a shrink");
}

/// **The structural question behind D1–D5**, which the landing-column cases above only
/// glance at: *how is the stop table modelled?*
///
/// `mt-core` keeps a **sparse list of explicit `HTS` stops plus an implicit every-8 grid**
/// (`tab_stops: Vec<u16>` + `tab_defaults_cleared`), and `next_tab_stop` prefers *any*
/// explicit stop ahead of the cursor over a nearer implicit one. The oracles keep a **dense
/// bitmap initialised to every-8**, where an added stop is simply another bit.
///
/// The two models agree whenever an added stop happens to be nearer than the default —
/// which is why `d2_d3_hts_and_tbc_zero`'s column-3 case passes. They part company as soon
/// as it is not. This probe is the discriminating one, and it is separate from the landing
/// cases so a failure names the model rather than a column number.
#[test]
fn d2_an_hts_stop_beyond_the_first_default_stop() {
    // A stop at column 12, with the default stop at 8 still standing in front of it.
    let bytes = b"\x1b[1;13H\x1bH\x1b[1;1H\t";
    let four = tab_landing(bytes);
    println!(
        "D2 HTS at col 12, then HT from col 0: mt {:?} rio {:?} wez {:?} qw {:?}",
        four.mt, four.rio, four.wez, four.qw
    );

    // **DEFECT D2-a, fixed 2026-08-17 (row R3-02).** This asserted `mt == (12, 0)` — an
    // explicit stop outranking a nearer default — against the three lineages' `(8, 0)`.
    // `mt-core` now keeps the same dense table they do, so all four are asserted together.
    for (name, got) in [
        ("mt", four.mt),
        ("rio", four.rio),
        ("wez", four.wez),
        ("qw", four.qw),
    ] {
        assert_eq!(
            got,
            (8, 0),
            "{name} honours the surviving default stop at 8"
        );
    }
}

/// **D5's mirror of the same question.** `CBT` reads the table backwards, so a sparse model
/// that prefers explicit stops diverges here too — and in the opposite direction, which is
/// worth measuring separately rather than assuming it follows.
#[test]
fn d5_cbt_across_an_hts_stop_and_a_default() {
    let bytes = b"\x1b[1;5H\x1bH\x1b[1;20H\x1b[Z";
    let four = tab_landing(bytes);
    println!(
        "D5 HTS at col 4, CBT from col 19: mt {:?} rio {:?} wez {:?} qw {:?}",
        four.mt, four.rio, four.wez, four.qw
    );

    // **DEFECT D5-a, fixed 2026-08-17 (row R3-02) — it was the worst of the family.** This
    // asserted `mt == (4, 0)`: backwards, the sparse model skipped *two* surviving default
    // stops (16 and 8) to reach the single explicit one at 4, where forwards (D2-a) it
    // skipped one. Same root cause, and the dense table closes both.
    for (name, got) in [
        ("mt", four.mt),
        ("rio", four.rio),
        ("wez", four.wez),
        ("qw", four.qw),
    ] {
        assert_eq!(
            got,
            (16, 0),
            "{name} stops at the nearest default going back"
        );
    }
}

/// **D3's other half — `TBC 3` then `HTS`**, the path `tabs(1)` actually takes to install a
/// custom stop table. This one is expected to work on our side (`tab_defaults_cleared` is
/// exactly the bit that makes it work), and measuring it matters because it is the common
/// path: if it were broken the severity of the whole family would change.
#[test]
fn d3_clear_all_then_set_custom_stops() {
    // Clear everything, put stops at columns 4 and 10, then walk them from column 0.
    let install = b"\x1b[3g\x1b[1;5H\x1bH\x1b[1;11H\x1bH\x1b[1;1H";
    for (name, tabs) in [
        ("one tab", &b"\t"[..]),
        ("two tabs", &b"\t\t"[..]),
        ("three tabs", &b"\t\t\t"[..]),
    ] {
        let mut bytes = install.to_vec();
        bytes.extend_from_slice(tabs);
        let four = tab_landing(&bytes);
        println!(
            "D3 custom table, {name:>10}: mt {:?} rio {:?} wez {:?} qw {:?}",
            four.mt, four.rio, four.wez, four.qw
        );
        assert!(
            !four.ours_alone(),
            "the custom-stop path diverged at {name}: {four:?}"
        );
    }
}

// ======================================================= E. editing ops ===
// Thirteen `FULL` rows and one `PARTIAL`, none individually witnessed by `oracle.rs` — §6 of
// the matrix names "editing primitives individually (E1–E7)" as an unwitnessed set. Clause 7
// asks for parameter boundaries, defaults, invalid values and reset behaviour, so every
// primitive below is asked for `0`, its default, a value that runs off the end, and a
// position against a margin or a scroll region.

/// A canvas with a recognisable pattern, so a shift by one column or one row is legible in
/// the failure message rather than hidden in a field of blanks.
const CANVAS: &[u8] = b"ABCDEFGHIJ\r\nabcdefghij\r\nKLMNOPQRST\r\nklmnopqrst\r\n0123456789";

/// The whole visible grid after `CANVAS` and then `bytes`, on four engines.
fn edit_case(bytes: &[u8]) -> Four<Vec<String>> {
    let mut all = CANVAS.to_vec();
    all.extend_from_slice(bytes);
    four_rows(&all, SWEEP_COLS, SWEEP_ROWS)
}

/// Positive control for the editing reader. Without the first half every "they agree" below
/// could be four engines agreeing on an empty screen; without the second, on an unmodified
/// one.
#[test]
fn control_the_editing_reader_sees_the_canvas_and_a_change() {
    let untouched = edit_case(b"");
    assert_eq!(
        untouched.mt[0], "ABCDEFGHIJ",
        "the canvas is not reaching our grid"
    );
    for (name, rows) in [
        ("rio", &untouched.rio),
        ("wez", &untouched.wez),
        ("qw", &untouched.qw),
    ] {
        assert_eq!(rows[0], "ABCDEFGHIJ", "the canvas is not reaching {name}");
    }
    let erased = edit_case(b"\x1b[1;1H\x1b[2K");
    assert_ne!(
        erased.mt[0], untouched.mt[0],
        "the editing reader cannot see an erase"
    );
}

/// Runs a table of cases and separates two outcomes that must never be confused: cases where
/// the three independent witnesses agree and we differ (a finding about us), and cases where
/// the witnesses split (an oracle disagreement, printed but not charged to us).
fn report_sweep(family: &str, cases: &[(&str, &[u8])]) {
    let mut ours_alone = Vec::new();
    for (name, bytes) in cases {
        let four = edit_case(bytes);
        if four.ours_alone() {
            ours_alone.push(format!(
                "{family} {name}\n      mt  {:?}\n      all {:?}",
                four.mt, four.rio
            ));
        } else if four.rio != four.wez || four.wez != four.qw {
            println!(
                "{family} {name}: WITNESSES SPLIT\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
                four.mt, four.rio, four.wez, four.qw
            );
        }
    }
    assert!(
        ours_alone.is_empty(),
        "{family}: three independent witnesses agree against us in {} case(s):\n    {}",
        ours_alone.len(),
        ours_alone.join("\n    ")
    );
}

/// **E1 ICH, E2 DCH, E3 ECH** — the in-row primitives, at every boundary clause 7 names.
#[test]
fn e1_e2_e3_in_row_primitives() {
    report_sweep(
        "E1/E2/E3",
        &[
            ("ICH default", b"\x1b[1;3H\x1b[@"),
            ("ICH 0 (means 1)", b"\x1b[1;3H\x1b[0@"),
            ("ICH 3", b"\x1b[1;3H\x1b[3@"),
            ("ICH past the row", b"\x1b[1;3H\x1b[99@"),
            ("ICH at the last column", b"\x1b[1;20H\x1b[3@"),
            ("DCH default", b"\x1b[1;3H\x1b[P"),
            ("DCH 0 (means 1)", b"\x1b[1;3H\x1b[0P"),
            ("DCH 5", b"\x1b[1;3H\x1b[5P"),
            ("DCH past the row", b"\x1b[1;3H\x1b[99P"),
            ("DCH at the last column", b"\x1b[1;20H\x1b[3P"),
            ("ECH default", b"\x1b[1;3H\x1b[X"),
            ("ECH 0 (means 1)", b"\x1b[1;3H\x1b[0X"),
            ("ECH 4", b"\x1b[1;3H\x1b[4X"),
            ("ECH past the row", b"\x1b[1;3H\x1b[99X"),
            ("ECH at the last column", b"\x1b[1;20H\x1b[9X"),
        ],
    );
}

/// **E4 IL, E5 DL** — the line primitives, including the case the matrix claims is
/// region-clamped and the one that tests whether the clamp holds when the cursor sits
/// *outside* the region, where implementations classically differ.
#[test]
fn e4_e5_line_primitives() {
    report_sweep(
        "E4/E5",
        &[
            ("IL default", b"\x1b[2;1H\x1b[L"),
            ("IL 0 (means 1)", b"\x1b[2;1H\x1b[0L"),
            ("IL 2", b"\x1b[2;1H\x1b[2L"),
            ("IL past the screen", b"\x1b[2;1H\x1b[99L"),
            ("IL on the last row", b"\x1b[6;1H\x1b[2L"),
            ("IL keeps the column", b"\x1b[2;5H\x1b[L"),
            ("DL default", b"\x1b[2;1H\x1b[M"),
            ("DL 0 (means 1)", b"\x1b[2;1H\x1b[0M"),
            ("DL 3", b"\x1b[2;1H\x1b[3M"),
            ("DL past the screen", b"\x1b[2;1H\x1b[99M"),
            ("DL on the last row", b"\x1b[6;1H\x1b[2M"),
            ("IL inside a region", b"\x1b[2;4r\x1b[3;1H\x1b[L"),
            ("DL inside a region", b"\x1b[2;4r\x1b[3;1H\x1b[M"),
            (
                "IL with the cursor above the region",
                b"\x1b[3;5r\x1b[1;1H\x1b[L",
            ),
            (
                "DL with the cursor above the region",
                b"\x1b[3;5r\x1b[1;1H\x1b[M",
            ),
            (
                "IL with the cursor below the region",
                b"\x1b[2;3r\x1b[5;1H\x1b[L",
            ),
            (
                "DL with the cursor below the region",
                b"\x1b[2;3r\x1b[5;1H\x1b[M",
            ),
        ],
    );
}

/// **E6 SU, E7 SD** — scrolling, with and without a region, at their boundaries.
#[test]
fn e6_e7_scroll_up_and_down() {
    report_sweep(
        "E6/E7",
        &[
            ("SU default", b"\x1b[S"),
            ("SU 0 (means 1)", b"\x1b[0S"),
            ("SU 3", b"\x1b[3S"),
            ("SU past the screen", b"\x1b[99S"),
            ("SD default", b"\x1b[T"),
            ("SD 0 (means 1)", b"\x1b[0T"),
            ("SD 3", b"\x1b[3T"),
            ("SD past the screen", b"\x1b[99T"),
            ("SU inside a region", b"\x1b[2;4r\x1b[S"),
            ("SD inside a region", b"\x1b[2;4r\x1b[T"),
            ("SU 99 inside a region", b"\x1b[2;4r\x1b[99S"),
            ("SD 99 inside a region", b"\x1b[2;4r\x1b[99T"),
            ("SU with a one-row region", b"\x1b[3;3r\x1b[S"),
        ],
    );
}

/// **E8 ED, E10 EL**, every parameter including the invalid ones. E9's scrollback half is a
/// separate test, since the engines spell history differently.
#[test]
fn e8_e10_erase_in_display_and_line() {
    report_sweep(
        "E8/E10",
        &[
            ("ED default (0)", b"\x1b[3;5H\x1b[J"),
            ("ED 0", b"\x1b[3;5H\x1b[0J"),
            ("ED 1", b"\x1b[3;5H\x1b[1J"),
            ("ED 2", b"\x1b[3;5H\x1b[2J"),
            ("ED 4 (invalid)", b"\x1b[3;5H\x1b[4J"),
            ("ED 0 at the home cell", b"\x1b[1;1H\x1b[0J"),
            ("ED 1 at the last cell", b"\x1b[6;20H\x1b[1J"),
            ("EL default (0)", b"\x1b[3;5H\x1b[K"),
            ("EL 0", b"\x1b[3;5H\x1b[0K"),
            ("EL 1", b"\x1b[3;5H\x1b[1K"),
            ("EL 2", b"\x1b[3;5H\x1b[2K"),
            ("EL 4 (invalid)", b"\x1b[3;5H\x1b[4K"),
            ("EL 0 at column 0", b"\x1b[3;1H\x1b[0K"),
            ("EL 1 at the last column", b"\x1b[3;20H\x1b[1K"),
        ],
    );
}

/// **E12 REP**, whose whole risk is *what* it repeats. The matrix says it repeats
/// `last_printed` through `print_char`, so wrap and wide behave identically — the cases that
/// test that claim are a repeat with no prior character, one after a control, one after a
/// cursor move, one after a wide character, and one that runs off the row.
#[test]
fn e12_rep_boundaries() {
    report_sweep(
        "E12",
        &[
            ("REP with no prior print", b"\x1b[2J\x1b[1;1H\x1b[3b"),
            ("REP default", b"\x1b[6;1HZ\x1b[b"),
            ("REP 0 (means 1)", b"\x1b[6;1HZ\x1b[0b"),
            ("REP 5", b"\x1b[6;1HZ\x1b[5b"),
            ("REP past the row", b"\x1b[6;1HZ\x1b[99b"),
            ("REP after a control", b"\x1b[6;1HZ\r\x1b[3b"),
            ("REP after a CUP", b"\x1b[6;1HZ\x1b[6;5H\x1b[3b"),
            ("REP after a wide char", "\x1b[6;1H世\x1b[3b".as_bytes()),
            ("REP after SGR", b"\x1b[6;1HZ\x1b[31m\x1b[3b"),
        ],
    );
}

/// **E13 IRM insert mode**, including the two interactions the matrix claims elsewhere: a
/// wide character at the last column, and the deferred wrap.
#[test]
fn e13_insert_mode() {
    report_sweep(
        "E13",
        &[
            ("IRM off (baseline)", b"\x1b[4l\x1b[1;3HXY"),
            ("IRM on", b"\x1b[4h\x1b[1;3HXY"),
            ("IRM on at column 0", b"\x1b[4h\x1b[1;1HXY"),
            ("IRM on at the last column", b"\x1b[4h\x1b[1;20HXY"),
            ("IRM on then off", b"\x1b[4h\x1b[1;3HX\x1b[4lY"),
            ("IRM on with a wide char", "\x1b[4h\x1b[1;3H世".as_bytes()),
            (
                "IRM on with a wide char at the last column",
                "\x1b[4h\x1b[1;20H世".as_bytes(),
            ),
        ],
    );
}

/// **A limit of the fourth reader, measured rather than assumed.**
///
/// `qwertty`'s `dump_string` does not emit the spacer cell that follows a wide character;
/// the other three engines are read cell by cell and do. So on any case containing a wide
/// character the fourth column differs for a reason that is about the *reader*, not the
/// engine — and a three-witness consensus can never form there.
///
/// That matters in the unsafe direction: `ours_alone()` requires all three witnesses to
/// agree, so a spurious qwertty difference can **hide** a real defect of ours behind a false
/// "the witnesses split". Every wide-character verdict in `SEMANTIC-CORRECTNESS.md`
/// therefore falls back to two witnesses (rio + wezterm) and says so.
#[test]
fn control_the_qwertty_reader_drops_the_wide_char_spacer() {
    let four = four_rows("世X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    four.report("wide-char spacer");
    assert_eq!(four.mt[0], "世 X", "we spell the spacer as a space");
    assert_eq!(four.rio[0], "世 X", "so does rio");
    assert_eq!(four.wez[0], "世 X", "so does wezterm");
    assert_eq!(
        four.qw[0], "世X",
        "qwertty's dump omits it — a reader artifact, not an engine one"
    );
}

/// **E11 — EL 0 at the deferred-wrap column.** The matrix records this as already matched to
/// the ecosystem after measurement, with an `oracle.rs` test naming rio. It is re-measured
/// here against the **third** lineage, which that test never asked.
#[test]
fn e11_erase_right_at_the_deferred_wrap_column() {
    let bytes = b"12345678901234567890\x1b[K";
    let four = four_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
    four.report("E11 EL 0 with the wrap armed");
    assert!(
        !four.ours_alone(),
        "E11 was aligned to rio and wezterm; the third lineage disagrees with that \
         alignment: {four:?}"
    );
}

/// **E9 — ED 3 clears scrollback only.** Read through each engine's own history count rather
/// than the visible grid, since that is the state the row is about.
#[test]
fn e9_ed3_clears_history_and_keeps_the_screen() {
    let fill = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(fill, 0);
    let screen_before = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    let history_before = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    ours.advance(b"\x1b[3J", 0);
    let history_after = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    let screen_after = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, fill);
    let rio_before = rio.grid.history_size();
    parser.advance(&mut rio, b"\x1b[3J");
    let rio_after = rio.grid.history_size();
    let rio_screen = rio_rows_of(&rio, SWEEP_COLS, SWEEP_ROWS);

    println!(
        "E9 history before→after: mt {history_before}→{history_after}, rio {rio_before}→{rio_after}"
    );
    assert!(
        history_before > 0 && rio_before > 0,
        "the fill produced no history — the reader is blind"
    );
    assert_eq!(history_after, 0, "ED 3 must drop our history");
    assert_eq!(rio_after, 0, "ED 3 must drop rio's history");
    assert_eq!(
        screen_before, screen_after,
        "ED 3 must not touch the visible screen"
    );
    assert_eq!(
        screen_after, rio_screen,
        "the visible screen must survive identically"
    );
}

/// **E14 — protected areas.** The matrix calls this `PARTIAL`: `?J` / `?K` are accepted but
/// aliased to the ordinary erase, and no DECSCA attribute exists. Pass 1 records that as a
/// documented approximation.
///
/// Whether it is an *observable* divergence turns on something Pass 1 never measured: does
/// any oracle actually enforce protection? If none does, the approximation is the
/// ecosystem's behaviour and E14 is `INTENTIONALLY_DIFFERENT` at worst. If one does, a
/// program using DECSCA sees protected text erased here and kept there — a real defect.
///
/// **One does — qwertty — and the answer was measured, so this now asserts rather than
/// reports.** All four readings, `\e[1"qPROT\e[0"qXXXX\e[1;1H\e[?2K` over `CANVAS`:
/// ours `""`, rio `"PROTXXXXIJ"`, wezterm `"PROTXXXXIJ"`, qwertty `"PROT"`. Ours was the only
/// engine that *destroyed* the protected text — the aliasing turned a sequence meant to spare
/// it into a total erase, and a form-entry program lost its template.
///
/// **Session R3c closed R3-08 on decision D-03 branch (a): stop the aliasing.** So the target
/// is "no erase occurs", not "protection enforced" — rio and wezterm ignore `?J`/`?K` outright,
/// that is the majority Alex chose, and it is what our own DA1 already promises by omitting
/// parameter 6. Real DECSCA (qwertty's answer) stays an R7-02 candidate; this test is written
/// so that implementing it later reddens **this** assertion and nothing else, which is the
/// signal that wants to exist on the day someone tries.
#[test]
fn e14_decsel_is_ignored_because_protection_is_not_modelled() {
    // Mark `PROT` protected, leave `XXXX` unprotected, then selectively erase the line.
    let bytes = b"\x1b[1;1H\x1b[1\"qPROT\x1b[0\"qXXXX\x1b[1;1H\x1b[?2K";
    let four = edit_case(bytes);
    four.report("E14 DECSCA + DECSEL ?2K — protected text survives iff protection is modelled");
    assert_eq!(
        four.mt[0], "PROTXXXXIJ",
        "R3-08 branch (a): `?2K` must erase nothing at all. Read `\"\"` — the whole line, \
         protected text included — while the aliasing stood"
    );
    assert_eq!(
        four.mt[0], four.rio[0],
        "rio ignores DECSEL; we now agree with it"
    );
    assert_eq!(
        four.mt[0], four.wez[0],
        "and with wezterm, which is the majority D-03 followed"
    );
    assert_eq!(
        four.qw[0], "PROT",
        "qwertty is the one engine that models protection — the R7-02 capability, not this row"
    );

    // The control, and it is the whole reason a no-op is safe to assert: the *unprotected*
    // erase still erases. Without it this test would pass on a terminal that had stopped
    // implementing EL altogether.
    let unprotected = edit_case(b"\x1b[1;1HPROTXXXX\x1b[1;1H\x1b[2K");
    println!(
        "E14 the same erase with no DECSCA at all: mt {:?}",
        unprotected.mt[0]
    );
    assert_eq!(
        unprotected.mt[0], "",
        "the standard `\\e[2K` must still clear the line"
    );
}

// ================================================= I. device queries ===
// Replies, not grids. §6 of the matrix names "device query replies beyond the mode probes"
// as unwitnessed. The grading rule differs from every other family here: **an identity reply
// is supposed to differ between engines**, so DA1/DA2/XTVERSION are graded on shape and
// truthfulness rather than on byte equality, and only the positional and status replies
// (CPR, DSR, DECRQM) are compared literally.

/// Prints what three engines answered, for the rows where the answer is an identity.
fn report_replies(label: &str, bytes: &[u8]) -> Three<Vec<u8>> {
    let three = three_replies(bytes);
    println!(
        "{label}\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        show(&three.mt),
        show(&three.rio),
        show(&three.wez)
    );
    three
}

/// **I4 DSR 5, I5 DSR 6 / CPR, I6 DECXCPR** — the replies that carry *state* rather than an
/// identity, so they can be compared byte for byte and must be.
#[test]
fn i4_i5_positional_replies_are_byte_identical() {
    // DSR 5: a fixed "terminal ok".
    let dsr = report_replies("I4 DSR 5", b"\x1b[5n");
    assert_eq!(dsr.mt, b"\x1b[0n", "DSR 5 must answer 'ready'");
    assert_eq!(dsr.mt, dsr.rio, "DSR 5 is a fixed status — rio must match");
    assert_eq!(
        dsr.mt, dsr.wez,
        "DSR 5 is a fixed status — wezterm must match"
    );

    // CPR from several positions, including the origin and the far corner.
    for (name, bytes, want) in [
        ("home", &b"\x1b[1;1H\x1b[6n"[..], &b"\x1b[1;1R"[..]),
        ("middle", &b"\x1b[3;5H\x1b[6n"[..], &b"\x1b[3;5R"[..]),
        ("last cell", &b"\x1b[6;20H\x1b[6n"[..], &b"\x1b[6;20R"[..]),
        (
            "after CUP past the end",
            &b"\x1b[99;99H\x1b[6n"[..],
            &b"\x1b[6;20R"[..],
        ),
    ] {
        let three = three_replies(bytes);
        assert_eq!(three.mt, want, "I5 CPR {name}: ours");
        assert_eq!(three.rio, want, "I5 CPR {name}: rio");
        assert_eq!(three.wez, want, "I5 CPR {name}: wezterm");
    }
}

/// **I5's real question — C14: does CPR report the deferred column?** The matrix claims it
/// reports the column the cursor still sits on, "the behaviour `readline` needs". That is
/// exactly the state D1-a showed us mishandling for tabs, so it is worth a literal witness.
#[test]
fn i5_c14_cpr_at_the_deferred_wrap_column() {
    let bytes = b"12345678901234567890\x1b[6n";
    let three = report_replies("I5/C14 CPR with the wrap armed (20 cols)", bytes);
    assert_eq!(
        three.mt, b"\x1b[1;20R",
        "we must report the column the caret still occupies"
    );
    assert_eq!(three.rio, three.mt, "rio must agree");
    assert_eq!(three.wez, three.mt, "wezterm must agree");
}

/// **I6 DECXCPR** (`CSI ? 6 n`) — the private form, which carries a page number. Pass 1
/// records every oracle cell as UNKNOWN, so this measures whether they answer at all.
#[test]
fn i6_decxcpr_private_cursor_report() {
    let three = report_replies("I6 DECXCPR \\e[?6n from row 2 col 3", b"\x1b[2;3H\x1b[?6n");
    assert_eq!(
        three.mt, b"\x1b[?2;3;1R",
        "ours carries row, column and page"
    );
    // Recorded, not required: whether the oracles implement the private form at all.
    println!(
        "I6 oracle support: rio {}, wezterm {}",
        if three.rio.is_empty() {
            "silent"
        } else {
            "answers"
        },
        if three.wez.is_empty() {
            "silent"
        } else {
            "answers"
        }
    );
}

/// **I1 DA1, I2 DA2** — identity replies. Graded on *shape and truthfulness*, never on byte
/// equality: three engines are supposed to answer three different identities, and a test
/// that demanded they match would mark all of them wrong.
///
/// The truthfulness half is the one that matters. DA1's parameters are a capability claim,
/// and a terminal that claims a capability it does not have breaks the programs that believe
/// it — the matrix records that MetalTerm deliberately omits `4` (sixel) because K3/N1 say
/// sixel is not implemented. That consistency is what is checked here.
#[test]
fn i1_i2_device_attributes_are_well_formed_and_truthful() {
    let da1 = report_replies("I1 DA1 \\e[c", b"\x1b[c");
    for (name, reply) in [("mt", &da1.mt), ("rio", &da1.rio), ("wez", &da1.wez)] {
        assert!(!reply.is_empty(), "{name} did not answer DA1 at all");
        assert!(
            reply.starts_with(b"\x1b[?"),
            "{name}'s DA1 is not a private CSI: {:?}",
            show(reply)
        );
        assert!(
            reply.ends_with(b"c"),
            "{name}'s DA1 does not end in 'c': {:?}",
            show(reply)
        );
    }
    // Truthfulness: we must not advertise sixel (`4`) while K3/N1 record it as absent.
    let ours = String::from_utf8_lossy(&da1.mt).to_string();
    let params: Vec<&str> = ours
        .trim_start_matches("\x1b[?")
        .trim_end_matches('c')
        .split(';')
        .collect();
    assert!(
        !params.contains(&"4"),
        "DA1 advertises sixel (4) that N1 records as unimplemented"
    );
    assert!(
        params.contains(&"62"),
        "DA1 should claim a VT220-class level: {ours:?}"
    );

    // DA2 and DA1 must not be confused with each other; both are `c`-final.
    let da2 = report_replies("I2 DA2 \\e[>c", b"\x1b[>c");
    assert!(
        !da2.mt.is_empty() && da2.mt.ends_with(b"c"),
        "DA2 must answer"
    );
    assert_ne!(da2.mt, da1.mt, "DA2 must not repeat DA1's answer");
    assert!(
        da2.mt.starts_with(b"\x1b[>"),
        "DA2 must use the secondary form: {:?}",
        show(&da2.mt)
    );

    // I3 DA3 is a `NO` row; recorded here because the probe is free and confirms silence
    // rather than a malformed answer.
    let da3 = report_replies("I3 DA3 \\e[=c (a NO row)", b"\x1b[=c");
    assert!(
        da3.mt.is_empty(),
        "we should stay silent on DA3, not answer badly"
    );
}

/// **I7 XTVERSION** — a DCS-framed identity. Same grading rule; what is checked is that the
/// framing is well formed, since a malformed DCS reply can leave a client's parser stuck.
#[test]
fn i7_xtversion_is_a_well_formed_dcs() {
    let three = report_replies("I7 XTVERSION \\e[>q", b"\x1b[>q");
    assert!(!three.mt.is_empty(), "we must answer XTVERSION");
    assert!(
        three.mt.starts_with(b"\x1bP>|"),
        "XTVERSION must open with DCS >| : {:?}",
        show(&three.mt)
    );
    assert!(
        three.mt.ends_with(b"\x1b\\"),
        "XTVERSION must close with ST: {:?}",
        show(&three.mt)
    );
}

/// **I8 / K1 XTGETTCAP** — `PARTIAL` in the matrix: three capability names answered, `TN`
/// deliberately refused, everything else refused. The correctness question is not *how many*
/// names are answered but whether a refusal is **well formed**: XTGETTCAP's protocol says a
/// failed request is `DCS 0 + r ... ST` and a successful one `DCS 1 + r ... ST`, and a client
/// that gets silence where it expects one of those waits.
#[test]
fn i8_k1_xtgettcap_answers_and_refusals_are_well_formed() {
    // `Co` = number of colours, hex-encoded as `436f`.
    let known = report_replies("I8 XTGETTCAP Co (known)", b"\x1bP+q436f\x1b\\");
    assert!(
        known.mt.starts_with(b"\x1bP1+r"),
        "a known capability must answer DCS 1+r: {:?}",
        show(&known.mt)
    );
    assert!(
        known.mt.ends_with(b"\x1b\\"),
        "and close with ST: {:?}",
        show(&known.mt)
    );

    // `TN` = terminal name, hex `544e` — deliberately refused per the matrix.
    let refused = report_replies(
        "I8 XTGETTCAP TN (deliberately refused)",
        b"\x1bP+q544e\x1b\\",
    );
    assert!(
        !refused.mt.is_empty(),
        "a deliberate refusal must still be a reply — silence hangs a client that waits"
    );
    assert!(
        refused.mt.starts_with(b"\x1bP0+r"),
        "a refusal must be DCS 0+r: {:?}",
        show(&refused.mt)
    );

    // A name no engine has, hex for `zz`.
    let unknown = report_replies("I8 XTGETTCAP zz (unknown)", b"\x1bP+q7a7a\x1b\\");
    assert!(
        unknown.mt.starts_with(b"\x1bP0+r"),
        "an unknown capability must be refused, not ignored"
    );

    // Malformed payload: odd-length hex. The reply may be anything, but it must not hang or
    // leak the payload onto the screen.
    let malformed = report_replies("I8 XTGETTCAP malformed (odd hex)", b"\x1bP+q436\x1b\\");
    println!(
        "I8 malformed accepted without panic; ours {:?}",
        show(&malformed.mt)
    );
}

/// **I9 / K2 DECRQSS** — same shape of question. Three settings answered, the rest given an
/// explicit refusal. DECRQSS's protocol is `DCS 1 $ r ... ST` for a valid request and
/// `DCS 0 $ r ST` for an invalid one, and the matrix says the refusal is explicit rather
/// than silent. That claim is checked, not assumed.
#[test]
fn i9_k2_decrqss_answers_and_refusals_are_well_formed() {
    for (name, request, want_ok) in [
        ("DECSTBM (r)", &b"\x1bP$qr\x1b\\"[..], true),
        ("SGR (m)", &b"\x1bP$qm\x1b\\"[..], true),
        ("DECSCUSR ( q)", &b"\x1bP$q q\x1b\\"[..], true),
        (
            "DECSLRM (s) — refused by design",
            &b"\x1bP$qs\x1b\\"[..],
            false,
        ),
        (
            "DECSCL (\"p) — refused by design",
            &b"\x1bP$q\"p\x1b\\"[..],
            false,
        ),
        ("nonsense (Zz)", &b"\x1bP$qZz\x1b\\"[..], false),
    ] {
        let three = report_replies(&format!("I9 DECRQSS {name}"), request);
        assert!(
            !three.mt.is_empty(),
            "I9 {name}: silence hangs a client that waits for a reply"
        );
        let prefix: &[u8] = if want_ok { b"\x1bP1$r" } else { b"\x1bP0$r" };
        assert!(
            three.mt.starts_with(prefix),
            "I9 {name}: expected {:?}, got {:?}",
            show(prefix),
            show(&three.mt)
        );
        assert!(
            three.mt.ends_with(b"\x1b\\"),
            "I9 {name}: must close with ST"
        );
    }
}

/// **I9's substance, not just its framing.** A DECRQSS answer that is well formed but
/// *reports the wrong setting* is worse than a refusal, because the client believes it.
/// These three read back a setting the probe itself has just established.
#[test]
fn i9_decrqss_reports_the_setting_that_was_actually_set() {
    let stbm = our_reply(b"\x1b[2;5r\x1bP$qr\x1b\\");
    assert_eq!(
        stbm, b"\x1bP1$r2;5r\x1b\\",
        "DECSTBM must read back the region that was set"
    );

    let cusr = our_reply(b"\x1b[4 q\x1bP$q q\x1b\\");
    assert_eq!(
        cusr, b"\x1bP1$r4 q\x1b\\",
        "DECSCUSR must read back the shape that was set"
    );
}

/// **I9's colour half — a defect no oracle can witness, so it is graded against the
/// specification and against MetalTerm's own design.**
///
/// DECRQSS SGR is a *round trip*: xterm's `ctlseqs` defines the answer as the SGR parameters
/// in effect, and the only useful thing a client can do with it is replay them. So the
/// answer has to be replayable **into the same state**.
///
/// It is not, for indexed colours: `SGR 31` comes back as `38;2;R;G;B` resolved through the
/// current theme. Replaying that pins the cell to a literal RGB triple, and MetalTerm's own
/// G16 design — the `DEFAULT_FG` flag that lets a live theme change retint theme-coloured
/// cells — depends on the distinction the readback has just destroyed.
///
/// Neither oracle can witness this: rio does not implement DECRQSS at all and wezterm
/// refuses `m`. The finding rests on the specification and on internal consistency.
///
/// **Fixed 2026-08-17 (R3-05)**, hence the rename from
/// `i9_decrqss_sgr_readback_loses_the_indexed_colour`: the old name asserted the defect.
#[test]
fn i9_decrqss_sgr_readback_keeps_the_indexed_colour() {
    let body = |bytes: &[u8]| {
        let reply = our_reply(bytes);
        assert!(
            reply.starts_with(b"\x1bP1$r") && reply.ends_with(b"m\x1b\\"),
            "not an SGR readback: {:?}",
            show(&reply)
        );
        String::from_utf8_lossy(&reply[5..reply.len() - 3]).to_string()
    };

    let indexed = body(b"\x1b[1;31m\x1bP$qm\x1b\\");
    let cube = body(b"\x1b[38;5;9m\x1bP$qm\x1b\\");
    let truecolour = body(b"\x1b[38;2;1;2;3m\x1bP$qm\x1b\\");
    let default = body(b"\x1b[39m\x1bP$qm\x1b\\");
    println!(
        "I9 SGR readback:\n  \\e[1;31m      -> {indexed:?}\n  \\e[38;5;9m    -> {cube:?}\n  \
         \\e[38;2;1;2;3m -> {truecolour:?}\n  \\e[39m        -> {default:?}"
    );

    // The parts that were already right, pinned so they cannot regress with the fix.
    assert!(
        indexed.split(';').any(|p| p == "1"),
        "bold must survive the round trip: {indexed:?}"
    );
    assert!(
        indexed.starts_with('0'),
        "the answer should open with a reset: {indexed:?}"
    );
    assert_eq!(
        truecolour, "0;38;2;1;2;3",
        "an SGR that really was truecolour round-trips exactly"
    );
    assert_eq!(default, "0", "a default foreground reports nothing at all");

    // **DEFECT I9-a, fixed 2026-08-17 (R3-05).** `31` was reported as a theme-resolved RGB
    // triple: the assertions here were `!indexed.split(';').any(|p| p == "31")` together with
    // `indexed.contains("38;2;")`, and `!cube.contains("38;5;")` for the cube half. Both now
    // assert the round trip instead — the pen remembers which SGR chose the colour.
    //
    // No runtime witness exists either way (rio has no DECRQSS, wezterm refuses `m`), so what
    // this test now enforces is xterm's `ctlseqs` plus internal consistency: whatever comes
    // back must reproduce the state it describes, which a literal triple does not.
    assert_eq!(
        indexed, "0;1;31",
        "SGR 31 must come back as 31: {indexed:?}"
    );
    assert_eq!(
        cube, "0;38;5;9",
        "SGR 38;5;9 must come back as 38;5;9, not as 91: {cube:?}"
    );

    // The replay half of "round trip", asserted rather than argued: feeding the answer back
    // must reproduce the answer. A report that resolved the index would pass the two
    // assertions above and fail this one the moment the palette moved beneath it.
    let replayed = body(format!("\x1b[{indexed}m\x1bP$qm\x1b\\").as_bytes());
    assert_eq!(
        replayed, indexed,
        "the answer must be replayable into the same state"
    );
}

/// What a DECRQM answer says, with each state's two spellings folded together — wezterm
/// answers `3` ("permanently set") where the others say `1`, and `4` where they say `2`, so
/// comparing reply bytes would call one state in two words a divergence. `Unrecognized`
/// (status `0`) stays apart from both: it is an engine honestly saying it does not implement
/// the mode. `Silent` is worse than either — a program that probes and waits gets nothing.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum ModeAnswer {
    Silent,
    Unrecognized,
    Set,
    Reset,
    Malformed,
}

fn parse_mode_answer(reply: &[u8], mode: u16, private: bool) -> ModeAnswer {
    if reply.is_empty() {
        return ModeAnswer::Silent;
    }
    let text = String::from_utf8_lossy(reply);
    let prefix = if private {
        format!("\x1b[?{mode};")
    } else {
        format!("\x1b[{mode};")
    };
    let Some(rest) = text.strip_prefix(prefix.as_str()) else {
        return ModeAnswer::Malformed;
    };
    match rest.strip_suffix("$y") {
        Some("0") => ModeAnswer::Unrecognized,
        Some("1" | "3") => ModeAnswer::Set,
        Some("2" | "4") => ModeAnswer::Reset,
        _ => ModeAnswer::Malformed,
    }
}

fn mode_answers(setup: &[u8], mode: u16, private: bool) -> Three<ModeAnswer> {
    let q = if private {
        format!("\x1b[?{mode}$p")
    } else {
        format!("\x1b[{mode}$p")
    };
    let mut bytes = setup.to_vec();
    bytes.extend_from_slice(q.as_bytes());
    let replies = three_replies(&bytes);
    Three {
        mt: parse_mode_answer(&replies.mt, mode, private),
        rio: parse_mode_answer(&replies.rio, mode, private),
        wez: parse_mode_answer(&replies.wez, mode, private),
        gh: None,
    }
}

/// Positive control for the mode reader — the exact failure `oracle.rs` documents, which
/// once made a whole axis pass while measuring nothing. Every engine must be seen to say
/// both `Set` and `Reset` for a mode that certainly flips.
#[test]
fn control_the_mode_reader_sees_a_flip_on_every_engine() {
    let on = mode_answers(b"\x1b[?25h", 25, true);
    let off = mode_answers(b"\x1b[?25l", 25, true);
    for (name, a, b) in [
        ("mt", on.mt, off.mt),
        ("rio", on.rio, off.rio),
        ("wez", on.wez, off.wez),
    ] {
        assert_eq!(a, ModeAnswer::Set, "{name} did not report ?25 set");
        assert_eq!(b, ModeAnswer::Reset, "{name} did not report ?25 reset");
    }
}

/// **I11 — DECRQM in its ANSI form**, the `PARTIAL` row. The matrix says only IRM and LNM
/// are answered and the rest are honestly reported as `0` = not recognised.
///
/// Two separable questions, and only the second can be a defect: *is the answer correct for
/// the modes that are implemented*, and *is an unimplemented mode refused honestly rather
/// than answered wrongly or met with silence*. Claiming `Reset` for a mode you do not model
/// is the dangerous answer — a client believes it and proceeds.
#[test]
fn i11_ansi_decrqm_is_honest_about_what_it_does_not_model() {
    // The two that are modelled must track their own setter.
    for (mode, name) in [(4u16, "IRM"), (20, "LNM")] {
        let set = mode_answers(format!("\x1b[{mode}h").as_bytes(), mode, false);
        let reset = mode_answers(format!("\x1b[{mode}l").as_bytes(), mode, false);
        println!("I11 {name} ({mode}): set {:?} reset {:?}", set, reset);
        assert_eq!(set.mt, ModeAnswer::Set, "I11 {name} must report itself set");
        assert_eq!(
            reset.mt,
            ModeAnswer::Reset,
            "I11 {name} must report itself reset"
        );
    }

    // The ones that are not modelled must be refused, never described.
    for (mode, name) in [(2u16, "KAM"), (12, "SRM"), (21, "GATM/unassigned")] {
        let three = mode_answers(b"", mode, false);
        println!(
            "I11 {name} ({mode}) unmodelled: mt {:?} rio {:?} wez {:?}",
            three.mt, three.rio, three.wez
        );
        assert_ne!(
            three.mt,
            ModeAnswer::Silent,
            "I11 {name}: silence hangs a client that probes and waits"
        );
        assert_ne!(
            three.mt,
            ModeAnswer::Malformed,
            "I11 {name}: the answer is not a DECRPM"
        );
        assert_eq!(
            three.mt,
            ModeAnswer::Unrecognized,
            "I11 {name}: we describe a mode we do not model — a client will believe it"
        );
    }
}

// ============================================================== J. OSC ===
// §6 names "OSC colour handling (J2, J5)" as unwitnessed. Two rows are `PARTIAL` and their
// gradings rest on reasoning rather than measurement: J2 says only indices 0–15 are
// settable, J5 that only OSC 10 accepts a set.

/// **J2 — OSC 4 palette query.** The query half is the one both sides can witness, since a
/// colour *set* is only observable through a subsequent query. Checked for framing first: an
/// OSC colour reply must echo the index and carry an `rgb:` spec, and its terminator must
/// mirror the request's (BEL in, BEL out; ST in, ST out) or a client's parser desynchronises.
#[test]
fn j2_osc4_query_framing_and_terminator_echo() {
    // ST-terminated request.
    let st = report_replies("J2 OSC 4 query index 1, ST-terminated", b"\x1b]4;1;?\x1b\\");
    assert!(
        st.mt.starts_with(b"\x1b]4;1;rgb:"),
        "must echo the index and an rgb: spec: {:?}",
        show(&st.mt)
    );
    assert!(
        st.mt.ends_with(b"\x1b\\"),
        "an ST request must get an ST reply: {:?}",
        show(&st.mt)
    );

    // BEL-terminated request — the same query, the other spelling.
    let bel = report_replies("J2 OSC 4 query index 1, BEL-terminated", b"\x1b]4;1;?\x07");
    assert!(
        bel.mt.starts_with(b"\x1b]4;1;rgb:"),
        "must echo the index: {:?}",
        show(&bel.mt)
    );
    assert!(
        bel.mt.ends_with(b"\x07"),
        "a BEL request must get a BEL reply: {:?}",
        show(&bel.mt)
    );

    // The bodies must be the same colour in both spellings.
    assert_eq!(
        &st.mt[..st.mt.len() - 2],
        &bel.mt[..bel.mt.len() - 1],
        "the terminator changed the colour"
    );
}

/// **J2's substance — does a set actually take?** Set index 1 to a known colour, then read it
/// back. This is the only way the set half is observable at all.
#[test]
fn j2_osc4_set_then_query_round_trips() {
    let low = our_reply(b"\x1b]4;1;rgb:ff/00/00\x1b\\\x1b]4;1;?\x1b\\");
    println!("J2 set index 1 to ff0000, read back: {:?}", show(&low));
    assert!(
        low.contains(&b'f') || low.windows(2).any(|w| w == b"ff"),
        "a set to index 1 must be visible in the readback: {:?}",
        show(&low)
    );

    // The matrix says 16–255 are pinned to the theme. Whether that is observable: set one,
    // read it back, and see whether the value moved.
    let before = our_reply(b"\x1b]4;200;?\x1b\\");
    let after = our_reply(b"\x1b]4;200;rgb:ff/00/00\x1b\\\x1b]4;200;?\x1b\\");
    println!(
        "J2 index 200 before {:?}, after a set {:?}",
        show(&before),
        show(&after)
    );
    let rio_after = rio_reply(b"\x1b]4;200;rgb:ff/00/00\x1b\\\x1b]4;200;?\x1b\\");
    println!("J2 index 200 after a set, rio: {:?}", show(&rio_after));
}

/// **J2's boundary cases** — the ones a fuzzer or a careless program produces. None may hang,
/// panic, or answer something a client will misparse.
#[test]
fn j2_osc4_boundaries_and_malformed_input() {
    for (name, bytes) in [
        ("index 0", &b"\x1b]4;0;?\x1b\\"[..]),
        ("index 15", &b"\x1b]4;15;?\x1b\\"[..]),
        ("index 16", &b"\x1b]4;16;?\x1b\\"[..]),
        ("index 255", &b"\x1b]4;255;?\x1b\\"[..]),
        ("index 256 (out of range)", &b"\x1b]4;256;?\x1b\\"[..]),
        ("index 99999", &b"\x1b]4;99999;?\x1b\\"[..]),
        ("no index", &b"\x1b]4;?\x1b\\"[..]),
        ("empty", &b"\x1b]4\x1b\\"[..]),
        (
            "garbage spec",
            &b"\x1b]4;1;notacolour\x1b\\\x1b]4;1;?\x1b\\"[..],
        ),
        (
            "multi-pair set",
            &b"\x1b]4;1;rgb:11/22/33;2;rgb:44/55/66\x1b\\\x1b]4;2;?\x1b\\"[..],
        ),
    ] {
        let three = three_replies(bytes);
        println!(
            "J2 {name:>26}: mt {:?} | rio {:?} | wez {:?}",
            show(&three.mt),
            show(&three.rio),
            show(&three.wez)
        );
    }

    // **DEFECT J2-a, fixed 2026-08-17 (R3-04).** 16–255 answered nothing at all while both
    // oracles answered; the assertion here was `three.mt.is_empty()` for indices 16, 100 and
    // 255. It is now the whole range rather than those three, and the *value* is asserted
    // against wezterm byte for byte — a stronger bar than the row promised.
    let mut rio_disagreed = Vec::new();
    for index in 16u16..=255 {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        let opening = format!("\x1b]4;{index};rgb:").into_bytes();
        assert!(
            three.mt.starts_with(&opening),
            "index {index} must answer, and answer about itself: {:?}",
            show(&three.mt)
        );
        assert_eq!(
            three.mt, three.wez,
            "index {index}: our answer must be wezterm's, byte for byte"
        );
        assert!(!three.rio.is_empty(), "rio must answer index {index}");
        if three.rio != three.mt {
            rio_disagreed.push(index);
        }
    }
    // rio answers every index and disagrees about the *value* on most of the cube: it uses a
    // linear 0/51/102/153/204/255 ramp where xterm's `ctlseqs` — and wezterm, and the theme
    // table `palette_colour` reads — use 0/95/135/175/215/255. Recorded rather than charged to
    // anyone: the two witnesses agree that something must be reported, and only one of them
    // agrees with the specification about what. This is why J2-a's ✅ rests on the spec and on
    // wezterm, not on "two engines answered".
    println!(
        "J2 rio disagrees on {} of 240 indices, first few {:?}",
        rio_disagreed.len(),
        &rio_disagreed[..rio_disagreed.len().min(6)]
    );
    for index in [16u16, 231, 232, 255] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        assert_eq!(
            three.mt, three.rio,
            "index {index}: the cube's corners and the grey ramp are unanimous"
        );
    }
    // Two controls, because a reader stuck at "answer" passes as quietly as one stuck at
    // "silence" (METHOD §6). The indices we answered all along must still answer —
    for index in [0u16, 7, 15] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        assert!(
            !our_reply(&bytes).is_empty(),
            "index {index} must answer on our side"
        );
    }
    // — and past the palette there is nothing to report, on any engine. `99999` is the one
    // that catches a bound checked after the cast rather than before it: as a `u8` it is 159,
    // an index that does have a colour.
    for index in ["256", "1000", "99999"] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        for (name, reply) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
            assert!(
                reply.is_empty(),
                "{name}: index {index} is past the palette: {:?}",
                show(reply)
            );
        }
    }
}

/// **J5 — OSC 10/11/12 dynamic colours.** The matrix grades this `PARTIAL`: all three answer
/// a query, only OSC 10 accepts a set, and the reasoning given is that the renderer owns the
/// clear colour and the cursor has no model slot.
///
/// The correctness questions are separable. *Answering a query* is the one a program depends
/// on — `vim`, `neovim` and every background-detection heuristic query OSC 11 and wait. *Not
/// accepting a set* is a design choice with a stated rationale. So the probe asks both and
/// keeps them apart.
#[test]
fn j5_osc_10_11_12_queries_and_sets() {
    for (osc, name) in [(10u16, "foreground"), (11, "background"), (12, "cursor")] {
        let query = format!("\x1b]{osc};?\x1b\\");
        let three = three_replies(query.as_bytes());
        println!(
            "J5 OSC {osc} ({name}) query: mt {:?} | rio {:?} | wez {:?}",
            show(&three.mt),
            show(&three.rio),
            show(&three.wez)
        );
        assert!(
            !three.mt.is_empty(),
            "J5 OSC {osc}: a query answered with silence hangs every program that waits — \
             and background detection is the commonest such query"
        );
        let prefix = format!("\x1b]{osc};rgb:");
        assert!(
            three.mt.starts_with(prefix.as_bytes()),
            "J5 OSC {osc}: the reply must echo the number and an rgb: spec: {:?}",
            show(&three.mt)
        );
    }

    // The set half, measured rather than assumed: set, then read back, and see whether the
    // value moved on each engine.
    //
    // **Asserted since R3c, where it used to only print.** All three sets are honoured now
    // (R3-10, decision D-02): OSC 10 always was, OSC 11 was refused because the window
    // background belongs to the renderer, and OSC 12 for want of a model slot — and a terminal
    // that refuses a set while still answering the query lies about the same thing in the other
    // direction. The seam is that the core stores and reports; compositing stays the renderer's.
    for (osc, name) in [(10u16, "foreground"), (11, "background"), (12, "cursor")] {
        let before = our_reply(format!("\x1b]{osc};?\x1b\\").as_bytes());
        let after =
            our_reply(format!("\x1b]{osc};rgb:12/34/56\x1b\\\x1b]{osc};?\x1b\\").as_bytes());
        let wez_after =
            wez_reply(format!("\x1b]{osc};rgb:12/34/56\x1b\\\x1b]{osc};?\x1b\\").as_bytes());
        println!(
            "J5 OSC {osc} ({name}) set: ours {} | wezterm {}",
            if before == after { "IGNORED" } else { "took" },
            if wez_after.windows(2).any(|w| w == b"12") {
                "took"
            } else {
                "IGNORED"
            }
        );
        assert_ne!(
            before, after,
            "J5 OSC {osc} ({name}): the set must move the value a later query reports. \
             OSC 11 and OSC 12 read IGNORED here until R3-10"
        );
        assert!(
            after.windows(2).any(|w| w == b"12"),
            "J5 OSC {osc} ({name}): and it must be the colour that was set: {:?}",
            show(&after)
        );
        assert!(
            wez_after.windows(2).any(|w| w == b"12"),
            "J5 OSC {osc} ({name}): wezterm takes it too — the witness this row follows"
        );
    }
}

/// **J1 title, J3 OSC 7 cwd, J4 OSC 8 hyperlinks, J6 OSC 52 write** — the rows whose effect
/// is state rather than a reply. Read through our own accessors, with the boundary cases
/// clause 7 asks for: empty payloads, a missing terminator, and an over-long one.
#[test]
fn j1_j3_osc_state_boundaries() {
    let title_of = |bytes: &[u8]| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        (t.state.title.clone(), t.title_revision())
    };

    let (plain, rev) = title_of(b"\x1b]0;hello\x1b\\");
    assert_eq!(plain, "hello", "OSC 0 must set the title");
    assert!(rev > 0, "and bump the revision so the UI can diff");

    assert_eq!(
        title_of(b"\x1b]2;via osc 2\x07").0,
        "via osc 2",
        "OSC 2 is the same slot"
    );
    assert_eq!(
        title_of(b"\x1b]0;\x1b\\").0,
        "",
        "an empty title must clear it, not be ignored"
    );

    // Unterminated: the title must not be set from a string that never ended.
    let (unterminated, unterminated_rev) = title_of(b"\x1b]0;never ends");
    println!("J1 unterminated OSC 0: title {unterminated:?}, revision {unterminated_rev}");

    // A control byte inside the payload — a sanitisation question, not a parsing one.
    println!(
        "J1 title with an embedded newline: {:?}",
        title_of(b"\x1b]0;a\nb\x1b\\").0
    );

    // J3: OSC 7 keeps the path and discards the host, per the matrix.
    let cwd_of = |bytes: &[u8]| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        t.state.cwd.clone()
    };
    assert_eq!(
        cwd_of(b"\x1b]7;file://host/tmp/x\x1b\\"),
        Some("/tmp/x".into()),
        "host discarded, path kept"
    );
    println!(
        "J3 OSC 7 with no scheme: {:?}",
        cwd_of(b"\x1b]7;/tmp/y\x1b\\")
    );
    println!("J3 OSC 7 empty: {:?}", cwd_of(b"\x1b]7;\x1b\\"));
    println!(
        "J3 OSC 7 percent-encoded: {:?}",
        cwd_of(b"\x1b]7;file://h/tmp/a%20b\x1b\\")
    );
}

// ============================================== Q. reset, O/F. alt screen ===
// §6 names "reset semantics (Q1–Q2)" and "resize of the alternate screen (O5)" as
// unwitnessed. Both are state-wide rather than cell-local, so both are read back through
// several channels at once — grid, cursor, modes and tab stops — because a reset that
// clears four of five things looks correct through any single one of them.

/// Everything a reset could plausibly be asked to touch, set to a non-default value.
const DIRTY: &[u8] = b"\x1b[?7l\x1b[?25l\x1b[?1h\x1b[?6h\x1b[4h\x1b[20h\x1b[2;5r\
\x1b[1;31;4m\x1b(0\x1b[1;13H\x1bH\x1b[3;3Hdirty";

/// **Q1 RIS, Q2 DECSTR** — what each one clears, read back through four channels.
///
/// The two are *supposed* to differ, and the difference is the point: RIS is a power-on
/// reset, DECSTR is a soft reset that must leave the screen and the cursor alone. An engine
/// that implements DECSTR as RIS passes any test that only looks at modes.
#[test]
fn q1_q2_reset_clears_the_right_things() {
    for (name, reset) in [("RIS", &b"\x1bc"[..]), ("DECSTR", &b"\x1b[!p"[..])] {
        let mut bytes = DIRTY.to_vec();
        bytes.extend_from_slice(reset);

        // Modes, via DECRQM, on all three engines.
        for (mode, private, label) in [
            (7u16, true, "DECAWM"),
            (25, true, "DECTCEM"),
            (1, true, "DECCKM"),
            (6, true, "DECOM"),
            (4, false, "IRM"),
            (20, false, "LNM"),
        ] {
            let three = mode_answers(&bytes, mode, private);
            println!(
                "{name} {label}: mt {:?} rio {:?} wez {:?}",
                three.mt, three.rio, three.wez
            );
        }

        // Screen, cursor and the scroll region, ours against both witnesses.
        let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let cursor = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "{name} grid row2: mt {:?} rio {:?} wez {:?} qw {:?}",
            rows.mt[2], rows.rio[2], rows.wez[2], rows.qw[2]
        );
        println!(
            "{name} cursor:   mt {:?} rio {:?} wez {:?}",
            cursor.mt, cursor.rio, cursor.wez
        );

        // Tab stops, probed the only way they are observable: tab and see where it lands.
        let mut probe = bytes.clone();
        probe.extend_from_slice(b"\x1b[1;1H\t");
        let tabs = tab_landing(&probe);
        println!(
            "{name} first tab stop after reset: mt {:?} rio {:?} wez {:?} qw {:?}",
            tabs.mt, tabs.rio, tabs.wez, tabs.qw
        );

        // The scroll region, probed by scrolling and seeing what moves.
        let mut region = bytes.clone();
        region.extend_from_slice(b"\x1b[1;1HA\r\nB\r\nC\r\nD\r\nE\r\nF\r\nG");
        let after = four_rows(&region, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "{name} region after reset (7 lines into 6 rows): mt {:?}",
            after.mt
        );
        println!(
            "{name}                                            rio {:?}",
            after.rio
        );
        println!(
            "{name}                                            wez {:?}",
            after.wez
        );
    }
}

/// **Q2's distinguishing claim** — DECSTR must **not** clear the screen and must **not** move
/// the cursor, where RIS does both. The matrix says exactly this; here it is measured, and
/// against the witnesses rather than against the claim.
#[test]
fn q2_decstr_preserves_the_screen_where_ris_clears_it() {
    let painted = b"\x1b[1;1Hkeep me";
    let mut soft = painted.to_vec();
    soft.extend_from_slice(b"\x1b[!p");
    let mut hard = painted.to_vec();
    hard.extend_from_slice(b"\x1bc");

    let after_soft = four_rows(&soft, SWEEP_COLS, SWEEP_ROWS);
    let after_hard = four_rows(&hard, SWEEP_COLS, SWEEP_ROWS);
    after_soft.report("Q2 DECSTR — the screen must survive");
    after_hard.report("Q1 RIS — the screen must go");

    assert_eq!(
        after_soft.mt[0], "keep me",
        "DECSTR must not clear the screen"
    );
    for (name, rows) in [
        ("rio", &after_soft.rio),
        ("wez", &after_soft.wez),
        ("qw", &after_soft.qw),
    ] {
        assert_eq!(
            rows[0], "keep me",
            "{name}: DECSTR must not clear the screen"
        );
    }
    assert_eq!(after_hard.mt[0], "", "RIS must clear the screen");
}

/// **Q2-a, the defect this row's cited anchor never asserted.** `q1_q2_reset_clears_the_right_things`
/// *prints* the six mode answers and asserts none of them, and the test above is about the
/// screen — so there was no wrong-state assertion to invert here. This is the witness, built
/// rather than inverted (REMEDIATION §1.3).
///
/// LNM is not listed among DECSTR's effects, and wezterm keeps it. rio cannot witness this at
/// all: it does not implement DECSTR, so every mode answer after `\e[!p` is whatever the
/// prelude left — which is why it is printed here and not asserted; counting it would be
/// counting our own prelude. One witness, so the confidence is capped.
#[test]
fn q2_decstr_leaves_lnm_alone_where_ris_clears_it() {
    let soft = mode_answers(b"\x1b[20h\x1b[!p", 20, false);
    let hard = mode_answers(b"\x1b[20h\x1bc", 20, false);
    println!(
        "Q2-a LNM after DECSTR: mt {:?} rio {:?} wez {:?}",
        soft.mt, soft.rio, soft.wez
    );
    println!(
        "Q1   LNM after RIS:    mt {:?} rio {:?} wez {:?}",
        hard.mt, hard.rio, hard.wez
    );

    for (name, answer) in [("mt", soft.mt), ("wez", soft.wez)] {
        assert_eq!(
            answer,
            ModeAnswer::Set,
            "{name}: DECSTR must leave LNM as it found it"
        );
    }
    // The control that keeps the assertion above from passing on a terminal that answers
    // `Set` to everything: the same probe through RIS, which *is* specified to clear LNM.
    assert_eq!(hard.mt, ModeAnswer::Reset, "RIS must clear LNM");
    assert_eq!(hard.wez, ModeAnswer::Reset, "wez: RIS must clear LNM");
}

/// **Q1's documented deviation** — RIS keeps scrollback and theme where a literal RIS would
/// drop them. The matrix records this as deliberate. It is only a *deviation* if the oracles
/// really do clear history, which Pass 1 never checked.
#[test]
fn q1_ris_and_the_scrollback_the_matrix_says_it_keeps() {
    let fill = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(fill, 0);
    let before = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    ours.advance(b"\x1bc", 0);
    let after = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, fill);
    let rio_before = rio.grid.history_size();
    parser.advance(&mut rio, b"\x1bc");
    let rio_after = rio.grid.history_size();

    println!("Q1 RIS scrollback: mt {before}→{after}, rio {rio_before}→{rio_after}");
    assert!(
        before > 0 && rio_before > 0,
        "the fill produced no history — the reader is blind"
    );
}

/// **O5 / F6 — the alternate screen across a resize.** §6 names this unwitnessed, and it is
/// the one resize question with a known ecosystem split: on a shrink, which rows survive?
///
/// The matrix said `resize_dropping(…, 0)` keeps the **top**, "as a canvas should". Measured,
/// both independent lineages keep the **bottom**: a six-row alternate screen shrunk to three
/// leaves `A4 A5 A6` in rio and in wezterm, and left `A1 A2 A3` here. A full-screen program puts
/// its status line on the last row, so keeping the top discarded the row the user reads.
///
/// **Session R3c changed it to keep the bottom** (R3-09, decision D-01 — "follow the majority",
/// and it is 2 of 2 measured). **The test's own name said `keeps_the_top`**, so inverting the
/// assertion alone would have left a name that lies; it is renamed with it.
///
/// The second half of the probe is the one where a real bug would live and it is unchanged:
/// after switching back, **is the parked primary intact?** That half covers O6, which this
/// decision does not touch.
#[test]
fn o5_f6_alternate_screen_resize_keeps_the_bottom_and_the_primary() {
    // Numbered rows on the alternate screen, so a survivor names itself.
    let setup = b"\x1b[?1049hA1\r\nA2\r\nA3\r\nA4\r\nA5\r\nA6";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6", 0);
    let primary_before = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    ours.advance(setup, 0);
    ours.resize(SWEEP_COLS, 3);
    let alt_after: Vec<String> = our_rows_of(&ours, SWEEP_COLS, 3);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6");
    wez.advance_bytes(setup);
    wez.resize(TerminalSize {
        rows: 3,
        cols: SWEEP_COLS as usize,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    let wez_alt = wez_rows_of(&mut wez, SWEEP_COLS, 3);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6");
    parser.advance(&mut rio, setup);
    rio.resize(Size {
        cols: SWEEP_COLS as usize,
        rows: 3,
    });
    let rio_alt = rio_rows_of(&rio, SWEEP_COLS, 3);

    println!(
        "O5 alt after a 6→3 shrink:\n  mt  {alt_after:?}\n  rio {rio_alt:?}\n  wez {wez_alt:?}"
    );
    let trimmed = |rows: &[String]| {
        rows.iter()
            .map(|r| r.trim_end().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        trimmed(&alt_after),
        vec!["A4", "A5", "A6"],
        "R3-09: the shrink must keep the last rows — the status line is on the last one. Read \
         [A1, A2, A3] while we dropped from the bottom"
    );
    assert_eq!(
        trimmed(&rio_alt),
        trimmed(&alt_after),
        "rio keeps the same three rows"
    );
    assert_eq!(
        trimmed(&wez_alt),
        trimmed(&alt_after),
        "and so does wezterm — 2 of 2 measured"
    );

    // Back to the primary, at the original height, and the question that matters.
    ours.resize(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"\x1b[?1049l", 0);
    let primary_after = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    println!("O5 primary before {primary_before:?}\nO5 primary after  {primary_after:?}");
    assert_eq!(
        primary_after, primary_before,
        "the parked primary did not survive an alternate-screen resize round trip"
    );
}

/// **F6's other half** — the three alternate-screen codes are supposed to differ from each
/// other, and 1049 alone is supposed to save and restore the cursor. An engine that treats
/// all three alike passes any test that only checks the screen contents.
#[test]
fn f6_the_three_alt_screen_codes_are_distinguished() {
    for (code, saves_cursor) in [(47u16, false), (1047, false), (1049, true)] {
        let bytes = format!("\x1b[3;5Hprimary\x1b[?{code}halt\x1b[?{code}l").into_bytes();
        let cursor = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "F6 ?{code} (saves cursor: {saves_cursor}): cursor mt {:?} rio {:?} wez {:?}\n     grid mt {:?}",
            cursor.mt, cursor.rio, cursor.wez, rows.mt[2]
        );
        // `\e[3;5H` is 1-based, so the text starts at column 4.
        assert_eq!(
            rows.mt[2], "    primary",
            "the primary screen's text must come back after ?{code}l"
        );
    }
}

// ============================================================ L. mouse ===
// **A single-witness family, and that is stated rather than worked around.** `rio-vt` and
// `alacritty_terminal` encode no input at all — they are parsers, and a parser cannot
// witness an encoder. `wezterm-term` has `mouse_event`, so it is the only runtime oracle
// here; the second lineage is xterm's `ctlseqs`, which is documentary rather than executable.
// Every verdict in this family is therefore capped at MEDIUM confidence.

use mt_core::mouse::{Button, MouseEvent as MtMouse, MouseModifiers, Tracking, encode};
use wezterm_term::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

/// What MetalTerm puts on the wire for one pointer event.
fn mt_mouse(
    tracking: Tracking,
    kind: MtMouse,
    button: Button,
    col: u16,
    row: u16,
    mods: MouseModifiers,
) -> Vec<u8> {
    let mut out = Vec::new();
    encode(tracking, kind, button, col, row, mods, &mut out);
    out
}

/// What wezterm puts on the wire for the same event, with the modes it needs set first.
///
/// **A release must be preceded by its press.** wezterm tracks which buttons are down and
/// drops a release for a button it never saw pressed — the first version of this helper sent
/// the release alone, got nothing back, and reported a divergence that was the harness's own
/// doing. `prelude` carries the events that establish the state; only the bytes produced by
/// the **last** event are returned.
fn wez_mouse_after(
    modes: &[u8],
    prelude: &[(MouseEventKind, MouseButton)],
    kind: MouseEventKind,
    button: MouseButton,
    x: usize,
    y: i64,
    mods: KeyModifiers,
    cols: u16,
) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(cols, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(modes);

    let mut send = |k: MouseEventKind, b: MouseButton| {
        term.mouse_event(MouseEvent {
            kind: k,
            x,
            y,
            x_pixel_offset: 0,
            y_pixel_offset: 0,
            button: b,
            modifiers: mods,
        })
        .expect("wezterm rejected the pointer event");
    };
    for (k, b) in prelude {
        send(*k, *b);
    }
    // Let the prelude's own bytes land, then take the mark.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.0.lock().expect("sole other holder").len();
    send(kind, button);

    // Short deadline: an empty answer is a real result here (a report the engine declines to
    // send), so this must not sit for seconds on every such case.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.len() > mark {
                return buf[mark..].to_vec();
            }
        }
        if std::time::Instant::now() >= deadline {
            return Vec::new();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn wez_mouse(
    modes: &[u8],
    kind: MouseEventKind,
    button: MouseButton,
    x: usize,
    y: i64,
    mods: KeyModifiers,
    cols: u16,
) -> Vec<u8> {
    wez_mouse_after(modes, &[], kind, button, x, y, mods, cols)
}

/// Positive control. The failure this guards is the one that would make the whole family
/// vacuous: an encoder that returns empty for everything, on either side.
#[test]
fn control_both_mouse_encoders_produce_bytes_and_vary() {
    let sgr = Tracking {
        buttons: true,
        sgr: true,
        ..Default::default()
    };
    let a = mt_mouse(
        sgr,
        MtMouse::Press,
        Button::Left,
        3,
        4,
        MouseModifiers::default(),
    );
    let b = mt_mouse(
        sgr,
        MtMouse::Press,
        Button::Left,
        9,
        4,
        MouseModifiers::default(),
    );
    assert!(
        !a.is_empty(),
        "our encoder produced nothing for a wanted event"
    );
    assert_ne!(
        a, b,
        "our encoder answers a constant — the column is not reaching it"
    );

    let w = wez_mouse(
        b"\x1b[?1000h\x1b[?1006h",
        MouseEventKind::Press,
        MouseButton::Left,
        3,
        4,
        KeyModifiers::NONE,
        SWEEP_COLS,
    );
    assert!(
        !w.is_empty(),
        "wezterm's encoder produced nothing — the writer is not wired"
    );
    // And the off case: with no tracking mode, nothing may be sent.
    let silent = mt_mouse(
        Tracking::default(),
        MtMouse::Press,
        Button::Left,
        3,
        4,
        MouseModifiers::default(),
    );
    assert!(
        silent.is_empty(),
        "we sent a report the child never asked for"
    );
}

/// **L2 `?1000`, L5 `?1006`, L11 wheel, L12 modifiers** — the encodings a program actually
/// receives, ours against wezterm's byte for byte.
#[test]
fn l2_l5_l11_l12_sgr_and_legacy_encodings_match_wezterm() {
    let sgr = Tracking {
        buttons: true,
        sgr: true,
        ..Default::default()
    };
    let legacy = Tracking {
        buttons: true,
        ..Default::default()
    };
    let sgr_modes: &[u8] = b"\x1b[?1000h\x1b[?1006h";
    let legacy_modes: &[u8] = b"\x1b[?1000h";

    let cases: Vec<(String, Vec<u8>, Vec<u8>)> = vec![
        (
            "SGR left press at (3,4)".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Left,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR left release at (3,4)".into(),
            mt_mouse(
                sgr,
                MtMouse::Release,
                Button::Left,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse_after(
                sgr_modes,
                &[(MouseEventKind::Press, MouseButton::Left)],
                MouseEventKind::Release,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR middle press".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Middle,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Middle,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR right press".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Right,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Right,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR wheel up (L11: own bank)".into(),
            mt_mouse(
                sgr,
                MtMouse::Wheel,
                Button::WheelUp,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::WheelUp(1),
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR wheel down".into(),
            mt_mouse(
                sgr,
                MtMouse::Wheel,
                Button::WheelDown,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::WheelDown(1),
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR shift+left (L12: modifier bits)".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Left,
                3,
                4,
                MouseModifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::SHIFT,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR ctrl+left".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Left,
                3,
                4,
                MouseModifiers {
                    control: true,
                    ..Default::default()
                },
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::CTRL,
                SWEEP_COLS,
            ),
        ),
        (
            "SGR alt+left".into(),
            mt_mouse(
                sgr,
                MtMouse::Press,
                Button::Left,
                3,
                4,
                MouseModifiers {
                    alt: true,
                    ..Default::default()
                },
            ),
            wez_mouse(
                sgr_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::ALT,
                SWEEP_COLS,
            ),
        ),
        (
            "legacy left press at (3,4)".into(),
            mt_mouse(
                legacy,
                MtMouse::Press,
                Button::Left,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse(
                legacy_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "legacy left release at (3,4)".into(),
            mt_mouse(
                legacy,
                MtMouse::Release,
                Button::Left,
                3,
                4,
                MouseModifiers::default(),
            ),
            wez_mouse_after(
                legacy_modes,
                &[(MouseEventKind::Press, MouseButton::Left)],
                MouseEventKind::Release,
                MouseButton::Left,
                3,
                4,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
        (
            "legacy at (0,0) — the coordinate origin".into(),
            mt_mouse(
                legacy,
                MtMouse::Press,
                Button::Left,
                0,
                0,
                MouseModifiers::default(),
            ),
            wez_mouse(
                legacy_modes,
                MouseEventKind::Press,
                MouseButton::Left,
                0,
                0,
                KeyModifiers::NONE,
                SWEEP_COLS,
            ),
        ),
    ];

    let mut differ = Vec::new();
    for (name, ours, theirs) in &cases {
        println!(
            "L {name:>40}: ours {:?} | wezterm {:?}",
            show(ours),
            show(theirs)
        );
        if ours != theirs {
            differ.push(format!(
                "{name}: ours {:?}, wezterm {:?}",
                show(ours),
                show(theirs)
            ));
        }
    }
    assert!(
        differ.is_empty(),
        "mouse encodings differ from the only runtime witness:\n  {}",
        differ.join("\n  ")
    );
}

/// **L10 — the 223-column refusal**, the sharpest single probe in the family. The legacy
/// encoding puts a coordinate in one byte as `32 + n`, so it cannot name a column past 223.
/// The matrix says MetalTerm **refuses to send** rather than wrapping the coordinate, on the
/// grounds that a program survives a missing report better than a wrong one.
///
/// A wide terminal is needed: wezterm clamps pointer coordinates to the screen, so on a
/// 20-column screen the boundary is unreachable.
#[test]
fn l10_the_legacy_encoding_past_223_columns() {
    const WIDE: u16 = 300;
    let legacy = Tracking {
        buttons: true,
        ..Default::default()
    };
    let sgr = Tracking {
        buttons: true,
        sgr: true,
        ..Default::default()
    };

    for col in [221u16, 222, 223, 224, 250] {
        let ours = mt_mouse(
            legacy,
            MtMouse::Press,
            Button::Left,
            col,
            0,
            MouseModifiers::default(),
        );
        let theirs = wez_mouse(
            b"\x1b[?1000h",
            MouseEventKind::Press,
            MouseButton::Left,
            col as usize,
            0,
            KeyModifiers::NONE,
            WIDE,
        );
        // The same column under SGR, which has no such limit and must always report.
        let ours_sgr = mt_mouse(
            sgr,
            MtMouse::Press,
            Button::Left,
            col,
            0,
            MouseModifiers::default(),
        );
        println!(
            "L10 col {col:>3}: legacy ours {:?} | wezterm {:?} || SGR ours {:?}",
            show(&ours),
            show(&theirs),
            show(&ours_sgr)
        );
        assert!(
            !ours_sgr.is_empty(),
            "SGR has no coordinate limit and must report column {col}"
        );
    }

    // The contract, pinned: at and below the limit we report, past it we stay silent.
    assert!(
        !mt_mouse(
            legacy,
            MtMouse::Press,
            Button::Left,
            222,
            0,
            MouseModifiers::default()
        )
        .is_empty()
    );
    assert!(
        mt_mouse(
            legacy,
            MtMouse::Press,
            Button::Left,
            223,
            0,
            MouseModifiers::default()
        )
        .is_empty(),
        "past the limit we must send nothing rather than a wrong coordinate"
    );
}

/// **L1 `?9` X10, L3 `?1002`, L4 `?1003`** — the gating question: which events each mode
/// lets through. The matrix makes three specific claims — X10 sends no release and carries
/// no modifier bits, and `?1003` motion uses button 3 rather than a fake left-drag.
#[test]
fn l1_l3_l4_which_events_each_mode_reports() {
    let x10 = Tracking {
        x10: true,
        ..Default::default()
    };
    let buttons = Tracking {
        buttons: true,
        ..Default::default()
    };
    let drag = Tracking {
        drag: true,
        ..Default::default()
    };
    let any = Tracking {
        any_motion: true,
        ..Default::default()
    };
    let shift = MouseModifiers {
        shift: true,
        ..Default::default()
    };

    for (name, tracking) in [
        ("?9 X10", x10),
        ("?1000", buttons),
        ("?1002", drag),
        ("?1003", any),
    ] {
        let press = mt_mouse(
            tracking,
            MtMouse::Press,
            Button::Left,
            3,
            4,
            MouseModifiers::default(),
        );
        let release = mt_mouse(
            tracking,
            MtMouse::Release,
            Button::Left,
            3,
            4,
            MouseModifiers::default(),
        );
        let dragging = mt_mouse(
            tracking,
            MtMouse::Drag,
            Button::Left,
            3,
            4,
            MouseModifiers::default(),
        );
        let motion = mt_mouse(
            tracking,
            MtMouse::Motion,
            Button::Left,
            3,
            4,
            MouseModifiers::default(),
        );
        println!(
            "L {name:>7}: press {:?} release {:?} drag {:?} motion {:?}",
            show(&press),
            show(&release),
            show(&dragging),
            show(&motion)
        );
    }

    // X10's three documented properties.
    assert!(
        !mt_mouse(
            x10,
            MtMouse::Press,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        )
        .is_empty(),
        "X10 reports presses"
    );
    assert!(
        mt_mouse(
            x10,
            MtMouse::Release,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        )
        .is_empty(),
        "X10 has no release event"
    );
    assert_eq!(
        mt_mouse(x10, MtMouse::Press, Button::Left, 3, 4, shift),
        mt_mouse(
            x10,
            MtMouse::Press,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        ),
        "X10's byte has nowhere to put a modifier — setting the bits makes a shift-click decode as button 3"
    );
    // A child that asked for 1000 *as well* is not in the X10-only case and gets modifiers.
    let both = Tracking {
        x10: true,
        buttons: true,
        ..Default::default()
    };
    assert_ne!(
        mt_mouse(both, MtMouse::Press, Button::Left, 3, 4, shift),
        mt_mouse(
            both,
            MtMouse::Press,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        ),
        "?9 plus ?1000 must carry modifiers"
    );

    // L4: motion with no button uses button 3, not a fake left-drag.
    // `C` is 0x43; the wire value is `32 + code`, so code = 35 = 32 (the motion bit) + 3
    // (button 3, "no button"). A fake left-drag would be 32 + 0 = 32, i.e. a space.
    let motion = mt_mouse(
        any,
        MtMouse::Motion,
        Button::Left,
        3,
        4,
        MouseModifiers::default(),
    );
    assert_eq!(
        motion, b"\x1b[MC$%",
        "?1003 motion must report the no-button code, not button 0"
    );
    let dragging = mt_mouse(
        any,
        MtMouse::Drag,
        Button::Left,
        3,
        4,
        MouseModifiers::default(),
    );
    assert_eq!(
        dragging, b"\x1b[M@$%",
        "a real drag is the motion bit plus button 0"
    );
    assert_ne!(
        motion, dragging,
        "button-free motion and a left-drag must not encode alike"
    );

    // The gate itself: ?1002 must not report button-free motion, ?1000 must not report drag.
    assert!(
        mt_mouse(
            drag,
            MtMouse::Motion,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        )
        .is_empty(),
        "?1002 does not report button-free motion"
    );
    assert!(
        mt_mouse(
            buttons,
            MtMouse::Drag,
            Button::Left,
            3,
            4,
            MouseModifiers::default()
        )
        .is_empty(),
        "?1000 does not report drag"
    );
}

// ==================================================== G. SGR / rendition ===
// **Session R4a — Pass 2 completion, group G.** Fifteen rows: G1–G5, G7–G11, G13–G16, G19.
// `SEM-C:1198` lists every one of them as *"covered by `oracle.rs`'s grid / SGR / cursor /
// mode / scrollback comparisons, to the extent those comparisons reach them"*, and says in the
// same breath that the membership is **inferred from what `oracle.rs` compares, not from a
// per-row check**. Doing the per-row check is what this section is.
//
// **Eight of the fifteen are reached by nothing, and `oracle.rs` says so itself.** Its `Attrs`
// — now `tests/attrs/mod.rs`, moved there under R4-02 — carries six axes and its doc comment
// names the exclusions as deliberate: colour (because the three engines resolve it at
// different times, so a naive comparison measures whose default palette is whose), SGR 7
// (same reason, from the other side), and blink and overline (because rio's `StyleFlags` can
// represent neither). Those exclusions are correct engineering. They are also, one for one,
// **G13 G14 G15 G16 G8 G7 G11** plus G19's background half. `grep -in colo tests/oracle.rs`
// returns the wezterm palette config and three doc comments and nothing else: no comparison in
// this repository reads a cell's colour.
//
// So this section does not widen `Attrs`. Widening it would reintroduce exactly the artifact
// its comment records. It builds **aimed, cell-local, palette-independent** readers instead:
//
// - an *equivalence-class* reading of colour — "which cells in this row share an ink" — which
//   every engine can answer in its own palette, and which therefore compares across three;
// - a *literal* RGB reading, admissible for **G15 only**, where all three carry the triple;
// - an underline-*kind* reading, because all three distinguish `4:n` and the shared `Attrs`
//   provably folds them to a bool;
// - blink and overline read from ours and wezterm, with rio recorded as **unable to witness**
//   rather than counted as agreeing.
//
// **The `G` column of the matrix is unavailable to this session** — `libghostty-vt` needs Zig
// exactly 0.15.2 and the feature is off (decision **D-08**), so where a row below says "three
// engines" it means mt-core, rio and wezterm, and where it says "one witness" it means one.
//
// `mod attrs;` is declared **at the end of this file on purpose**: `audit/ADDENDUM.md` cites
// eight `semantics.rs:<line>` anchors written the day before this session, and a declaration
// at the top would have shifted every one of them silently. Nothing above this banner moved.

mod attrs;
use attrs::{Attrs, our_attrs, rio_attrs, wez_attrs};

// ------------------------------------------------------ the flag axes ---

/// The shared `Attrs` readers over a whole grid, through **this file's** wezterm constructor.
///
/// `oracle.rs` has a walker of the same name built on its own `wez_term`, which injects `?7h`.
/// This one does not, for the reason stated at `wez_term_raw`: it must not be the harness that
/// decides an autowrap question. That is why the walkers are per-file and only the readers are
/// shared — R4-02 asks for the readers not to be duplicated, and they are not.
fn wez_attr_grid_raw(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<Attrs>> {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
                    Some(cell) => wez_attrs(cell),
                    None => Attrs::default(),
                })
                .collect()
        })
        .collect()
}

/// The six shared flag axes of one cell, on three engines.
fn three_attrs(bytes: &[u8], col: u16, row: u16) -> Three<Attrs> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let wez = wez_attr_grid_raw(bytes, SWEEP_COLS, SWEEP_ROWS);
    Three {
        mt: our_attrs(&mine, col, row),
        rio: rio_attrs(&rio, col as usize, row as usize),
        wez: wez[row as usize][col as usize],
        gh: None,
    }
}

// --------------------------------------------------- the underline kind ---

/// Which underline, not whether. All three engines distinguish the `4:n` styles — we in three
/// bits (`flags::UNDERLINE_STYLE_SHIFT`), rio in five separate `StyleFlags`, wezterm in an
/// `Underline` enum — and the shared `Attrs` folds all of that to one bool
/// (`style.flags.intersects(ALL_UNDERLINES)`), which is why G5 needed a reader of its own.
///
/// There is deliberately no `Other` variant. An earlier draft carried one for `4:9` — a style
/// none of the three names — on the assumption that some engine would report it distinctly.
/// Measured, none does: all three fold an unnamed style to `Single`, so a seventh variant
/// would have been an enum arm no reader could ever produce, which is the shape of a witness
/// that cannot say a thing and is never noticed for it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum UnderKind {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

fn our_under(term: &Term, col: u16, row: u16) -> UnderKind {
    use mt_core::screen::{UnderlineStyle, flags};
    let Some(cell) = term.cell(col, row) else {
        return UnderKind::None;
    };
    if cell.flags & flags::UNDERLINE == 0 {
        return UnderKind::None;
    }
    match UnderlineStyle::from_flags(cell.flags) {
        UnderlineStyle::Single => UnderKind::Single,
        UnderlineStyle::Double => UnderKind::Double,
        UnderlineStyle::Curly => UnderKind::Curly,
        UnderlineStyle::Dotted => UnderKind::Dotted,
        UnderlineStyle::Dashed => UnderKind::Dashed,
    }
}

fn rio_under(term: &Crosswords<VoidListener>, col: usize, row: usize) -> UnderKind {
    use rio_vt::crosswords::style::StyleFlags;
    let square = term.grid[Line(row as i32)][Column(col)];
    let styles = term.grid.style_set.styles();
    let Some(style) = styles.get(square.style_id() as usize) else {
        return UnderKind::None;
    };
    let f = style.flags;
    if f.contains(StyleFlags::DOUBLE_UNDERLINE) {
        UnderKind::Double
    } else if f.contains(StyleFlags::UNDERCURL) {
        UnderKind::Curly
    } else if f.contains(StyleFlags::DOTTED_UNDERLINE) {
        UnderKind::Dotted
    } else if f.contains(StyleFlags::DASHED_UNDERLINE) {
        UnderKind::Dashed
    } else if f.contains(StyleFlags::UNDERLINE) {
        UnderKind::Single
    } else {
        UnderKind::None
    }
}

fn wez_under(cell: &wezterm_term::Cell) -> UnderKind {
    use wezterm_term::Underline;
    match cell.attrs().underline() {
        Underline::None => UnderKind::None,
        Underline::Single => UnderKind::Single,
        Underline::Double => UnderKind::Double,
        Underline::Curly => UnderKind::Curly,
        Underline::Dotted => UnderKind::Dotted,
        Underline::Dashed => UnderKind::Dashed,
    }
}

fn three_under(bytes: &[u8], col: u16, row: u16) -> Three<UnderKind> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let wez_kind = match wez.screen_mut().get_cell(col as usize, i64::from(row)) {
        Some(cell) => wez_under(cell),
        None => UnderKind::None,
    };
    Three {
        mt: our_under(&mine, col, row),
        rio: rio_under(&rio, col as usize, row as usize),
        wez: wez_kind,
        gh: None,
    }
}

// ---------------------------------------------------------- the ink axis ---

/// **The instrument group G needed and this repository did not have.**
///
/// A cell's colour cannot be compared across the three directly, and `attrs/mod.rs` explains
/// why: we store `fg`/`bg` already resolved through the active theme, rio stores an
/// `AnsiColor` and wezterm a `ColorAttribute`, both resolved at draw time against a palette of
/// their own. Comparing the values measures whose defaults are whose.
///
/// What *is* comparable is the **partition**: which cells of a row carry the same ink as which
/// other cells. Every engine can answer that inside its own representation, and the answer is
/// a sequence of small integers with no palette in it. `[0, 0, 1, 0]` means "cells 0, 1 and 3
/// share an ink and cell 2 does not", and that sentence is true or false independently of what
/// the ink actually is.
///
/// The one thing it cannot see is two *distinct* SGR spellings that resolve to the same value
/// — `\e[31m` and a `38;2` triple that happens to equal the theme's red would be one class for
/// us and two for the witnesses. That is a real difference and it is `i9`'s subject, not this
/// reader's; the probes below never mix spellings inside one row for exactly that reason.
fn classes<T: PartialEq>(keys: &[T]) -> Vec<usize> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: Vec<&T> = Vec::new();
    for k in keys {
        let id = match seen.iter().position(|s| *s == k) {
            Some(i) => i,
            None => {
                seen.push(k);
                seen.len() - 1
            }
        };
        out.push(id);
    }
    out
}

/// One row's `(foreground, background)` pairs, spelled in each engine's own vocabulary. Only
/// ever consumed by [`classes`] — the strings are compared with each other, never across
/// engines.
fn our_inks(term: &Term, cols: u16, row: u16) -> Vec<String> {
    (0..cols)
        .map(|col| match term.cell(col, row) {
            Some(cell) => format!("{:08x}/{:08x}", cell.fg, cell.bg),
            None => "none/none".to_string(),
        })
        .collect()
}

fn rio_inks(term: &Crosswords<VoidListener>, cols: u16, row: u16) -> Vec<String> {
    (0..cols)
        .map(|col| {
            let square = term.grid[Line(i32::from(row))][Column(col as usize)];
            let styles = term.grid.style_set.styles();
            match styles.get(square.style_id() as usize) {
                Some(style) => format!("{:?}/{:?}", style.fg, style.bg),
                None => "none/none".to_string(),
            }
        })
        .collect()
}

fn wez_inks(term: &mut Terminal, cols: u16, row: u16) -> Vec<String> {
    let screen = term.screen_mut();
    (0..cols)
        .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
            Some(cell) => format!(
                "{:?}/{:?}",
                cell.attrs().foreground(),
                cell.attrs().background()
            ),
            None => "none/none".to_string(),
        })
        .collect()
}

/// The ink partition of one row, on three engines — the shape every colour row below reads.
fn three_ink_classes(bytes: &[u8], row: u16) -> Three<Vec<usize>> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    Three {
        mt: classes(&our_inks(&mine, SWEEP_COLS, row)),
        rio: classes(&rio_inks(&rio, SWEEP_COLS, row)),
        wez: classes(&wez_inks(&mut wez, SWEEP_COLS, row)),
        gh: None,
    }
}

/// Whether two named cells carry the same ink, asked of each engine **inside its own
/// representation**. The partition reader above answers this for one row; G19 needs it across
/// rows, because the cell a scroll blanks and the cell that records what the pen was are not
/// on the same line.
fn three_same_ink(bytes: &[u8], a: (u16, u16), b: (u16, u16)) -> Three<bool> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    Three {
        mt: our_inks(&mine, SWEEP_COLS, a.1)[a.0 as usize]
            == our_inks(&mine, SWEEP_COLS, b.1)[b.0 as usize],
        rio: rio_inks(&rio, SWEEP_COLS, a.1)[a.0 as usize]
            == rio_inks(&rio, SWEEP_COLS, b.1)[b.0 as usize],
        wez: wez_inks(&mut wez, SWEEP_COLS, a.1)[a.0 as usize]
            == wez_inks(&mut wez, SWEEP_COLS, b.1)[b.0 as usize],
        gh: None,
    }
}

/// The literal triple, admissible for **G15 and nothing else**: `38;2`/`48;2` is the one
/// spelling all three carry as an RGB value rather than as an index into a palette of their
/// own, so here — and only here — the values themselves can be compared.
fn three_rgb(bytes: &[u8], col: u16, row: u16) -> Three<Option<(u8, u8, u8)>> {
    use rio_vt::config::colors::AnsiColor;
    use wezterm_term::color::ColorAttribute;

    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    // `fg` is RGBA8 packed `(r << 24) | (g << 16) | (b << 8) | a` — `term.rs`'s `rgba`.
    let mt = mine.cell(col, row).map(|c| {
        (
            (c.fg >> 24) as u8,
            ((c.fg >> 16) & 0xff) as u8,
            ((c.fg >> 8) & 0xff) as u8,
        )
    });

    let mut rio_t = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio_t, bytes);
    let square = rio_t.grid[Line(i32::from(row))][Column(col as usize)];
    let styles = rio_t.grid.style_set.styles();
    let rio = styles
        .get(square.style_id() as usize)
        .and_then(|s| match s.fg {
            AnsiColor::Spec(rgb) => Some((rgb.r, rgb.g, rgb.b)),
            _ => None,
        });

    let mut wez_t = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez_t.advance_bytes(bytes);
    let wez = wez_t
        .screen_mut()
        .get_cell(col as usize, i64::from(row))
        .and_then(|c| match c.attrs().foreground() {
            ColorAttribute::TrueColorWithDefaultFallback(t)
            | ColorAttribute::TrueColorWithPaletteFallback(t, _) => {
                let (r, g, b, _) = t.to_srgb_u8();
                Some((r, g, b))
            }
            _ => None,
        });

    Three {
        mt,
        rio,
        wez,
        gh: None,
    }
}

// ------------------------------------------- the two one-witness axes ---

/// SGR 5/6 blink and SGR 53 overline, as **ours and wezterm** — and rio's inability to
/// represent either, stated rather than counted.
///
/// `attrs/mod.rs` leaves both out because rio's `StyleFlags` has no bit for them. That is the
/// right call for a grid sweep and it is also the reason G7 and G11 have never been measured
/// at all. Here they are measured with the witness that exists, and the row's confidence is
/// written down as what one witness buys — the same shape `SEM-C:993-1000` uses for the mouse
/// rows, which have wezterm and nobody else.
///
/// `blink` is wezterm's three-valued `Blink`, kept three-valued on purpose: we fold SGR 6 into
/// SGR 5's bit and the matrix's G7 row says so, so a bool here would hide the one thing worth
/// measuring.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Rare {
    blink_slow: bool,
    blink_rapid: bool,
    overline: bool,
}

fn our_rare(term: &Term, col: u16, row: u16) -> Rare {
    use mt_core::screen::{ext_flags, flags};
    let Some(cell) = term.cell(col, row) else {
        return Rare {
            blink_slow: false,
            blink_rapid: false,
            overline: false,
        };
    };
    Rare {
        // One bit for both, by design — SGR 6 sets the same flag SGR 5 does.
        blink_slow: cell.ext & ext_flags::BLINK != 0,
        blink_rapid: false,
        overline: cell.flags & flags::OVERLINE != 0,
    }
}

fn wez_rare(cell: &wezterm_term::Cell) -> Rare {
    use wezterm_term::Blink;
    let a = cell.attrs();
    Rare {
        blink_slow: a.blink() == Blink::Slow,
        blink_rapid: a.blink() == Blink::Rapid,
        overline: a.overline(),
    }
}

/// Ours and wezterm's reading of the two axes rio cannot represent. Deliberately **not** a
/// `Three`: there is no third value to put in it, and a `Three` with a default in the rio slot
/// is precisely the constant-answering witness METHOD §6 is about.
fn two_rare(bytes: &[u8], col: u16, row: u16) -> (Rare, Rare) {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let theirs = match wez.screen_mut().get_cell(col as usize, i64::from(row)) {
        Some(cell) => wez_rare(cell),
        None => Rare {
            blink_slow: false,
            blink_rapid: false,
            overline: false,
        },
    };
    (our_rare(&mine, col, row), theirs)
}

// =========================================== positive controls, group G ===
// METHOD §6, once per reader. Each must be shown able to say **both** things.

/// **The mirrored control R4-02 asks for.** `oracle.rs`'s
/// `the_attribute_readers_actually_see_an_attribute` proves the shared readers see an
/// attribute under *that* file's harness — the one with the `?7h` equaliser. This file builds
/// wezterm differently, so the same readers need the same proof here, or every "they agree"
/// below could be three readers agreeing on `Attrs::default()`.
#[test]
fn control_the_shared_attribute_readers_see_an_attribute_here_too() {
    let bytes = b"\x1b[1mB\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0m\x1b[9mS\x1b[0m\x1b[2mD\x1b[0m";
    for (col, name) in [
        (0u16, "bold"),
        (1, "italic"),
        (2, "underline"),
        (3, "strike"),
        (4, "dim"),
    ] {
        let three = three_attrs(bytes, col, 0);
        assert_ne!(
            three.mt,
            Attrs::default(),
            "our reader saw no {name} at col {col}"
        );
        assert_ne!(
            three.rio,
            Attrs::default(),
            "rio's reader saw no {name} at col {col}"
        );
        assert_ne!(
            three.wez,
            Attrs::default(),
            "wezterm's reader saw no {name} at col {col}"
        );
        assert!(three.unanimous(), "{name}: the three disagreed — {three:?}");
    }
    // The other half: an untouched cell must read back as nothing on all three, or the
    // readers are stuck at "some attribute".
    let plain = three_attrs(b"x", 0, 0);
    assert_eq!(
        plain.mt,
        Attrs::default(),
        "our reader invents an attribute on plain text"
    );
    assert!(plain.unanimous(), "plain text disagreed: {plain:?}");
}

/// The underline-kind reader can tell the kinds apart, and is not answering `Single` to
/// everything. Both halves matter: a reader that collapsed `4:3` to `Single` would make G5
/// pass while measuring exactly what the shared `Attrs` already measures.
#[test]
fn control_the_underline_kind_reader_can_tell_two_kinds_apart() {
    let single = three_under(b"\x1b[4mU", 0, 0);
    let curly = three_under(b"\x1b[4:3mU", 0, 0);
    assert_eq!(
        single.mt,
        UnderKind::Single,
        "our reader cannot see a plain underline"
    );
    assert_eq!(
        curly.mt,
        UnderKind::Curly,
        "our reader folds 4:3 into a plain underline"
    );
    assert_ne!(
        single.rio, curly.rio,
        "rio's reader answers one kind for two"
    );
    assert_ne!(
        single.wez, curly.wez,
        "wezterm's reader answers one kind for two"
    );
    let none = three_under(b"U", 0, 0);
    assert_eq!(
        (none.mt, none.rio, none.wez),
        (UnderKind::None, UnderKind::None, UnderKind::None),
        "an unstyled cell is not underlined on any engine"
    );
}

/// The ink reader can say **same** and **different**, on each engine separately. Without the
/// first half a partition of all-zeroes would look like agreement; without the second, a
/// reader that gave every cell its own class would too.
#[test]
fn control_the_ink_class_reader_can_say_same_and_different() {
    // Three cells: red, default, red again. Same-different-same, on every engine.
    let three = three_ink_classes(b"\x1b[31mA\x1b[39mB\x1b[31mC", 0);
    for (name, row) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
        assert_eq!(
            row[0], row[2],
            "{name}: two cells written under one SGR read as two inks"
        );
        assert_ne!(
            row[0], row[1],
            "{name}: a coloured cell and a default cell read as one ink"
        );
    }
    // And the flat case: four cells, one ink, no partition at all.
    let flat = three_ink_classes(b"\x1b[31mABCD", 0);
    for (name, row) in [("mt", &flat.mt), ("rio", &flat.rio), ("wez", &flat.wez)] {
        assert_eq!(
            &row[..4],
            &[0, 0, 0, 0],
            "{name}: one SGR run came back partitioned"
        );
    }
}

/// The literal-triple reader reads the triple that was set, on all three, and answers `None`
/// where no triple was set — the half that stops "all three agree" from meaning "all three
/// returned `None`".
#[test]
fn control_the_truecolour_reader_reads_the_triple_and_knows_when_there_is_none() {
    let set = three_rgb(b"\x1b[38;2;17;34;51mX", 0, 0);
    assert_eq!(
        (set.mt, set.rio, set.wez),
        (Some((17, 34, 51)), Some((17, 34, 51)), Some((17, 34, 51))),
        "the truecolour reader did not read back what was set: {set:?}"
    );
    let unset = three_rgb(b"\x1b[31mX", 0, 0);
    assert_eq!(
        unset.rio, None,
        "rio reported a triple for an indexed colour"
    );
    assert_eq!(
        unset.wez, None,
        "wezterm reported a triple for an indexed colour"
    );
}

/// The blink and overline readers are not stuck, on either engine that has them.
#[test]
fn control_the_blink_and_overline_readers_are_not_stuck() {
    let (mt_on, wez_on) = two_rare(b"\x1b[5m\x1b[53mX", 0, 0);
    assert!(
        mt_on.blink_slow && mt_on.overline,
        "our reader sees neither blink nor overline"
    );
    assert!(
        wez_on.blink_slow && wez_on.overline,
        "wezterm's reader sees neither"
    );
    let (mt_off, wez_off) = two_rare(b"X", 0, 0);
    assert!(
        !mt_off.blink_slow && !mt_off.overline,
        "our reader is stuck on"
    );
    assert!(
        !wez_off.blink_slow && !wez_off.overline,
        "wezterm's reader is stuck on"
    );
}

// ================================================== the fifteen G rows ===

/// One row of cells, cell *i* written under `sgrs[i]` — the shape every ink-partition probe
/// below reads. The character is the same everywhere on purpose: the partition is about ink.
fn ink_row(sgrs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in sgrs {
        out.extend_from_slice(format!("\x1b[{s}mX").as_bytes());
    }
    out
}

/// **G1 — SGR 0 reset, and the matrix's "also on empty params".**
///
/// Every axis this session can read is set at once and then cleared two ways: `\e[0m`, and the
/// empty-parameter `\e[m` the row's note names. A reset that missed one axis on one engine is
/// the whole question, so the probe asserts on the full `Attrs`, on the underline *kind*, on
/// the ink partition and on the two one-witness axes rather than on any single bit.
#[test]
fn g1_sgr_0_and_the_empty_parameter_reset_every_axis() {
    let all = "1;2;3;4:3;5;7;8;9;53;31;41";
    for (name, reset) in [("SGR 0", "0"), ("empty params", "")] {
        let bytes = ink_row(&[all, reset]);
        let three = three_attrs(&bytes, 1, 0);
        assert_eq!(
            three.mt,
            Attrs::default(),
            "{name}: our flags survived the reset — {three:?}"
        );
        assert!(
            three.unanimous(),
            "{name}: the three disagree after a reset — {three:?}"
        );
        assert_eq!(
            three_under(&bytes, 1, 0).mt,
            UnderKind::None,
            "{name}: our underline survived"
        );

        let (mine, wez) = two_rare(&bytes, 1, 0);
        assert_eq!(
            mine, wez,
            "{name}: blink/overline disagree with wezterm after a reset"
        );
        assert!(
            !mine.blink_slow && !mine.overline,
            "{name}: our blink or overline survived"
        );

        // The ink half: a reset cell must share its ink with an untouched one, on all three.
        let with_plain = ink_row(&[all, reset, "39;49"]);
        let ink = three_ink_classes(&with_plain, 0);
        for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
            assert_eq!(
                row[1], row[2],
                "{name}: {engine} — a reset cell does not carry default ink"
            );
            assert_ne!(
                row[0], row[1],
                "{name}: {engine} — the reader saw no colour to reset"
            );
        }
    }
}

/// **G2 — intensity as one axis (1 / 2 / 22), and the row's own note is too strong.**
///
/// `MATRIX:253` reads *"Bold clears dim and vice-versa — aligned to both witnesses after
/// `attributes_agree_under_the_consensus_rule`"*. Measured at the boundary that alignment did
/// not name — **both intensities live at once** — the two witnesses do not agree with each
/// other: wezterm carries a three-valued `Intensity` and takes the later code, rio carries
/// `BOLD` and `DIM` as independent bits and ends up holding both. We are with wezterm.
///
/// So the consensus rule has nothing to convict us with (`witnesses_split`), and this is
/// recorded as a split rather than as agreement — a witness answering for a reason of its own
/// is not a witness, which is the whole of METHOD §6.
#[test]
fn g2_intensity_is_one_axis_where_the_witnesses_allow_the_question() {
    // The unambiguous half: one intensity at a time, and `22` clearing whichever stands.
    for (name, sgr, want) in [
        ("bold alone", "1", (true, false)),
        ("dim alone", "2", (false, true)),
        ("bold then 22", "1;22", (false, false)),
        ("dim then 22", "2;22", (false, false)),
    ] {
        let three = three_attrs(&ink_row(&[sgr]), 0, 0);
        assert_eq!(
            (three.mt.bold, three.mt.dim),
            want,
            "{name}: ours — {three:?}"
        );
        assert!(three.unanimous(), "{name}: the three disagree — {three:?}");
    }

    // The half the row's note asserts and the witnesses will not settle. Both spellings are
    // asked, because "one SGR with two parameters" and "two SGRs" reach the intensity state
    // by different routes and an engine may treat them differently.
    for (name, sgr) in [
        ("bold then dim, one SGR", "1;2"),
        ("dim then bold, one SGR", "2;1"),
        ("bold then dim, two SGRs", "1m\x1b[2"),
        ("dim then bold, two SGRs", "2m\x1b[1"),
    ] {
        let three = three_attrs(&ink_row(&[sgr]), 0, 0);
        println!(
            "G2 {name}: mt ({}, {}) rio ({}, {}) wez ({}, {})  [bold, dim]",
            three.mt.bold,
            three.mt.dim,
            three.rio.bold,
            three.rio.dim,
            three.wez.bold,
            three.wez.dim
        );
        assert!(
            three.witnesses_split(),
            "{name}: the witnesses agreed after all — this probe's premise, and the verdict \
             filed against it, need re-taking: {three:?}"
        );
        assert!(
            !three.ours_alone(),
            "{name}: the consensus rule convicts us — {three:?}"
        );
        assert_eq!(
            three.mt, three.wez,
            "{name}: we no longer side with the one-axis engine — {three:?}"
        );
        assert!(
            three.mt.bold ^ three.mt.dim,
            "{name}: ours holds both intensities, which is the thing the row says it does not"
        );
        assert!(
            three.rio.bold && three.rio.dim,
            "{name}: rio no longer holds both — {three:?}"
        );
    }
}

/// **G3 italic, G4 underline, G9 hidden, G10 strike** — the four axes the shared `Attrs`
/// reaches directly, each set and each cleared by its own reset code. Four rows in one probe
/// because they share a shape and nothing about them interacts.
#[test]
fn g3_g4_g9_g10_the_simple_axes_set_and_clear() {
    let axes: [(&str, &str, &str, fn(&Attrs) -> bool); 4] = [
        ("G3 italic", "3", "23", |a| a.italic),
        ("G4 underline", "4", "24", |a| a.underline),
        ("G9 hidden", "8", "28", |a| a.hidden),
        ("G10 strike", "9", "29", |a| a.strike),
    ];
    for (row, set, clear, read) in axes {
        let on = three_attrs(&ink_row(&[set]), 0, 0);
        assert!(read(&on.mt), "{row}: ours did not set it — {on:?}");
        assert!(
            on.unanimous(),
            "{row}: the three disagree once set — {on:?}"
        );

        let off = three_attrs(&ink_row(&[&format!("{set};{clear}")]), 0, 0);
        assert!(!read(&off.mt), "{row}: ours did not clear it — {off:?}");
        assert_eq!(
            off.mt,
            Attrs::default(),
            "{row}: clearing it disturbed another axis — {off:?}"
        );
        assert!(
            off.unanimous(),
            "{row}: the three disagree once cleared — {off:?}"
        );
    }
}

/// **G5 — the `4:n` underline styles**, the row the shared `Attrs` provably cannot witness:
/// it folds every kind into one bool (`intersects(ALL_UNDERLINES)`), so until this probe the
/// only thing established about `4:3` was that it underlines *something*.
///
/// Five named styles, plus the two boundaries that matter: `4:0` is "off" and not a style, and
/// `4:9` is a style nobody names — where the matrix's own G5 note ("`UnderlineStyle` in 3
/// bits") meets an engine that has an enum instead.
#[test]
fn g5_underline_styles_are_distinguished_not_folded() {
    for (param, want) in [
        ("4", UnderKind::Single),
        ("4:1", UnderKind::Single),
        ("4:2", UnderKind::Double),
        ("4:3", UnderKind::Curly),
        ("4:4", UnderKind::Dotted),
        ("4:5", UnderKind::Dashed),
    ] {
        let three = three_under(&ink_row(&[param]), 0, 0);
        assert_eq!(
            three.mt, want,
            "{param}: ours read the wrong kind — {three:?}"
        );
        assert!(
            three.unanimous(),
            "{param}: the three read different kinds — {three:?}"
        );
        // And the shared `Attrs` sees the same cell as a plain bool, which is the point.
        assert!(
            three_attrs(&ink_row(&[param]), 0, 0).mt.underline,
            "{param}: not underlined at all"
        );
    }

    // `4:0` turns it off; it is not a sixth style.
    let off = three_under(&ink_row(&["4:3;4:0"]), 0, 0);
    assert_eq!(
        off.mt,
        UnderKind::None,
        "4:0 left an underline standing — {off:?}"
    );
    assert!(
        off.unanimous(),
        "4:0 read differently across the three — {off:?}"
    );

    // `24` clears a styled underline, not just a plain one.
    let cleared = three_under(&ink_row(&["4:5;24"]), 0, 0);
    assert_eq!(
        cleared.mt,
        UnderKind::None,
        "SGR 24 did not clear a dashed underline — {cleared:?}"
    );
    assert!(
        cleared.unanimous(),
        "SGR 24 read differently across the three — {cleared:?}"
    );

    // An unnamed style. `mt-core` documents "an unknown style still underlines"; measured, all
    // three go further and agree on *which* — they fold it to a plain single underline.
    let unknown = three_under(&ink_row(&["4:9"]), 0, 0);
    assert_ne!(
        unknown.mt,
        UnderKind::None,
        "4:9 dropped the underline entirely on ours"
    );
    assert_eq!(
        unknown.mt,
        UnderKind::Single,
        "4:9 is no longer folded to a plain underline"
    );
    assert!(
        unknown.unanimous(),
        "4:9 is no longer read alike by the three — {unknown:?}"
    );
}

/// **G7 — blink 5 / 6 / 25, with one witness.** rio's `StyleFlags` has no blink bit at all
/// (`attrs/mod.rs` says so and that is why the shared reader omits the axis), so this row has
/// **wezterm and nobody else** — the same one-witness shape `SEM-C` records for the L rows,
/// and it is written down here rather than implied.
///
/// The measurable question is the matrix's own G7 note, "5 and 6 folded to one bit": wezterm
/// carries a three-valued `Blink`, we carry one flag. The fold is a real difference and this
/// probe pins its exact extent.
#[test]
fn g7_blink_folds_slow_and_rapid_where_wezterm_separates_them() {
    let (slow_mt, slow_wez) = two_rare(&ink_row(&["5"]), 0, 0);
    assert!(slow_mt.blink_slow, "SGR 5 did not set our blink bit");
    assert!(slow_wez.blink_slow, "SGR 5 is not slow blink on wezterm");

    let (rapid_mt, rapid_wez) = two_rare(&ink_row(&["6"]), 0, 0);
    assert!(
        rapid_mt.blink_slow,
        "SGR 6 must set the same one bit SGR 5 does"
    );
    assert!(!rapid_mt.blink_rapid, "we have no rapid bit to set");
    assert!(rapid_wez.blink_rapid, "SGR 6 is rapid blink on wezterm");
    println!(
        "G7 the fold, measured: SGR 6 → mt {{slow {} rapid {}}} · wez {{slow {} rapid {}}}",
        rapid_mt.blink_slow, rapid_mt.blink_rapid, rapid_wez.blink_slow, rapid_wez.blink_rapid
    );

    // SGR 25 clears both spellings, on both engines.
    for set in ["5", "6"] {
        let (mt, wez) = two_rare(&ink_row(&[&format!("{set};25")]), 0, 0);
        assert!(
            !mt.blink_slow,
            "SGR 25 did not clear our blink after SGR {set}"
        );
        assert!(
            !wez.blink_slow && !wez.blink_rapid,
            "SGR 25 did not clear wezterm's after SGR {set}"
        );
    }
}

/// **G8 — inverse 7 / 27, a difference in kind that no grid comparison can state.**
///
/// `attrs/mod.rs` excludes SGR 7 from the shared axes because we apply it at write time — the
/// cell is stored with its foreground and background already exchanged — while rio and wezterm
/// store a bit and exchange at draw time. So the two representations disagree by construction
/// and neither is wrong; what has to be established is that the **observable result** is the
/// same, and that is what the ink partition can say and a bit comparison cannot.
///
/// Read: an inverse cell's `(fg, bg)` must equal the swap of a plain cell's, and `27` must put
/// it back. On the witnesses the same fact appears as a flag, so both spellings are asserted.
#[test]
fn g8_inverse_is_resolved_at_write_time_and_the_result_matches() {
    let bytes = ink_row(&["31;44", "7", "27"]);

    // Ours: cell 1 is the swap of cell 0, cell 2 is cell 0 again.
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&bytes, 0);
    let plain = mine.cell(0, 0).expect("cell 0");
    let inverse = mine.cell(1, 0).expect("cell 1");
    let back = mine.cell(2, 0).expect("cell 2");
    assert_eq!(
        (inverse.fg, inverse.bg),
        (plain.bg, plain.fg),
        "SGR 7 did not exchange the pair at write time"
    );
    assert_eq!(
        (back.fg, back.bg),
        (plain.fg, plain.bg),
        "SGR 27 did not put the pair back"
    );
    assert_ne!(
        plain.fg, plain.bg,
        "the probe needs a pen whose two halves differ"
    );

    // The witnesses: same fact, spelled as a bit, and their stored ink is *unchanged* — which
    // is exactly why the ink partition below reads differently on us than on them.
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, &bytes);
    let rio_flag = |col: usize| {
        use rio_vt::crosswords::style::StyleFlags;
        let square = rio.grid[Line(0)][Column(col)];
        rio.grid.style_set.styles()[square.style_id() as usize]
            .flags
            .contains(StyleFlags::INVERSE)
    };
    assert!(
        !rio_flag(0) && rio_flag(1) && !rio_flag(2),
        "rio's INVERSE bit does not follow 7/27"
    );

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(&bytes);
    let screen = wez.screen_mut();
    let wez_flag: Vec<bool> = (0..3)
        .map(|col| {
            screen
                .get_cell(col, 0)
                .map(|c| c.attrs().reverse())
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        wez_flag,
        [false, true, false],
        "wezterm's reverse bit does not follow 7/27"
    );

    // And the difference in kind, stated as a measurement rather than as a claim: ours
    // partitions the row into two inks, the witnesses into one.
    let ink = three_ink_classes(&bytes, 0);
    assert_eq!(
        ink.mt[..3],
        [0, 1, 0],
        "ours must show the exchange as a different ink"
    );
    assert_eq!(ink.rio[..3], [0, 0, 0], "rio stores one ink and a bit");
    assert_eq!(ink.wez[..3], [0, 0, 0], "wezterm stores one ink and a bit");
}

/// **G11 — overline 53 / 55, with one witness.** rio has no overline bit either. Same shape
/// as G7 and the same caveat: one witness, and it is named.
#[test]
fn g11_overline_has_exactly_one_witness_and_agrees_with_it() {
    let (on_mt, on_wez) = two_rare(&ink_row(&["53"]), 0, 0);
    assert!(on_mt.overline, "SGR 53 did not set our overline");
    assert_eq!(
        on_mt.overline, on_wez.overline,
        "SGR 53 disagrees with the only witness"
    );

    let (off_mt, off_wez) = two_rare(&ink_row(&["53;55"]), 0, 0);
    assert!(!off_mt.overline, "SGR 55 did not clear our overline");
    assert_eq!(
        off_mt.overline, off_wez.overline,
        "SGR 55 disagrees with the only witness"
    );

    // 53 must not disturb the axes the shared reader can see — the cheap way this could be
    // wrong is a bit collision, and `flags::OVERLINE` sits next to `UNDERLINE_STYLE_MASK`.
    let three = three_attrs(&ink_row(&["53"]), 0, 0);
    assert_eq!(
        three.mt,
        Attrs::default(),
        "SGR 53 set something else as well — {three:?}"
    );
    assert_eq!(
        three_under(&ink_row(&["53"]), 0, 0).mt,
        UnderKind::None,
        "SGR 53 set an underline"
    );
}

/// **G13 — the indexed banks: 30–37, 40–47, 90–97, 100–107.**
///
/// Read as a partition, not as values: eight cells written under eight codes must fall into
/// eight classes on every engine, and the same code twice must fall into one. That is
/// palette-independent — it is true of xterm's defaults, of ours and of rio's alike — where
/// comparing the resolved colours would only measure whose theme is whose.
///
/// The bright bank is the half worth measuring: **ours resolves through the theme**, so
/// `\e[90m` and `\e[30m` collapsing into one class would be a real defect of the theme
/// mapping that no witness could show us, because rio and wezterm keep the index and can
/// never collapse anything.
#[test]
fn g13_the_four_indexed_banks_are_sixteen_distinct_inks() {
    for (bank, base) in [
        ("fg normal", 30u16),
        ("bg normal", 40),
        ("fg bright", 90),
        ("bg bright", 100),
    ] {
        let codes: Vec<String> = (0..8).map(|i| (base + i).to_string()).collect();
        let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
        let ink = three_ink_classes(&ink_row(&refs), 0);
        assert_eq!(
            ink.mt[..8],
            [0, 1, 2, 3, 4, 5, 6, 7],
            "{bank}: ours does not give eight inks — {ink:?}"
        );
        assert!(
            ink.unanimous(),
            "{bank}: the three partition the bank differently — {ink:?}"
        );
    }

    // Normal against bright, in one row: sixteen codes, sixteen inks, no collapse.
    let codes: Vec<String> = (0..8)
        .map(|i| (30 + i).to_string())
        .chain((0..8).map(|i| (90 + i).to_string()))
        .collect();
    let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
    let ink = three_ink_classes(&ink_row(&refs), 0);
    assert_eq!(
        ink.mt[..16],
        (0..16).collect::<Vec<_>>()[..],
        "the bright bank collides with the normal one — {ink:?}"
    );
    assert!(
        ink.unanimous(),
        "the three disagree about the two banks — {ink:?}"
    );

    // The same code twice is one ink — the half that stops "sixteen classes" from meaning
    // "the reader gives every cell its own".
    let repeat = three_ink_classes(&ink_row(&["31", "32", "31"]), 0);
    for (engine, row) in [
        ("mt", &repeat.mt),
        ("rio", &repeat.rio),
        ("wez", &repeat.wez),
    ] {
        assert_eq!(
            row[..3],
            [0, 1, 0],
            "{engine}: one code gave two inks — {repeat:?}"
        );
    }
}

/// **G14 — `38;5` / `48;5`.** The same partition reading, over the three regions of the
/// 256-colour space that are built differently: the first sixteen (aliases of the indexed
/// bank), the 6×6×6 cube, and the greyscale ramp.
///
/// **The cube's *values* are known to differ** — `audit/ADDENDUM.md` §1.1 records rio using a
/// linear `0/51/102/…` ramp against xterm's `0/95/135/175/215/255` on 208 of 240 indices —
/// which is exactly why this row is read as a partition. Distinctness is the property `38;5`
/// has to have; agreeing about what colour index 100 *is* is a palette question and belongs to
/// J2, where it is already filed.
#[test]
fn g14_the_256_colour_space_partitions_the_same_way_on_three_engines() {
    for (region, indices) in [
        ("low sixteen", vec![0u16, 1, 7, 8, 9, 15]),
        ("the cube", vec![16, 21, 100, 196, 230, 231]),
        ("the grey ramp", vec![232, 240, 248, 255]),
    ] {
        let codes: Vec<String> = indices.iter().map(|i| format!("38;5;{i}")).collect();
        let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
        let ink = three_ink_classes(&ink_row(&refs), 0);
        let want: Vec<usize> = (0..indices.len()).collect();
        assert_eq!(
            ink.mt[..indices.len()],
            want[..],
            "{region}: ours collapsed two indices — {ink:?}"
        );
        assert!(
            ink.unanimous(),
            "{region}: the three partition it differently — {ink:?}"
        );
    }

    // The background spelling, and a repeat, in one row.
    let bg = three_ink_classes(&ink_row(&["48;5;17", "48;5;18", "48;5;17"]), 0);
    for (engine, row) in [("mt", &bg.mt), ("rio", &bg.rio), ("wez", &bg.wez)] {
        assert_eq!(
            row[..3],
            [0, 1, 0],
            "{engine}: `48;5` did not partition — {bg:?}"
        );
    }
}

/// **G15 — truecolour `38;2` / `48;2`, the one colour row that can be compared literally.**
///
/// Every other colour row goes through the partition reader because the three engines resolve
/// an index against a palette of their own. `38;2` carries the triple itself, so here — and
/// only here — the values are the same question on all three and are asserted as such.
#[test]
fn g15_truecolour_is_carried_as_the_literal_triple() {
    for triple in [
        (0u8, 0u8, 0u8),
        (1, 2, 3),
        (17, 34, 51),
        (255, 255, 255),
        (212, 130, 111),
    ] {
        let (r, g, b) = triple;
        let three = three_rgb(&ink_row(&[&format!("38;2;{r};{g};{b}")]), 0, 0);
        assert_eq!(
            three.mt,
            Some(triple),
            "ours did not keep the triple — {three:?}"
        );
        assert!(
            three.unanimous(),
            "the three read different triples for {triple:?} — {three:?}"
        );
    }

    // `48;2` as a partition, since the literal reader is a foreground one: two triples that
    // differ by one unit must not collapse anywhere.
    let bg = three_ink_classes(
        &ink_row(&["48;2;10;20;30", "48;2;10;20;31", "48;2;10;20;30"]),
        0,
    );
    for (engine, row) in [("mt", &bg.mt), ("rio", &bg.rio), ("wez", &bg.wez)] {
        assert_eq!(
            row[..3],
            [0, 1, 0],
            "{engine}: two distinct backgrounds collapsed — {bg:?}"
        );
    }
}

/// **G16 — default fg / bg (39 / 49), and the `DEFAULT_FG` flag the row exists for.**
///
/// The matrix's note is not about the SGR codes at all: *"`DEFAULT_FG` exists so a live theme
/// change can retint only theme-coloured cells"*. So the row has two halves, and only the
/// first is differential.
///
/// The second half is the cross-check this session's block asks for by name. R3-05 changed
/// DECRQSS **because of** this flag — an indexed colour now reports as its index rather than
/// as a resolved triple — so the flag and the readback have to agree about one thing: a cell
/// whose foreground is the theme's default is a cell whose SGR readback names no foreground.
/// If those two ever disagree, a client that saves and restores SGR moves cells between the
/// two populations, which is the defect I9-a was.
#[test]
fn g16_default_fg_and_bg_and_the_decrqss_readback_agree() {
    use mt_core::screen::flags;

    // The differential half: `39` and `49` return the cell to the ink an untouched cell has.
    let bytes = ink_row(&["31;41", "39;49", "0"]);
    let ink = three_ink_classes(&bytes, 0);
    for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
        assert_eq!(
            row[1], row[2],
            "{engine}: `39;49` and `0` left different ink"
        );
        assert_ne!(
            row[0], row[1],
            "{engine}: the reader saw nothing to return from"
        );
    }
    // Each half on its own, so a probe that only ever moved both cannot pass by accident.
    let fg_only = three_ink_classes(&ink_row(&["31", "39", "0"]), 0);
    let bg_only = three_ink_classes(&ink_row(&["41", "49", "0"]), 0);
    for (name, three) in [("39", &fg_only), ("49", &bg_only)] {
        for (engine, row) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
            assert_eq!(
                row[1], row[2],
                "{engine}: `{name}` did not restore the default"
            );
            assert_ne!(
                row[0], row[1],
                "{engine}: `{name}`'s probe set no colour to begin with"
            );
        }
    }

    // The flag half, which is ours alone: set on a default-foreground cell, clear on a
    // coloured one, and back on again after `39`.
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&ink_row(&["0", "31", "39", "38;2;1;2;3"]), 0);
    let has_default = |col: u16| mine.cell(col, 0).expect("cell").flags & flags::DEFAULT_FG != 0;
    assert!(
        has_default(0),
        "an untouched cell is not marked as theme-coloured"
    );
    assert!(
        !has_default(1),
        "an indexed foreground still claims to follow the theme"
    );
    assert!(
        has_default(2),
        "`39` did not put the cell back into the theme-following population"
    );
    assert!(
        !has_default(3),
        "a truecolour foreground still claims to follow the theme"
    );

    // The cross-check: the flag and the DECRQSS readback must name the same population.
    // wezterm refuses `$q m` and rio has no DECRQSS at all (`SEM-C:1585-1586`), so this half
    // is graded against internal consistency, exactly as I9 is — no oracle is implied.
    let sgr_of = |bytes: &[u8]| {
        let reply = our_reply(bytes);
        assert!(
            reply.starts_with(b"\x1bP1$r") && reply.ends_with(b"m\x1b\\"),
            "not an SGR readback: {:?}",
            show(&reply)
        );
        String::from_utf8_lossy(&reply[5..reply.len() - 3]).to_string()
    };
    assert_eq!(
        sgr_of(b"\x1bP$qm\x1b\\"),
        "0",
        "a fresh pen reports a foreground it does not have"
    );
    assert_eq!(
        sgr_of(b"\x1b[31m\x1bP$qm\x1b\\"),
        "0;31",
        "an indexed foreground is not reported as its index"
    );
    assert_eq!(
        sgr_of(b"\x1b[31m\x1b[39m\x1bP$qm\x1b\\"),
        "0",
        "`39` left a foreground in the readback"
    );
    assert_eq!(
        sgr_of(b"\x1b[41m\x1b[49m\x1bP$qm\x1b\\"),
        "0",
        "`49` left a background in the readback"
    );
}

/// **G19 — "an erased cell carries the pen's background", the B5 rule.**
///
/// Deliberately **not** tested only through an erase. `pen.blank()` is handed to every erase
/// *and* to every scroll and line insertion, and the erase path is the one that already has
/// witnesses; testing there alone would witness the fast path and nothing else, which is what
/// this session's block warns about. So the same question is asked six ways: `ECH`, `EL`,
/// `ED`, `IL`, `SU`, and a scroll caused by ordinary output running off the bottom.
///
/// It also lands squarely on the two filed blank-pen findings —
/// `is_known_blank_pen_divergence` (A1: a blank where we carry no attributes and a witness
/// carries the pen's) and `is_pen_on_a_blank_the_witnesses_cleared` (R2x-04's subject, where
/// two divergences cancel). Both are about the **flag** axes on a blank. This row is about the
/// **background**, which neither predicate can see, so the two do not overlap — and the probe
/// asserts the flag axes separately below so the boundary between them is measured rather than
/// assumed.
#[test]
fn g19_every_path_that_blanks_a_cell_carries_the_pens_background() {
    // Every row is filled first, by absolute placement rather than by newlines, so that the
    // fill itself never scrolls and each case's blanked row is at a known index. `MARKER` is
    // written last, at the top right, under the same pen — it is the independent reading of
    // "what the pen's background actually is", and it sits where no case blanks after it.
    const MARKER: &str = "\x1b[1;20H\x1b[41mZ";
    let fill = {
        let mut out = Vec::new();
        for row in 1..=SWEEP_ROWS {
            out.extend_from_slice(format!("\x1b[{row};1HXXXXXXXXXX").as_bytes());
        }
        out
    };

    // **The control for the reading the loop below uses.** "The blanked cell shares an ink
    // with the marker" would be true of every cell on every engine if the marker's ink were
    // the default one, so first: a cell written *without* the pen must not share it. All
    // three must say no, or the six answers that follow mean nothing.
    let mut plain = fill.clone();
    plain.extend_from_slice(MARKER.as_bytes());
    let different = three_same_ink(&plain, (0, 0), (SWEEP_COLS - 1, 0));
    assert_eq!(
        (different.mt, different.rio, different.wez),
        (false, false, false),
        "the marker cell's ink is indistinguishable from an unpenned cell's — {different:?}"
    );

    // Each case names the cell it expects to have been blanked — the whole point of covering
    // six paths is lost if they are all read at (0, 0), which only the in-row erases touch.
    let cases: [(&str, &str, (u16, u16)); 6] = [
        ("ECH", "\x1b[1;1H\x1b[41m\x1b[3X", (0, 0)),
        ("EL", "\x1b[1;1H\x1b[41m\x1b[K", (0, 0)),
        ("ED", "\x1b[1;1H\x1b[41m\x1b[J", (0, 0)),
        // IL at visible row 1 pushes a blank row in at row 1.
        ("IL", "\x1b[2;1H\x1b[41m\x1b[L", (0, 1)),
        // SU brings the blank row in at the bottom.
        ("SU", "\x1b[41m\x1b[S", (0, SWEEP_ROWS - 1)),
        // And so does a newline on the last row — the path ordinary output takes.
        (
            "scroll by output",
            "\x1b[6;1H\x1b[41m\r\n",
            (0, SWEEP_ROWS - 1),
        ),
    ];
    for (name, tail, (col, row)) in cases {
        let mut bytes = fill.clone();
        bytes.extend_from_slice(tail.as_bytes());
        bytes.extend_from_slice(MARKER.as_bytes());

        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(&bytes, 0);

        let pen_bg = mine.cell(SWEEP_COLS - 1, 0).expect("the marker cell").bg;
        assert_ne!(
            pen_bg, 0,
            "{name}: the pen's background is not set, so the probe measures nothing"
        );
        assert_eq!(
            ours(&mine, col, row),
            " ",
            "{name}: the cell under test was not blanked at all"
        );
        assert_eq!(
            mine.cell(col, row).map(|c| c.bg),
            Some(pen_bg),
            "{name}: the blanked cell did not take the pen's background"
        );

        // **And the same question put to the witnesses**, on every path and not only on the
        // in-row erase. Asked as "does the blanked cell carry the same ink as a cell written
        // under that pen", inside each engine's own representation, because the marker is on
        // another row and a per-row partition cannot reach across.
        let same = three_same_ink(&bytes, (col, row), (SWEEP_COLS - 1, 0));
        assert!(
            same.mt,
            "{name}: our own reading disagrees with the `bg` field — the readers differ"
        );
        if same.witnesses_split() {
            println!(
                "G19 {name}: WITNESSES SPLIT — mt {} rio {} wez {}",
                same.mt, same.rio, same.wez
            );
        } else {
            assert!(
                !same.ours_alone(),
                "{name}: both witnesses agree against us about the pen's background — {same:?}"
            );
            assert!(
                same.unanimous(),
                "{name}: unreachable — split was ruled out above: {same:?}"
            );
        }
    }

    // The witnesses, on the one case all three model identically — an in-row erase. This is
    // the differential half; the paths above are asserted against `mt-core`'s own rule because
    // a scroll region's blanks are where the engines' *flag* handling already diverges (A1).
    let erased = b"\x1b[HXXXXXXXXXX\x1b[1;1H\x1b[41m\x1b[3X\x1b[1;8H\x1b[41mZ";
    let ink = three_ink_classes(erased, 0);
    for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
        assert_eq!(
            row[0], row[7],
            "{engine}: an erased cell and a written one differ in ink"
        );
        assert_ne!(
            row[0], row[4],
            "{engine}: the erase reached further than three columns"
        );
    }

    // **The B5 split, which is what "the B5 rule" in `MATRIX:270` actually names.** It is not
    // the matrix's own B5 row (ZWJ emoji clusters) — that reference does not resolve inside
    // the frozen documents — but `oracle-divergences.md`'s B5, cited in the code at
    // `screen.rs:303` as "(B5, 2026-08-15)": *an erase blanks with the background and nothing
    // else, while a scroll hands the whole pen through*. `Blank::background_only` is the erase
    // half and `Blank::new` the scroll half, and the split was measured, not reasoned —
    // carrying the pen onto every blanked cell put mt-core 13 296 cells wrong against both
    // reference engines. G19's claim is therefore about the background on **both** paths and
    // about the attributes on **one**, and both halves are asserted here.
    let erase_blank = three_attrs(b"\x1b[HXXXXXXXXXX\x1b[1;1H\x1b[1;4;41m\x1b[3X", 0, 0);
    assert_eq!(
        erase_blank.mt,
        Attrs::default(),
        "an erase carried the pen's attributes — that is the 13 296-cell mistake B5 undid"
    );

    let mut scrolled = fill.clone();
    scrolled.extend_from_slice(b"\x1b[1;4;41m\x1b[S");
    let scroll_blank = three_attrs(&scrolled, 0, SWEEP_ROWS - 1);
    assert!(
        scroll_blank.mt.bold && scroll_blank.mt.underline,
        "a scroll did not hand the pen through"
    );
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&scrolled, 0);
    assert_ne!(
        mine.cell(0, SWEEP_ROWS - 1)
            .expect("the scrolled-in row")
            .bg,
        0,
        "the row a scroll exposed did not take the pen's background either"
    );

    // The witnesses on that same cell are the A1 family — `is_known_blank_pen_divergence` and
    // `is_pen_on_a_blank_the_witnesses_cleared`, both filed, both about the flag axes on a
    // blank. So the rule that applies is the consensus one, not equality: it is asserted that
    // they do not agree *against* us, which is a different and weaker claim than agreement,
    // and the weaker claim is the true one.
    assert!(
        !scroll_blank.ours_alone(),
        "the consensus rule now convicts us on a scrolled-in blank, which A1 records as \
         one-sided — {scroll_blank:?}"
    );
    println!(
        "G19 flag axes on a scrolled-in blank (the A1 boundary): mt {:?} rio {:?} wez {:?}",
        scroll_blank.mt, scroll_blank.rio, scroll_blank.wez
    );
}

// ======================================= groups C and F — cursor and screen ===
// Session R4b, Pass 2 completion. Twenty rows the frozen deliverables left at `—`: C1–C4,
// C7–C13, C15, C16 and F1, F2, F4, F7–F9, F12. All twenty are `MT = YES`, `Coverage = FULL`,
// `Conf = HIGH` in Pass 1 — read off a dispatch surface, never put under a runtime witness.
//
// `SEM-C:1194-1198` parks them as *"covered by `oracle.rs`'s grid / SGR / cursor / mode /
// scrollback comparisons"*, with the same caveat §2.5 of the addendum already had to correct
// for group G: *"membership here is inferred from what `oracle.rs` compares, not from a
// per-row check"*. What `oracle.rs` actually compares is a random-op sweep over grid text,
// six attribute flags, history and wrap flags. That reaches the *consequences* of a cursor
// move — where a character landed — and nothing about the cursor itself at a boundary, which
// is where implementations differ. `random_ops` emits three CSI finals (`H`, `K`, `m`), so of
// this block's twenty rows the generator can address exactly one: C2.
//
// Three witness counts appear below and each verdict names its own, because they are not
// interchangeable:
//   * **three witnesses** (rio, wezterm, qwertty) wherever the axis is cursor position or
//     grid text — `Four::ours_alone`, the strongest rule this file has;
//   * **two witnesses** (rio, wezterm) for history contents and per-row wrap flags, which
//     qwertty's dump cannot express — `Three::ours_alone`, and REMEDIATION §1.9's
//     "one mechanism or two?" question applies before any conviction;
//   * **per-engine** for the cursor's presentation state, where the engines model different
//     things and the divergence is in the model, not the answer.
// libghostty is unbuilt (Zig exactly 0.15.2 — decision D-08), so the `G` column witnesses
// nothing here; four engines are named throughout, never five.

/// The cursor after `CANVAS` and then `bytes`, on four engines, in the one coordinate space
/// all four can be read in: 0-based column, 0-based visible row.
///
/// The canvas is the same one the editing sweep uses, for two reasons. A scroll has to have
/// something to scroll, or RI and IND move a cursor over a field of blanks and every engine
/// agrees about nothing. And sharing it means a cursor case and a grid case with identical
/// bytes are the same experiment read on two axes, so the two halves of a row's verdict
/// cannot drift apart.
fn cursor_case(bytes: &[u8]) -> Four<(u16, u16)> {
    let mut all = CANVAS.to_vec();
    all.extend_from_slice(bytes);
    Four {
        mt: our_cursor(&all, SWEEP_COLS, SWEEP_ROWS),
        rio: rio_cursor(&all, SWEEP_COLS, SWEEP_ROWS),
        wez: wez_cursor(&all, SWEEP_COLS, SWEEP_ROWS),
        qw: qw_cursor(&all, SWEEP_COLS, SWEEP_ROWS),
        gh: gh_cursor(&all, SWEEP_COLS, SWEEP_ROWS),
    }
}

/// `report_sweep`'s cursor twin, and it keeps the same two outcomes apart for the same
/// reason: "three witnesses agree and we differ" is a finding about us, "the witnesses split"
/// is a fact about them, and a sweep that printed one number for both would be unreadable.
fn report_cursor_sweep(family: &str, cases: &[(&str, &[u8])]) {
    let mut ours_alone = Vec::new();
    for (name, bytes) in cases {
        let four = cursor_case(bytes);
        if four.ours_alone() {
            ours_alone.push(format!(
                "{family} {name} [{}]\n      mt  {:?}\n      all {:?}",
                show(bytes),
                four.mt,
                four.rio
            ));
        } else if four.witnesses_split() {
            println!(
                "{family} {name} [{}]: WITNESSES SPLIT\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
                show(bytes),
                four.mt,
                four.rio,
                four.wez,
                four.qw
            );
        }
    }
    assert!(
        ours_alone.is_empty(),
        "{family}: three independent witnesses agree against us in {} case(s):\n    {}",
        ours_alone.len(),
        ours_alone.join("\n    ")
    );
}

/// Positive control for the four-engine cursor reader. `three_cursor`'s control at
/// `control_the_cursor_reader_can_see_both_answers` covers the first three; this one exists
/// because adding qwertty adds a reader that can fail on its own, and because the sweep
/// above asks a question that control does not: it must be able to report a **split among the
/// witnesses**, not only a divergence of ours.
#[test]
fn control_the_four_cursor_reader_sees_agreement_a_move_and_a_split() {
    let placed = cursor_case(b"\x1b[3;5H");
    assert_eq!(
        placed.mt,
        (4, 2),
        "our own CUP is not being read: {placed:?}"
    );
    assert!(
        placed.unanimous(),
        "CUP to an in-range cell disagreed: {placed:?}"
    );

    let moved = cursor_case(b"\x1b[1;1H");
    assert_ne!(
        placed.mt, moved.mt,
        "the four-cursor reader answers a constant"
    );
    assert!(
        moved.unanimous(),
        "CUP to the home cell disagreed: {moved:?}"
    );

    // The split half, and it has to come from a *characterised* divergence rather than a
    // guess. `CSI 99;99H` is clamped by everyone and a deferred wrap turned out to be
    // unanimous — all four hold the cursor at column 19 — so neither can serve. `R2x-05`
    // can: wezterm splits a wide pair at the last column where mt-core and rio blank the
    // column and wrap, which is a disagreement *among the witnesses* and therefore exactly
    // the outcome `witnesses_split` exists to report. If this could never fire, every
    // "no split" the sweeps print would be worth nothing.
    let wide = cursor_case(
        &[
            b"\x1b[1;1H".as_slice(),
            &b"x".repeat(SWEEP_COLS as usize - 1),
            "宽".as_bytes(),
        ]
        .concat(),
    );
    println!(
        "control: a wide pair at the last column (R2x-05) — mt {:?} rio {:?} wez {:?} qw {:?}",
        wide.mt, wide.rio, wide.wez, wide.qw
    );
    assert!(
        wide.witnesses_split(),
        "the cursor reader cannot see the one witness split this repository has already \
         characterised (R2x-05, a wide pair at the last column): {wide:?}"
    );
}

/// **F1 — a DECSTBM bottom margin past the page is clamped, as all three witnesses clamp it.**
///
/// `CSI 2;99r` on a six-row screen. rio, wezterm and qwertty all **clamp** the bottom margin
/// to the last row, set the region and home the cursor; `mt-core` now does the same.
///
/// **DEFECT R4b-01, fixed 2026-08-17 (session R3d).** Until the fix `term.rs` required
/// `bottom < rows` before it would accept anything (`if top < bottom && bottom < rows`) and so
/// **ignored the sequence entirely** — no region, and no homing either — and this test asserted
/// that measured state deliberately, Pass 2's convention: `mt` stayed at `(6, 2)` where all
/// three witnesses homed to `(0, 0)`, and the scroll that follows moved the whole screen where
/// every witness moved the region. Both halves are now asserted **against the witnesses rather
/// than apart from them**, so there is no `mt` expectation left to drift away from theirs.
/// This test was named `f1_decstbm_past_the_bottom_is_ignored_where_every_witness_clamps` while
/// it witnessed the defect; the name is kept here so a grep from `BACKLOG-CLOSED.md` finds it.
#[test]
fn f1_decstbm_past_the_bottom_clamps_as_every_witness_does() {
    let placed = cursor_case(b"\x1b[3;7H");
    let past = cursor_case(b"\x1b[3;7H\x1b[2;99r");
    println!(
        "F1 DECSTBM 2;99 on a {SWEEP_ROWS}-row screen — mt {:?} rio {:?} wez {:?} qw {:?}",
        past.mt, past.rio, past.wez, past.qw
    );

    assert_eq!(
        placed.mt,
        (6, 2),
        "the cursor did not start where this test believes it did"
    );
    for (name, seen) in [
        ("mt", past.mt),
        ("rio", past.rio),
        ("wez", past.wez),
        ("qw", past.qw),
    ] {
        assert_eq!(
            seen,
            (0, 0),
            "{name} did not clamp `CSI 2;99r` and home; on mt that is R4b-01 regressing, on a \
             witness it is the consensus this row rests on changing"
        );
    }

    // The second half, and the one that says why it mattered: the region was not merely
    // un-homed, it was **not set**. A program that asks for a top margin and gets none
    // scrolls its whole screen where every other engine scrolls four rows of it.
    let grid = edit_case(b"\x1b[2;99r\x1b[6;1H\x1bD");
    println!(
        "F1 the scroll that follows — mt {:?}\n                             rio {:?}\n                             wez {:?}\n                             qw  {:?}",
        grid.mt, grid.rio, grid.wez, grid.qw
    );
    assert!(
        grid.unanimous(),
        "the *consequence* of the clamped DECSTBM no longer matches the three witnesses; \
         re-measure the row before trusting either half: {grid:?}"
    );
}

/// **C1 — CUU / CUD / CUF / CUB.** Relative motion at every boundary clause 7 names, plus the
/// two places implementations classically differ: whether a relative move stops at a scroll
/// margin, and what it does when the cursor starts outside the region.
#[test]
fn c1_relative_cursor_moves_at_their_boundaries() {
    report_cursor_sweep(
        "C1",
        &[
            ("CUU default", b"\x1b[4;5H\x1b[A"),
            ("CUU 0 (means 1)", b"\x1b[4;5H\x1b[0A"),
            ("CUU 2", b"\x1b[4;5H\x1b[2A"),
            ("CUU past the top", b"\x1b[4;5H\x1b[99A"),
            ("CUU on the top row", b"\x1b[1;5H\x1b[A"),
            ("CUD default", b"\x1b[2;5H\x1b[B"),
            ("CUD 0 (means 1)", b"\x1b[2;5H\x1b[0B"),
            ("CUD 3", b"\x1b[2;5H\x1b[3B"),
            ("CUD past the bottom", b"\x1b[2;5H\x1b[99B"),
            ("CUD on the last row", b"\x1b[6;5H\x1b[B"),
            ("CUF default", b"\x1b[3;5H\x1b[C"),
            ("CUF 0 (means 1)", b"\x1b[3;5H\x1b[0C"),
            ("CUF 4", b"\x1b[3;5H\x1b[4C"),
            ("CUF past the last column", b"\x1b[3;5H\x1b[99C"),
            ("CUF on the last column", b"\x1b[3;20H\x1b[C"),
            ("CUB default", b"\x1b[3;5H\x1b[D"),
            ("CUB 0 (means 1)", b"\x1b[3;5H\x1b[0D"),
            ("CUB 4", b"\x1b[3;5H\x1b[4D"),
            ("CUB past column one", b"\x1b[3;5H\x1b[99D"),
            ("CUB on column one", b"\x1b[3;1H\x1b[D"),
            // The margin cases. A relative move must not leave the region it started inside.
            ("CUU stops at the top margin", b"\x1b[2;5r\x1b[4;5H\x1b[99A"),
            (
                "CUD stops at the bottom margin",
                b"\x1b[2;5r\x1b[3;5H\x1b[99B",
            ),
            ("CUU from above the region", b"\x1b[3;5r\x1b[1;5H\x1b[99A"),
            ("CUD from below the region", b"\x1b[2;4r\x1b[6;5H\x1b[99B"),
            ("CUU from below the region", b"\x1b[2;4r\x1b[6;5H\x1b[A"),
            // Origin mode changes what "the top" means.
            (
                "CUU past the top under DECOM",
                b"\x1b[2;5r\x1b[?6h\x1b[3;5H\x1b[99A",
            ),
            (
                "CUD past the bottom under DECOM",
                b"\x1b[2;5r\x1b[?6h\x1b[1;5H\x1b[99B",
            ),
        ],
    );
}

/// **C2 — CUP / HVP.** The one row in this block `oracle.rs`'s generator can already address
/// (`H` is one of its three CSI finals), and the only one where a random-op sweep is evidence
/// — for the ordinary in-range case. The boundaries below are still its own: `random_ops`
/// emits in-range coordinates by construction, so clamping, missing parameters and the
/// origin-mode interaction were never generated.
#[test]
fn c2_cup_and_hvp_including_the_parameters_random_ops_never_emits() {
    report_cursor_sweep(
        "C2",
        &[
            ("CUP no parameters (home)", b"\x1b[4;5H\x1b[H"),
            ("CUP 0;0 (both mean 1)", b"\x1b[4;5H\x1b[0;0H"),
            ("CUP 3;5", b"\x1b[3;5H"),
            ("CUP row only", b"\x1b[4H"),
            ("CUP column only", b"\x1b[;7H"),
            ("CUP past both ends", b"\x1b[99;99H"),
            ("CUP row past the end", b"\x1b[99;5H"),
            ("CUP column past the end", b"\x1b[3;99H"),
            ("HVP no parameters", b"\x1b[4;5H\x1b[f"),
            ("HVP 0;0", b"\x1b[4;5H\x1b[0;0f"),
            ("HVP 3;5", b"\x1b[3;5f"),
            ("HVP past both ends", b"\x1b[99;99f"),
            // CUP is absolute in the *page*, or in the *region*, depending on DECOM — and the
            // clamp changes with it.
            (
                "CUP 1;1 under DECOM with a region",
                b"\x1b[2;5r\x1b[?6h\x1b[1;1H",
            ),
            (
                "CUP 3;1 under DECOM with a region",
                b"\x1b[2;5r\x1b[?6h\x1b[3;1H",
            ),
            (
                "CUP past the region under DECOM",
                b"\x1b[2;5r\x1b[?6h\x1b[99;1H",
            ),
            (
                "CUP 1;1 with a region and DECOM off",
                b"\x1b[2;5r\x1b[?6l\x1b[1;1H",
            ),
        ],
    );
}

/// **C3 — CHA / HPA**, the two spellings of "column, absolutely", which every engine is
/// expected to treat as one behaviour under two finals.
#[test]
fn c3_cha_and_hpa_are_one_behaviour_under_two_finals() {
    report_cursor_sweep(
        "C3",
        &[
            ("CHA default", b"\x1b[3;5H\x1b[G"),
            ("CHA 0 (means 1)", b"\x1b[3;5H\x1b[0G"),
            ("CHA 7", b"\x1b[3;5H\x1b[7G"),
            ("CHA past the last column", b"\x1b[3;5H\x1b[99G"),
            ("CHA on the last column", b"\x1b[3;5H\x1b[20G"),
            ("HPA default", b"\x1b[3;5H\x1b[`"),
            ("HPA 0 (means 1)", b"\x1b[3;5H\x1b[0`"),
            ("HPA 7", b"\x1b[3;5H\x1b[7`"),
            ("HPA past the last column", b"\x1b[3;5H\x1b[99`"),
            // A column move must not disturb the row, including from a margin-relative position.
            (
                "CHA keeps the row inside a region",
                b"\x1b[2;4r\x1b[?6h\x1b[2;5H\x1b[3G",
            ),
            (
                "HPA keeps the row inside a region",
                b"\x1b[2;4r\x1b[?6h\x1b[2;5H\x1b[3`",
            ),
        ],
    );
}

/// **C2 and C3's clamp cases have two witnesses, not three, and the sweep above cannot say
/// so** — `R4b-05`, on the rows it actually bites.
///
/// Asking for a column past the last one is exactly what C2 and C3 are *about*, and it is the
/// one place wezterm leaves the shared coordinate space: it reports the deferred-wrap position
/// as `x == cols` — 20 on a 20-column screen — where the other three report `cols - 1`. So on
/// `CUP 99;99`, `CUP 3;99`, `HVP 99;99` and `CHA 99`, `Four::ours_alone` requires
/// `rio == wez == qw` and **can never be true**, whatever we do. The sweep reports those four
/// as WITNESSES SPLIT and charges us nothing, which is correct and is also not a verdict.
///
/// This is the comparison the row's grade actually rests on: against rio and qwertty **by
/// name**, with wezterm's different space asserted rather than assumed, so that if wezterm
/// ever joins the shared space this test says so instead of quietly strengthening.
#[test]
fn c2_c3_clamping_past_the_last_column_is_witnessed_by_two_engines_not_three() {
    for (name, bytes) in [
        ("CUP past both ends", b"\x1b[99;99H".as_slice()),
        ("CUP column past the end", b"\x1b[3;99H"),
        ("HVP past both ends", b"\x1b[99;99f"),
        ("CHA past the last column", b"\x1b[3;5H\x1b[99G"),
    ] {
        let four = cursor_case(bytes);
        println!(
            "C2/C3 {name}: mt {:?} rio {:?} qw {:?} | wez {:?} (its own space)",
            four.mt, four.rio, four.qw, four.wez
        );
        assert_eq!(
            four.wez.0, SWEEP_COLS,
            "wezterm no longer reports the clamped column as `cols` — it has joined the shared \
             coordinate space, so these four cases now have three witnesses and C2/C3 can be \
             graded on `ours_alone` after all: {four:?}"
        );
        assert_eq!(
            four.mt.0,
            SWEEP_COLS - 1,
            "{name}: we do not clamp to the last column"
        );
        assert_eq!(four.mt, four.rio, "{name}: rio disagrees with us: {four:?}");
        assert_eq!(
            four.mt, four.qw,
            "{name}: qwertty disagrees with us: {four:?}"
        );
    }
}

/// **C4 — VPA.** Row absolute, and the row axis is the one origin mode redefines, so the
/// DECOM cases are the substance rather than an extra.
#[test]
fn c4_vpa_is_row_absolute_and_origin_aware() {
    report_cursor_sweep(
        "C4",
        &[
            ("VPA default", b"\x1b[3;5H\x1b[d"),
            ("VPA 0 (means 1)", b"\x1b[3;5H\x1b[0d"),
            ("VPA 4", b"\x1b[3;5H\x1b[4d"),
            ("VPA past the last row", b"\x1b[3;5H\x1b[99d"),
            ("VPA on the last row", b"\x1b[3;5H\x1b[6d"),
            ("VPA keeps the column", b"\x1b[3;9H\x1b[2d"),
            (
                "VPA 1 under DECOM with a region",
                b"\x1b[2;5r\x1b[?6h\x1b[3;5H\x1b[1d",
            ),
            (
                "VPA 3 under DECOM with a region",
                b"\x1b[2;5r\x1b[?6h\x1b[1;5H\x1b[3d",
            ),
            (
                "VPA past the region under DECOM",
                b"\x1b[2;5r\x1b[?6h\x1b[1;5H\x1b[99d",
            ),
            (
                "VPA 1 with a region and DECOM off",
                b"\x1b[2;5r\x1b[?6l\x1b[3;5H\x1b[1d",
            ),
        ],
    );
}

/// **C15 — RI (`ESC M`)**, read on both axes. The cursor half says where it went; the grid
/// half says whether the screen — or the region — scrolled underneath it, which is the part
/// a position reader cannot see and the part that loses data when it is wrong.
#[test]
fn c15_reverse_index_moves_and_scrolls() {
    const CASES: &[(&str, &[u8])] = &[
        ("RI in the middle", b"\x1b[3;5H\x1bM"),
        ("RI on the top row scrolls", b"\x1b[1;5H\x1bM"),
        ("RI twice on the top row", b"\x1b[1;5H\x1bM\x1bM"),
        (
            "RI at the top margin scrolls the region",
            b"\x1b[2;4r\x1b[2;5H\x1bM",
        ),
        (
            "RI inside a region, not at its top",
            b"\x1b[2;4r\x1b[3;5H\x1bM",
        ),
        ("RI above the region", b"\x1b[3;5r\x1b[1;5H\x1bM"),
        ("RI below the region", b"\x1b[2;3r\x1b[5;5H\x1bM"),
        (
            "RI at the top under DECOM",
            b"\x1b[2;4r\x1b[?6h\x1b[1;5H\x1bM",
        ),
    ];
    report_cursor_sweep("C15 cursor", CASES);
    report_sweep("C15 grid", CASES);
}

/// **C16 — IND (`ESC D`) and NEL (`ESC E`)**, both axes for the same reason as C15. NEL
/// carries a column reset IND does not, which is the whole difference between them and is
/// invisible to a grid comparison.
#[test]
fn c16_index_and_next_line_move_and_scroll() {
    const CASES: &[(&str, &[u8])] = &[
        ("IND in the middle", b"\x1b[3;5H\x1bD"),
        ("IND on the last row scrolls", b"\x1b[6;5H\x1bD"),
        ("IND twice on the last row", b"\x1b[6;5H\x1bD\x1bD"),
        (
            "IND at the bottom margin scrolls the region",
            b"\x1b[2;4r\x1b[4;5H\x1bD",
        ),
        (
            "IND inside a region, not at its bottom",
            b"\x1b[2;4r\x1b[3;5H\x1bD",
        ),
        ("IND below the region", b"\x1b[2;3r\x1b[5;5H\x1bD"),
        ("NEL in the middle resets the column", b"\x1b[3;5H\x1bE"),
        ("NEL on the last row scrolls", b"\x1b[6;5H\x1bE"),
        ("NEL at the bottom margin", b"\x1b[2;4r\x1b[4;5H\x1bE"),
        ("NEL below the region", b"\x1b[2;3r\x1b[5;5H\x1bE"),
    ];
    report_cursor_sweep("C16 cursor", CASES);
    report_sweep("C16 grid", CASES);
}

/// **F1 — DECSTBM.** Setting the region, the invalid forms, the reset, and the homing the
/// matrix's own note claims (*"Homes the cursor"*). Both axes: a region that is set but not
/// honoured is invisible to the cursor reader until something scrolls.
#[test]
fn f1_scroll_region_set_reset_and_the_invalid_forms() {
    const CASES: &[(&str, &[u8])] = &[
        ("DECSTBM 2;4 homes", b"\x1b[3;7H\x1b[2;4r"),
        ("DECSTBM no parameters resets", b"\x1b[2;4r\x1b[3;7H\x1b[r"),
        ("DECSTBM 0;0", b"\x1b[3;7H\x1b[0;0r"),
        ("DECSTBM top only", b"\x1b[3;7H\x1b[3r"),
        ("DECSTBM whole screen", b"\x1b[3;7H\x1b[1;6r"),
        ("DECSTBM inverted (invalid)", b"\x1b[3;7H\x1b[4;2r"),
        (
            "DECSTBM equal top and bottom (one row)",
            b"\x1b[3;7H\x1b[3;3r",
        ),
        // "DECSTBM past the screen" is deliberately NOT here — it is the one case in this
        // block where three witnesses convict us, and it has its own test below.
        (
            "DECSTBM then scroll past the bottom margin",
            b"\x1b[2;4r\x1b[4;1H\x1bD",
        ),
        ("DECSTBM then SU inside it", b"\x1b[2;4r\x1b[S"),
        ("DECSTBM reset then SU", b"\x1b[2;4r\x1b[r\x1b[S"),
        ("DECSTBM homes under DECOM", b"\x1b[?6h\x1b[3;7H\x1b[2;4r"),
    ];
    report_cursor_sweep("F1 cursor", CASES);
    report_sweep("F1 grid", CASES);
}

/// **F2 — DECOM.** The matrix says the cursor homes *"on either transition"*, which is a
/// claim about `?6h` **and** `?6l`, and the second half is the one an implementation forgets.
#[test]
fn f2_origin_mode_homes_on_both_transitions_and_rebases_addressing() {
    const CASES: &[(&str, &[u8])] = &[
        ("DECOM set homes", b"\x1b[2;4r\x1b[3;7H\x1b[?6h"),
        ("DECOM reset homes", b"\x1b[2;4r\x1b[?6h\x1b[2;7H\x1b[?6l"),
        ("DECOM set with no region", b"\x1b[3;7H\x1b[?6h"),
        ("DECOM reset with no region", b"\x1b[?6h\x1b[3;7H\x1b[?6l"),
        ("DECOM set twice", b"\x1b[2;4r\x1b[?6h\x1b[3;7H\x1b[?6h"),
        (
            "addressing is region-relative",
            b"\x1b[2;4r\x1b[?6h\x1b[2;3H",
        ),
        (
            "addressing clamps to the region",
            b"\x1b[2;4r\x1b[?6h\x1b[9;3H",
        ),
        (
            "addressing is absolute again after reset",
            b"\x1b[2;4r\x1b[?6h\x1b[?6l\x1b[2;3H",
        ),
        (
            "DECOM survives a region change",
            b"\x1b[2;4r\x1b[?6h\x1b[3;5r\x1b[1;1H",
        ),
    ];
    report_cursor_sweep("F2 cursor", CASES);
    report_sweep("F2 grid", CASES);
}

// ------------------------------------------- C7/C8/C9: the one save slot ---

/// **C7 DECSC/DECRC, C8 SCOSC/SCORC, C9 `?1048`** — three matrix rows over **one piece of
/// state**, which is the whole design: `MATRIX:189` calls C8 *"Deliberately shares DECSC's
/// slot, xterm-style"* and `:190` puts `?1048` on the same slot with an explicit arm.
///
/// Probing each in isolation would give three green rows that say nothing about the sharing,
/// so every case below **saves with one spelling and restores with another**. The identity
/// cases are kept as the baseline that makes a cross-restore failure legible.
#[test]
fn c7_c8_c9_three_spellings_of_one_save_slot() {
    report_cursor_sweep(
        "C7/C8/C9 position",
        &[
            ("DECSC then DECRC", b"\x1b[3;7H\x1b7\x1b[1;1H\x1b8"),
            ("SCOSC then SCORC", b"\x1b[3;7H\x1b[s\x1b[1;1H\x1b[u"),
            (
                "?1048 save then restore",
                b"\x1b[3;7H\x1b[?1048h\x1b[1;1H\x1b[?1048l",
            ),
            // The cross-restores. If the slot were not shared, each of these would restore
            // something else — or nothing.
            ("DECSC then SCORC", b"\x1b[3;7H\x1b7\x1b[1;1H\x1b[u"),
            ("SCOSC then DECRC", b"\x1b[3;7H\x1b[s\x1b[1;1H\x1b8"),
            (
                "DECSC then ?1048 restore",
                b"\x1b[3;7H\x1b7\x1b[1;1H\x1b[?1048l",
            ),
            (
                "?1048 save then DECRC",
                b"\x1b[3;7H\x1b[?1048h\x1b[1;1H\x1b8",
            ),
            (
                "SCOSC then ?1048 restore",
                b"\x1b[3;7H\x1b[s\x1b[1;1H\x1b[?1048l",
            ),
            // One slot means the second save overwrites the first, whatever spelled it.
            (
                "the second save wins",
                b"\x1b[2;3H\x1b7\x1b[4;9H\x1b[s\x1b[1;1H\x1b8",
            ),
            (
                "restore twice yields the same place",
                b"\x1b[3;7H\x1b7\x1b[1;1H\x1b8\x1b[1;1H\x1b8",
            ),
            // Restore with nothing ever saved: home on every engine, or a divergence worth naming.
            ("restore with nothing saved", b"\x1b[3;7H\x1b8"),
            ("SCORC with nothing saved", b"\x1b[3;7H\x1b[u"),
        ],
    );
}

/// The half of the slot that is **not** a coordinate, and the reason C7 cannot be verdicted on
/// position alone: DECSC saves the pen with the cursor. A probe that only compared coordinates
/// would call this row correct while the graphic rendition half was silently dropped.
///
/// Read on three engines — the shared `Attrs` from `attrs/mod.rs` needs a per-cell reader and
/// qwertty's dump is text-only, so this axis has two witnesses, not three. Stated, not assumed.
#[test]
fn c7_the_save_slot_carries_the_pen_not_only_the_position() {
    // Bold on, save, reset the pen, restore, print. If the pen came back, the cell is bold.
    let restored = three_attrs(b"\x1b[1;1H\x1b[1m\x1b7\x1b[0m\x1b8X", 0, 0);
    println!(
        "C7 pen after DECSC/DECRC: mt {:?} rio {:?} wez {:?}",
        restored.mt, restored.rio, restored.wez
    );
    assert!(
        !restored.ours_alone(),
        "both witnesses restore the pen with the cursor and we do not: {restored:?}"
    );

    // The control this needs, or "they agree" could be three engines agreeing on a plain
    // cell: without the restore the same bytes must read back *differently*.
    let not_restored = three_attrs(b"\x1b[1;1H\x1b[1m\x1b7\x1b[0mX", 0, 0);
    println!(
        "C7 pen with no restore:   mt {:?} rio {:?} wez {:?}",
        not_restored.mt, not_restored.rio, not_restored.wez
    );
    assert_ne!(
        restored.mt, not_restored.mt,
        "our own pen reads the same with and without DECRC, so this probe is measuring nothing"
    );

    // And the third thing the slot holds: origin mode. DECRC restores DECOM, so addressing
    // after a restore is relative or absolute depending on what was saved.
    report_cursor_sweep(
        "C7 origin mode in the slot",
        &[
            (
                "DECOM saved on, restored",
                b"\x1b[2;5r\x1b[?6h\x1b7\x1b[?6l\x1b8\x1b[1;1H",
            ),
            (
                "DECOM saved off, restored",
                b"\x1b[2;5r\x1b[?6l\x1b7\x1b[?6h\x1b8\x1b[1;1H",
            ),
        ],
    );
}

// ------------------------------- C10/C11/C12: the cursor's own appearance ---

/// Cursor shape in the one vocabulary all four engines can be read into. `Default` is
/// "nothing has been asked for" — DECSCUSR 0 — which three of the four model explicitly.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Shape {
    Default,
    Block,
    Underline,
    Bar,
}

/// DECSCUSR's *other* half. Three engines model three different things here, which is the
/// finding rather than an inconvenience: we carry a tri-state `Option<bool>`, rio a plain
/// `bool` that cannot say "unspecified", wezterm folds the rate into the shape enum, and
/// qwertty **does not model it at all** — its `CursorStyle` has Block/Underline/Bar/
/// BlockHollow and no rate, so `1` and `2` are one value to it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Blink {
    Unspecified,
    On,
    Off,
}

/// Cursor visibility on four engines — `?25`, read from each engine's own state rather than
/// from a DECRQM reply, so it is a second and independent witness to the one
/// `control_the_mode_reader_sees_a_flip_on_every_engine` already provides.
fn four_visible(bytes: &[u8]) -> Four<bool> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);

    let mut qw = qw_stream(SWEEP_COLS, SWEEP_ROWS);
    qw.feed(bytes);

    Four {
        mt: mine.state.cursor_visible,
        // rio keeps visibility in its mode set, not in `cursor_shape`; the `Hidden` variant
        // of that enum is computed by `Crosswords::cursor()` and never stored by `?25l`.
        rio: rio.mode().contains(rio_vt::crosswords::Mode::SHOW_CURSOR),
        wez: wez.cursor_pos().visibility == wezterm_surface::CursorVisibility::Visible,
        qw: qw
            .handler
            .terminal
            .modes
            .get(qwertty_term_vt::modes::Mode::CursorVisible),
        gh: None,
    }
}

/// Cursor shape on four engines, each folded into `Shape`.
fn four_shape(bytes: &[u8]) -> Four<Shape> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);

    let mut qw = qw_stream(SWEEP_COLS, SWEEP_ROWS);
    qw.feed(bytes);

    Four {
        mt: match mine.state.cursor_shape {
            None => Shape::Default,
            Some(mt_core::term::CursorShape::Block) => Shape::Block,
            Some(mt_core::term::CursorShape::Underline) => Shape::Underline,
            Some(mt_core::term::CursorShape::Bar) => Shape::Bar,
        },
        rio: match rio.cursor_shape {
            CursorShape::Block => Shape::Block,
            CursorShape::Underline => Shape::Underline,
            CursorShape::Beam => Shape::Bar,
            // Not reachable through DECSCUSR — rio spells "hidden" in its mode set — but the
            // enum admits it, so it is mapped rather than left to panic.
            CursorShape::Hidden => Shape::Default,
        },
        wez: match wez.cursor_pos().shape {
            wezterm_surface::CursorShape::Default => Shape::Default,
            wezterm_surface::CursorShape::BlinkingBlock
            | wezterm_surface::CursorShape::SteadyBlock => Shape::Block,
            wezterm_surface::CursorShape::BlinkingUnderline
            | wezterm_surface::CursorShape::SteadyUnderline => Shape::Underline,
            wezterm_surface::CursorShape::BlinkingBar | wezterm_surface::CursorShape::SteadyBar => {
                Shape::Bar
            }
        },
        qw: match qw.handler.terminal.screen().cursor.cursor_style {
            qwertty_term_vt::screen::cursor::CursorStyle::Block
            | qwertty_term_vt::screen::cursor::CursorStyle::BlockHollow => Shape::Block,
            qwertty_term_vt::screen::cursor::CursorStyle::Underline => Shape::Underline,
            qwertty_term_vt::screen::cursor::CursorStyle::Bar => Shape::Bar,
        },
        gh: None,
    }
}

/// The blink half, on the **three** engines that model it. qwertty is absent by construction,
/// not by omission — see `Blink`.
fn three_blink(bytes: &[u8]) -> Three<Blink> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);

    Three {
        mt: match mine.state.cursor_blink {
            None => Blink::Unspecified,
            Some(true) => Blink::On,
            Some(false) => Blink::Off,
        },
        rio: if rio.blinking_cursor {
            Blink::On
        } else {
            Blink::Off
        },
        wez: match wez.cursor_pos().shape {
            wezterm_surface::CursorShape::Default => Blink::Unspecified,
            wezterm_surface::CursorShape::BlinkingBlock
            | wezterm_surface::CursorShape::BlinkingUnderline
            | wezterm_surface::CursorShape::BlinkingBar => Blink::On,
            _ => Blink::Off,
        },
        gh: None,
    }
}

/// Positive control for all three appearance readers. Each must be shown to say **both**
/// things on **every** engine it claims to read, or a row below is agreement with a constant.
#[test]
fn control_the_cursor_appearance_readers_are_not_stuck() {
    let shown = four_visible(b"\x1b[?25h");
    let hidden = four_visible(b"\x1b[?25l");
    for (name, on, off) in [
        ("mt", shown.mt, hidden.mt),
        ("rio", shown.rio, hidden.rio),
        ("wez", shown.wez, hidden.wez),
        ("qw", shown.qw, hidden.qw),
    ] {
        assert!(on, "{name}: the visibility reader does not see ?25h");
        assert!(!off, "{name}: the visibility reader does not see ?25l");
    }

    let bar = four_shape(b"\x1b[5 q");
    let underline = four_shape(b"\x1b[3 q");
    assert_eq!(
        bar.mt,
        Shape::Bar,
        "our shape reader does not see DECSCUSR 5"
    );
    for (name, a, b) in [
        ("mt", bar.mt, underline.mt),
        ("rio", bar.rio, underline.rio),
        ("wez", bar.wez, underline.wez),
        ("qw", bar.qw, underline.qw),
    ] {
        assert_ne!(a, b, "{name}: the shape reader answers a constant");
    }

    let blinking = three_blink(b"\x1b[1 q");
    let steady = three_blink(b"\x1b[2 q");
    for (name, a, b) in [
        ("mt", blinking.mt, steady.mt),
        ("rio", blinking.rio, steady.rio),
        ("wez", blinking.wez, steady.wez),
    ] {
        assert_ne!(
            a, b,
            "{name}: the blink reader answers a constant across DECSCUSR 1 and 2"
        );
    }
}

/// **C10 — cursor visibility `?25`.** Read twice over, by two independent routes: each
/// engine's own state, and the DECRQM reply. The matrix's note claims both
/// (*"Mode bit + DECRQM readback"*), and the two can disagree — a mode that is set but
/// reported unset is a bug a state-only probe cannot see.
#[test]
fn c10_cursor_visibility_agrees_by_state_and_by_decrqm() {
    for (name, bytes, want) in [
        ("default", b"".as_slice(), true),
        ("?25l", b"\x1b[?25l", false),
        ("?25l then ?25h", b"\x1b[?25l\x1b[?25h", true),
        ("?25h twice", b"\x1b[?25h\x1b[?25h", true),
        ("?25l twice", b"\x1b[?25l\x1b[?25l", false),
    ] {
        let four = four_visible(bytes);
        println!(
            "C10 {name}: mt {} rio {} wez {} qw {}",
            four.mt, four.rio, four.wez, four.qw
        );
        assert!(
            !four.ours_alone(),
            "C10 {name}: three witnesses agree against us: {four:?}"
        );
        assert_eq!(
            four.mt, want,
            "C10 {name}: our own visibility is not what the row claims"
        );
    }

    // The protocol route. `?25` is the mode the existing mode-reader control already flips,
    // so this asserts the two routes give the same answer rather than re-establishing one.
    for (name, bytes, want) in [
        ("?25l", b"\x1b[?25l".as_slice(), ModeAnswer::Reset),
        ("?25h", b"\x1b[?25h", ModeAnswer::Set),
    ] {
        let answers = mode_answers(bytes, 25, true);
        assert_eq!(
            answers.mt, want,
            "C10 {name}: our DECRQM readback contradicts our state"
        );
        assert!(
            !answers.ours_alone(),
            "C10 {name}: both witnesses report a different DECRQM state than we do: {answers:?}"
        );
    }
}

/// **C11 DECSCUSR shape and C12 `?12` blink** — one test, because the engines do not agree on
/// where the boundary between the two rows lies, and separating them would hide that.
///
/// The matrix says C11 is *"Six shapes; `0` yields `None` = user default"* and C12 a
/// *"Tri-state `Option<bool>`"*. Measured, the four engines model this three different ways:
/// we keep shape and rate apart and can say "unspecified" for both, rio keeps them apart but
/// its rate is a plain `bool`, wezterm folds the rate into the shape, and qwertty does not
/// model the rate at all.
#[test]
fn c11_c12_cursor_shape_and_blink_are_modelled_three_different_ways() {
    for (name, bytes) in [
        ("DECSCUSR 0 (user default)", b"\x1b[0 q".as_slice()),
        ("DECSCUSR default (no param)", b"\x1b[ q"),
        ("DECSCUSR 1 blinking block", b"\x1b[1 q"),
        ("DECSCUSR 2 steady block", b"\x1b[2 q"),
        ("DECSCUSR 3 blinking underline", b"\x1b[3 q"),
        ("DECSCUSR 4 steady underline", b"\x1b[4 q"),
        ("DECSCUSR 5 blinking bar", b"\x1b[5 q"),
        ("DECSCUSR 6 steady bar", b"\x1b[6 q"),
        ("DECSCUSR 7 (out of range)", b"\x1b[7 q"),
    ] {
        let shape = four_shape(bytes);
        let blink = three_blink(bytes);
        println!(
            "C11/C12 {name}: shape mt {:?} rio {:?} wez {:?} qw {:?} | blink mt {:?} rio {:?} wez {:?}",
            shape.mt, shape.rio, shape.wez, shape.qw, blink.mt, blink.rio, blink.wez
        );
        assert!(
            !shape.ours_alone(),
            "C11 {name}: three witnesses agree on a shape and we differ: {shape:?}"
        );
    }

    // C12's own sequence is a *mode*, not a DECSCUSR parameter, and it has **exactly one
    // witness**: wezterm does not model `?12` at all — it reads `Unspecified` whatever the
    // mode does, because its only blink state is the one folded into `CursorShape`.
    //
    // That makes `Three::ours_alone` structurally blind here, and this is not a deduction:
    // injecting `12 => {}` over `term.rs`'s `12 => t.cursor_blink = Some(set)` left the whole
    // file **green — 104 passed, 0 failed** — while our `?12` setter did nothing at all. The
    // rule requires `rio == wez`, and wezterm is pinned at `Unspecified`, so no conviction can
    // ever form. METHOD §6, in the shape a positive control does not catch: the reader was
    // not stuck, the *comparison* was.
    //
    // So the `?12` half is compared **against rio by name**, with the one-witness limitation
    // stated, exactly as G7 and G11 are "wez only" in §3.1.
    for (name, bytes, want) in [
        ("?12h", b"\x1b[?12h".as_slice(), Blink::On),
        ("?12l", b"\x1b[?12l", Blink::Off),
        ("?12h after DECSCUSR 2", b"\x1b[2 q\x1b[?12h", Blink::On),
    ] {
        let blink = three_blink(bytes);
        println!(
            "C12 {name}: mt {:?} rio {:?} wez {:?} (one witness — wez cannot see ?12)",
            blink.mt, blink.rio, blink.wez
        );
        assert_eq!(
            blink.mt, want,
            "C12 {name}: our own blink state did not follow the mode"
        );
        assert_eq!(
            blink.mt, blink.rio,
            "C12 {name}: our only witness for `?12` disagrees with us: {blink:?}"
        );
    }

    // The half that *does* have two witnesses: a later DECSCUSR overrides an earlier `?12`.
    let overridden = three_blink(b"\x1b[?12h\x1b[2 q");
    println!(
        "C12 DECSCUSR 2 after ?12h: mt {:?} rio {:?} wez {:?}",
        overridden.mt, overridden.rio, overridden.wez
    );
    assert!(
        overridden.unanimous() && overridden.mt == Blink::Off,
        "all three engines let a later DECSCUSR win over an earlier `?12`: {overridden:?}"
    );

    // And the default, recorded rather than asserted as agreement: rio's plain `bool` cannot
    // say "nothing has been asked for", so `mt Unspecified` against `rio Off` is a modelling
    // difference and not a divergence.
    let dflt = three_blink(b"");
    println!(
        "C12 default (modelling difference, not a divergence): mt {:?} rio {:?} wez {:?}",
        dflt.mt, dflt.rio, dflt.wez
    );
    assert_eq!(
        dflt.mt,
        Blink::Unspecified,
        "our tri-state no longer starts unspecified"
    );
}

// ------------------------------------------------ C13: the deferred wrap ---

/// **C13 — deferred (pending) wrap as a distinct state.** The matrix names the cancellation
/// set: *"`wrap_pending`; cancelled by C0, CR, tabs, absolute moves"*. That is a claim about
/// **nine different sequences**, and the only way to see it from outside is to fill a row to
/// its last column, apply one of them, print a character and ask where the character landed.
///
/// The neighbour this shares an edge with is **E11**, and R3-01 is three weeks old at most:
/// `HT` at the deferred column used to destroy the pending character. `d1_ht_at_the_deferred_wrap_column`
/// guards the HT case; this covers the rest of the set, on the same axis, so a future change
/// to `wrap_pending` cannot pass by only satisfying HT.
#[test]
fn c13_the_deferred_wrap_cancellation_set() {
    // 20 columns of `x` puts the cursor in the deferred state on every engine — established
    // by `control_the_four_cursor_reader_sees_agreement_a_move_and_a_split`, which measured
    // all four at (19, 0).
    let fill: Vec<u8> = [b"\x1b[1;1H".as_slice(), &b"x".repeat(SWEEP_COLS as usize)].concat();
    let case = |seq: &[u8]| -> Vec<u8> { [fill.as_slice(), seq, b"Z"].concat() };

    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("nothing — the wrap happens", case(b"")),
        ("CR cancels", case(b"\r")),
        // BS is deliberately not here — it is the second of this session's two three-witness
        // convictions and has its own test below.
        ("HT cancels (R3-01's row)", case(b"\t")),
        ("LF", case(b"\n")),
        ("CUP is an absolute move", case(b"\x1b[1;20H")),
        ("CHA is an absolute move", case(b"\x1b[20G")),
        ("VPA is an absolute move", case(b"\x1b[1d")),
        ("CUF is a relative move", case(b"\x1b[C")),
        ("CUB is a relative move", case(b"\x1b[D")),
        ("SGR does not cancel", case(b"\x1b[1m")),
        ("EL right (E11's edge)", case(b"\x1b[K")),
        ("ECH does not move the cursor", case(b"\x1b[X")),
        ("RI", case(b"\x1bM")),
    ];

    let mut ours_alone = Vec::new();
    for (name, bytes) in &cases {
        let cursor = Four {
            mt: our_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
            rio: rio_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
            wez: wez_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
            qw: qw_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
            gh: None,
        };
        let grid = four_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "C13 {name}: where Z landed — mt {:?} rio {:?} wez {:?} qw {:?}\n     rows mt {:?} rio {:?} wez {:?} qw {:?}",
            cursor.mt,
            cursor.rio,
            cursor.wez,
            cursor.qw,
            grid.mt[0],
            grid.rio[0],
            grid.wez[0],
            grid.qw[0]
        );
        // The grid is the axis that carries the claim: a cancelled deferred wrap means `Z`
        // overwrote the last column, an honoured one means it opened row two. The cursor is
        // printed alongside because wezterm's column can read `20`, which is a
        // representation difference rather than a different landing place.
        if grid.ours_alone() {
            ours_alone.push(format!(
                "C13 {name}\n      mt  {:?}\n      all {:?}",
                grid.mt, grid.rio
            ));
        } else if grid.witnesses_split() {
            println!(
                "C13 {name}: WITNESSES SPLIT\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
                grid.rio, grid.wez, grid.qw
            );
        }
    }
    assert!(
        ours_alone.is_empty(),
        "C13: three independent witnesses agree against us in {} case(s):\n    {}",
        ours_alone.len(),
        ours_alone.join("\n    ")
    );
}

/// **C13 — `BS` at the deferred-wrap column clears the flag *and* steps back, as all three
/// witnesses do.**
///
/// Fill a 20-column row, then `BS`, then print `Z`. rio, wezterm, qwertty and now `mt-core`
/// all put `Z` in **column 18**.
///
/// **DEFECT R4b-02, fixed 2026-08-17 (session R3d).** Until the fix `term.rs`'s two branches
/// were exclusive — `if t.wrap_pending { t.wrap_pending = false; } else if t.col > 0 { t.col
/// -= 1; }` — so a backspace that found the flag set never moved, and `mt` put `Z` in **column
/// 19**, overwriting the character the backspace was almost certainly aimed at correcting.
/// This test asserted that measured state deliberately, Pass 2's convention; `mt` is now
/// asserted in the same loop as the three witnesses. xterm's `CursorBack` does both, which is
/// what all three implement. `term.rs`'s own `backspace_over_a_pending_wrap_stays_on_the_row`
/// was inverted in the same change (`"abcdX"` → `"abcXe"`); the property its *name* guards —
/// a backspace does not wrap to the previous row — was never what changed.
/// This test was named `c13_backspace_at_the_deferred_wrap_column_does_not_step_back` while it
/// witnessed the defect; the name is kept here so a grep from `BACKLOG-CLOSED.md` finds it.
#[test]
fn c13_backspace_at_the_deferred_wrap_column_steps_back() {
    let bytes: Vec<u8> = [
        b"\x1b[1;1H".as_slice(),
        &b"x".repeat(SWEEP_COLS as usize),
        b"\x08",
        b"Z",
    ]
    .concat();
    let grid = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!(
        "C13 BS at the deferred-wrap column —\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
        grid.mt[0], grid.rio[0], grid.wez[0], grid.qw[0]
    );

    for (name, row) in [
        ("mt", &grid.mt[0]),
        ("rio", &grid.rio[0]),
        ("wez", &grid.wez[0]),
        ("qw", &grid.qw[0]),
    ] {
        assert_eq!(
            row, "xxxxxxxxxxxxxxxxxxZx",
            "{name} did not step back over a deferred wrap; on mt that is R4b-02 regressing, \
             on a witness it is the three-witness consensus this row rests on changing"
        );
    }
    assert!(
        grid.unanimous(),
        "the four engines no longer agree on a case R4b-02 made unanimous: {grid:?}"
    );

    // One column short of the last is the control that keeps this specific: with no deferred
    // wrap armed, our backspace steps back like everyone's, so the divergence is the flag's
    // and not the backspace's.
    let ordinary: Vec<u8> = [
        b"\x1b[1;1H".as_slice(),
        &b"x".repeat(SWEEP_COLS as usize - 1),
        b"\x08",
        b"Z",
    ]
    .concat();
    let plain = four_rows(&ordinary, SWEEP_COLS, SWEEP_ROWS);
    println!(
        "C13 BS one column short —\n    mt  {:?}\n    all {:?}",
        plain.mt[0], plain.rio[0]
    );
    assert!(
        plain.unanimous(),
        "a backspace with no deferred wrap armed already disagrees, so the case above is not \
         about the flag at all: {plain:?}"
    );
}

// ------------------------------------------------------- F4: autowrap ---

/// **F4 — DECAWM `?7`.** The matrix's note carries a second claim beyond the mode itself:
/// *"wide chars refuse to straddle when off"*, which is the case R2x-05 already showed the
/// witnesses split on at the **last column**, so it is measured here rather than assumed.
#[test]
fn f4_autowrap_off_pins_the_last_column() {
    let fill = |n: usize| -> Vec<u8> { [b"\x1b[1;1H".as_slice(), &b"x".repeat(n)].concat() };

    for (name, bytes) in [
        (
            "?7l then overflow",
            [b"\x1b[?7l".as_slice(), &fill(SWEEP_COLS as usize + 4)].concat(),
        ),
        (
            "?7h then overflow",
            [b"\x1b[?7h".as_slice(), &fill(SWEEP_COLS as usize + 4)].concat(),
        ),
        (
            "?7l then ?7h mid-row",
            [
                b"\x1b[?7l".as_slice(),
                &fill(SWEEP_COLS as usize),
                b"\x1b[?7hZ",
            ]
            .concat(),
        ),
        (
            "?7h then ?7l mid-row",
            [
                b"\x1b[?7h".as_slice(),
                &fill(SWEEP_COLS as usize),
                b"\x1b[?7lZ",
            ]
            .concat(),
        ),
        (
            "?7l with a wide char at the last column",
            [
                b"\x1b[?7l".as_slice(),
                &fill(SWEEP_COLS as usize - 1),
                "宽".as_bytes(),
            ]
            .concat(),
        ),
        (
            "?7h with a wide char at the last column",
            [
                b"\x1b[?7h".as_slice(),
                &fill(SWEEP_COLS as usize - 1),
                "宽".as_bytes(),
            ]
            .concat(),
        ),
    ] {
        let grid = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "F4 {name}:\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
            grid.mt[0], grid.rio[0], grid.wez[0], grid.qw[0]
        );
        assert!(
            !grid.ours_alone(),
            "F4 {name}: three witnesses agree against us: {grid:?}"
        );
        if grid.witnesses_split() {
            println!("F4 {name}: WITNESSES SPLIT — no consensus to be wrong about");
        }
    }

    // The DECRQM half — `?7` is a mode, and a mode that is set but misreported is a defect a
    // grid probe cannot see.
    for (name, bytes, want) in [
        ("?7l", b"\x1b[?7l".as_slice(), ModeAnswer::Reset),
        ("?7h", b"\x1b[?7h", ModeAnswer::Set),
    ] {
        let answers = mode_answers(bytes, 7, true);
        println!(
            "F4 {name} DECRQM: mt {:?} rio {:?} wez {:?}",
            answers.mt, answers.rio, answers.wez
        );
        assert_eq!(
            answers.mt, want,
            "F4 {name}: our DECRQM readback contradicts the mode we set"
        );
        assert!(
            !answers.ours_alone(),
            "F4 {name}: both witnesses disagree with our readback: {answers:?}"
        );
    }
}

// ------------------------------- F7/F8/F9/F12: what is behind the viewport ---
// **These four rows have two witnesses, not three, and the difference is load-bearing.**
// qwertty is read through `dump_string`, which is text and cannot express either a per-row
// wrap flag or the history/screen boundary — `search_symbols` over `crates/mt-oracle/tests`
// finds no `qw_history` and no `qw_wraps`, in this file or in `oracle.rs`. So `Three` is the
// container here and `Three::ours_alone` the rule, which REMEDIATION §1.9 warns can be
// satisfied by two witnesses arriving at one answer along unrelated routes. Any conviction
// below therefore has to say *why* rio and wezterm agree before it is filed as ours.
//
// The readers are ported from `oracle.rs` — `our_history`/`rio_history`/`wez_history` and
// `our_wraps`/`rio_wraps`/`wez_wraps`, whose anchors the block for this session gave as
// `:1659/:1691/:1721` and `:1998/:2010/:2029` and which are actually at `:1736/:1768/:1798`
// and `:2075/:2087/:2106`. A separate test binary cannot import them (the same reason the
// harness block at the top of this file is a copy), so they are reproduced with their
// behaviour unchanged and their one deliberate narrowing intact: history is read one `char`
// per column, so combining marks in scrollback are outside what this axis can say.

/// Lines that have left the viewport, oldest first, one string per column.
fn our_history_of(term: &Term, cols: u16) -> Vec<Vec<String>> {
    let range = term.line_range();
    let history_end = range.end.saturating_sub(u64::from(term.rows()));
    let mut chars = Vec::with_capacity(cols as usize);
    let mut out = Vec::new();
    for number in range.start..history_end {
        let line = term
            .absolute_line(number)
            .expect("absolute_line answers over exactly the domain line_range names");
        chars.clear();
        line.write_chars(0, cols, &mut chars);
        out.push(
            chars
                .iter()
                .map(|&c| {
                    if c == '\0' {
                        " ".to_string()
                    } else {
                        c.to_string()
                    }
                })
                .collect(),
        );
    }
    out
}

fn rio_history_of(term: &Crosswords<VoidListener>, cols: u16) -> Vec<Vec<String>> {
    let history = term.grid.history_size();
    (1..=history)
        .rev()
        .map(|back| {
            let row = -(back as i32);
            (0..cols)
                .map(|col| rio_cell(term, col as usize, row))
                .collect()
        })
        .collect()
}

fn wez_history_of(term: &mut Terminal, cols: u16) -> Vec<Vec<String>> {
    let screen = term.screen_mut();
    // `get_cell` clamps a negative row to zero, so it cannot reach past the viewport at all;
    // history is read by physical index instead, `0` being the oldest line still held.
    let count = screen
        .scrollback_rows()
        .saturating_sub(screen.physical_rows);
    (0..count)
        .map(|phys| {
            let line = screen.line_mut(phys);
            (0..cols)
                .map(|col| match line.get_cell(col as usize) {
                    Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                    _ => " ".to_string(),
                })
                .collect()
        })
        .collect()
}

/// History on the three engines that model it, at a caller-chosen scrollback limit — the
/// parameter exists for F8's control, which cannot be written against a constant.
fn three_history_at(bytes: &[u8], limit: usize) -> Three<Vec<Vec<String>>> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.state.screen.set_scrollback_limit(limit);
    mine.advance(bytes, 0);

    let mut rio = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        limit,
    );
    Processor::default().advance(&mut rio, bytes);

    let mut wez = Terminal::new(
        TerminalSize {
            rows: SWEEP_ROWS as usize,
            cols: SWEEP_COLS as usize,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        },
        Arc::new(LimitedConfig(limit)),
        "metalterm-oracle",
        "0",
        Box::new(Vec::new()),
    );
    wez.advance_bytes(bytes);

    Three {
        mt: our_history_of(&mine, SWEEP_COLS),
        rio: rio_history_of(&rio, SWEEP_COLS),
        wez: wez_history_of(&mut wez, SWEEP_COLS),
        gh: None,
    }
}

fn three_history(bytes: &[u8]) -> Three<Vec<Vec<String>>> {
    three_history_at(bytes, DEFAULT_SCROLLBACK_LIMIT)
}

/// A wezterm configuration whose scrollback is a **parameter**. `OracleConfig` answers
/// `DEFAULT_SCROLLBACK_LIMIT`, which is *our own constant*: a probe that fed overflow to three
/// engines configured from one number and reported agreement would be measuring the number,
/// not the eviction. F8's control needs to move it.
#[derive(Debug)]
struct LimitedConfig(usize);

impl TerminalConfiguration for LimitedConfig {
    fn scrollback_size(&self) -> usize {
        self.0
    }
    fn color_palette(&self) -> wezterm_term::color::ColorPalette {
        wezterm_term::color::ColorPalette::default()
    }
}

/// Per-line wrap flags — history first, oldest of it first, then the live rows. One `bool`
/// per line, in the order the buffer holds them.
fn three_wraps(bytes: &[u8]) -> Three<Vec<bool>> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mt = mine
        .line_range()
        .map(|number| {
            mine.absolute_line(number)
                .expect("absolute_line answers over exactly the domain line_range names")
                .wrapped()
        })
        .collect();

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let history = rio.grid.history_size() as i32;
    // rio's flag is `WRAPLINE` on the row's **last cell**, kept there deliberately so it
    // survives a clear-to-end-of-line; wezterm's is the `wrapped` attribute of the last cell
    // the line actually holds; ours is a flag on the line itself.
    let rio_flags = (-history..i32::from(SWEEP_ROWS))
        .map(|row| rio.grid[Line(row)][Column(SWEEP_COLS as usize - 1)].wrapline())
        .collect();

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let screen = wez.screen_mut();
    let wez_flags = (0..screen.scrollback_rows())
        .map(|phys| screen.line_mut(phys).last_cell_was_wrapped())
        .collect();

    Three {
        mt,
        rio: rio_flags,
        wez: wez_flags,
        gh: gh_wraps(bytes, SWEEP_COLS, SWEEP_ROWS),
    }
}

/// Twelve numbered lines on a six-row screen: six leave the viewport, and every one of them
/// is distinguishable from every other, so "history holds the wrong lines" and "history holds
/// them in the wrong order" are different failures rather than one blur.
const LADDER: &[u8] =
    b"L01\r\nL02\r\nL03\r\nL04\r\nL05\r\nL06\r\nL07\r\nL08\r\nL09\r\nL10\r\nL11\r\nL12";

fn text_of(rows: &[Vec<String>]) -> Vec<String> {
    rows.iter()
        .map(|r| r.concat().trim_end().to_string())
        .collect()
}

/// Positive control for the history reader — the `0 vs 0` failure METHOD §6 names, which on
/// this axis would be three engines agreeing that scrollback is empty.
#[test]
fn control_the_history_reader_sees_lines_leave_the_viewport() {
    let none = three_history(b"L01\r\nL02");
    for (name, rows) in [("mt", &none.mt), ("rio", &none.rio), ("wez", &none.wez)] {
        assert!(
            rows.is_empty(),
            "{name}: history is not empty on a screen nothing has left: {rows:?}"
        );
    }

    let some = three_history(LADDER);
    for (name, rows) in [("mt", &some.mt), ("rio", &some.rio), ("wez", &some.wez)] {
        assert!(
            !rows.is_empty(),
            "{name}: nothing reached history after twelve lines on six rows"
        );
        assert_eq!(
            text_of(rows)[0],
            "L01",
            "{name}: the oldest line in history is not the first line written — the reader is \
             either ordered backwards or reading the wrong region: {:?}",
            text_of(rows)
        );
    }
}

/// Positive control for the wrap reader: it must be able to say **both** `true` and `false`,
/// on every engine, for lines in the same buffer.
#[test]
fn control_the_wrap_reader_can_say_wrapped_and_not() {
    // One line long enough to wrap, then one that is not.
    let bytes: Vec<u8> = [&b"w".repeat(SWEEP_COLS as usize + 4)[..], b"\r\nshort"].concat();
    let three = three_wraps(&bytes);
    for (name, flags) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
        assert!(
            flags.iter().any(|&f| f),
            "{name}: the wrap reader never says true: {flags:?}"
        );
        assert!(
            flags.iter().any(|&f| !f),
            "{name}: the wrap reader never says false: {flags:?}"
        );
    }
    println!(
        "control wrap flags: mt {:?} rio {:?} wez {:?} gh {:?}",
        three.mt, three.rio, three.wez, three.gh
    );
}

/// **F7 — scrollback history.** What scrolled off is reached by a different code path from
/// the live grid: a line is written on screen and *moved* into history afterwards, so a
/// divergence in the move is invisible to every viewport comparison however green it is.
#[test]
fn f7_what_scrolled_off_is_the_same_on_three_engines() {
    for (name, bytes) in [
        ("a plain ladder", LADDER.to_vec()),
        (
            "a ladder inside a scroll region",
            [b"\x1b[2;5r".as_slice(), LADDER].concat(),
        ),
        (
            "SU pushes rows into history",
            [LADDER, b"\x1b[10S"].concat(),
        ),
        (
            "a wrapped line crossing the boundary",
            [&b"w".repeat(SWEEP_COLS as usize * 3)[..], b"\r\n", LADDER].concat(),
        ),
        (
            "erase in display does not rewrite history",
            [LADDER, b"\x1b[2J"].concat(),
        ),
    ] {
        let three = three_history(&bytes);
        println!(
            "F7 {name}: mt {:?}\n        rio {:?}\n        wez {:?}",
            text_of(&three.mt),
            text_of(&three.rio),
            text_of(&three.wez)
        );
        if three.ours_alone() {
            panic!(
                "F7 {name}: both witnesses agree on history and we differ.\n  mt  {:?}\n  both {:?}",
                text_of(&three.mt),
                text_of(&three.rio)
            );
        }
        if three.witnesses_split() {
            println!("F7 {name}: WITNESSES SPLIT — no consensus to be wrong about");
        }
    }
}

/// **F8 — the scrollback limit.** The row the frozen matrix backs with nothing but the name
/// of our own constant (`DEFAULT_SCROLLBACK_LIMIT`), and the one place in this block where a
/// naive probe measures itself: all three engines are *configured by this harness*, and until
/// this session all three were configured from that same constant. Feeding overflow to three
/// engines told to hold N lines and reporting "they all hold N" is not evidence about
/// eviction.
///
/// So the limit is a parameter here, the control below moves it, and what is compared is
/// **which** lines survive — the newest N — not how many.
#[test]
fn f8_the_scrollback_limit_evicts_the_oldest_lines_first() {
    for limit in [2usize, 4, 6] {
        let three = three_history_at(LADDER, limit);
        let seen = (text_of(&three.mt), text_of(&three.rio), text_of(&three.wez));
        println!(
            "F8 limit {limit}: mt {:?} rio {:?} wez {:?}",
            seen.0, seen.1, seen.2
        );

        assert!(
            three.mt.len() <= limit,
            "our history holds {} lines at a limit of {limit}",
            three.mt.len()
        );
        // Six lines leave a six-row screen after twelve are written, so at limits below six
        // the oldest must have been evicted and the survivors must be the newest ones.
        let ours = seen.0.clone();
        assert_eq!(
            ours.len(),
            limit.min(6),
            "our history length at limit {limit} is not what eviction predicts: {ours:?}"
        );
        let expected: Vec<String> = (0..limit.min(6))
            .map(|i| format!("L{:02}", 6 - limit.min(6) + i + 1))
            .collect();
        assert_eq!(ours, expected, "we did not keep the newest {limit} lines");

        if three.ours_alone() {
            panic!("F8 limit {limit}: both witnesses agree and we differ: {seen:?}");
        }
    }
}

/// F8's positive control, and the one this row could not do without: the limit must be a
/// **knob the reader can see turning** on every engine. Two different limits that read back
/// identically would mean the harness is measuring its own constant.
#[test]
fn control_the_scrollback_limit_is_a_knob_and_not_a_constant() {
    let tight = three_history_at(LADDER, 2);
    let loose = three_history_at(LADDER, 6);
    for (name, a, b) in [
        ("mt", &tight.mt, &loose.mt),
        ("rio", &tight.rio, &loose.rio),
        ("wez", &tight.wez, &loose.wez),
    ] {
        assert_ne!(
            a.len(),
            b.len(),
            "{name}: history is the same length at limits 2 and 6, so the limit this probe \
             sets is not the limit the engine uses — every F8 reading is of the harness"
        );
    }
    println!(
        "control limits 2 vs 6: mt {} vs {} · rio {} vs {} · wez {} vs {}",
        tight.mt.len(),
        loose.mt.len(),
        tight.rio.len(),
        loose.rio.len(),
        tight.wez.len(),
        loose.wez.len()
    );
}

/// **F9 — viewport scroll and absolute line addressing.** The comparable core of a row whose
/// name is half a renderer concern: the buffer's **total extent** and the mapping from an
/// absolute position to a line. Ours is `line_range()` + `absolute_line()`, rio's is
/// `history_size()` + negative `Line` indices, wezterm's is `scrollback_rows()` + physical
/// indices; the three spell it differently and must agree about what is in the buffer and in
/// what order.
#[test]
fn f9_the_buffer_extent_and_ordering_agree_across_engines() {
    for (name, bytes) in [
        ("twelve lines on six rows", LADDER.to_vec()),
        (
            "a scroll region feeding history",
            [b"\x1b[1;3r".as_slice(), LADDER].concat(),
        ),
        ("SU beyond the screen", [LADDER, b"\x1b[99S"].concat()),
        ("RIS empties the viewport", [LADDER, b"\x1bc"].concat()),
    ] {
        let three = three_history(&bytes);
        let lens = (three.mt.len(), three.rio.len(), three.wez.len());
        println!(
            "F9 {name}: history extent mt {} rio {} wez {}",
            lens.0, lens.1, lens.2
        );

        // Extent first — a reader that agrees on contents but not on how much there is has
        // not agreed about the buffer.
        if lens.1 == lens.2 && lens.0 != lens.1 {
            println!(
                "F9 {name}: EXTENT DIVERGES — mt {} against both witnesses at {}\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
                lens.0,
                lens.1,
                text_of(&three.mt),
                text_of(&three.rio),
                text_of(&three.wez)
            );
        }
        // Then ordering, over the overlap the three do share.
        let n = lens.0.min(lens.1).min(lens.2);
        let (mt, rio, wez) = (text_of(&three.mt), text_of(&three.rio), text_of(&three.wez));
        let window = Three {
            mt: mt[mt.len() - n..].to_vec(),
            rio: rio[rio.len() - n..].to_vec(),
            wez: wez[wez.len() - n..].to_vec(),
            gh: None,
        };
        assert!(
            !window.ours_alone(),
            "F9 {name}: over the newest {n} lines both witnesses agree and we differ: {window:?}"
        );
    }
}

/// **F12 — the per-row wrap flag, and the first independent look at code that is three days
/// old.** R3c closed `R2x-02` and `R2x-06` by deriving the flag from the row's last column
/// instead of maintaining it by hand. Nothing outside R3c's own tests has looked at that
/// representation since.
///
/// The axis matters beyond its size: two engines can hold identical characters and still
/// disagree about where a logical line begins, and when they do a resize rewraps the wrong
/// lines together, a copy puts a newline mid-sentence, and a search for a phrase straddling a
/// wrap finds nothing.
#[test]
fn f12_the_per_row_wrap_flag_after_r3cs_representation_change() {
    let wide = "宽".as_bytes();
    let mut divergent = Vec::new();
    for (name, bytes) in [
        ("one wrapped line", b"w".repeat(SWEEP_COLS as usize + 4)),
        ("exactly one full row", b"w".repeat(SWEEP_COLS as usize)),
        (
            "a full row then an explicit newline",
            [&b"w".repeat(SWEEP_COLS as usize)[..], b"\r\n"].concat(),
        ),
        (
            "three rows of one logical line",
            b"w".repeat(SWEEP_COLS as usize * 3),
        ),
        (
            "a wrapped line pushed into history",
            [&b"w".repeat(SWEEP_COLS as usize * 2)[..], b"\r\n", LADDER].concat(),
        ),
        // The case R3c's change is *about*: the flag now comes from the last column, so
        // erasing or overwriting that column is where a derived flag and a maintained one
        // part company.
        (
            "the last column erased after wrapping",
            [
                &b"w".repeat(SWEEP_COLS as usize + 2)[..],
                b"\x1b[1;20H\x1b[X",
            ]
            .concat(),
        ),
        (
            "the last column overwritten after wrapping",
            [&b"w".repeat(SWEEP_COLS as usize + 2)[..], b"\x1b[1;20H "].concat(),
        ),
        (
            "EL to end of line on the wrapped row",
            [
                &b"w".repeat(SWEEP_COLS as usize + 2)[..],
                b"\x1b[1;10H\x1b[K",
            ]
            .concat(),
        ),
        (
            "a wide char wrapping the row",
            [&b"w".repeat(SWEEP_COLS as usize - 1)[..], wide].concat(),
        ),
        (
            "autowrap off, no flag",
            [
                b"\x1b[?7l".as_slice(),
                &b"w".repeat(SWEEP_COLS as usize + 4),
            ]
            .concat(),
        ),
    ] {
        let three = three_wraps(&bytes);
        println!(
            "F12 {name}:\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    gh  {:?}",
            three.mt, three.rio, three.wez, three.gh
        );
        // **Back to one characterised case — `R3e-02`, the owner's direction.** `R4b-03` had
        // put three here: the overwrite, and the two erases that joined it while our erase
        // path preserved the flag. The erase path drops it again (rio, wezterm and libghostty
        // are 3 of 3), so those two cases agree with the witnesses now and excusing them would
        // be a filter over nothing — and a filter is never free (REMEDIATION §1.9): every one
        // of them widens the false-consensus blind spot. What is left is the print axis, where
        // a flag kept on the row survives a write to the last column and a flag kept on the
        // cell — rio's `Square`, wezterm's last cell — cannot. What is *not* excused is the
        // other direction, a case where both witnesses keep a flag we lost, which is what this
        // sweep exists to catch and what it still catches.
        const CHARACTERISED: [&str; 1] = ["the last column overwritten after wrapping"];
        if three.ours_alone() && !CHARACTERISED.contains(&name) {
            divergent.push(format!(
                "F12 {name}\n      mt   {:?}\n      both {:?}",
                three.mt, three.rio
            ));
        }
        if three.witnesses_split() {
            println!("F12 {name}: WITNESSES SPLIT — no consensus to be wrong about");
        }
    }
    assert!(
        divergent.is_empty(),
        "F12: both witnesses agree against us in {} case(s) beyond the one already \
         characterised below:\n    {}",
        divergent.len(),
        divergent.join("\n    ")
    );
}

/// **F12's one divergence, and the mechanism question REMEDIATION §1.9 demands before it can
/// be called a defect of ours.**
///
/// Wrap a row, then **print a space over its last column**. rio and wezterm drop the row's
/// continuation flag; we keep it. The neighbouring case — *erasing* that column with `ECH` —
/// is unanimous: all three drop it.
///
/// **Why do the two witnesses agree? One mechanism, not two.** Both store the continuation
/// *in the last cell* — rio as `WRAPLINE` on the row's final `Square`, wezterm as the
/// `wrapped` attribute of the last cell the line holds — so **any** write to that cell
/// destroys the flag as a side effect, whether the write meant to say anything about wrapping
/// or not. They do not agree because they independently decided that overwriting a column
/// ends a logical line; they agree because they made the same storage choice. That is a
/// shared representation artifact, and §1.9 exists precisely so this is written down rather
/// than filed as two votes.
///
/// **We are still the minority**, so §1.9's narrow escape hatch — "only when we hold the
/// majority reading" — does not apply and this is not dismissed as a coincidence. `mt-core`
/// keeps the continuation in a side table (`wrap_col`, `screen.rs:1077-1088`) which an
/// *erase* clears by range (`:2317-2324`, R3c's own change, and the comment there says the
/// range rule was chosen because "their flag is a cell, and an erase that reaches that cell
/// replaces it") but which an ordinary print does not touch.
///
/// **Decided twice, and the second decision is the one below — `R3e-02`, 2026-08-18.** On the
/// *print* axis D-10 stands: the owner's rule is the majority of the oracles that can witness
/// the axis, and `ADDENDUM.md` §2.8's count with the fourth witness came back 2–1 with ghostty
/// *keeping* the flag as we do — two storage choices against two, not three engines against
/// one. So we keep ours there.
///
/// Session R3e then closed our own print/erase asymmetry **on the preserving side**, which put
/// us alone against 3 of 3 on the erase axis, and filed the cost as `R3e-02` rather than
/// hiding it. The owner read that row and reversed it: «делаем как большинство движков» — the
/// erase path drops the flag again. The asymmetry is therefore **reopened deliberately**, and
/// it is the majority's own: ghostty, the engine that shares our row-borne storage, has the
/// same split, and rio and wezterm cannot have it because any write to their last cell takes
/// the flag with it. A **whole-row** erase clears on every engine including ours, unchanged
/// throughout.
///
/// **What that costs, asserted below rather than argued.** The erase block pins all four
/// readings — now unanimous, us included — so a change on any side reddens, and the closing
/// `assert_ne!` pins the asymmetry itself: if our two paths ever agree again, one of D-10 and
/// `R3e-02` has been undone without its row.
#[test]
fn f12_overwriting_the_last_column_keeps_our_continuation_and_drops_theirs() {
    let wrapped: Vec<u8> = b"w".repeat(SWEEP_COLS as usize + 2);

    let overwritten = three_wraps(&[wrapped.as_slice(), b"\x1b[1;20H "].concat());
    println!(
        "F12 print a space over the last column: mt {:?} rio {:?} wez {:?} gh {:?}",
        overwritten.mt, overwritten.rio, overwritten.wez, overwritten.gh
    );
    assert!(
        overwritten.mt[0],
        "we no longer keep the continuation over an overwrite"
    );
    assert!(
        !overwritten.rio[0] && !overwritten.wez[0],
        "a witness now keeps it too — re-measure"
    );

    // The neighbour that used to make the asymmetry visible, and now measures what closing it
    // cost: same column, erased instead of printed.
    let erased = three_wraps(&[wrapped.as_slice(), b"\x1b[1;20H\x1b[X"].concat());
    println!(
        "F12 erase the same column:              mt {:?} rio {:?} wez {:?} gh {:?}",
        erased.mt, erased.rio, erased.wez, erased.gh
    );
    // **Inverted again by `R3e-02`, and this is the second flip of the same three bits.** R3e
    // read `erased.mt[0]` — we alone kept the flag over an erase — and the owner decided on
    // 2026-08-18 to follow the majority: «делаем как большинство движков». The assertion is
    // therefore back to unanimity, and unanimity *including us* is what it now pins. Note the
    // bytes: `\e[1;20H\e[X` is an `ECH` of **one column**, not a row erase — a row erase ends
    // the line on every engine including ours either way
    // (`an_erase_through_the_last_column_still_clears_our_wrap_flag` in `oracle.rs`).
    assert!(
        !erased.mt[0],
        "an ECH over the continuation column left the logical line open — R3e-02's change to \
         `erase_cells_inner` has been reverted: {erased:?}"
    );
    assert!(
        !erased.rio[0] && !erased.wez[0],
        "a witness now keeps the flag over an erase too — re-measure, the 3-of-3 count R3e-02 \
         was decided on has changed: {erased:?}"
    );
    // ghostty's erase answer was printed and never checked while this row was open, and it is
    // the number that says what D-10's direction costs: our storage-mate on the *print* axis
    // parts company with us on this one. Pinned so the cost cannot change unnoticed.
    if let Some(gh) = &erased.gh {
        assert!(
            !gh[0],
            "libghostty now keeps the continuation over an erase as well, which would break the \
             3-of-3 count `R3e-02` was decided on — re-put the decision"
        );
    }
    // **The cost of the decision, asserted rather than argued.** Our print path keeps the flag
    // (D-10, 2–1 with ghostty) and our erase path drops it (R3e-02, 3–0), so the two answer
    // differently about one column — deliberately, and it is the majority's own asymmetry:
    // ghostty, our storage-mate on the print axis, has exactly the same split, and rio and
    // wezterm hide theirs behind a flag that rides on the cell. Pinned as an inequality so that
    // closing it silently — in either direction — reddens here.
    assert_ne!(
        overwritten.mt[0], erased.mt[0],
        "our print and erase paths now agree about the continuation column, which means one of \
         D-10 (print: keep) and R3e-02 (erase: drop) has been undone without its row"
    );
}

/// **D-10's count, taken with the fourth lineage — and it does not go the way the decision
/// expected.** Session R1e, 2026-08-17.
///
/// D-10 accepted "follow the majority of the oracles that can witness the axis" and deferred
/// the count until libghostty existed, naming two outcomes: *"If ghostty drops the flag it is
/// 3–0 and we change; if it keeps it, 2–1 and the §1.9 mechanism argument becomes the
/// tie-break."* qwertty cannot witness the axis at all — its `dump_string` returns text — so
/// the witnesses are rio, wezterm and ghostty.
///
/// **Measured: ghostty keeps the continuation, exactly as we do.** It is **2–1, not 3–0**.
///
/// And the mechanism argument stops being an argument. ghostty's flag is *row* data —
/// `Row::is_wrapped()` reads `RowData::WRAP` — which is our representation, a property of the
/// line, not `rio`'s `WRAPLINE` on the final `Square` or wezterm's `wrapped` attribute on the
/// last cell the line holds. So the split is not 3 engines against 1; it is **two storage
/// choices against two**: the engines that keep the flag over an overwrite are exactly the
/// engines that do not store it in the overwritten cell. §1.9 predicted that rio and wezterm
/// agree "as a side effect of where the bit lives, not by decision", and an independent
/// lineage now confirms it rather than merely asserting it.
///
/// This test reports the reading and pins it. **The direction is not decided here** — the
/// change, or the documented refusal, is `R4b-03`'s, and R1e's block says so in as many
/// words. What this removes is the reason `R4b-03` was blocked.
#[test]
fn d10_the_fourth_witness_does_not_make_the_overwrite_case_unanimous() {
    let wrapped: Vec<u8> = b"w".repeat(SWEEP_COLS as usize + 2);
    let overwritten = three_wraps(&[wrapped.as_slice(), b"\x1b[1;20H "].concat());

    let majority = overwritten.ours_against_the_majority();
    println!(
        "D-10 F12 overwrite: witnesses {} · mt {:?} rio {:?} wez {:?} gh {:?} · majority against us {:?}",
        overwritten.live_witnesses(),
        overwritten.mt[0],
        overwritten.rio[0],
        overwritten.wez[0],
        overwritten.gh.as_ref().map(|g| g[0]),
        majority
    );

    match &overwritten.gh {
        // The feature is on: three witnesses, and ghostty is with us.
        Some(gh) => {
            assert_eq!(
                overwritten.live_witnesses(),
                3,
                "the third witness is not being counted"
            );
            assert!(
                gh[0],
                "libghostty now DROPS the continuation over an overwrite. That is 3-0 against \
                 us and D-10's first branch applies — re-open R4b-03 with this reading"
            );
            // **The count still goes against us, and saying otherwise would be the easy
            // mistake here.** Two of three witnesses is a strict majority, so the head-count
            // rule convicts us 2-1 exactly as it convicted us 2-0 before ghostty existed;
            // what the fourth lineage changes is not the arithmetic but what the arithmetic
            // is *made of*. D-10's own second branch is the operative one: at 2-1 the §1.9
            // mechanism argument breaks the tie, and it now has evidence rather than an
            // inference behind it — the two engines that drop the flag are the two that keep
            // it inside the overwritten cell, and the two that keep it are the two that keep
            // it on the row. A rule that counted engines rather than mechanisms would read
            // this 2-1 the same as a genuine 2-1 between independent designs.
            assert_eq!(
                majority,
                Some(2),
                "the head-count reading has moved: it was 2 of 3 witnesses against us"
            );
        }
        // Built without `--features ghostty`: two witnesses, and the old 2-0 reading stands.
        // Asserted rather than skipped, so this test cannot pass by seeing nothing.
        None => {
            assert_eq!(
                overwritten.live_witnesses(),
                2,
                "witness count without the feature"
            );
            assert_eq!(
                majority,
                Some(2),
                "without ghostty the two witnesses are a majority against us"
            );
        }
    }
}

// ================================ groups A and B — the parser and the text ===
// Session R4c, the fifteen rows the frozen deliverables left at `—`: A1, A3, A5–A9 and B1–B4,
// B6, B8, B9, B13.
//
// **This section is appended rather than filed into the `A. parser layer` banner above, and
// that is deliberate.** REMEDIATION §1.10 exists because `oracle.rs` and `semantics.rs` grow
// by hundreds of lines a session and every anchor another row cites goes stale. Inserting the
// A rows where they belong topically would have shifted every line below `:895` — `f12_…`,
// `d10_…`, the whole G/C/F apparatus — for a gain in reading order. Appending shifts nothing:
// **no anchor in this file moved by this session.** Groups G, C and F are already their own
// trailing sections, so this is the file's existing shape and not a departure from it.

// ------------------------------------- the witness set, counted by lineage ---

/// Which independent lineages may witness a given axis.
///
/// Not a stylistic distinction — it is the difference between a verdict and a false green.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Surface {
    /// **The parser layer — rio is not a witness.** `SEMANTIC-CORRECTNESS.md:1172` states it
    /// in the "cannot witness" table: *"**rio-vt** | **parser-layer questions in general** —
    /// it shares vte's ground dispatch with us | all of A"*. `mt-core` pins `vte = "0.14"` and
    /// uses it as a parser only; `alacritty_terminal` 0.26 — rio's ancestor — pins
    /// `vte = "0.15.0"` *with* the `ansi` feature (`MATRIX:66-71`). Same ground dispatch, two
    /// versions of it. So on an A row rio's agreement is our own parser agreeing with itself,
    /// and counting it is the single most likely way a group-A verdict goes false green.
    Parser,
    /// **The text layer — rio is a witness.** Width, marks and charset mapping are `mt-core`'s
    /// own code, not vte's: we resolve width through `unicode-width` and rio through its own
    /// `rio-grapheme-width` + `rio-unicode` crates (`crates/mt-oracle/Cargo.lock`). Different
    /// tables, different code, a real second reading.
    Text,
}

/// Five readings of one axis, with the witness set counted **by lineage rather than by
/// engine** — the correction `Four` cannot make and `R4b-05` is the general case of.
///
/// `Four::ours_alone` requires `rio == wez == qw == gh`, which treats four readers as four
/// witnesses. Two of those four are one architecture: `qwertty-term-vt` is a **port of
/// ghostty's core** and `libghostty-vt` is **ghostty's own VT through its C ABI**
/// (`MATRIX:28-37`, and R1e's own note that duplicating a reader "would make two witnesses out
/// of one engine"). They vote once here, and when they disagree with each other the family
/// contributes **both** answers — a split lineage cannot support a consensus, and saying so
/// out loud is the whole point of the container.
///
/// The two exclusions this file already carries are *reader* limits and are handled per axis
/// rather than here, because they are narrower than a lineage:
///
/// - **qwertty cannot see a wide cell** — its `dump_string` omits the spacer
///   (`SEM-C:1173`, `control_the_qwertty_reader_drops_the_wide_char_spacer`).
/// - **libghostty cannot see a combining mark** — `gh_rows` reads `cell.codepoint()` and
///   nothing else, so every zero-width mark is invisible to it. Measured by this session;
///   `control_the_ghostty_row_reader_cannot_see_a_combining_mark` is the proof, and
///   `b4_the_fourth_reader_withholds_the_conviction_the_other_three_produce` is what it costs.
struct Lineages<T> {
    mt: T,
    /// **Recorded on every axis and counted only on `Surface::Text`.** Printing it is not
    /// decoration: `rio == mt` on a parser axis is the positive evidence that the shared
    /// ground dispatch is doing the work, and `rio != mt` there is a surprising result about
    /// vte 0.14 vs 0.15 that must stay visible rather than be discarded with the witness.
    rio: T,
    wez: T,
    qw: T,
    /// `None` means **not witnessed here**, never "agrees" — the rule `Three` and `Four`
    /// already obey.
    gh: Option<T>,
}

impl<T: PartialEq + std::fmt::Debug> Lineages<T> {
    fn report(&self, label: &str) {
        println!(
            "{label}\n  mt   {:?}\n  rio  {:?}  (a witness only on the text layer)\n  wez  {:?}\n  qw   {:?}\n  gh   {:?}",
            self.mt, self.rio, self.wez, self.qw, self.gh
        );
    }

    /// The ghostty lineage's vote: one entry when its two readers agree (or when only
    /// `qwertty` is present), **both** when they split.
    fn ghostty_family(&self) -> Vec<&T> {
        match &self.gh {
            Some(g) if *g != self.qw => vec![&self.qw, g],
            _ => vec![&self.qw],
        }
    }

    /// The witnesses for this surface, in lineage order.
    fn witnesses(&self, surface: Surface) -> Vec<&T> {
        let mut w = Vec::new();
        if surface == Surface::Text {
            w.push(&self.rio);
        }
        w.push(&self.wez);
        w.extend(self.ghostty_family());
        w
    }

    /// How many **independent lineages** can observe this axis — 2 on the parser surface
    /// (wezterm and ghostty), 3 on the text surface. Distinct from `Three::live_witnesses`,
    /// which counts readers present: two readers of one architecture are one number here and
    /// two there, and that difference is `R4b-05`'s subject one layer out.
    fn independent_lineages(&self, surface: Surface) -> usize {
        match surface {
            Surface::Parser => {
                1 + usize::from(self.gh.is_none() || self.gh.as_ref() == Some(&self.qw))
            }
            Surface::Text => {
                2 + usize::from(self.gh.is_none() || self.gh.as_ref() == Some(&self.qw))
            }
        }
    }

    /// The witnesses agree with each other and we do not — the consensus rule, with the
    /// independent-lineage requirement actually met for this surface.
    fn ours_alone(&self, surface: Surface) -> bool {
        let w = self.witnesses(surface);
        w.iter().all(|x| **x == *w[0]) && self.mt != *w[0]
    }

    /// Everything that can see this axis agrees, us included.
    fn unanimous(&self, surface: Surface) -> bool {
        let w = self.witnesses(surface);
        w.iter().all(|x| **x == *w[0]) && self.mt == *w[0]
    }

    /// The witnesses disagree among themselves, so there is no consensus to be wrong about.
    fn witnesses_split(&self, surface: Surface) -> bool {
        let w = self.witnesses(surface);
        !w.iter().all(|x| **x == *w[0])
    }
}

fn lineage_rows(bytes: &[u8], cols: u16, rows: u16) -> Lineages<Vec<String>> {
    Lineages {
        mt: trimmed(&our_rows(bytes, cols, rows)),
        rio: trimmed(&rio_rows(bytes, cols, rows)),
        wez: trimmed(&wez_rows(bytes, cols, rows)),
        qw: trimmed(&qw_rows(bytes, cols, rows)),
        gh: gh_rows(bytes, cols, rows).map(|r| trimmed(&r)),
    }
}

fn lineage_cursor(bytes: &[u8], cols: u16, rows: u16) -> Lineages<(u16, u16)> {
    Lineages {
        mt: our_cursor(bytes, cols, rows),
        rio: rio_cursor(bytes, cols, rows),
        wez: wez_cursor(bytes, cols, rows),
        qw: qw_cursor(bytes, cols, rows),
        gh: gh_cursor(bytes, cols, rows),
    }
}

/// `report_sweep`'s shape for these two groups: the two outcomes that must never be confused,
/// kept apart. Cases where every lineage agrees against us are a finding about **us**; cases
/// where the lineages split are an oracle disagreement, printed and not charged to us.
fn report_lineage_sweep(family: &str, surface: Surface, cases: &[(&str, &[u8])]) {
    let mut ours_alone = Vec::new();
    for (name, bytes) in cases {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        if seen.ours_alone(surface) {
            ours_alone.push(format!(
                "{family} {name}\n      mt  {:?}\n      wez {:?}\n      qw  {:?}\n      gh  {:?}",
                seen.mt, seen.wez, seen.qw, seen.gh
            ));
        } else if seen.witnesses_split(surface) {
            println!("{family} {name}: WITNESSES SPLIT");
            seen.report("   ");
        }
    }
    assert!(
        ours_alone.is_empty(),
        "{family}: every independent lineage on the {surface:?} surface agrees against us in {} case(s):\n    {}",
        ours_alone.len(),
        ours_alone.join("\n    ")
    );
}

// ------------------------------------ positive controls, groups A and B ---
// METHOD §6. `Lineages` is a new comparison rule, not only a new reader, so the control has
// to show it can reach **all four** of its outcomes on live bytes — agreement, a conviction,
// a split among the witnesses, and a ghostty family that has split against itself. A rule
// stuck at "no verdict" is exactly as quiet as one stuck at "agree", and `R4b-05` is the row
// that measured what that costs.

/// The container can say all four things, each on a case whose answer is already established
/// elsewhere in this repository, so the control cannot drift with the code under test.
#[test]
fn control_the_lineage_container_reaches_all_four_of_its_outcomes() {
    // 1. Unanimous: plain ASCII, on both surfaces.
    let plain = lineage_rows(b"hello", SWEEP_COLS, SWEEP_ROWS);
    assert!(
        plain.unanimous(Surface::Parser),
        "plain ASCII is not unanimous on the parser surface: {:?}",
        plain.mt
    );
    assert!(
        plain.unanimous(Surface::Text),
        "plain ASCII is not unanimous on the text surface: {:?}",
        plain.mt
    );
    assert_eq!(
        plain.independent_lineages(Surface::Parser),
        2,
        "the parser surface should have wezterm and ghostty"
    );
    assert_eq!(
        plain.independent_lineages(Surface::Text),
        3,
        "the text surface should add rio"
    );

    // 2. A conviction. `ESC # 8` (DECALN) is **`BEHAVIOR-MATRIX.md:433`, row R5, `NO` /
    //    `MISSING`** — a capability we knowingly do not have (`term.rs:4619` says so in as
    //    many words). Every other engine fills the screen with `E`. It is the ideal control
    //    case precisely because it is a *documented* gap: it will not move under us, so a
    //    control built on it cannot start passing for the wrong reason.
    let decaln = lineage_rows(b"\x1b#8", SWEEP_COLS, SWEEP_ROWS);
    decaln.report("control: DECALN — a conviction that exists by construction (matrix row R5, NO)");
    assert!(
        decaln.ours_alone(Surface::Parser),
        "the container cannot produce a conviction on a case where every witness differs from us: {:?}",
        decaln.mt
    );
    assert!(
        decaln.mt[0].is_empty(),
        "this control's premise moved — we now implement DECALN, and matrix row R5 says we do not"
    );

    // 3. The witnesses split. A raw 8-bit ST (`0x9C`) closing an OSC: wezterm honours it as
    //    C1, every other lineage treats it as invalid UTF-8. Established by A4 and by R3-03.
    let eight_bit_st = lineage_rows(b"\x1b]0;hi\x9cX", SWEEP_COLS, SWEEP_ROWS);
    assert!(
        eight_bit_st.witnesses_split(Surface::Parser),
        "the container cannot see a split among its own witnesses: {eight_bit_st:?}",
        eight_bit_st = eight_bit_st.mt
    );
    assert!(
        !eight_bit_st.ours_alone(Surface::Parser),
        "a split must not read as a conviction"
    );

    // 4. The ghostty family split against itself, which must cost it its vote rather than be
    //    silently resolved. Four combining marks: qwertty reports them, libghostty's row
    //    reader cannot see a mark at all (control below). One lineage, two answers.
    let marks = lineage_rows(
        "e\u{300}\u{301}\u{302}\u{303}".as_bytes(),
        SWEEP_COLS,
        SWEEP_ROWS,
    );
    if marks.gh.is_some() {
        assert_eq!(
            marks.ghostty_family().len(),
            2,
            "a ghostty family that disagrees with itself must contribute both answers: {marks:?}",
            marks = marks.gh
        );
        assert_eq!(
            marks.independent_lineages(Surface::Text),
            2,
            "a split family must not still be counted as a lineage"
        );
    }
}

/// **The reader limit this session measured, and the reason every mark axis below sets
/// `gh: None` by hand.**
///
/// `gh_rows` builds each row from `cell.codepoint()` and nothing else. libghostty stores
/// combining marks off to the side of the cell's primary codepoint, so **every zero-width
/// mark is invisible to this reader** — it is not that ghostty drops them, it is that this
/// binding surface does not expose them. Same family as qwertty's missing wide-char spacer
/// (`SEM-C:1173`), one axis over, and newly created by R1e's wiring rather than inherited.
///
/// The control has to show the reader is otherwise live on the same bytes, or "it cannot see
/// marks" is indistinguishable from "it is not running".
#[cfg(feature = "ghostty")]
#[test]
fn control_the_ghostty_row_reader_cannot_see_a_combining_mark() {
    let marked = gh_rows("e\u{301}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    assert_eq!(
        marked[0].trim_end(),
        "eX",
        "this control's premise moved — the ghostty row reader now reports combining marks, so \
         the hand-set `gh: None` on every mark axis below is no longer warranted: {marked:?}"
    );
    // The reader is live on the same bytes: the base and the following character are both
    // there, and a different base reads back differently.
    let other = gh_rows("o\u{301}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    assert_eq!(
        other[0].trim_end(),
        "oX",
        "the ghostty row reader is not seeing the base character"
    );
    assert_ne!(
        marked[0], other[0],
        "the ghostty row reader answers a constant on this axis"
    );
    // And it is not blind to *all* non-ASCII: a wide character and its spacer come through.
    let wide = gh_rows("\u{65e5}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS).expect("feature is on");
    assert_eq!(
        wide[0].trim_end(),
        "\u{65e5} X",
        "the ghostty row reader has lost the wide pair too"
    );
}

// ------------------------------------------------------ A1, A3, A5–A9 ---
// Seven rows, all `YES`/`FULL`/HIGH in Pass 1 and none of them measured. §17 says why for
// three of them — A5 "a grid comparison reaches this only by accident; no aimed probe
// exists", A7 "the `ignore` flag's effect was never asserted", A9 "partly exercised through
// I8/I9's DCS replies, never as framing in its own right" — and says nothing at all about
// A6 and A8, which is itself a finding (`ADDENDUM.md` §3.3).
//
// **Every verdict here rests on two lineages, not four.** rio is us on this surface and the
// two ghostty readers are one architecture. That is `Surface::Parser`, and it is why none of
// these tests calls `Four`.

/// **A1 — UTF-8 decode of printable text.** The row's own subject is *printable text*; what
/// happens to an invalid sequence is A2's, already graded `PARTIALLY_CORRECT`, and the seam
/// between them is measured by the sibling test below rather than assumed.
#[test]
fn a1_utf8_decode_of_printable_text_agrees_on_every_lineage() {
    report_lineage_sweep(
        "A1",
        Surface::Parser,
        &[
            ("1-byte ASCII", b"hello, world"),
            ("2-byte U+00E9", "caf\u{e9}!".as_bytes()),
            ("2-byte U+0416 Cyrillic", "\u{416}\u{443}\u{43a}".as_bytes()),
            ("3-byte U+03A9", "a\u{3a9}b".as_bytes()),
            ("3-byte U+20AC euro", "a\u{20ac}b".as_bytes()),
            ("4-byte U+1D518 astral", "a\u{1d518}b".as_bytes()),
            ("4-byte U+10FFFF top of range", "a\u{10ffff}b".as_bytes()),
            ("U+0080 as a 2-byte sequence", "a\u{80}b".as_bytes()),
            ("U+07FF, the 2-byte ceiling", "a\u{7ff}b".as_bytes()),
            ("U+0800, the 3-byte floor", "a\u{800}b".as_bytes()),
            ("U+FFFF, the 3-byte ceiling", "a\u{ffff}b".as_bytes()),
            ("U+10000, the 4-byte floor", "a\u{10000}b".as_bytes()),
            (
                "mixed scripts in one run",
                "a\u{416}\u{3a9}\u{20ac}z".as_bytes(),
            ),
        ],
    );

    // The decode must survive being cut in half between two writes, which is the shape a PTY
    // actually delivers and the one a `Vec<u8>` probe never exercises. The sweep above cannot
    // reach this, because every helper in this file feeds one slice.
    let mut split = Term::new(SWEEP_COLS, SWEEP_ROWS);
    split.advance(b"caf\xc3", 0);
    split.advance(b"\xa9!", 0);
    let whole = our_rows("caf\u{e9}!".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        trimmed(&our_rows_of(&split, SWEEP_COLS, SWEEP_ROWS))[0],
        trimmed(&whole)[0],
        "a 2-byte sequence split across two writes does not decode to the same thing as one write"
    );
}

/// **A1/A2's seam, and the one place on the parser surface where rio is not us.**
///
/// Not a verdict row — A2 already carries `PARTIALLY_CORRECT` — but it is the measurement that
/// makes A1's verdict readable, and it is the evidence behind `ADDENDUM.md` §3.3's claim that
/// rio holds our answer on this surface. Of every parser case this session probes, the **only**
/// ones where rio's answer is not identical to ours are invalid UTF-8 sequences longer than one
/// byte, and the reason is the parser version rather than `mt-core`: we pin `vte 0.14`, rio's
/// lineage pins `vte 0.15`, and the two count *maximal subparts* differently.
///
/// Unicode's recommended practice is one `U+FFFD` per maximal subpart. `ED A0 80` is three
/// subparts, so three. We give three and the ghostty lineage gives three; rio gives two and
/// wezterm one. On the axis the numbers disagree about, **we hold the recommended reading with
/// an independent lineage beside us.**
#[test]
fn a1_a2_the_invalid_sequence_boundary_is_where_the_two_vte_versions_part() {
    let mut ours_differs_from_rio = 0;
    for (name, bytes) in [
        ("overlong C0 80", &b"a\xc0\x80b"[..]),
        ("surrogate ED A0 80", &b"a\xed\xa0\x80b"[..]),
        ("out of range F5 80 80 80", &b"a\xf5\x80\x80\x80b"[..]),
    ] {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        let count = |row: &str| {
            row.chars()
                .filter(|c| *c == char::REPLACEMENT_CHARACTER)
                .count()
        };
        let (mt, rio, wez, qw) = (
            count(&seen.mt[0]),
            count(&seen.rio[0]),
            count(&seen.wez[0]),
            count(&seen.qw[0]),
        );
        let gh = seen.gh.as_ref().map(|r| count(&r[0]));
        println!(
            "A1/A2 {name}: U+FFFD count — mt {mt} · rio {rio} · wez {wez} · qw {qw} · gh {gh:?}"
        );
        assert_eq!(
            mt, qw,
            "{name}: we and the ghostty lineage should count subparts the same way"
        );
        if let Some(gh) = gh {
            assert_eq!(
                mt, gh,
                "{name}: libghostty should agree with qwertty, its own architecture"
            );
        }
        assert!(
            mt > rio,
            "{name}: vte 0.14 should emit more replacement characters than 0.15, not fewer"
        );
        assert!(
            rio >= wez,
            "{name}: wezterm should be the most collapsing of the three"
        );
        if seen.rio != seen.mt {
            ours_differs_from_rio += 1;
        }
    }
    assert_eq!(
        ours_differs_from_rio, 3,
        "all three invalid-sequence cases should separate us from rio; the parser-surface claim \
         that rio otherwise holds our answer is measured against exactly this exception"
    );
}

/// **A3 — C0 execution.** The row names nine controls; each is asked for its effect on the
/// grid *and* on the cursor, because BEL and SO/SI change one and not the other.
#[test]
fn a3_every_c0_the_row_names_is_executed_on_every_lineage() {
    report_lineage_sweep(
        "A3",
        Surface::Parser,
        &[
            ("BEL is not printed", b"a\x07b"),
            ("BS at column 0 does not wrap back", b"\x08X"),
            ("BS mid-row steps back", b"abc\x08X"),
            ("HT from column 0", b"\x09X"),
            ("LF at the last row scrolls", b"\x1b[6;1Ha\nX"),
            ("VT behaves as LF", b"ab\x0bX"),
            ("FF behaves as LF", b"ab\x0cX"),
            ("CR returns to column 0", b"abc\rX"),
            ("SO/SI switch to G1 and back", b"\x1b)0\x0eqqq\x0fqqq"),
            ("SO with G1 left at ASCII", b"\x0eqqq\x0fzz"),
            ("CR LF pair", b"abc\r\nX"),
            ("a C0 inside a print run", b"ab\rcd"),
        ],
    );

    // Cursor effects, which the grid cannot show for BEL or for SO/SI.
    for (name, bytes, expect) in [
        ("BEL moves nothing", &b"ab\x07"[..], (2u16, 0u16)),
        ("BS at column 0 stays", &b"\x08"[..], (0, 0)),
        ("SO does not move the cursor", &b"ab\x0e"[..], (2, 0)),
        ("SI does not move the cursor", &b"ab\x0e\x0f"[..], (2, 0)),
        (
            "VT advances a row and keeps the column",
            &b"ab\x0b"[..],
            (2, 1),
        ),
        (
            "FF advances a row and keeps the column",
            &b"ab\x0c"[..],
            (2, 1),
        ),
        ("CR keeps the row", &b"ab\r"[..], (0, 0)),
    ] {
        let seen = lineage_cursor(bytes, SWEEP_COLS, SWEEP_ROWS);
        assert_eq!(
            seen.mt, expect,
            "A3 {name}: our own reading moved — {:?}",
            seen.mt
        );
        assert!(
            seen.unanimous(Surface::Parser),
            "A3 {name}: not unanimous — mt {:?} wez {:?} qw {:?} gh {:?}",
            seen.mt,
            seen.wez,
            seen.qw,
            seen.gh
        );
    }
}

/// **A5 — ESC dispatch with intermediates.** §17: *"a grid comparison reaches this only by
/// accident; no aimed probe exists"*. This is the aimed probe, and it asks the dispatch
/// question rather than any one handler's: does an `ESC` carrying intermediates reach the
/// right arm, and — the half a grid walk never asks — is an `ESC` form we do **not** implement
/// *consumed* rather than painted as text?
///
/// **Row-level `FULL` is not parameter-level parity, and A5 is a clean instance of it.** The
/// one intermediate form where we differ from every other engine is `ESC # 8` (DECALN), and
/// that is not an A5 defect: it has its own row, **`BEHAVIOR-MATRIX.md:433` R5, `NO` /
/// `MISSING`**, and `term.rs:4619` records it as knowingly unsupported. A5 is about the
/// dispatch and R5 about the handler; a probe that cannot tell them apart reports a missing
/// capability as a broken parser. Named here because the confusion is one reading away — the
/// same shape as `PARITY-ROADMAP.md` §5's I1/DA1 finding, one group over.
#[test]
fn a5_esc_dispatch_routes_every_intermediate_form_and_paints_none_of_them() {
    report_lineage_sweep(
        "A5",
        Surface::Parser,
        &[
            // Implemented intermediates: the byte after the intermediate must change behaviour.
            ("ESC ( 0 designates line drawing", b"\x1b(0qq\x1b(Bqq"),
            ("ESC ) 0 designates G1", b"\x1b)0\x0eqq\x0fqq"),
            ("ESC ( B returns to ASCII", b"\x1b(0q\x1b(Bq"),
            ("ESC % G selects UTF-8", b"\x1b%Gab"),
            // Unimplemented intermediate forms: consumed, never painted. This is the half no grid
            // walk asks, and the half a dispatch defect would show up in.
            ("ESC # 3 DECDHL top half", b"\x1b#3abc"),
            ("ESC # 4 DECDHL bottom half", b"\x1b#4abc"),
            ("ESC # 5 DECSWL", b"\x1b#5abc"),
            ("ESC # 6 DECDWL", b"\x1b#6abc"),
            ("ESC SP F selects 7-bit C1", b"\x1b F ab"),
            ("ESC SP G selects 8-bit C1", b"\x1b G ab"),
            ("ESC $ @ unknown intermediate", b"\x1b$@ab"),
            ("ESC ( ( B two intermediates", b"\x1b((Bqq"),
            ("ESC * 0 designates G2", b"\x1b*0qq"),
            ("ESC + 0 designates G3", b"\x1b+0qq"),
            ("an intermediate with no final", b"\x1b#"),
        ],
    );

    // The one divergence on this axis, pinned so it reddens if it ever moves, and named as
    // row R5 rather than as an A5 defect.
    let decaln = lineage_rows(b"\x1b#8", SWEEP_COLS, SWEEP_ROWS);
    decaln.report(
        "A5/R5 DECALN — the only intermediate form where every other lineage differs from us",
    );
    assert!(
        decaln.mt[0].is_empty(),
        "we now implement DECALN — matrix row R5 (`NO`/`MISSING`) is stale"
    );
    for (name, rows) in [("wez", &decaln.wez), ("qw", &decaln.qw)] {
        assert_eq!(
            rows[0],
            "E".repeat(SWEEP_COLS as usize),
            "{name} should fill the screen with E"
        );
    }
    if let Some(gh) = &decaln.gh {
        assert_eq!(
            gh[0],
            "E".repeat(SWEEP_COLS as usize),
            "libghostty should fill the screen with E"
        );
    }
}

/// **A6 — CSI parameters including `:` sub-parameters.** Listed by nothing: it is in neither
/// of §17's two lists (`ADDENDUM.md` §3.3). Two halves, because they have different witness
/// counts and only one of them reaches the grid.
///
/// The *splitting* of a colon form is vte's, and rio's alike; the *use* of `p.get(1)` is
/// `mt-core`'s own (`MATRIX:152`). So the grid half — is a sub-parameter list consumed as one
/// parameter rather than painted — is asked of both lineages, and the attribute half is asked
/// of **wezterm by name**, because `three_under` has no ghostty reader and rio is us here.
#[test]
fn a6_colon_subparameters_are_split_and_used_not_painted() {
    report_lineage_sweep(
        "A6",
        Surface::Parser,
        &[
            ("SGR 4:3 curly underline", b"\x1b[4:3mX"),
            ("SGR 4:0 underline off", b"\x1b[4:0mX"),
            ("SGR 4::3 an empty sub-parameter", b"\x1b[4::3mX"),
            (
                "SGR 38:2::255:0:0 colon truecolour",
                b"\x1b[38:2::255:0:0mX",
            ),
            ("SGR 38:5:196 colon indexed", b"\x1b[38:5:196mX"),
            ("a colon in a non-SGR CSI", b"\x1b[1:2HX"),
            ("colon and semicolon mixed", b"\x1b[1;4:3;31mX"),
            ("a trailing colon", b"\x1b[4:mX"),
            ("a lone colon parameter", b"\x1b[:mX"),
        ],
    );

    // The attribute half. `4:3` must reach the curly arm and `4:0` must clear it — a parser
    // that dropped sub-parameters would fold both onto plain underline, and the grid would
    // never show it.
    let curly = three_under(b"\x1b[4:3mX", 0, 0);
    let double = three_under(b"\x1b[4:2mX", 0, 0);
    let plain = three_under(b"\x1b[4mX", 0, 0);
    let off = three_under(b"\x1b[4:0mX", 0, 0);
    println!("A6 underline kinds: 4:3 {curly:?} · 4:2 {double:?} · 4 {plain:?} · 4:0 {off:?}");
    assert_ne!(
        curly.mt, plain.mt,
        "our parser folds `4:3` onto plain underline — the sub-parameter is not read"
    );
    assert_ne!(
        curly.mt, double.mt,
        "our parser folds `4:3` and `4:2` together"
    );
    assert_eq!(
        off.mt,
        three_under(b"X", 0, 0).mt,
        "`4:0` should leave no underline at all"
    );
    // **One witness, by name.** rio shares our ground dispatch, and there is no ghostty
    // underline reader in this file — `oracle.rs` owns that comparison, and duplicating it
    // here would make two witnesses out of one engine. So this is wezterm alone, and the row
    // is graded on that rather than on an apparent consensus.
    assert_eq!(
        curly.wez, curly.mt,
        "wezterm reads `4:3` differently from us"
    );
    assert_eq!(
        double.wez, double.mt,
        "wezterm reads `4:2` differently from us"
    );
    assert_eq!(off.wez, off.mt, "wezterm reads `4:0` differently from us");

    // The colon truecolour spelling must carry the literal triple, exactly as `38;2` does.
    let colon = three_rgb(b"\x1b[38:2::255:0:0mX", 0, 0);
    let semi = three_rgb(b"\x1b[38;2;255;0;0mX", 0, 0);
    println!("A6 truecolour: colon {colon:?} · semicolon {semi:?}");
    assert_eq!(
        colon.mt,
        Some((255, 0, 0)),
        "the colon truecolour spelling did not reach our pen"
    );
    assert_eq!(
        colon.mt, semi.mt,
        "the two spellings of one colour disagree on our side"
    );
    assert_eq!(
        colon.wez, colon.mt,
        "wezterm disagrees with us about the colon truecolour spelling"
    );
}

/// **A7 — a malformed or overlong CSI is honoured as ignored.** §17: *"the `ignore` flag's
/// effect was never asserted"*. `MATRIX:153` cites `if ignore { return }` in both
/// `csi_dispatch` and `esc_dispatch`; this asserts the effect rather than the line.
///
/// The observable is chosen so every lineage can answer it: a `CUP` whose parameters are
/// preceded by filler. Ignored, the cursor stays home; honoured, it moves. That is a cursor
/// read, which all four readers have — unlike an SGR, whose effect only `three_under` and
/// `three_ink_classes` can see, and which would have left this row on wezterm alone.
#[test]
fn a7_the_ignore_flag_actually_suppresses_an_overlong_csi() {
    // Where each engine starts ignoring a parameter list. Printed rather than asserted at a
    // fixed number: the threshold belongs to the parser, and the row's claim is that we agree
    // with the lineages about *whether* a sequence is honoured, not that vte's constant is 32.
    // **The filler goes after the real parameters, not before, and that is not cosmetic.**
    // The first draft put `1;` in front of `3;5H`, which makes the *honoured* reading `CUP(1,1)`
    // — the home cell — indistinguishable from the *ignored* one. It measured a threshold of 2
    // on a monotone quantity that has none. With `3;5` first, every extra parameter is surplus:
    // honoured lands the caret at (4,2) on every engine, ignored leaves it at (0,0).
    let cup_with_filler =
        |n: usize| [b"\x1b[3;5".to_vec(), b";1".repeat(n), b"H".to_vec()].concat();
    let mut thresholds = Vec::new();
    for engine in ["mt", "rio", "wez", "qw", "gh"] {
        let mut first_ignored = None;
        for n in 0..40usize {
            let seen = lineage_cursor(&cup_with_filler(n), SWEEP_COLS, SWEEP_ROWS);
            let placed = match engine {
                "mt" => seen.mt == (4, 2),
                "rio" => seen.rio == (4, 2),
                "wez" => seen.wez == (4, 2),
                "qw" => seen.qw == (4, 2),
                _ => seen.gh.is_none_or(|c| c == (4, 2)),
            };
            if !placed && first_ignored.is_none() {
                first_ignored = Some(n);
            }
        }
        thresholds.push(format!("{engine} {first_ignored:?}"));
    }
    println!(
        "A7 first filler count at which a CUP stops being honoured: {}",
        thresholds.join(" · ")
    );

    // **Half one — the parser-level `ignore` flag, which is A7's literal claim, and it holds.**
    // Past vte's parameter limit the sequence is dropped by every lineage. Both directions, so
    // the case cannot pass on an engine that drops everything.
    for (name, bytes, expect) in [
        (
            "no filler at all, the control half",
            b"\x1b[3;5H".to_vec(),
            (4u16, 2u16),
        ),
        (
            "a CSI past the parameter limit is ignored",
            cup_with_filler(40),
            (0, 0),
        ),
        (
            "a CSI with three intermediates is ignored",
            b"\x1b[!!!3;5H".to_vec(),
            (0, 0),
        ),
        // Honoured, and clamped to the last row rather than dropped: an out-of-range value is
        // not a malformed sequence, and the two must not be confused.
        (
            "a CSI with an out-of-range parameter still dispatches",
            b"\x1b[99999999;5H".to_vec(),
            (4, SWEEP_ROWS - 1),
        ),
    ] {
        let seen = lineage_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        seen.report(&format!("A7 {name}"));
        assert_eq!(
            seen.mt, expect,
            "A7 {name}: our own reading is not what the case is for"
        );
        assert!(
            !seen.ours_alone(Surface::Parser),
            "A7 {name}: both independent lineages agree against us"
        );
    }

    // **Half two — the pen, and it runs the other way.** `SGR` is variadic, so 41 parameters
    // is a legal `SGR` and not a malformed one; vte's cap is a *parser* limit that does not
    // know that. We drop the sequence, wezterm applies it. Same root cause as `R4c-01`'s first
    // direction seen from the opposite side: our parameter rule is a global count where both
    // witnesses' rule is the control function's own arity.
    //
    // **One witness, by name, and the limitation is the reason this half is graded separately
    // from the caret half above.** rio is us on this surface, and neither ghostty reader in
    // this file can read a pen — `oracle.rs` owns the ghostty attribute comparison, and
    // duplicating it here would make two witnesses out of one engine. So this is wezterm
    // alone: a divergence recorded against a named engine, not a consensus conviction.
    let overlong_sgr = [
        b"\x1b[".to_vec(),
        b"0;".repeat(40),
        b"31mAB\x1b[0mCD".to_vec(),
    ]
    .concat();
    let ignored = three_ink_classes(&overlong_sgr, 0);
    let honoured = three_ink_classes(b"\x1b[31mAB\x1b[0mCD", 0);
    println!(
        "A7 ink partitions — overlong {:?} · ordinary {:?}",
        &ignored.mt[..4],
        &honoured.mt[..4]
    );
    // The control half: the reader can see an SGR partition a row at all.
    assert_ne!(
        honoured.mt[0], honoured.mt[2],
        "the control half: an honoured SGR must partition the row"
    );
    assert_eq!(
        honoured.wez[0] != honoured.wez[2],
        true,
        "the control half: wezterm's reader must see it too"
    );
    // The measured state, asserted in Pass 2's idiom so it reddens the day either side moves.
    assert_eq!(
        ignored.mt[0], ignored.mt[2],
        "we now honour an overlong SGR — R4c-01's second direction is closed"
    );
    assert_ne!(
        ignored.wez[0], ignored.wez[2],
        "wezterm now drops an overlong SGR as we do"
    );
    // Compared over the four written cells only. Past them the readers disagree about
    // *unwritten* cells — ours carries a pen on every cell, rio's `style_id` does not — which
    // is a reader difference and not an engine one, and the G probes slice for the same reason.
    assert_eq!(
        ignored.rio[..4],
        ignored.mt[..4],
        "rio left our lineage on the parameter cap — it shares vte's with us"
    );
}

/// **A7's second half, and the one conviction this session produced: a *surplus* parameter on
/// a fixed-arity CSI.** Filed as **`R4c-01`**, not fixed — Pass 2 produces verdicts.
///
/// The threshold measurement above is what found it. vte's `ignore` flag fires at **32
/// parameters**, and we and rio inherit exactly that; wezterm and both ghostty readers stop
/// honouring a `CUP` at **three**, which is not a parameter-count limit at all — it is the
/// sequence's own arity. `CUP` takes two parameters, so a third makes it not a `CUP`, and
/// those engines drop it. We take the first two and discard the rest.
///
/// **REMEDIATION §1.9, answered before the row is filed: one mechanism, not two.** Both
/// witnesses reject for the same reason — the control function's declared arity — rather than
/// arriving at the same bits by unrelated routes, which is what makes `R2x-04` and `R2x-09`
/// coincidences. The check does not gate this row anyway: §1.9 applies where *we* hold the
/// majority reading, and here we hold the minority, with rio beside us and rio not a witness.
///
/// Two of the five cases below change **content**, not only the caret, which is why the row is
/// worth a decision rather than a shrug: a malformed `ICH` shifts a row on MetalTerm and does
/// nothing on either witness, and a malformed `EL` erases text both witnesses keep.
///
/// **Fixed and inverted by session R3e (REMEDIATION §1.4).** This asserted the measured, wrong
/// state in Pass 2's idiom — `mt` acting where both independent lineages dropped the sequence,
/// and `ours_alone(Surface::Parser)` at every case. `term.rs`'s `csi_dispatch` now rejects a
/// sequence carrying more parameters than the control function's declared arity, so the
/// readings below are inverted: we answer what wezterm, qwertty and libghostty answer, and
/// `rio` is left holding the vte-lenient reading alone. The negative half at the end is
/// unchanged, and it is what keeps the fix from having been a widening.
#[test]
fn a7_a_surplus_parameter_is_ignored_by_us_and_rejects_the_whole_sequence_on_both_witnesses() {
    // Caret cases. `lenient` is what vte's 32-parameter rule produced and what rio still
    // produces; `strict` is the arity answer, and ours since R3e.
    for (name, bytes, lenient, strict) in [
        (
            "CUP with a third parameter",
            &b"\x1b[3;5;1H"[..],
            (4u16, 2u16),
            (0u16, 0u16),
        ),
        (
            "CUP with two surplus parameters",
            &b"\x1b[3;5;1;1H"[..],
            (4, 2),
            (0, 0),
        ),
        (
            "CHA with a second parameter",
            &b"\x1b[5;1G"[..],
            (4, 0),
            (0, 0),
        ),
        (
            "CUU with a second parameter",
            &b"\x1b[5;1H\x1b[2;1A"[..],
            (0, 2),
            (0, 4),
        ),
    ] {
        let seen = lineage_cursor(bytes, SWEEP_COLS, SWEEP_ROWS);
        seen.report(&format!("A7/R4c-01 {name}"));
        assert_eq!(
            seen.mt, strict,
            "{name}: a surplus parameter is being honoured again — R4c-01 has regressed"
        );
        assert_eq!(
            seen.rio, lenient,
            "{name}: rio left the vte reading — R4c-01's minority is no longer us and rio"
        );
        assert_eq!(
            seen.wez, strict,
            "{name}: wezterm no longer rejects a surplus parameter"
        );
        assert_eq!(
            seen.qw, strict,
            "{name}: qwertty no longer rejects a surplus parameter"
        );
        if let Some(gh) = seen.gh {
            assert_eq!(
                gh, strict,
                "{name}: libghostty no longer rejects a surplus parameter"
            );
        }
        assert!(
            seen.unanimous(Surface::Parser),
            "{name}: we and the parser-surface witnesses no longer agree — R4c-01 has regressed"
        );
    }

    // Content cases, which are the reason the row carried a severity at all: these were data
    // loss, not a misplaced caret.
    for (name, bytes, lenient, strict) in [
        (
            "ICH with a second parameter no longer shifts a row",
            &b"abcde\x1b[1;1H\x1b[2;1@"[..],
            "  abcde",
            "abcde",
        ),
        (
            "EL with a second parameter no longer erases",
            &b"abcde\x1b[1;3H\x1b[0;1K"[..],
            "ab",
            "abcde",
        ),
    ] {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        seen.report(&format!("A7/R4c-01 {name}"));
        assert_eq!(
            seen.mt[0], strict,
            "{name}: a surplus parameter is changing content again — R4c-01 has regressed"
        );
        assert_eq!(seen.rio[0], lenient, "{name}: rio left the vte reading");
        assert_eq!(
            seen.wez[0], strict,
            "{name}: wezterm no longer rejects a surplus parameter"
        );
        assert_eq!(
            seen.qw[0], strict,
            "{name}: qwertty no longer rejects a surplus parameter"
        );
        assert!(
            seen.unanimous(Surface::Parser),
            "{name}: we and the parser-surface witnesses no longer agree"
        );
    }

    // **What the file's existing rule would have said about `R4c-01`, measured.** This is the
    // group-A blindness `SEM-C:1172` predicts, on a live defect rather than in the abstract.
    // `Four::ours_alone` requires `rio == wez == qw == gh`; rio held *our* answer here because
    // it shares vte's parameter handling with us, so the equality failed and the comparison
    // reported **no verdict at all** on a divergence both independent lineages agreed about.
    // Counting rio as a witness on a parser row was not a weaker verdict — it was none. The
    // reading below still fails the four-engine rule, now because rio is the one out of step;
    // what changed is the parser-surface rule, which said `ours_alone` and now says
    // `unanimous`.
    let surplus = four_rows(b"\x1b[3;5;1H", SWEEP_COLS, SWEEP_ROWS);
    let surplus_caret = lineage_cursor(b"\x1b[3;5;1H", SWEEP_COLS, SWEEP_ROWS);
    let as_four = Four {
        mt: surplus_caret.mt,
        rio: surplus_caret.rio,
        wez: surplus_caret.wez,
        qw: surplus_caret.qw,
        gh: surplus_caret.gh,
    };
    let _ = surplus;
    assert!(
        !as_four.ours_alone(),
        "the premise of `Surface::Parser` moved: rio has left our lineage on the parameter rule"
    );
    assert!(
        surplus_caret.unanimous(Surface::Parser),
        "the parser-surface rule convicted where it should now find agreement"
    );
    println!(
        "A7/R4c-01 the same bytes, two rules: Four::ours_alone = {} · Lineages::unanimous(Parser) = {} (rio alone holds the vte reading)",
        as_four.ours_alone(),
        surplus_caret.unanimous(Surface::Parser)
    );

    // **The negative half, and it is what keeps the row narrow.** A variadic final takes as
    // many parameters as it is given, and there every lineage agrees with us — so this is
    // "surplus relative to a fixed arity", not "we accept parameters others refuse".
    for (name, bytes) in [
        (
            "SGR is variadic: three parameters are legal",
            &b"\x1b[1;4;31mX"[..],
        ),
        (
            "an unknown final is dropped by everyone",
            &b"\x1b[1;2;3YX"[..],
        ),
    ] {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        assert!(
            seen.unanimous(Surface::Parser),
            "A7 {name}: not unanimous — {:?}",
            (&seen.mt[0], &seen.wez[0], &seen.qw[0])
        );
    }
}

/// **A8 — OSC, BEL- and ST-terminated.** Listed by nothing (`ADDENDUM.md` §3.3). The
/// terminator question has an aimed probe one row over —
/// `j2_osc4_query_framing_and_terminator_echo` measures the *echo* — so what is missing, and
/// asked here, is the framing itself: does each terminator end the string, and does the text
/// after it land on the grid?
#[test]
fn a8_osc_framing_ends_on_both_terminators_and_the_text_after_it_lands() {
    report_lineage_sweep(
        "A8",
        Surface::Parser,
        &[
            ("BEL terminates", b"\x1b]0;title\x07X"),
            ("ST terminates", b"\x1b]0;title\x1b\\X"),
            ("an empty OSC, BEL", b"\x1b]\x07X"),
            ("an empty OSC, ST", b"\x1b]\x1b\\X"),
            ("a numeric-only OSC", b"\x1b]0\x07X"),
            ("semicolons inside the payload", b"\x1b]0;a;b;c\x07X"),
            ("an unknown OSC number", b"\x1b]99999;junk\x07X"),
            (
                "OSC 8 hyperlink open and close",
                b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07X",
            ),
            ("CAN aborts the string", b"\x1b]0;title\x18X"),
            ("SUB aborts the string", b"\x1b]0;title\x1aX"),
            ("an unterminated OSC swallows the rest", b"\x1b]0;titleX"),
            (
                "a long payload still ends cleanly",
                b"\x1b]0;aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\x07X",
            ),
        ],
    );

    // **The 8-bit terminator, and it is a decision rather than a defect.** `0x9C` is `ST` in
    // the ECMA-48 8-bit reading and invalid UTF-8 in ours. wezterm honours it; we, rio and
    // both ghostty readers do not. That is A4's primary semantics, which REMEDIATION §1.6
    // Group 1 keeps deliberately — *"two independent lineages agree with MetalTerm; wezterm is
    // the outlier"* — so this is `INTENTIONALLY_DIFFERENT`, and the assertions pin which side
    // each engine is on rather than calling either wrong.
    let eight = lineage_rows(b"\x1b]0;title\x9cX", SWEEP_COLS, SWEEP_ROWS);
    eight.report("A8 8-bit ST (0x9C) — A4's decision, seen from the OSC side");
    assert_eq!(
        eight.wez[0], "X",
        "wezterm should honour 0x9C as an 8-bit ST"
    );
    assert!(
        eight.mt[0].is_empty(),
        "we should treat 0x9C as invalid UTF-8, not as ST (REMEDIATION §1.6 Group 1)"
    );
    assert_eq!(
        eight.qw[0], eight.mt[0],
        "the ghostty lineage should be on our side of A4's decision"
    );
    assert!(
        !eight.ours_alone(Surface::Parser),
        "we are not alone here: the ghostty lineage holds our reading"
    );
}

/// **A9 — DCS hook / put / unhook framing.** §17: *"partly exercised through I8/I9's DCS
/// replies, never as framing in its own right"*. The replies test what comes back; this tests
/// what the grid does, which is the half that can lose characters.
#[test]
fn a9_dcs_framing_consumes_the_payload_on_every_lineage() {
    let over_the_payload_limit =
        [b"\x1bPq".to_vec(), vec![b'z'; 70_000], b"\x1b\\X".to_vec()].concat();
    report_lineage_sweep(
        "A9",
        Surface::Parser,
        &[
            ("a known DCS, ST-terminated", b"\x1bP$q m\x1b\\X"),
            ("an unknown final", b"\x1bP1;2|payload\x1b\\X"),
            ("no parameters", b"\x1bPqpayload\x1b\\X"),
            ("an empty payload", b"\x1bPq\x1b\\X"),
            ("an empty DCS", b"\x1bP\x1b\\X"),
            ("intermediates in the DCS", b"\x1bP0;1$rpayload\x1b\\X"),
            ("ESC inside the payload is not ST", b"\x1bPq a\x1bb \x1b\\X"),
            ("a payload containing a CSI", b"\x1bPq\x1b[31m\x1b\\X"),
            ("CAN aborts the string", b"\x1bPqpayload\x18X"),
            ("SUB aborts the string", b"\x1bPqpayload\x1aX"),
            (
                "a payload past our DCS_PAYLOAD_LIMIT",
                &over_the_payload_limit,
            ),
            ("two DCS strings in a row", b"\x1bPqa\x1b\\\x1bPqb\x1b\\X"),
        ],
    );

    // BEL does **not** terminate a DCS — it terminates an OSC. A parser sharing one string
    // state between the two would end here and print the rest, and that is the failure this
    // asserts against. Unanimous on every lineage.
    let bel = lineage_rows(b"\x1bPqzzz\x07X", SWEEP_COLS, SWEEP_ROWS);
    bel.report("A9 BEL inside a DCS — an OSC terminator, not a DCS one");
    assert!(
        bel.mt[0].is_empty(),
        "BEL ended our DCS and the trailing X printed"
    );
    assert!(
        bel.unanimous(Surface::Parser),
        "the lineages disagree about BEL inside a DCS"
    );

    // An unterminated DCS swallows everything after it, on every lineage — the shape
    // `k7_unterminated_apc_pm_sos_swallow_the_rest` asserts for the other string types.
    let open = lineage_rows(b"\x1bPqzzzX", SWEEP_COLS, SWEEP_ROWS);
    assert!(
        open.mt[0].is_empty(),
        "an unterminated DCS did not swallow the trailing text"
    );
    assert!(
        open.unanimous(Surface::Parser),
        "the lineages disagree about an unterminated DCS"
    );
}

// -------------------------------------------- B1–B4, B6, B8, B9, B13 ---
// Eight rows on the text layer, where **rio is a witness again** — width, marks and charset
// mapping are `mt-core`'s own code and rio's own crates, not a shared parser. Two reader
// limits bite here instead, and each is handled by naming it rather than by hoping:
//
// - **qwertty cannot see a wide cell** (`SEM-C:1173`). Every wide-pair case below uses
//   `three_rows` — mt, rio, wez, gh — exactly as this session's block instructs.
// - **libghostty cannot see a combining mark** (measured here;
//   `control_the_ghostty_row_reader_cannot_see_a_combining_mark`). Every mark case sets
//   `gh: None` by hand, which is the container's word for *not witnessed*.

/// **B1 — printable ASCII to cells.** The bulk path (`flush_print_run`), asked for the whole
/// printable range, the wrap it causes and the boundaries a run-based writer can get wrong.
#[test]
fn b1_printable_ascii_lands_in_cells_and_wraps_identically() {
    let whole_range: Vec<u8> = (0x20u8..=0x7e).collect();
    report_lineage_sweep(
        "B1",
        Surface::Text,
        &[
            ("the whole printable range", &whole_range),
            (
                "a run that exactly fills a row",
                &b"a".repeat(SWEEP_COLS as usize),
            ),
            (
                "a run one character past a row",
                &b"a".repeat(SWEEP_COLS as usize + 1),
            ),
            (
                "a run that fills the screen",
                &b"b".repeat(SWEEP_COLS as usize * SWEEP_ROWS as usize),
            ),
            ("space is a printable character", b"a b"),
            ("DEL is not printed", b"a\x7fb"),
            ("a run interrupted by a CSI and resumed", b"abc\x1b[31mdef"),
            ("a run interrupted by a cursor move", b"abc\x1b[1;1Hz"),
        ],
    );

    // The caret after a run that exactly fills a row: deferred wrap, not a new row. This is
    // the boundary a bulk writer gets wrong, and the grid alone cannot show it.
    let filled = lineage_cursor(&b"a".repeat(SWEEP_COLS as usize), SWEEP_COLS, SWEEP_ROWS);
    filled.report("B1 the caret after a run that exactly fills a row");
    assert!(
        filled.unanimous(Surface::Text),
        "the lineages disagree about the deferred wrap after a full row"
    );
}

/// **B2 — a wide character occupies two columns.** `Three`, not `Four`: qwertty's
/// `dump_string` omits the spacer (`SEM-C:1173`,
/// `control_the_qwertty_reader_drops_the_wide_char_spacer`), so its row text cannot answer
/// this question and counting it would be counting a reader artifact as a witness.
#[test]
fn b2_a_wide_character_takes_two_columns_on_every_engine_that_can_say_so() {
    for (name, bytes) in [
        ("an ideograph between two letters", "a\u{65e5}b"),
        ("three ideographs in a row", "\u{65e5}\u{672c}\u{8a9e}"),
        ("a fullwidth form", "a\u{ff01}b"),
        (
            "a wide character after a cursor move",
            "\u{1b}[1;5H\u{65e5}",
        ),
        (
            "a wide character overwritten by a narrow one",
            "\u{65e5}\u{1b}[1;1Hx",
        ),
        (
            "a narrow character overwritten by a wide one",
            "abcd\u{1b}[1;1H\u{65e5}",
        ),
    ] {
        let seen = three_rows(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        println!(
            "B2 {name}: mt {:?} · rio {:?} · wez {:?} · gh {:?}",
            seen.mt[0],
            seen.rio[0],
            seen.wez[0],
            seen.gh.as_ref().map(|r| r[0].clone())
        );
        assert!(
            !seen.ours_alone(),
            "B2 {name}: the witnesses agree against us — {:?}",
            seen.mt[0]
        );
    }

    // The column arithmetic itself, which the row is actually about: two columns consumed,
    // and the spacer is a spacer rather than a second copy.
    let caret = lineage_cursor("a\u{65e5}b".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    caret.report("B2 the caret after a · wide · b");
    assert_eq!(
        caret.mt,
        (4, 0),
        "a wide character should consume two columns"
    );
    assert!(
        caret.unanimous(Surface::Text),
        "the lineages disagree about a wide character's column cost"
    );

    // **The last-column case is `R2x-05`, and the fourth lineage now answers it.** wezterm
    // places the pair split across the edge where every other engine blanks the column and
    // wraps. Recorded here because R2x-05 waits on D-07 and its instrument half is R4e's: the
    // reading was 2-1 when it was filed and it is **3-1** now, all three against wezterm.
    let edge = three_rows("\u{1b}[1;20H\u{65e5}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    println!(
        "B2/R2x-05 a wide pair at the last column: mt {:?} · rio {:?} · wez {:?} · gh {:?}",
        edge.mt[0],
        edge.rio[0],
        edge.wez[0],
        edge.gh.as_ref().map(|r| r[0].clone())
    );
    assert!(
        edge.mt[0].trim_end().is_empty(),
        "we should blank the last column and wrap the pair"
    );
    assert_eq!(edge.rio[0], edge.mt[0], "rio should wrap the pair as we do");
    assert!(
        edge.wez[0].contains('\u{65e5}'),
        "wezterm should still split the pair at the edge (R2x-05)"
    );
    if let Some(gh) = &edge.gh {
        assert_eq!(
            gh[0], edge.mt[0],
            "libghostty should wrap the pair as we do — R2x-05 is 3-1, not 2-1"
        );
    }
}

/// **B3 — combining marks attach to the base cell.** `gh: None` throughout: libghostty's row
/// reader returns `cell.codepoint()` and cannot express a mark at all, so it is *not
/// witnessed here* rather than agreeing. rio, wezterm and qwertty can all answer.
#[test]
fn b3_combining_marks_attach_to_the_base_cell_and_cost_no_column() {
    // **R4e:** was a `Lineages` with `gh: None` set by hand at this call site. It is now the
    // registry's `panel_rows(_, blind_to_marks = true)`, which says *why* the reader is not
    // counted — `Seen::Blind`, a present reader that cannot express the axis — and is checked
    // against the measured pin by `the_registrys_blind_declaration_agrees_with_the_measured_pin`.
    let marks = |bytes: &[u8]| panel_rows(bytes, true);
    for (name, bytes) in [
        ("acute on a letter", "e\u{301}X"),
        ("diaeresis on a letter", "u\u{308}X"),
        ("two marks on one base", "e\u{301}\u{308}X"),
        ("a mark on a non-breaking space", "\u{a0}\u{301}X"),
        ("a mark at the start of a row, no base at all", "\u{301}X"),
        (
            "a mark on a blank the caret moved onto",
            "\u{1b}[1;5H\u{301}X",
        ),
        ("a mark after a cursor move", "ab\u{1b}[1;1H\u{301}"),
        (
            "a mark behind a deferred wrap",
            &("a".repeat(SWEEP_COLS as usize) + "\u{301}"),
        ),
    ] {
        let seen = marks(bytes.as_bytes());
        seen.report(&format!("B3 {name}"));
        seen.assert_a_verdict_is_possible(Surface::Text, &format!("B3 {name}"));
        assert_ne!(
            seen.ours_alone(Surface::Text),
            Some(true),
            "B3 {name}: every witnessing lineage agrees against us — {:?}",
            seen.mt
        );
    }

    // A mark costs no column, on every lineage that can read a caret. The caret reader *can*
    // see this even where the row reader cannot, so libghostty is a witness here.
    let caret = lineage_cursor("e\u{301}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    caret.report("B3 the caret after e + acute + X");
    assert_eq!(
        caret.mt,
        (2, 0),
        "a combining mark should consume no column"
    );
    assert!(
        caret.unanimous(Surface::Text),
        "the lineages disagree about a mark's column cost"
    );

    // **`R4c-02`, fixed by session R3e — inverted here in the same change (REMEDIATION §1.4).**
    // This read `assert_eq!(on_a_space.mt[0], " X")` and `assert!(ours_alone(Text))`: a mark on
    // a *plain space* was stored and then discarded on the way out, by the one accessor the
    // renderer's instance builder reads through. `GridSource::cell` now consults the marks
    // before it calls a cell empty (`screen.rs`, the `!cell.occupies_row() && marks[0] ==
    // '\0'` test), so we answer what all three witnesses answer.
    let on_a_space = marks(" \u{301}X".as_bytes());
    on_a_space.report("B3/R4c-02 a mark on a plain space");
    assert_eq!(
        on_a_space.mt.answer("mt")[0],
        " \u{301}X",
        "the mark on a plain space is being dropped again — R4c-02 has regressed"
    );
    for (name, rows) in [
        ("rio", &on_a_space.rio),
        ("wez", &on_a_space.wez),
        ("qw", &on_a_space.qw),
    ] {
        assert_eq!(
            rows.answer(name)[0],
            " \u{301}X",
            "{name} no longer keeps a mark on a space"
        );
    }
    assert_ne!(
        on_a_space.ours_alone(Surface::Text),
        Some(true),
        "we are alone on the mark-on-a-space case again — R4c-02 has regressed"
    );

    // **The row-shape control.** A space with no mark is still a space on every lineage — this
    // pins the reading, not the predicate. The claim that the *predicate* was not widened into
    // "any cell is occupied" is not measurable from a row of text at all, because `our_rows`
    // renders a reported blank and an unreported one identically; it is measured where it can
    // be, in `mt-core`'s own `a_marked_trailing_space_does_not_extend_the_line` and by this
    // fix's injection leaving `mt-core --lib` unmoved.
    let plain = marks("  X".as_bytes());
    println!(
        "B3/R4c-02 negative control — two plain spaces: mt {:?}",
        plain.mt.answer("mt")[0]
    );
    assert_eq!(
        plain.mt.answer("mt")[0],
        "  X",
        "an unmarked space became content — the fix was widened"
    );
    assert_eq!(
        plain.unanimous(Surface::Text),
        Some(true),
        "the lineages disagree about a plain space"
    );

    // **And what the file's existing rule would have said about `R4c-02`.** `Four` carries the
    // ghostty row reader, which cannot see a mark, so with `--features ghostty` on it answered
    // `" X"` — which was *our* answer while the defect stood, and the conviction three engines
    // support disappeared into an agreement. Now that we keep the mark, ghostty's reader is the
    // only one answering `" X"`, so the four-engine rule still reports nothing here — for the
    // opposite reason. Same shape as `R4c-03` one row over, and the reason every mark case here
    // sets `gh: None` by hand.
    let as_four = four_rows(" \u{301}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    if as_four.gh.is_some() {
        assert!(
            !as_four.ours_alone(),
            "libghostty's row reader now sees marks — `R4c-02`'s silencing is closed, and the \
             hand-set `gh: None` above should be revisited"
        );
        println!(
            "B3/R4c-02 the same bytes, two rules: Four::ours_alone = {} · Panel::ours_alone(Text) = {:?}",
            as_four.ours_alone(),
            on_a_space.ours_alone(Surface::Text)
        );
    }

    // **The mechanism, kept because it is what named the site — and inverted with the fix.**
    // The mark was always *stored*: giving the same space anything that made
    // `Cell::occupies_row` answer `true` — a background, an underline, a strike — brought the
    // identical mark back, while **bold**, which is not in that function's
    // `VISIBLE_SPACE_ATTRS` list, left it invisible. That difference *was* the defect: the
    // list decided "nothing here" from `ch`, `bg` and five flags and never consulted the
    // marks, so `GridSource::cell` returned `None` for the bold case alone.
    //
    // All four now read `true`, and the row below is the one that moved. Kept as four cases
    // rather than collapsed into one, because a fix that re-introduced any attribute
    // dependence here would show up as three greens and a red exactly as it did before.
    for (name, bytes, visible) in [
        ("a background", "\u{1b}[41m \u{301}\u{1b}[0mX", true),
        ("an underline", "\u{1b}[4m \u{301}\u{1b}[0mX", true),
        ("a strike", "\u{1b}[9m \u{301}\u{1b}[0mX", true),
        (
            "bold, which is not in VISIBLE_SPACE_ATTRS — the case R4c-02 was",
            "\u{1b}[1m \u{301}\u{1b}[0mX",
            true,
        ),
    ] {
        let row = trimmed(&our_rows(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS))[0].clone();
        println!("B3/R4c-02 mechanism — space with {name}: {row:?}");
        assert_eq!(
            row.contains('\u{301}'),
            visible,
            "the mechanism moved: a space with {name} should {} the mark",
            if visible { "show" } else { "hide" }
        );
    }

    // Behind a wide trail: the mark must reach the *lead* cell, not the spacer. `Three`,
    // because a wide pair is involved.
    let behind_wide = three_rows("\u{65e5}\u{301}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    println!(
        "B3 mark behind a wide trail: mt {:?} · rio {:?} · wez {:?}",
        behind_wide.mt[0], behind_wide.rio[0], behind_wide.wez[0]
    );
    assert!(
        behind_wide.mt[0].starts_with("\u{65e5}\u{301}"),
        "the mark did not attach to the wide lead cell"
    );
    assert_eq!(
        behind_wide.rio[0], behind_wide.mt[0],
        "rio attaches the mark elsewhere"
    );
    assert_eq!(
        behind_wide.wez[0], behind_wide.mt[0],
        "wezterm attaches the mark elsewhere"
    );
}

/// **B4 — combining-mark depth.** Pass 1 graded this `PARTIAL` and named the reason:
/// `MAX_MARKS = 3` (`screen.rs:55`), *"deliberate and measured … paired with the atlas cap"*
/// (`MATRIX:167`, `MATRIX:582`). So the verdict to reach is **not** whether the cap should
/// exist — that is a design choice with its own R7 ranking — but whether it is implemented
/// correctly: exactly three kept, the surplus dropped without damaging the base, the column
/// arithmetic unaffected, and the caret where every other engine leaves it.
#[test]
fn b4_the_three_mark_cap_keeps_exactly_three_and_drops_the_rest_cleanly() {
    let row_of = |bytes: &[u8]| trimmed(&our_rows(bytes, SWEEP_COLS, SWEEP_ROWS))[0].clone();
    let marks_in = |row: &str| {
        row.chars()
            .filter(|c| ('\u{300}'..='\u{36f}').contains(c))
            .count()
    };

    // The cap holds from below and at the boundary, and it clamps rather than corrupts.
    for (n, kept) in [(0usize, 0usize), (1, 1), (2, 2), (3, 3), (4, 3), (8, 3)] {
        let mut bytes = String::from("e");
        for i in 0..n {
            bytes.push(char::from_u32(0x300 + i as u32).expect("a combining mark"));
        }
        bytes.push('X');
        let row = row_of(bytes.as_bytes());
        assert_eq!(
            marks_in(&row),
            kept,
            "{n} marks should leave {kept} on the cell — got {row:?}"
        );
        assert!(
            row.starts_with('e'),
            "{n} marks damaged the base character: {row:?}"
        );
        assert!(
            row.ends_with('X'),
            "{n} marks displaced the character after them: {row:?}"
        );
    }

    // The surplus costs no column and moves no caret — the failure mode that would push a
    // whole accented line right of where the program drawing it believes it is.
    for n in [0usize, 3, 4, 8] {
        let mut bytes = String::from("e");
        for i in 0..n {
            bytes.push(char::from_u32(0x300 + i as u32).expect("a combining mark"));
        }
        let seen = lineage_cursor(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        assert_eq!(
            seen.mt,
            (1, 0),
            "{n} marks moved our caret off the base's column"
        );
        assert!(
            seen.unanimous(Surface::Text),
            "{n} marks: the lineages disagree about a mark's column cost — {:?}",
            (seen.mt, seen.wez, seen.qw, seen.gh)
        );
    }

    // The cap is `MAX_MARKS`, and the divergence past it is the documented one. Named so the
    // row's verdict cannot be read as "we match the oracles here" — we do not, deliberately.
    let four = trimmed(&qw_rows(
        "e\u{300}\u{301}\u{302}\u{303}".as_bytes(),
        SWEEP_COLS,
        SWEEP_ROWS,
    ));
    assert_eq!(
        marks_in(&four[0]),
        4,
        "qwertty should carry a fourth mark where we cap at three"
    );
}

/// **The measurement `R4b-05` predicted, on a second axis, and it is the fourth witness that
/// causes it.** Filed as `R4c-03`.
///
/// `Four::ours_alone` requires `rio == wez == qw == gh`. On the mark axis rio, wezterm and
/// qwertty all carry a fourth mark and we do not — a textbook conviction. `gh_rows` cannot see
/// a mark at all, so with `--features ghostty` on it answers `"eX"`, the equality fails, and
/// the comparison reports **no verdict** on a divergence three engines agree about.
///
/// So the conviction is present or absent depending on a **build flag**, and the direction is
/// the dangerous one: turning the third lineage *on* is what silences it. R1e's own note says
/// a witness added to a unanimity rule "can only ever make a conviction rarer"; this is the
/// measured instance where what it withholds is a true one.
///
/// Both states are constructed here from the same readings rather than from two builds, so the
/// measurement stands whether or not the feature is on.
#[test]
fn b4_the_fourth_reader_withholds_the_conviction_the_other_three_produce() {
    let bytes = "e\u{300}\u{301}\u{302}\u{303}X".as_bytes();
    let full = four_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
    full.report("B4/R4c-03 four combining marks");

    let without_ghostty = Four {
        mt: full.mt.clone(),
        rio: full.rio.clone(),
        wez: full.wez.clone(),
        qw: full.qw.clone(),
        gh: None,
    };
    assert!(
        without_ghostty.ours_alone(),
        "the premise moved: rio, wezterm and qwertty no longer agree against us past the mark cap"
    );

    if full.gh.is_some() {
        assert!(
            !full.ours_alone(),
            "libghostty's row reader now sees combining marks — `R4c-03` is closed and this test \
             should be inverted along with the hand-set `gh: None` on every mark axis above"
        );
        assert!(
            full.witnesses_split(),
            "with the ghostty reader present the witnesses should split"
        );
        println!(
            "B4/R4c-03 the same divergence, two verdicts: without libghostty ours_alone = true, \
             with it ours_alone = {} — the flag, not the code, decides",
            full.ours_alone()
        );
    }

    // **R4e — what the registry answers on the same bytes, and why this test was extended
    // rather than inverted.** `Four` is unchanged and everything above still holds: it is the
    // measurement of the hole, and it stays true at `Four`'s other call sites. What changed is
    // that this axis's *verdict* no longer comes from `Four`. `Panel` is told libghostty's row
    // reader is `Blind` here — a declaration checked against a measured pin — excludes it
    // instead of letting its answer break the equality, and convicts on three lineages.
    //
    // The whole of `R4c-03` is the last assertion: the same number with the feature and
    // without it. The flag no longer decides.
    let registry = panel_rows(bytes, true);
    registry.report("B4/R4c-03 the same bytes through the reader registry");
    assert_eq!(
        registry.live_lineages(Surface::Text),
        3,
        "the mark axis should witness on three lineages — {:?}",
        registry.witnessing_lineages(Surface::Text)
    );
    assert_eq!(
        registry.ours_alone(Surface::Text),
        Some(true),
        "the registry must reach the conviction `Four` withholds, and reach it identically \
         with `--features ghostty` and without it"
    );
}

/// **B6 — variation selectors.** Pass 1: `PARTIAL`, *"VS is width 0 so it is stored as a mark,
/// but no presentation switch is modelled"* (`MATRIX:169`). Measured, that description is
/// right about us and **only one engine of the four models the switch**.
///
/// Note for the record: this session's own block cites `R0x-01`'s "B6 five-engine sweep" as the
/// precondition to read before grading B6. That row is `oracle-divergences.md`'s **B6** — the
/// rewrap caret line, `+1`/`+0` — a different id namespace from this matrix row, so it does not
/// bear on variation selectors at all. Recorded in `ADDENDUM.md` §3.3; this row is graded from
/// scratch.
#[test]
fn b6_only_rio_switches_presentation_width_on_a_variation_selector() {
    for (name, bytes, ours) in [
        (
            "VS15 text presentation on a heart",
            "\u{2764}\u{fe0e}X",
            (2u16, 0u16),
        ),
        (
            "VS16 emoji presentation on a heart",
            "\u{2764}\u{fe0f}X",
            (2, 0),
        ),
        ("VS16 on a digit", "1\u{fe0f}X", (2, 0)),
        (
            "VS16 on an already-wide character",
            "\u{65e5}\u{fe0f}X",
            (3, 0),
        ),
        ("a bare VS16 with no base", "\u{fe0f}X", (1, 0)),
    ] {
        let seen = lineage_cursor(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        seen.report(&format!("B6 {name}"));
        assert_eq!(seen.mt, ours, "B6 {name}: our measured state moved");
        assert!(
            !seen.ours_alone(Surface::Text),
            "B6 {name}: every witness agrees against us"
        );
    }

    // The one engine that models it, named. rio widens a VS16 sequence to two columns;
    // wezterm, qwertty and libghostty leave it at the base's own width, as we do. So the
    // `PARTIAL` is real and it is a **1-of-4** capability, not a consensus we are missing —
    // which is what makes it an R7 ranking candidate rather than a defect.
    let vs16 = lineage_cursor("\u{2764}\u{fe0f}X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        vs16.rio,
        (3, 0),
        "rio no longer widens a VS16 sequence — B6's only witness has moved"
    );
    assert_eq!(vs16.wez, vs16.mt, "wezterm should hold our reading of VS16");
    assert_eq!(vs16.qw, vs16.mt, "qwertty should hold our reading of VS16");
    if let Some(gh) = vs16.gh {
        assert_eq!(gh, vs16.mt, "libghostty should hold our reading of VS16");
    }

    // The storage half of Pass 1's description, asserted: the selector is kept as a
    // zero-width mark rather than dropped or given a column.
    let row = trimmed(&our_rows(
        "\u{2764}\u{fe0f}X".as_bytes(),
        SWEEP_COLS,
        SWEEP_ROWS,
    ))[0]
        .clone();
    assert_eq!(
        row, "\u{2764}\u{fe0f}X",
        "the variation selector is not being stored on the base cell"
    );
}

/// **B8 — emoji presentation is two columns.** `Three`, not `Four`: an emoji is a wide pair,
/// and qwertty's dump omits the spacer (`SEM-C:1173`).
#[test]
fn b8_emoji_presentation_is_two_columns_on_every_engine_that_can_say_so() {
    for (name, bytes) in [
        ("a grinning face", "\u{1f600}X"),
        ("a rocket", "\u{1f680}X"),
        ("a watch, wide since Unicode 9", "\u{231a}X"),
        ("an emoji between two letters", "a\u{1f600}b"),
        ("two emoji in a row", "\u{1f600}\u{1f680}"),
        (
            "an emoji at the last column wraps",
            "\u{1b}[1;20H\u{1f600}X",
        ),
    ] {
        let seen = three_rows(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        println!(
            "B8 {name}: mt {:?} · rio {:?} · wez {:?} · gh {:?}",
            seen.mt[0],
            seen.rio[0],
            seen.wez[0],
            seen.gh.as_ref().map(|r| r[0].clone())
        );
        assert!(
            !seen.ours_alone(),
            "B8 {name}: the witnesses agree against us — {:?}",
            seen.mt[0]
        );
    }

    // The column arithmetic, which every reader including qwertty's caret can answer.
    for (name, bytes) in [
        ("grinning face", "\u{1f600}"),
        ("rocket", "\u{1f680}"),
        ("watch", "\u{231a}"),
    ] {
        let seen = lineage_cursor(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        assert_eq!(
            seen.mt,
            (2, 0),
            "B8 {name}: an emoji should consume two columns"
        );
        assert!(
            seen.unanimous(Surface::Text),
            "B8 {name}: the lineages disagree — {:?}",
            (seen.mt, seen.rio, seen.wez, seen.qw, seen.gh)
        );
    }
}

/// **B9 — DEC special graphics through G0 and G1 (SCS).** Both designation paths, the
/// `SO`/`SI` shift, and the boundary the row's own note implies: the mapping covers a
/// *range* of ASCII and must leave everything outside it alone.
#[test]
fn b9_dec_special_graphics_maps_through_both_g0_and_g1() {
    report_lineage_sweep(
        "B9",
        Surface::Text,
        &[
            ("G0 designated, no shift needed", b"\x1b(0lqk"),
            ("G0 back to ASCII", b"\x1b(0lqk\x1b(Blqk"),
            ("G1 designated, reached by SO", b"\x1b)0\x0elqk\x0flqk"),
            ("SI returns to G0", b"\x1b)0\x0el\x0fl"),
            (
                "G0 line drawing survives a cursor move",
                b"\x1b(0l\x1b[1;5Hq",
            ),
            ("the whole mapped range", b"\x1b(0jklmnqtuvwx"),
            ("characters outside the mapped range", b"\x1b(0ABC123"),
            ("a space is not remapped", b"\x1b(0l l"),
            (
                "G0 line drawing across a wrap",
                &[b"\x1b(0".to_vec(), b"q".repeat(SWEEP_COLS as usize + 3)].concat(),
            ),
        ],
    );

    // The mapping is real rather than a pass-through: `q` must not read back as `q`.
    let drawn = trimmed(&our_rows(b"\x1b(0q", SWEEP_COLS, SWEEP_ROWS))[0].clone();
    assert_eq!(
        drawn, "\u{2500}",
        "`ESC ( 0` then `q` should draw a horizontal line, not the letter"
    );
    let plain = trimmed(&our_rows(b"q", SWEEP_COLS, SWEEP_ROWS))[0].clone();
    assert_eq!(
        plain, "q",
        "the control half: without the designation `q` is a letter"
    );
}

/// **B13 — the width table.** Pass 1 recorded the source (`unicode-width` 0.2.2) at MEDIUM
/// confidence with the note *"version skew between engines is a real divergence source but was
/// not measured here"* (`MATRIX:176`). This measures it, and the first thing it establishes is
/// that **there is no version skew to measure**: no other engine uses this crate at all.
/// `crates/mt-oracle/Cargo.lock` — rio carries `rio-grapheme-width` + `rio-unicode`, wezterm
/// `finl_unicode` through `wezterm-cell`, and the ghostty lineage its own generated tables.
/// Four engines, four tables.
///
/// So the row's question becomes answerable in the only way that can charge anything to us:
/// **is our grid faithful to the table we declare?** Every disagreement below is then the other
/// engine's table by construction, and none of them is ours.
#[test]
fn b13_our_column_widths_are_the_table_we_declare() {
    use unicode_width::UnicodeWidthChar;

    // The advance a character costs, read from the caret: `a` first so a zero-width character
    // has a base to attach to, and the leading `a`'s own column subtracted back out.
    let advance = |c: char| {
        let mut bytes = String::from("a");
        bytes.push(c);
        lineage_cursor(bytes.as_bytes(), SWEEP_COLS, SWEEP_ROWS)
    };

    let mut divergent = Vec::new();
    for c in [
        'a',
        '\u{e9}',
        '\u{416}',
        '\u{2192}', // ordinary narrow
        '\u{65e5}',
        '\u{ff01}',
        '\u{1f600}',
        '\u{231a}', // wide
        '\u{301}',
        '\u{200d}',
        '\u{fe0f}',
        '\u{fe0e}', // zero width
        '\u{ad}',
        '\u{2e3a}',
        '\u{1160}',
        '\u{a9}',    // the four the engines argue about
        '\u{1f97a}', // Unicode 11, the version-skew probe
    ] {
        // Our grid must equal `char_width`, and `char_width` must equal the declared table
        // under its own documented mapping (`None`/`0` → 0, `1` → 1, anything else → 2).
        let table = match UnicodeWidthChar::width(c) {
            Some(0) | None => 0u16,
            Some(1) => 1,
            Some(_) => 2,
        };
        assert_eq!(
            u16::from(mt_core::width::char_width(c)),
            table,
            "U+{:04X}: `char_width` disagrees with `unicode-width` 0.2.2, which is the table it wraps",
            c as u32
        );
        let seen = advance(c);
        assert_eq!(
            seen.mt.0 - 1,
            table,
            "U+{:04X}: our grid advanced {} columns where our own table says {table}",
            c as u32,
            seen.mt.0 - 1
        );
        let theirs = [
            ("rio", seen.rio.0 - 1),
            ("wez", seen.wez.0 - 1),
            ("qw", seen.qw.0 - 1),
        ];
        let gh = seen.gh.map(|c| c.0 - 1);
        if theirs.iter().any(|(_, w)| *w != table) || gh.is_some_and(|w| w != table) {
            divergent.push(format!(
                "U+{:04X} ours {table} · {theirs:?} · gh {gh:?}",
                c as u32
            ));
        }
    }
    println!(
        "B13 codepoints where an engine's table differs from ours:\n    {}",
        divergent.join("\n    ")
    );

    // **The three divergences, pinned by name.** Each is the other engine's table answering a
    // different question from `unicode-width` 0.2.2 — not our code failing to read its own.
    // Asserted individually so a change in any engine reddens rather than passing under a count.
    let soft_hyphen = advance('\u{ad}');
    assert_eq!(
        soft_hyphen.mt.0 - 1,
        0,
        "U+00AD: `unicode-width` 0.2.2 says 0 and so should our grid"
    );
    assert_eq!(
        soft_hyphen.rio.0 - 1,
        1,
        "U+00AD: rio's table no longer says 1"
    );
    let two_em_dash = advance('\u{2e3a}');
    assert_eq!(
        two_em_dash.mt.0 - 1,
        1,
        "U+2E3A: `unicode-width` 0.2.2 says 1 and so should our grid"
    );
    assert_eq!(
        two_em_dash.qw.0 - 1,
        2,
        "U+2E3A: the ghostty lineage's table no longer says 2"
    );
    let hangul_filler = advance('\u{1160}');
    assert_eq!(
        hangul_filler.mt.0 - 1,
        0,
        "U+1160: `unicode-width` 0.2.2 says 0 and so should our grid"
    );

    // The control METHOD §6 asks for: the reader can say all three widths, or "we match the
    // table" would be a reader stuck at one answer.
    assert_eq!(advance('a').mt.0 - 1, 1, "the width reader cannot report 1");
    assert_eq!(
        advance('\u{65e5}').mt.0 - 1,
        2,
        "the width reader cannot report 2"
    );
    assert_eq!(
        advance('\u{301}').mt.0 - 1,
        0,
        "the width reader cannot report 0"
    );
}

/// **"rio is us on the parser surface" is a claim about this repository's evidence base, so it is
/// measured here rather than quoted.** `SEM-C:1172` states it from rio's side; this states it
/// from ours, over the whole corpus the A rows above are graded on.
///
/// The number is what `ADDENDUM.md` §3.3 rests on, and the shape of the exception matters as much
/// as the count: where rio *does* leave our answer it is the two vte versions differing about
/// invalid UTF-8, not `mt-core` differing from anything. So counting rio as a witness on a parser
/// row does not weaken a verdict — it replaces it with none, because `ours_alone` needs
/// `mt != rio` and that is false almost everywhere on this surface.
#[test]
fn rio_holds_our_answer_across_the_parser_corpus() {
    let over_the_payload_limit =
        [b"\x1bPq".to_vec(), vec![b'z'; 70_000], b"\x1b\\X".to_vec()].concat();
    let corpus: Vec<&[u8]> = vec![
        // A1
        b"hello, world",
        "caf\u{e9}!".as_bytes(),
        "a\u{3a9}b".as_bytes(),
        "a\u{1d518}b".as_bytes(),
        "a\u{10ffff}b".as_bytes(),
        "a\u{7ff}b".as_bytes(),
        "a\u{800}b".as_bytes(),
        "a\u{10000}b".as_bytes(),
        // A3
        b"a\x07b",
        b"\x08X",
        b"abc\x08X",
        b"\x09X",
        b"ab\x0bX",
        b"ab\x0cX",
        b"abc\rX",
        b"\x1b)0\x0eqqq\x0fqqq",
        b"\x0eqqq\x0fzz",
        b"abc\r\nX",
        // A5
        b"\x1b(0qq\x1b(Bqq",
        b"\x1b)0\x0eqq\x0fqq",
        b"\x1b%Gab",
        b"\x1b#3abc",
        b"\x1b#5abc",
        b"\x1b F ab",
        b"\x1b G ab",
        b"\x1b$@ab",
        b"\x1b((Bqq",
        b"\x1b*0qq",
        b"\x1b+0qq",
        b"\x1b#8",
        // A6
        b"\x1b[4:3mX",
        b"\x1b[4:0mX",
        b"\x1b[4::3mX",
        b"\x1b[38:2::255:0:0mX",
        b"\x1b[38:5:196mX",
        b"\x1b[1:2HX",
        b"\x1b[1;4:3;31mX",
        b"\x1b[4:mX",
        b"\x1b[:mX",
        // A7
        b"\x1b[3;5H",
        b"\x1b[!!!3;5H",
        b"\x1b[99999999;5H",
        b"\x1b[3;5;1H",
        b"\x1b[5;1G",
        b"abcde\x1b[1;1H\x1b[2;1@",
        b"abcde\x1b[1;3H\x1b[0;1K",
        b"\x1b[1;4;31mX",
        b"\x1b[1;2;3YX",
        // A8
        b"\x1b]0;title\x07X",
        b"\x1b]0;title\x1b\\X",
        b"\x1b]\x07X",
        b"\x1b]0\x07X",
        b"\x1b]0;a;b;c\x07X",
        b"\x1b]99999;junk\x07X",
        b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07X",
        b"\x1b]0;title\x18X",
        b"\x1b]0;title\x1aX",
        b"\x1b]0;titleX",
        b"\x1b]0;title\x9cX",
        // A9
        b"\x1bP$q m\x1b\\X",
        b"\x1bP1;2|payload\x1b\\X",
        b"\x1bPqpayload\x1b\\X",
        b"\x1bPq\x1b\\X",
        b"\x1bP\x1b\\X",
        b"\x1bP0;1$rpayload\x1b\\X",
        b"\x1bPq a\x1bb \x1b\\X",
        b"\x1bPq\x1b[31m\x1b\\X",
        b"\x1bPqpayload\x18X",
        b"\x1bPqpayload\x1aX",
        &over_the_payload_limit,
        b"\x1bPqa\x1b\\\x1bPqb\x1b\\X",
        b"\x1bPqzzz\x07X",
        b"\x1bPqzzzX",
        // the exception, kept in so the count below is over everything
        b"a\xc0\x80b",
        b"a\xed\xa0\x80b",
        b"a\xf5\x80\x80\x80b",
    ];

    let mut rio_differs = Vec::new();
    for bytes in &corpus {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        let caret = lineage_cursor(bytes, SWEEP_COLS, SWEEP_ROWS);
        if seen.mt != seen.rio || caret.mt != caret.rio {
            rio_differs.push(show(bytes));
        }
    }
    println!(
        "parser corpus: {} cases, rio holds our answer in {}, differs in {} — {:?}",
        corpus.len(),
        corpus.len() - rio_differs.len(),
        rio_differs.len(),
        rio_differs
    );
    // **Measured: 9 of 76, and none of the nine is rio independently witnessing our parser.**
    // Written as an exact list rather than a count, because the *kind* of each exception is what
    // the claim rests on and a bare number would let a new one slip in unexamined:
    //
    // * three are the **two vte versions** counting maximal subparts of invalid UTF-8 differently
    //   — a difference between 0.14 and 0.15, not between `mt-core` and anything;
    // * `ESC # 8` is a **handler rio has and we do not** — matrix row **R5**, `NO` / `MISSING`,
    //   so it is a recorded capability gap and not a parser divergence;
    // * `HT` is a **rio storage quirk**: it writes a literal `\t` into the landed cell where we,
    //   wezterm and qwertty all leave a blank, so it is visible in rio's dump and nowhere else;
    // * **four are `R4c-01`, added by session R3e, and they are the one kind that runs the other
    //   way**: rio still honours a surplus parameter on a fixed-arity final because that is what
    //   vte's 32-parameter rule leaves it doing, and we no longer do. It is still not rio
    //   witnessing our parser — it is rio holding the reading we left, which is the same fact
    //   about shared ancestry seen from the far side. `SEM-C:1172`'s claim is unchanged in
    //   substance and its arithmetic is not: 71 of 76 rather than 71 of 71.
    //
    // The five-entry version of this list is what corrected the first draft of `ADDENDUM.md`
    // §3.3, which said three.
    let expected = [
        "\tX",
        "\\e#8",
        "\\e[3;5;1H",
        "\\e[5;1G",
        "abcde\\e[1;1H\\e[2;1@",
        "abcde\\e[1;3H\\e[0;1K",
        "a\u{fffd}\u{fffd}b",
        "a\u{fffd}\u{fffd}\u{fffd}b",
        "a\u{fffd}\u{fffd}\u{fffd}\u{fffd}b",
    ];
    assert_eq!(
        rio_differs, expected,
        "the parser-surface premise has moved: rio leaves our answer on a case not in the list \
         above. Re-read `SEM-C:1172` and `ADDENDUM.md` §3.3 before trusting any A verdict — every \
         one of them is graded on two lineages *because* rio is not one of them"
    );

    // The other half of the control: the container is not simply reporting "everything agrees".
    // It read `R4c-01` until session R3e fixed that row, at which point a control resting on a
    // live defect stopped working — the reason a control is picked for what it *measures* and
    // not for what is convenient. `ESC # 8` replaces it: a handler rio, wezterm and qwertty all
    // have and we do not (matrix row **R5**, `NO`/`MISSING`), so the reader still has to be
    // able to say "ours alone" for this test to mean anything.
    for (row, bytes) in [("R5/DECALN", &b"\x1b#8"[..])] {
        let seen = lineage_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
        seen.report(&format!("parser-corpus control {row}"));
        assert!(
            seen.ours_alone(Surface::Parser),
            "{row}: the corpus reader cannot see a conviction"
        );
        assert_ne!(
            seen.rio, seen.mt,
            "{row}: rio agrees with us, so this is not a conviction at all"
        );
    }
}

// ================================================= H. modes · J. OSC ===
// Session **R4d**, Pass 2 completion for groups H and J. Appended past the end for the
// reason R4c's section states: inserting these where they belong topically would shift
// every anchor another row cites, and appending shifts nothing.

// ------------------------------------------ the mode bit, as each engine models it ---

/// One mode's bit in one engine's model.
///
/// **`Unmodelled` is not `Is(false)`** and the distinction is the whole reason this type
/// exists rather than a bare `bool`. `oracle.rs`'s mode gate already measured what happens
/// without it: an engine that answers a constant "reset" is indistinguishable from one that
/// tracks the mode and finds it reset, and the consensus rule convicts on the coincidence.
/// Nine of twenty private modes are in that state for at least one witness there — the
/// `deaf_modes` list — and three of them are R4d's rows.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Bit {
    /// The engine models this mode and its model holds this value.
    Is(bool),
    /// The engine has no such mode. A capability fact, never an answer, and never equal to
    /// `Is(false)`.
    Unmodelled,
    /// The engine answered, and answered the **same thing after `h` as after `l`**. Its
    /// reply is a constant, not a reading, and a constant cannot witness anything.
    ///
    /// **This is the variant `Unmodelled` alone would have missed, and it was measured
    /// rather than anticipated.** wezterm answers `?2026` from a hard-coded `false` with a
    /// source comment saying so — status `2`, not status `0` — so it presents as an engine
    /// that models the mode and holds it reset. Counting it left `?2026` looking like two
    /// modelling lineages when it has one. Same shape as `R4b-05`'s `?12`, which is the row
    /// that wants this made general; here it is applied to one axis, which is what that
    /// row's own "narrow fix" note asks a session to do until it lands.
    Pinned,
}

/// One mode read five ways, each engine asked in the **one vocabulary it has**.
///
/// **The mixing is deliberate and it is what un-deafens three of this session's rows.**
/// `oracle.rs`'s gate asks every engine by `DECRQM`, which is right for "what does a program
/// that probes get told" and wrong for "does the engine model the mode at all": rio carries
/// `APP_KEYPAD` in its mode word and never reports it, so `?66` reads as a mode rio does not
/// have. Reading the *field* where an engine exposes one and the *reply* where it does not is
/// the shape `alternate_scroll_defaults_on_in_every_engine_that_models_it` already uses in
/// `oracle.rs`, and its doc comment defends it: each default comes off a constructed engine
/// rather than off a quoted source line.
///
/// Who is read how, and why:
///
/// | engine | read | why |
/// | --- | --- | --- |
/// | `mt` | `DECRQM` | the program-visible answer, and the half the H rows are actually about |
/// | `rio` | `Crosswords::mode()` bitflags | its `DECRQM` arm reports a strict subset of what it models |
/// | `wez` | `DECRQM` | `wezterm-term` exposes no public mode accessor; the reply is the only reading there is |
/// | `qw` | `modes.get()` | ghostty's mode table, ported |
/// | `gh` | `Terminal::mode()` | ghostty's own, through the C ABI |
///
/// `gh: None` means **not witnessed here** — the crate was built without `--features
/// ghostty` — and is never read as agreement, the rule `Three` and `Four` already obey.
#[derive(Debug)]
struct ModeBits {
    mt: Bit,
    rio: Bit,
    wez: Bit,
    qw: Bit,
    gh: Option<Bit>,
}

impl ModeBits {
    fn report(&self, label: &str) {
        println!(
            "{label}: mt {:?} · rio {:?} · wez {:?} · qw {:?} · gh {:?}",
            self.mt, self.rio, self.wez, self.qw, self.gh
        );
    }

    /// The ghostty lineage's vote: one entry when its two readers agree (or when only
    /// `qwertty` is present), **both** when they split — `Lineages::ghostty_family`'s rule,
    /// for the same reason. A split lineage cannot support a consensus.
    fn ghostty_family(&self) -> Vec<Bit> {
        match self.gh {
            Some(g) if g != self.qw => vec![self.qw, g],
            _ => vec![self.qw],
        }
    }

    /// Every witness reading, in lineage order. rio **is** a witness here: group H is engine
    /// state, not vte's ground dispatch, so `SEM-C:1172`'s parser-layer exclusion does not
    /// reach it.
    fn witnesses(&self) -> Vec<Bit> {
        let mut w = vec![self.rio, self.wez];
        w.extend(self.ghostty_family());
        w
    }

    /// The witnesses that actually **witness** the mode — the only ones whose agreement can
    /// mean anything. `R4b-05`'s narrow fix, applied per axis: a witness pinned to one answer,
    /// whether because it has no such mode or because it answers a constant, is not a witness,
    /// and counting it is how `?12` left a dead setter green for the length of a session.
    fn modelling_witnesses(&self) -> Vec<bool> {
        self.witnesses()
            .into_iter()
            .filter_map(|b| match b {
                Bit::Is(v) => Some(v),
                Bit::Unmodelled | Bit::Pinned => None,
            })
            .collect()
    }

    /// How many **independent lineages** model this mode. `qwertty` and `libghostty` are one
    /// architecture and vote once (`MATRIX:28-37`), so three readers can be two lineages.
    fn modelling_lineages(&self) -> usize {
        let live = |b: Bit| matches!(b, Bit::Is(_));
        usize::from(live(self.rio))
            + usize::from(live(self.wez))
            + usize::from(self.ghostty_family().into_iter().any(live))
    }

    /// The witnesses that can see this axis at all, named — so a row with one witness can
    /// say which one in its own assertion message rather than in a comment.
    fn witnessing_lineages(&self) -> Vec<&'static str> {
        let live = |b: Bit| matches!(b, Bit::Is(_));
        let mut out = Vec::new();
        if live(self.rio) {
            out.push("rio");
        }
        if live(self.wez) {
            out.push("wez");
        }
        if self.ghostty_family().into_iter().any(live) {
            out.push("ghostty");
        }
        out
    }

    /// The consensus rule, restricted to the witnesses that model the mode, and **refusing
    /// to speak below two independent lineages**. Returns `None` where no verdict can form —
    /// which the caller must handle, rather than reading a quiet `false` as acquittal.
    fn ours_alone(&self) -> Option<bool> {
        if self.modelling_lineages() < 2 {
            return None;
        }
        let w = self.modelling_witnesses();
        let first = *w.first()?;
        Some(w.iter().all(|v| *v == first) && self.mt != Bit::Is(first))
    }

    /// Everything that models the mode agrees, us included.
    fn unanimous(&self) -> Option<bool> {
        if self.modelling_lineages() < 2 {
            return None;
        }
        let w = self.modelling_witnesses();
        let first = *w.first()?;
        Some(w.iter().all(|v| *v == first) && self.mt == Bit::Is(first))
    }
}

/// The mode named in every vocabulary at once.
///
/// `qw` and `gh` are looked up **from the number, by the engine** — `modes::mode_from_int`
/// and `Mode::new` + `Terminal::mode`'s own error — so "this engine has no such mode" is the
/// engine's answer, not this file's opinion. `rio` is the one hand mapping: its mode word is
/// a `bitflags!` block with no lookup by number, so the association is a reading of
/// `rio-vt-0.5.24/src/crosswords/mod.rs:73-113`. That block is a complete list of what rio
/// models, which is what makes a `None` here sound; the control below proves every `Some`
/// actually flips.
struct ModeRef {
    number: u16,
    private: bool,
    rio: Option<rio_vt::crosswords::Mode>,
}

const M_DECCKM: ModeRef = ModeRef {
    number: 1,
    private: true,
    rio: Some(rio_vt::crosswords::Mode::APP_CURSOR),
};
const M_DECNKM: ModeRef = ModeRef {
    number: 66,
    private: true,
    rio: Some(rio_vt::crosswords::Mode::APP_KEYPAD),
};
const M_FOCUS: ModeRef = ModeRef {
    number: 1004,
    private: true,
    rio: Some(rio_vt::crosswords::Mode::FOCUS_IN_OUT),
};
const M_ALT_SCROLL: ModeRef = ModeRef {
    number: 1007,
    private: true,
    rio: Some(rio_vt::crosswords::Mode::ALTERNATE_SCROLL),
};
const M_PASTE: ModeRef = ModeRef {
    number: 2004,
    private: true,
    rio: Some(rio_vt::crosswords::Mode::BRACKETED_PASTE),
};
/// `?2026` has **no bit in rio's mode word at all** — the `bitflags!` block runs
/// `SHOW_CURSOR`..`GRAPHEME_CLUSTER` and synchronised output is not in it. That is why
/// `oracle.rs`'s gate files 2026 as a mode with no live witness, and it is a fact about rio
/// rather than about the reader.
const M_SYNC: ModeRef = ModeRef {
    number: 2026,
    private: true,
    rio: None,
};
const M_LNM: ModeRef = ModeRef {
    number: 20,
    private: false,
    rio: Some(rio_vt::crosswords::Mode::LINE_FEED_NEW_LINE),
};

/// What one `DECRQM` answer means as a model bit. `Silent` and `Malformed` are **not**
/// folded into `Unmodelled`: an engine that says nothing is an instrument failure or a hung
/// client, and turning it into a quiet capability fact is METHOD §6's `0 vs 0` exactly.
fn bit_of(answer: ModeAnswer, who: &str, at: &str) -> Bit {
    match answer {
        ModeAnswer::Set => Bit::Is(true),
        ModeAnswer::Reset => Bit::Is(false),
        ModeAnswer::Unrecognized => Bit::Unmodelled,
        ModeAnswer::Silent => panic!(
            "{who} said nothing at all to DECRQM {at} — a program that probes and waits hangs, and this reader must not record it as a capability"
        ),
        ModeAnswer::Malformed => panic!(
            "{who}'s answer to DECRQM {at} is not a DECRPM — the reader is misparsing, not measuring"
        ),
    }
}

fn qw_mode_bit(term: &qwertty_term_vt::terminal::Terminal, m: &ModeRef) -> Bit {
    match qwertty_term_vt::modes::mode_from_int(m.number, !m.private) {
        Some(mode) => Bit::Is(term.modes.get(mode)),
        None => Bit::Unmodelled,
    }
}

fn gh_mode_bit(bytes: &[u8], m: &ModeRef) -> Option<Bit> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = (bytes, m);
        None
    }
    #[cfg(feature = "ghostty")]
    {
        use libghostty_vt::terminal::{Mode, ModeKind};
        let term = gh_term(SWEEP_COLS, SWEEP_ROWS, bytes);
        let kind = if m.private {
            ModeKind::Dec
        } else {
            ModeKind::Ansi
        };
        Some(match term.mode(Mode::new(m.number, kind)) {
            Ok(value) => Bit::Is(value),
            // libghostty's own refusal: the mode is not in its table.
            Err(_) => Bit::Unmodelled,
        })
    }
}

/// One mode, after `setup`, on every engine that can be asked.
fn mode_bits(m: &ModeRef, setup: &[u8]) -> ModeBits {
    let at = format!("{}{}", if m.private { "?" } else { "" }, m.number);
    let query = format!("\x1b[{}{}$p", if m.private { "?" } else { "" }, m.number);
    let mut asked = setup.to_vec();
    asked.extend_from_slice(query.as_bytes());

    let mt = bit_of(
        parse_mode_answer(&our_reply(&asked), m.number, m.private),
        "mt-core",
        &at,
    );
    let wez = bit_of(
        parse_mode_answer(&wez_reply(&asked), m.number, m.private),
        "wezterm",
        &at,
    );

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, setup);
    let rio = match m.rio {
        Some(flag) => Bit::Is(rio.mode().contains(flag)),
        None => Bit::Unmodelled,
    };

    let mut qw = qw_stream(SWEEP_COLS, SWEEP_ROWS);
    qw.feed(setup);
    let qw = qw_mode_bit(&qw.handler.terminal, m);

    ModeBits {
        mt,
        rio,
        wez,
        qw,
        gh: gh_mode_bit(setup, m),
    }
}

/// **Positive control for the mode-bit reader — METHOD §6.** Every engine that models a mode
/// must be seen saying *both* things about it, or a reader stuck at one value is
/// indistinguishable from agreement. `?25` is the mode `oracle.rs`'s own control uses,
/// because it certainly flips on all four.
#[test]
fn control_the_mode_bit_reader_sees_a_flip_on_every_engine_that_models_it() {
    const M_VISIBLE: ModeRef = ModeRef {
        number: 25,
        private: true,
        rio: Some(rio_vt::crosswords::Mode::SHOW_CURSOR),
    };
    let on = mode_bits(&M_VISIBLE, b"\x1b[?25h");
    let off = mode_bits(&M_VISIBLE, b"\x1b[?25l");
    on.report("control ?25h");
    off.report("control ?25l");
    for (who, a, b) in [
        ("mt", on.mt, off.mt),
        ("rio", on.rio, off.rio),
        ("wez", on.wez, off.wez),
        ("qw", on.qw, off.qw),
    ] {
        assert_eq!(a, Bit::Is(true), "{who} did not read ?25 as set");
        assert_eq!(b, Bit::Is(false), "{who} did not read ?25 as reset");
    }
    if let (Some(a), Some(b)) = (on.gh, off.gh) {
        assert_eq!(a, Bit::Is(true), "gh did not read ?25 as set");
        assert_eq!(b, Bit::Is(false), "gh did not read ?25 as reset");
    }
    assert_eq!(
        on.modelling_lineages(),
        3,
        "?25 must be modelled by all three witness lineages"
    );
    assert_eq!(on.unanimous(), Some(true), "?25 set must be unanimous");
}

/// **The other half of the same control, and the one that matters more here.**
///
/// [`Bit`] has three states and a reader that could only ever reach one of them would put
/// this whole axis back where `oracle.rs`'s deaf gate left it. So each of the three is
/// demanded on a case whose cause is established independently, and each cause is different:
///
/// * `Is` — rio and the ghostty lineage on `?1007`.
/// * `Unmodelled` — wezterm on `?1007`, whose `DecPrivateModeCode` has no 1007 at all
///   (`MATRIX:283`), and rio on `?2026`, absent from its mode word.
/// * `Pinned` — wezterm on `?2026`, which answers status `2` unconditionally from a
///   hard-coded `false`. **This is the state the first version of this control could not
///   see**: it asserted against `mode_bits`, where no `h`/`l` pair exists, so wezterm's
///   constant read as `Is(false)` and the mode presented as two modelling lineages. The
///   pin is computed in `mode_axis` and the control has to be taken there.
///
/// And the rule must **decline** rather than acquit when it is left with one lineage.
#[test]
fn control_the_mode_bit_reader_says_unmodelled_only_where_the_engine_says_so() {
    // `?1007`: present on two lineages, absent from wezterm's table entirely.
    let scroll = mode_axis(&M_ALT_SCROLL);
    scroll.report("control ?1007");
    assert_eq!(
        scroll.default.wez,
        Bit::Unmodelled,
        "wezterm has started modelling ?1007"
    );
    assert_eq!(
        scroll.after_h.rio,
        Bit::Is(true),
        "rio models ?1007 — the reader lost it"
    );
    assert_eq!(
        scroll.after_h.qw,
        Bit::Is(true),
        "qwertty models ?1007 — the reader lost it"
    );
    assert_eq!(
        scroll.default.modelling_lineages(),
        2,
        "?1007 has two modelling lineages"
    );

    // `?2026`: two silences from two different causes, and only one of them is an absence.
    let sync = mode_axis(&M_SYNC);
    sync.report("control ?2026");
    assert_eq!(
        sync.after_h.rio,
        Bit::Unmodelled,
        "rio has grown a ?2026 bit"
    );
    assert_eq!(
        sync.after_h.wez,
        Bit::Pinned,
        "wezterm's ?2026 used to be a constant — the pin pass must mark it, or a hard-coded \
         `false` counts as a witness"
    );

    // All three states reached, on live bytes, in one run.
    let seen = [scroll.after_h.rio, scroll.default.wez, sync.after_h.wez];
    assert!(seen.contains(&Bit::Is(true)), "the reader never said `Is`");
    assert!(
        seen.contains(&Bit::Unmodelled),
        "the reader never said `Unmodelled`"
    );
    assert!(
        seen.contains(&Bit::Pinned),
        "the reader never said `Pinned`"
    );

    // And the rule declines rather than acquitting: one lineage left, no verdict.
    assert_eq!(
        sync.after_h.modelling_lineages(),
        1,
        "?2026 is modelled by exactly one witnessing lineage — ghostty's"
    );
    assert_eq!(
        sync.after_h.ours_alone(),
        None,
        "with one modelling lineage the consensus rule must return no verdict, not `false` — \
         a quiet `false` reads as an acquittal and is R4b-05's failure exactly"
    );
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_the_h_group_mode_bits() {
    for (name, m) in [
        ("H1 ?1 DECCKM", &M_DECCKM),
        ("H3 ?66 DECNKM", &M_DECNKM),
        ("H5 ?1004 focus", &M_FOCUS),
        ("H6 ?1007 alt-scroll", &M_ALT_SCROLL),
        ("H4 ?2004 paste", &M_PASTE),
        ("H7 ?2026 sync", &M_SYNC),
        ("H8 20 LNM", &M_LNM),
    ] {
        let axis = mode_axis(m);
        axis.report(name);
        println!(
            "      witnessing lineages {:?} · ours_alone(h) {:?} · unanimous(h) {:?}",
            axis.after_h.witnessing_lineages(),
            axis.after_h.ours_alone(),
            axis.after_h.unanimous()
        );
    }
}

/// The three readings `oracle.rs`'s mode gate takes — default, after `h`, after `l` — with
/// the third doing the work the first two cannot.
///
/// **An engine whose answer after `h` equals its answer after `l` is not reporting this
/// mode's state; it is answering a constant.** That engine is marked [`Bit::Pinned`] in all
/// three readings, so no later comparison can mistake its constant for agreement. Without
/// the pass, `?2026` presents as two modelling lineages and has one.
///
/// **The pass applies to the `mt` slot too, and that turns out to be the useful half.**
/// Measured, with `66 => {}` and `2026 => {}` injected over `term.rs:2257` and `:2270`: our
/// own slot reads `Pinned` and the consensus rule answers `None` on both rows — *no verdict
/// at all*, which is `R4b-05`'s blind spot reproduced exactly. What reddens is
/// `assert_tracks_and_agrees`'s `mt == Is(true)`, because `Pinned != Is(true)`. So a dead
/// setter on a one-witness mode is caught by **our own reader answering a constant**, not by
/// the comparison — and that detector needs no witness at all.
struct ModeAxis {
    default: ModeBits,
    after_h: ModeBits,
    after_l: ModeBits,
}

fn mode_axis(m: &ModeRef) -> ModeAxis {
    let p = if m.private { "?" } else { "" };
    mode_axis_spelled(
        m,
        format!("\x1b[{p}{}h", m.number).as_bytes(),
        format!("\x1b[{p}{}l", m.number).as_bytes(),
    )
}

/// The same axis reached through a **different spelling** of the same mode — `ESC =` / `ESC >`
/// against `?66h` / `?66l`. H3's whole claim is that the two spellings cannot drift, and it
/// cannot be graded without asking the engines both ways.
fn mode_axis_spelled(m: &ModeRef, set: &[u8], reset: &[u8]) -> ModeAxis {
    let d = mode_bits(m, b"");
    let h = mode_bits(m, set);
    let l = mode_bits(m, reset);

    let pin = |a: Bit, b: Bit, v: Bit| {
        if a == b && a != Bit::Unmodelled {
            Bit::Pinned
        } else {
            v
        }
    };
    // Snapshot the two states the pin is computed from, so the three readings can be rewritten
    // without borrowing the values being rewritten.
    let (pmt, prio, pwez, pqw, pgh) = (h.mt, h.rio, h.wez, h.qw, h.gh);
    let (qmt, qrio, qwez, qqw, qgh) = (l.mt, l.rio, l.wez, l.qw, l.gh);
    let apply = |x: ModeBits| ModeBits {
        mt: pin(pmt, qmt, x.mt),
        rio: pin(prio, qrio, x.rio),
        wez: pin(pwez, qwez, x.wez),
        qw: pin(pqw, qqw, x.qw),
        gh: match (pgh, qgh, x.gh) {
            (Some(a), Some(b), Some(v)) => Some(pin(a, b, v)),
            (_, _, v) => v,
        },
    };
    ModeAxis {
        default: apply(d),
        after_h: apply(h),
        after_l: apply(l),
    }
}

impl ModeAxis {
    fn report(&self, label: &str) {
        self.default.report(&format!("{label} default"));
        self.after_h.report(&format!("{label} after h"));
        self.after_l.report(&format!("{label} after l"));
    }

    /// **The detector that needs no witness at all.** Our own reader answering the same thing
    /// after `h` as after `l` means the setter is doing nothing — and that is visible in the
    /// subject's own answer, without any oracle, at one witness or none. Asserted first and
    /// separately so the `failures:` message names the cause rather than a downstream
    /// symptom: without it a dead setter reddens whichever equality happens to be checked
    /// first, with a message about the wrong thing. `R4d-03` is this line.
    fn assert_our_reader_is_not_stuck(&self, row: &str) {
        assert_ne!(
            self.after_h.mt,
            Bit::Pinned,
            "{row}: OUR OWN reader answers the same after `h` as after `l` — the setter is \
             doing nothing. No witness is involved in noticing this"
        );
    }

    /// The verdict this session grades an H row on: the mode tracks its own setter on our
    /// side, every witnessing lineage agrees with us in all three states, and there were at
    /// least `min_lineages` of them. Panics with the witness list when it cannot.
    fn assert_tracks_and_agrees(&self, row: &str, min_lineages: usize) {
        self.assert_our_reader_is_not_stuck(row);
        assert_eq!(
            self.after_h.mt,
            Bit::Is(true),
            "{row}: our own bit does not follow `h`"
        );
        assert_eq!(
            self.after_l.mt,
            Bit::Is(false),
            "{row}: our own bit does not follow `l`"
        );
        let names = self.after_h.witnessing_lineages();
        assert!(
            names.len() >= min_lineages,
            "{row}: only {} witnessing lineage(s) — {names:?}. The row's confidence rests on \
             this number, so a drop below it is a change in what the verdict means, not a \
             failure of the code under test",
            names.len()
        );
        for (case, bits) in [
            ("default", &self.default),
            ("after h", &self.after_h),
            ("after l", &self.after_l),
        ] {
            assert_eq!(
                bits.ours_alone(),
                Some(false),
                "{row}, {case}: every witnessing lineage ({names:?}) holds an answer that is \
                 not ours — {bits:?}"
            );
        }
    }
}

/// **H1 — DECCKM `?1`.** Three witnessing lineages, unanimous in all three states.
///
/// The row's `Why` is *"consumed by the key encoder"*, and the encoder half is graded by
/// `h1_h6_the_arrows_deccm_selects_are_the_ones_wezterm_sends` below: the bit is what
/// `mt-core` owns, the encoding is what reads it.
#[test]
fn h1_deccm_tracks_its_setter_on_every_lineage() {
    let axis = mode_axis(&M_DECCKM);
    axis.report("H1 ?1 DECCKM");
    axis.assert_tracks_and_agrees("H1 ?1 DECCKM", 3);
    assert_eq!(axis.default.mt, Bit::Is(false), "H1: DECCKM defaults reset");
}

/// **H4 — bracketed paste `?2004`.** Three witnessing lineages, unanimous.
///
/// **Only the bit is graded here, and the reason is a crate boundary, not an omission.** The
/// row's `Why` reads *"Mode bit + encoder wrapping"*; the wrapping lives in
/// `mt-shell/src/keys.rs:391` (`encode_paste`), and `mt-shell` depends on `objc2-app-kit`, so
/// adding it to this crate's dev-dependencies would drag AppKit into a headless differential
/// suite. The half `mt-core` owns is measured; the half it does not is named, not assumed.
#[test]
fn h4_bracketed_paste_tracks_its_setter_on_every_lineage() {
    let axis = mode_axis(&M_PASTE);
    axis.report("H4 ?2004 bracketed paste");
    axis.assert_tracks_and_agrees("H4 ?2004", 3);
    assert_eq!(
        axis.default.mt,
        Bit::Is(false),
        "H4: bracketed paste defaults off"
    );
}

/// **H5 — focus reporting `?1004`.** Three witnessing lineages on the bit, and — unusually
/// for group H — the *consumer* is inside `mt-core`, so the bytes are graded too. See
/// `h5_the_focus_report_bytes_agree_with_both_encoders`.
#[test]
fn h5_focus_reporting_tracks_its_setter_on_every_lineage() {
    let axis = mode_axis(&M_FOCUS);
    axis.report("H5 ?1004 focus events");
    axis.assert_tracks_and_agrees("H5 ?1004", 3);
    assert_eq!(
        axis.default.mt,
        Bit::Is(false),
        "H5: focus reporting defaults off"
    );
}

/// **H8 — LNM, `CSI 20 h`, the ANSI form with no `?`.** Three witnessing lineages on the bit.
///
/// The output half — a line feed also returning the carriage — is graded on the grid by
/// `h8_lnm_makes_a_line_feed_return_the_carriage_on_every_lineage`, which is the one H row
/// whose behaviour four engines can be compared on directly.
#[test]
fn h8_lnm_tracks_its_setter_on_every_lineage() {
    let axis = mode_axis(&M_LNM);
    axis.report("H8 20 LNM");
    axis.assert_tracks_and_agrees("H8 20 LNM", 3);
    assert_eq!(axis.default.mt, Bit::Is(false), "H8: LNM defaults reset");
}

/// **H8's observable, on the grid — and the one place group H convicts an engine.**
///
/// With LNM set a bare `LF` must return the carriage as well. **rio tracks the bit and never
/// applies it on that path**, which is a defect of rio's, measured here and then confirmed
/// against its own source: `performer/handler.rs:1010` routes `C0::LF | C0::VT | C0::FF` to
/// `linefeed()`, and it is `newline()` — reachable only from `NEL` — that carries the
/// `if self.mode.contains(Mode::LINE_FEED_NEW_LINE)` arm (`crosswords/mod.rs:4006-4012`). So
/// rio answers `DECRQM ?20` "set" and then behaves as if it were reset, which is worse for a
/// program than not modelling the mode at all.
///
/// **REMEDIATION §1.9 does not arise and the reason is worth one line**: the rule is about a
/// two-witness consensus convicting *us*. Here we hold the reading three lineages implement
/// and one engine dissents alone, so there is no consensus against us to be a coincidence.
#[test]
fn h8_lnm_makes_a_line_feed_return_the_carriage_on_every_lineage_but_rio() {
    // Reset: the second run starts under the first's tail, not at column 0.
    let off = four_rows(b"\x1b[20labc\ndef", SWEEP_COLS, SWEEP_ROWS);
    off.report("H8 LNM reset, `abc\\ndef`");
    assert!(off.unanimous(), "H8: LNM reset must be unanimous — {off:?}");

    // Set: the LF also returns the carriage, so `def` starts at column 0.
    let on = four_rows(b"\x1b[20habc\ndef", SWEEP_COLS, SWEEP_ROWS);
    on.report("H8 LNM set, `abc\\ndef`");
    assert!(
        !on.ours_alone(),
        "H8: every witness holds an answer that is not ours on LNM — {on:?}"
    );
    assert_eq!(
        on.mt, on.wez,
        "H8: wezterm applies LNM to a bare LF and we must match it"
    );
    assert_eq!(
        on.mt, on.qw,
        "H8: the qwertty reading of LNM must match ours"
    );
    if let Some(gh) = on.gh.as_ref() {
        assert_eq!(&on.mt, gh, "H8: libghostty's LNM reading must match ours");
    }
    assert_ne!(
        on.mt, on.rio,
        "H8: rio has started applying LNM to a bare LF — the divergence this row records is \
         gone, and the verdict's witness count changes with it"
    );

    // Where rio's own boundary is, measured rather than deduced from the source: `NEL` goes
    // through `newline()`, which does consult the flag, so rio applies LNM there and only
    // there. Naming the boundary is what makes this a characterisation of rio's dispatch
    // rather than a bare "rio differs".
    let nel = four_rows(b"\x1b[20habc\x1bEdef", SWEEP_COLS, SWEEP_ROWS);
    nel.report("H8 LNM set, `abc\\x1bEdef` (NEL)");
    assert!(
        nel.unanimous(),
        "H8: `NEL` under LNM must be unanimous — it is the path rio's `newline()` reaches"
    );

    // The control this pair needs: the two states must not read alike, or the probe would
    // be asserting unanimity over a mode nothing applied.
    assert_ne!(
        off.mt, on.mt,
        "H8: the grid reads the same with LNM set and reset — the probe is measuring nothing"
    );
}

/// **H3 — DECNKM `?66` and DECKPAM/DECKPNM (`ESC =` / `ESC >`).**
///
/// The row's claim is *"one bit, two spellings, so they cannot drift"* (`MATRIX:280`), and it
/// cannot be graded without asking both ways. Both are asked, and the two spellings agree on
/// our side in every state.
///
/// **The witness count is one, and it is not the usual reason.** wezterm reports
/// `Unrecognized` — it has no `?66`. rio is worse than absent: it carries `APP_KEYPAD` in its
/// mode word and reaches it **only** through `ESC =` / `ESC >`, so `?66h` moves nothing and
/// rio's reading is a constant — [`Bit::Pinned`], not [`Bit::Unmodelled`]. That leaves the
/// ghostty lineage as the sole witness of the `?66` spelling, and it is compared **by name**
/// below rather than through a consensus rule that cannot form. This is the discipline
/// `R4b-05` asks for until the general fix lands.
#[test]
fn h3_decnkm_and_deckpam_are_one_bit_under_two_spellings() {
    let csi = mode_axis(&M_DECNKM);
    csi.report("H3 ?66 (DECNKM)");
    csi.assert_our_reader_is_not_stuck("H3 ?66");
    let esc = mode_axis_spelled(&M_DECNKM, b"\x1b=", b"\x1b>");
    esc.report("H3 ESC = / ESC > (DECKPAM/DECKPNM)");

    // Ours: the two spellings are the same bit, in every state.
    for (case, a, b) in [
        ("default", csi.default.mt, esc.default.mt),
        ("set", csi.after_h.mt, esc.after_h.mt),
        ("reset", csi.after_l.mt, esc.after_l.mt),
    ] {
        assert_eq!(
            a, b,
            "H3 {case}: our two spellings of the keypad bit have drifted apart"
        );
    }
    assert_eq!(
        csi.default.mt,
        Bit::Is(false),
        "H3: application keypad defaults off"
    );
    assert_eq!(csi.after_h.mt, Bit::Is(true), "H3: `?66h` must set our bit");
    assert_eq!(
        csi.after_l.mt,
        Bit::Is(false),
        "H3: `?66l` must reset our bit"
    );

    // The `?66` spelling has exactly one witnessing lineage. Pinned by name, because a
    // *widening* here — wezterm growing a `?66`, rio wiring it — changes what the verdict
    // below is worth, and must be noticed rather than silently absorbed.
    assert_eq!(
        csi.after_h.witnessing_lineages(),
        vec!["ghostty"],
        "H3: the `?66` spelling's witness set has changed"
    );
    assert_eq!(
        csi.after_h.wez,
        Bit::Unmodelled,
        "H3: wezterm has grown a `?66`"
    );
    assert_eq!(
        csi.after_h.rio,
        Bit::Pinned,
        "H3: rio's `?66` used to move nothing — if it now does, rio has become a second witness"
    );

    // Compared by name against the one witness, in both states.
    assert_eq!(
        csi.after_h.qw,
        Bit::Is(true),
        "H3: qwertty (ghostty's table) on `?66h`"
    );
    assert_eq!(csi.after_l.qw, Bit::Is(false), "H3: qwertty on `?66l`");
    if let Some(gh) = csi.after_h.gh {
        assert_eq!(gh, Bit::Is(true), "H3: libghostty on `?66h`");
    }

    // The other spelling is witnessed by two lineages, and rio joins there — which is the
    // measurement that turns "rio does not model the keypad" into "rio implements one of the
    // two spellings". The distinction is the row's whole subject.
    assert_eq!(
        esc.after_h.rio,
        Bit::Is(true),
        "H3: rio must reach APP_KEYPAD through `ESC =`"
    );
    assert_eq!(
        esc.after_l.rio,
        Bit::Is(false),
        "H3: rio must clear APP_KEYPAD on `ESC >`"
    );
    assert!(
        esc.after_h.witnessing_lineages().len() >= 2,
        "H3: the `ESC =` spelling should have at least two witnessing lineages, got {:?}",
        esc.after_h.witnessing_lineages()
    );
    assert_eq!(
        esc.after_h.ours_alone(),
        Some(false),
        "H3: `ESC =` — {:?}",
        esc.after_h
    );
    assert_eq!(
        esc.after_l.ours_alone(),
        Some(false),
        "H3: `ESC >` — {:?}",
        esc.after_l
    );
}

/// **H6 — alternate scroll `?1007`, whose whole content is its default.**
///
/// `oracle.rs` already carries `alternate_scroll_defaults_on_in_every_engine_that_models_it`,
/// which reads rio through DECRQM and alacritty and qwertty off their mode words. This is the
/// same question with **libghostty's own answer** added — the engine `MATRIX:283` reads as a
/// capability — and with the `h`/`l` transitions the other test does not take.
///
/// wezterm is `Unmodelled` here and that is a fact about wezterm: `DecPrivateModeCode` has no
/// 1007 at all, so its wheel handling never passes through the VT layer.
#[test]
fn h6_alternate_scroll_defaults_on_and_tracks_its_setter() {
    let axis = mode_axis(&M_ALT_SCROLL);
    axis.report("H6 ?1007 alternate scroll");

    // The default is the row's claim, and it is what a pager depends on: `less` enters the
    // alternate screen and never sends `?1007h`.
    assert_eq!(
        axis.default.mt,
        Bit::Is(true),
        "H6: `?1007` must default **on**"
    );
    assert_eq!(
        axis.default.ours_alone(),
        Some(false),
        "H6 default — {:?}",
        axis.default
    );
    assert_eq!(
        axis.default.unanimous(),
        Some(true),
        "H6: every engine that models `?1007` must default it on — {:?}",
        axis.default
    );
    axis.assert_tracks_and_agrees("H6 ?1007", 2);
    assert_eq!(
        axis.after_h.wez,
        Bit::Unmodelled,
        "H6: wezterm has grown a `?1007`"
    );
}

/// **H7 — synchronised output `?2026`, the row that is different by design rather than
/// missing.**
///
/// MetalTerm sets a bit and the **renderer** withholds frames (`term.rs:927-931`, read once
/// per frame); vte and rio buffer in the engine. Same observable to a program, different
/// layer, and the layer is not charged as a divergence — the verdict is about the bit a
/// program can probe, which is the only part of the mode that crosses the pty.
///
/// **One witnessing lineage, and both of the other two are quiet for different reasons.**
/// rio has no 2026 bit in its mode word at all — [`Bit::Unmodelled`]. wezterm answers status
/// `2` unconditionally, from a hard-coded `false` its source comments explain, so it presents
/// as an engine that models the mode and holds it reset — [`Bit::Pinned`], and exactly the
/// case METHOD §6 names: *"a witness answering a constant is indistinguishable from a witness
/// that agrees"*. Without the pin pass this axis would have read as two modelling lineages.
#[test]
fn h7_synchronised_output_is_a_bit_a_program_can_probe_with_one_witness() {
    let axis = mode_axis(&M_SYNC);
    axis.report("H7 ?2026 synchronised output");
    axis.assert_our_reader_is_not_stuck("H7 ?2026");

    assert_eq!(
        axis.default.mt,
        Bit::Is(false),
        "H7: no block is open before one is asked for"
    );
    assert_eq!(
        axis.after_h.mt,
        Bit::Is(true),
        "H7: `?2026h` must open a block we report"
    );
    assert_eq!(
        axis.after_l.mt,
        Bit::Is(false),
        "H7: `?2026l` must close it"
    );

    // The witness set, pinned by name — the count is what the verdict's confidence rests on.
    assert_eq!(
        axis.after_h.witnessing_lineages(),
        vec!["ghostty"],
        "H7: the `?2026` witness set has changed"
    );
    assert_eq!(
        axis.after_h.rio,
        Bit::Unmodelled,
        "H7: rio has grown a `?2026` bit"
    );
    assert_eq!(
        axis.after_h.wez,
        Bit::Pinned,
        "H7: wezterm's `?2026` used to be a constant — if it now moves, it is a second witness"
    );
    assert_eq!(
        axis.after_h.ours_alone(),
        None,
        "H7: with one witnessing lineage the rule must decline, not acquit"
    );

    // Compared by name against the one witness, in both states.
    assert_eq!(axis.after_h.qw, Bit::Is(true), "H7: qwertty on `?2026h`");
    assert_eq!(axis.after_l.qw, Bit::Is(false), "H7: qwertty on `?2026l`");
    if let (Some(h), Some(l)) = (axis.after_h.gh, axis.after_l.gh) {
        assert_eq!(h, Bit::Is(true), "H7: libghostty on `?2026h`");
        assert_eq!(l, Bit::Is(false), "H7: libghostty on `?2026l`");
    }

    // **The half that is ours alone, asserted because nothing else can.** A block must not
    // survive a reset: `end_synchronized_output` exists for the renderer's deadline, and RIS
    // has to clear the bit too or DECRQM would tell the next program a block is still open.
    let after_ris = mode_bits(&M_SYNC, b"\x1b[?2026h\x1bc");
    after_ris.report("H7 ?2026 set, then RIS");
    assert_eq!(
        after_ris.mt,
        Bit::Is(false),
        "H7: RIS must close an open synchronised block"
    );
}

// ------------------------------------------------- the consumers of the H bits ---
// The H rows' `Why` column names a consumer for every mode, and grading only the bit would
// repeat R4c's finding (e): a row-level `FULL` mistaken for parameter-level parity. Two of
// the seven consumers are inside `mt-core` and are graded here; the rest are not, and the
// reason is a crate boundary named in each test rather than an omission.
//
// **rio and alacritty encode no input at all** — this file's own module doc says so — so the
// consumer axis has at most two independent lineages, wezterm and ghostty, whatever the bit
// axis had.

/// What wezterm puts on the wire when the window's key status changes, with the mode already
/// set. Same shape as `wez_mouse_after`: an empty answer is a real result (the mode is off),
/// so the deadline is short rather than the five seconds `wez_reply` can afford.
///
/// **The terminal is driven into the opposite state first, and the positive control is what
/// found out why.** `focus_changed` early-returns when the new state equals the old
/// (`terminalstate/mod.rs:767-769`) and a fresh `Terminal` starts focused, so
/// `focus_changed(true)` on it is a no-op and the first version of this reader returned
/// nothing for "focus gained" — a harness artifact that would have been published as
/// "wezterm does not report focus". Exactly the failure `wez_mouse_after`'s doc comment
/// records one row over: a release wezterm drops because it never saw the press.
fn wez_focus(modes: &[u8], focused: bool) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(modes);
    // Establish the state the transition starts from, then take the mark past its bytes.
    term.focus_changed(!focused);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.0.lock().expect("sole other holder").len();
    term.focus_changed(focused);

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.len() > mark {
                return buf[mark..].to_vec();
            }
        }
        if std::time::Instant::now() >= deadline {
            return Vec::new();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// ghostty's own focus encoder. **Not mode-gated** — `focus::Event::encode` spells the report
/// and leaves the decision to the embedder — so it witnesses the *bytes* and not the
/// gating, which is stated rather than left for a reader to infer.
fn gh_focus_bytes(focused: bool) -> Option<Vec<u8>> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = focused;
        None
    }
    #[cfg(feature = "ghostty")]
    {
        let event = if focused {
            libghostty_vt::focus::Event::Gained
        } else {
            libghostty_vt::focus::Event::Lost
        };
        let mut buf = [0u8; 32];
        let n = event.encode(&mut buf).expect("ghostty focus encode");
        Some(buf[..n].to_vec())
    }
}

/// **Positive control for the focus readers.** Each must be seen producing bytes *and*
/// producing none — a reader stuck at "sends nothing" would make every assertion below pass
/// over an axis nobody measured, which is METHOD §6's `0 vs 0` on the input side.
#[test]
fn control_the_focus_readers_produce_bytes_and_can_also_be_silent() {
    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"\x1b[?1004h", 0);
    assert!(
        ours.state.focus_report(true).is_some(),
        "our focus reader produced nothing"
    );

    let mut off = Term::new(SWEEP_COLS, SWEEP_ROWS);
    assert!(
        off.state.focus_report(true).is_none(),
        "we report focus nobody asked for"
    );
    off.advance(b"\x1b[?1004h\x1b[?1004l", 0);
    assert!(
        off.state.focus_report(true).is_none(),
        "`?1004l` did not silence us"
    );

    assert!(
        !wez_focus(b"\x1b[?1004h", true).is_empty(),
        "wezterm's focus reader is not wired"
    );
    assert!(
        wez_focus(b"", true).is_empty(),
        "wezterm reported focus with the mode off"
    );

    if let Some(gained) = gh_focus_bytes(true) {
        assert!(
            !gained.is_empty(),
            "ghostty's focus encoder produced nothing"
        );
        assert_ne!(
            Some(gained),
            gh_focus_bytes(false),
            "ghostty's focus encoder answers a constant — it cannot tell the two events apart"
        );
    }
}

/// **H5's consumer — the exact bytes, on every lineage that encodes input.**
///
/// `MATRIX:282` says *"Mode bit + `focus_report` emitting `CSI I`/`CSI O`"*. The bit is graded
/// above; here the bytes are compared against wezterm's writer and ghostty's own encoder.
/// Both are `mt-core`'s own constants (`term.rs:917-923`), so this is the rare group-H case
/// where our consumer is inside the crate the oracle links.
#[test]
fn h5_the_focus_report_bytes_agree_with_both_encoders() {
    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"\x1b[?1004h", 0);

    for (focused, name) in [(true, "gained"), (false, "lost")] {
        let mine = ours
            .state
            .focus_report(focused)
            .expect("the mode is set")
            .to_vec();
        let wez = wez_focus(b"\x1b[?1004h", focused);
        let gh = gh_focus_bytes(focused);
        println!(
            "H5 focus {name}: mt {} · wez {} · gh {:?}",
            show(&mine),
            show(&wez),
            gh.as_deref().map(show)
        );
        assert_eq!(mine, wez, "H5 {name}: our bytes differ from wezterm's");
        if let Some(gh) = gh {
            assert_eq!(mine, gh, "H5 {name}: our bytes differ from ghostty's");
        }
    }

    // The gating, which the byte comparison cannot show: nothing goes out unasked. A shell at
    // a prompt would *print* `^[[I` at the user, so this is the half with a user-visible cost.
    let quiet = Term::new(SWEEP_COLS, SWEEP_ROWS);
    assert!(
        quiet.state.focus_report(true).is_none(),
        "H5: we report focus with the mode off"
    );
    assert!(
        wez_focus(b"", true).is_empty(),
        "H5: wezterm's gate has changed"
    );
}

/// What wezterm puts on the wire for one key press, with the modes already set.
fn wez_key(modes: &[u8], key: wezterm_term::KeyCode) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(modes);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.0.lock().expect("sole other holder").len();
    term.key_down(key, KeyModifiers::NONE)
        .expect("wezterm rejected the key");

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.len() > mark {
                return buf[mark..].to_vec();
            }
        }
        if std::time::Instant::now() >= deadline {
            return Vec::new();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// ghostty's own key encoder, with the two application-mode options set explicitly rather
/// than lifted off a terminal — the question is what each mode selects, so the input has to
/// be the mode and not a terminal that was fed it.
fn gh_key_up_arrow(cursor_application: bool) -> Option<Vec<u8>> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = cursor_application;
        None
    }
    #[cfg(feature = "ghostty")]
    {
        use libghostty_vt::key::{Action, Encoder, Event, Key};
        let mut encoder = Encoder::new().expect("ghostty key encoder");
        encoder.set_cursor_key_application(cursor_application);
        let mut event = Event::new().expect("ghostty key event");
        event.set_action(Action::Press).set_key(Key::ArrowUp);
        let mut out = Vec::with_capacity(32);
        encoder
            .encode_to_vec(&event, &mut out)
            .expect("ghostty key encode");
        Some(out)
    }
}

/// **Positive control for the arrow encoders.** Each must be seen saying **both** spellings,
/// or a reader stuck on one would make DECCKM's whole consumer axis vacuous.
#[test]
fn control_the_arrow_encoders_say_both_csi_and_ss3() {
    let ours = |bytes: &[u8]| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        t.state.alternate_scroll_keys(true).map(<[u8]>::to_vec)
    };
    // `?1049h` puts the alternate screen up, which is one of `alternate_scroll_keys`'s three
    // conditions; without it our reader answers `None` for every input.
    let csi = ours(b"\x1b[?1049h").expect("our arrow encoder produced nothing on the alt screen");
    let ss3 =
        ours(b"\x1b[?1049h\x1b[?1h").expect("our arrow encoder produced nothing under DECCKM");
    assert_ne!(
        csi, ss3,
        "our arrow encoder answers a constant — DECCKM is not reaching it"
    );

    let w_csi = wez_key(b"", wezterm_term::KeyCode::UpArrow);
    let w_ss3 = wez_key(b"\x1b[?1h", wezterm_term::KeyCode::UpArrow);
    assert!(!w_csi.is_empty(), "wezterm's key encoder is not wired");
    assert_ne!(w_csi, w_ss3, "wezterm's arrow encoder answers a constant");

    if let (Some(a), Some(b)) = (gh_key_up_arrow(false), gh_key_up_arrow(true)) {
        assert!(!a.is_empty(), "ghostty's key encoder produced nothing");
        assert_ne!(a, b, "ghostty's arrow encoder answers a constant");
    }
}

/// **H1's consumer, and H6's — DECCKM selects the arrow spelling, on every lineage that
/// encodes input.**
///
/// `MATRIX:278` says DECCKM is *"consumed by the key encoder"*. MetalTerm's keyboard encoder
/// lives in `mt-shell/src/keys.rs`, which this crate cannot link (it depends on
/// `objc2-app-kit`); what `mt-core` owns is `alternate_scroll_keys`, the wheel-to-arrow
/// synthesiser `?1007` drives — and it reads DECCKM through the same field, so the *rule*
/// DECCKM selects is measurable here even though the keyboard path is not.
///
/// Two lineages witness it — wezterm and ghostty. rio and alacritty encode no input at all.
#[test]
fn h1_h6_the_arrow_spelling_deccm_selects_agrees_with_both_encoders() {
    let ours = |bytes: &[u8], up: bool| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        t.state.alternate_scroll_keys(up).map(<[u8]>::to_vec)
    };

    for (application, modes) in [
        (false, &b"\x1b[?1049h"[..]),
        (true, &b"\x1b[?1049h\x1b[?1h"[..]),
    ] {
        let mine = ours(modes, true).expect("the alternate screen is up, so the wheel is claimed");
        let wez = wez_key(
            if application { b"\x1b[?1h" } else { b"" },
            wezterm_term::KeyCode::UpArrow,
        );
        let gh = gh_key_up_arrow(application);
        println!(
            "H1 up arrow, DECCKM {application}: mt {} · wez {} · gh {:?}",
            show(&mine),
            show(&wez),
            gh.as_deref().map(show)
        );
        assert_eq!(
            mine, wez,
            "H1: our arrow spelling differs from wezterm's under DECCKM {application}"
        );
        if let Some(gh) = gh {
            assert_eq!(
                mine, gh,
                "H1: our arrow spelling differs from ghostty's under DECCKM {application}"
            );
        }
    }

    // Down as well as up, so the pair is not being read off one direction.
    let down = ours(b"\x1b[?1049h", false).expect("the alt screen is up");
    assert_eq!(
        down,
        wez_key(b"", wezterm_term::KeyCode::DownArrow),
        "H1: the down arrow"
    );

    // **H6's own half, and it is ours alone — no oracle models `?1007`'s gating.** Stated as
    // an internal-consistency assertion rather than a differential one: the three conditions
    // `term.rs:970-985` documents, each shown to withhold the arrows on its own.
    assert!(
        ours(b"", true).is_none(),
        "H6: the wheel must belong to our own scrollback on the primary screen"
    );
    assert!(
        ours(b"\x1b[?1049h\x1b[?1007l", true).is_none(),
        "H6: `?1007l` must give the wheel back"
    );
    assert!(
        ours(b"\x1b[?1049h\x1b[?1000h", true).is_none(),
        "H6: a program tracking the mouse already receives the wheel as a button report"
    );
}

// ================================================================= J. OSC ===

/// What each engine hands its embedder for an `OSC 52` **write**, in the one shape all three
/// can be read in: the decoded text, or `None` when nothing was handed over.
///
/// Three engines here, not four: qwertty and libghostty are read through this file's grid and
/// mode surfaces and neither exposes a clipboard callback, so the ghostty lineage cannot
/// witness this axis and says so with `gh: None` rather than by agreeing.
///
/// **A local collector rather than an arm on `Collector::send_event`.** Adding a
/// `ClipboardStore` arm to the shared listener would insert lines in the middle of the file
/// and shift every anchor another row cites — the drift REMEDIATION §1.10 exists for. The
/// reader is a few lines and it keeps this session's anchor shift at zero.
fn clipboard_writes(bytes: &[u8]) -> Three<Option<String>> {
    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(bytes, 0);

    #[derive(Clone, Default)]
    struct RioClip(Rc<RefCell<Option<String>>>);
    impl EventListener for RioClip {
        fn send_event(&self, event: RioEvent, _id: WindowId) {
            if let RioEvent::ClipboardStore(_, text) = event {
                *self.0.borrow_mut() = Some(text);
            }
        }
    }
    let clip = RioClip::default();
    let mut rio = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        clip.clone(),
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio, bytes);

    #[derive(Default)]
    struct WezClip(std::sync::Mutex<Option<String>>);
    impl wezterm_term::Clipboard for WezClip {
        fn set_contents(
            &self,
            _selection: wezterm_term::ClipboardSelection,
            data: Option<String>,
        ) -> anyhow::Result<()> {
            *self.0.lock().expect("sole other holder") = data;
            Ok(())
        }
    }
    let wez_clip = Arc::new(WezClip::default());
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.set_clipboard(&(wez_clip.clone() as Arc<dyn wezterm_term::Clipboard>));
    wez.advance_bytes(bytes);

    let rio_text = clip.0.borrow().clone();
    let wez_text = wez_clip.0.lock().expect("sole other holder").clone();
    Three {
        mt: ours.state.clipboard_request.clone(),
        rio: rio_text,
        wez: wez_text,
        gh: None,
    }
}

/// **Positive control for the clipboard readers.** Each must be seen delivering text *and*
/// delivering nothing — a reader wired to the wrong sink returns `None` for everything, and
/// three `None`s agree perfectly while measuring nothing. This is the same trap the OSC
/// colour reader fell into one group over, where rio answers a query on a different event
/// entirely.
#[test]
fn control_the_clipboard_readers_see_a_write_and_its_absence() {
    let wrote = clipboard_writes(b"\x1b]52;c;aGVsbG8=\x07");
    println!("control OSC 52 write: {:?}", wrote);
    for (who, got) in [("mt", &wrote.mt), ("rio", &wrote.rio), ("wez", &wrote.wez)] {
        assert!(
            got.is_some(),
            "{who}'s clipboard reader saw no write at all"
        );
    }

    let quiet = clipboard_writes(b"hello");
    println!("control no OSC at all: {:?}", quiet);
    for (who, got) in [("mt", &quiet.mt), ("rio", &quiet.rio), ("wez", &quiet.wez)] {
        assert!(
            got.is_none(),
            "{who}'s clipboard reader invents a write from plain text"
        );
    }

    // And the text must reach the reader, not just a marker: a reader that reports `Some("")`
    // for everything would pass both checks above.
    assert_eq!(
        wrote.mt.as_deref(),
        Some("hello"),
        "our reader lost the payload"
    );
}

/// **J6 — `OSC 52` clipboard write.** `MATRIX:323`: *"base64-decoded into a request"*.
///
/// Two independent witnesses, rio and wezterm, each read through the callback its own
/// embedder would receive. The ghostty lineage cannot witness this axis at all — neither
/// `qwertty-term-vt` nor `libghostty-vt` exposes a clipboard sink to this file — so `Three`
/// carries `gh: None` and the witness count is two, stated rather than implied.
///
/// **J7 (the clipboard *read*) is not graded here and is not this row**: it is a deliberate
/// refusal on an exfiltration path, `MT = NO`, and REMEDIATION §1.6 Group 1 keeps it. What is
/// asserted below is only that the refusal is a refusal — a `?` must not be decoded as
/// payload — which is a property of the *write* path.
#[test]
fn j6_osc52_writes_decode_to_the_same_text_on_every_witness() {
    for (name, bytes, want) in [
        ("plain ascii", &b"\x1b]52;c;aGVsbG8=\x07"[..], Some("hello")),
        // ST-terminated as well as BEL-terminated: A8's two framings, on an OSC that carries
        // a payload rather than a colour.
        (
            "ST-terminated",
            &b"\x1b]52;c;aGVsbG8=\x1b\\"[..],
            Some("hello"),
        ),
        // UTF-8 through base64, which is where a byte-wise decoder and a char-wise one part.
        (
            "utf-8 payload",
            &b"\x1b]52;c;0L/RgNC40LLQtdGC\x07"[..],
            Some("привет"),
        ),
        // The empty payload: a program clearing the selection.
        ("empty payload", &b"\x1b]52;c;\x07"[..], Some("")),
    ] {
        let seen = clipboard_writes(bytes);
        println!(
            "J6 {name}: mt {:?} · rio {:?} · wez {:?}",
            seen.mt, seen.rio, seen.wez
        );
        assert!(
            !seen.ours_alone(),
            "J6 {name}: both witnesses agree on a clipboard write that is not ours — {seen:?}"
        );
        assert_eq!(seen.mt.as_deref(), want, "J6 {name}: our decoded text");
    }

    // The read is refused, and the refusal must not be mistaken for a write of the literal
    // `?`. Ours is `None`; the witnesses are free to answer it and this does not convict us —
    // J7 is `MT = NO` by decision, not by omission.
    let read = clipboard_writes(b"\x1b]52;c;?\x07");
    println!(
        "J6/J7 read request: mt {:?} · rio {:?} · wez {:?}",
        read.mt, read.rio, read.wez
    );
    assert_eq!(
        read.mt, None,
        "J6: a `?` must never be decoded into a clipboard write"
    );

    // Malformed base64 must be dropped, not half-decoded: a partial write would put arbitrary
    // bytes in the user's clipboard.
    let bad = clipboard_writes(b"\x1b]52;c;!!!!not base64!!!!\x07");
    println!(
        "J6 malformed: mt {:?} · rio {:?} · wez {:?}",
        bad.mt, bad.rio, bad.wez
    );
    assert_eq!(bad.mt, None, "J6: malformed base64 reached the clipboard");
}

/// The URI on one cell of the **buffer**, history included — the axis `oracle.rs`'s link
/// sweep cannot reach.
///
/// `hyperlinks_agree_under_the_consensus_rule` (`oracle.rs`) walks `0..rows` at
/// `view_offset == 0`, so it reads the viewport and nothing else. `MATRIX:321` claims the ids
/// *"survive wrap, scroll and rewrap"*, and the scroll leg means **into history** — which is
/// exactly what that sweep is blind to, and what `term.rs:4092-4101` records as *"the one path
/// of the four with no witness anywhere"*: making `push_history` carry `None` left every
/// target of mt-core, mt-gpu and the oracle green.
///
/// `Vec` is ordered **oldest history line first, then the live rows** — the order
/// `three_history` already uses, so the two can be read side by side.
fn three_history_links(bytes: &[u8], uri_of: &str) -> Three<Vec<Vec<bool>>> {
    let cols = SWEEP_COLS;
    let mut mine = Term::new(cols, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mt = {
        let screen = &mine.state.screen;
        let total = screen.scrollback_len() + usize::from(SWEEP_ROWS);
        (0..total)
            .map(|line| {
                (0..cols)
                    .map(|col| {
                        screen
                            .link_span(col, line)
                            .and_then(|(_, _, id)| mine.state.links.uri(id))
                            == Some(uri_of)
                    })
                    .collect()
            })
            .collect()
    };

    let mut rio = rio_term(cols, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let rio_out = {
        let history = rio.grid.history_size() as i32;
        (-history..i32::from(SWEEP_ROWS))
            .map(|row| {
                (0..cols)
                    .map(|col| {
                        let square = rio.grid[Pos::new(Line(row), Column(col as usize))];
                        square
                            .extras_id()
                            .filter(|_| !square.is_bg_only())
                            .and_then(|id| rio.grid.extras_table.get(id))
                            .and_then(|extras| extras.hyperlink.as_ref())
                            .map(|link| link.uri().to_string())
                            == Some(uri_of.to_string())
                    })
                    .collect()
            })
            .collect()
    };

    let mut wez = wez_term_raw(cols, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let wez_out = {
        let screen = wez.screen_mut();
        // Physical index, `0` the oldest line still held — `get_cell` clamps a negative row to
        // zero and cannot reach history at all, the same limit `wez_history_of` documents.
        let total = screen.scrollback_rows();
        (0..total)
            .map(|phys| {
                let line = screen.line_mut(phys);
                (0..cols)
                    .map(|col| {
                        line.get_cell(col as usize)
                            .and_then(|cell| cell.attrs().hyperlink().map(|l| l.uri().to_string()))
                            == Some(uri_of.to_string())
                    })
                    .collect()
            })
            .collect()
    };

    Three {
        mt,
        rio: rio_out,
        wez: wez_out,
        gh: None,
    }
}

/// How many cells in a buffer reading carry the link — the plausibility number every link
/// assertion needs, because agreement over zero linked cells is not agreement.
fn linked_cells(rows: &[Vec<bool>]) -> usize {
    rows.iter().flatten().filter(|&&b| b).count()
}

/// **Positive control for the history link readers.** Each must be seen finding the link
/// *and* finding its absence, and — the part that matters for this axis — must be seen
/// reading a line that has actually left the viewport. A reader that silently stopped at the
/// live rows would report the same "all three agree" as one that read history correctly.
#[test]
fn control_the_history_link_readers_reach_a_line_that_left_the_viewport() {
    const URI: &str = "https://example.com/a";
    let mut bytes = format!("\x1b]8;;{URI}\x07link\x1b]8;;\x07").into_bytes();
    // Twelve newlines on a six-row grid: the linked row is well into history.
    bytes.extend_from_slice(&b"\r\n".repeat(12));

    let seen = three_history_links(&bytes, URI);
    for (who, rows) in [("mt", &seen.mt), ("rio", &seen.rio), ("wez", &seen.wez)] {
        assert!(
            rows.len() > usize::from(SWEEP_ROWS),
            "{who}'s reader returned {} lines for a six-row grid with twelve newlines — it is \
             not reading history at all",
            rows.len()
        );
        assert!(
            linked_cells(rows) > 0,
            "{who}'s reader found no linked cell anywhere"
        );
        // The absence half: the row below the link was never inside a run.
        assert!(
            rows.iter().any(|row| row.iter().all(|&b| !b)),
            "{who}'s reader marks every cell linked — it is answering a constant"
        );
    }

    // And the link is genuinely out of the viewport: the last six lines carry none of it.
    let tail = &seen.mt[seen.mt.len() - usize::from(SWEEP_ROWS)..];
    assert_eq!(
        linked_cells(tail),
        0,
        "the link is still on screen, so this control is not testing history"
    );
}

/// **J4 — `OSC 8` hyperlinks, on the leg `oracle.rs` cannot see.**
///
/// The viewport legs are already witnessed by `hyperlinks_agree_under_the_consensus_rule`
/// (`oracle.rs`), which sweeps every viewport cell of every seed on a corpus whose runs wrap
/// and whose linked rows are printed over. What that sweep cannot reach is the **scroll into
/// history**, and that is what is graded here, on the two engines that carry a per-cell link
/// into scrollback. The ghostty lineage cannot witness it — neither reader in this file
/// exposes a link — so `gh: None`, and the witness count is two.
///
/// **The rewrap leg stays ungraded and is named rather than quietly folded in.** A resize
/// that reflows a linked line is a *compound* behaviour — links × resize — and `PLAN.md` puts
/// compound cases in Pass 4. `mt-core` carries its own guard for it
/// (`a_hyperlink_survives_the_resize_that_rewraps_its_line`), which is a self-witness and not
/// a differential one.
#[test]
fn j4_a_hyperlink_survives_the_scroll_into_history_on_both_witnesses() {
    const URI: &str = "https://example.com/a";
    let mut bytes = format!("\x1b]8;;{URI}\x07link\x1b]8;;\x07plain").into_bytes();
    bytes.extend_from_slice(&b"\r\n".repeat(12));

    let seen = three_history_links(&bytes, URI);
    println!(
        "J4 linked cells after the scroll into history: mt {} · rio {} · wez {}",
        linked_cells(&seen.mt),
        linked_cells(&seen.rio),
        linked_cells(&seen.wez)
    );

    // The plausibility gate first, and it is not a formality: without it every assertion
    // below passes on three readers that all found nothing.
    for (who, rows) in [("mt", &seen.mt), ("rio", &seen.rio), ("wez", &seen.wez)] {
        assert_eq!(
            linked_cells(rows),
            4,
            "{who}: the four cells of `link` must still carry the id in history — got {}",
            linked_cells(rows)
        );
    }

    // The run's extent, compared rather than counted: the four linked columns must be the
    // same four on every engine, and the unlinked text after the close must stay unlinked.
    let run = |rows: &Vec<Vec<bool>>| -> Vec<(usize, usize)> {
        rows.iter()
            .enumerate()
            .flat_map(|(line, row)| {
                row.iter()
                    .enumerate()
                    .filter(|&(_, &b)| b)
                    .map(move |(col, _)| (line, col))
            })
            .collect()
    };
    let (mine, rio, wez) = (run(&seen.mt), run(&seen.rio), run(&seen.wez));
    println!("J4 run positions: mt {mine:?} · rio {rio:?} · wez {wez:?}");
    assert_eq!(mine, rio, "J4: our link run in history differs from rio's");
    assert_eq!(
        mine, wez,
        "J4: our link run in history differs from wezterm's"
    );
    assert_eq!(
        mine,
        vec![(0, 0), (0, 1), (0, 2), (0, 3)],
        "J4: the run must be the four cells of `link` on the oldest line"
    );
}

/// **J13 — `OSC 7784`, the line-editor buffer. MetalTerm's own extension, and the evidence
/// form is stated here because it is not a differential one.**
///
/// `MATRIX:330` marks it *MT-only*: no oracle models it, so there is no witness to compare an
/// answer against and this file must not manufacture one. What Pass 2 can still establish, and
/// what is asserted below, is **two properties, one of them genuinely differential**:
///
/// 1. **The private OSC is inert on every other engine — four lineages, measured.** A private
///    sequence that is not universally *consumed* is not a private sequence; it is corruption
///    of anyone else's screen. This is the half a differential oracle can witness, and it is
///    the half that decides whether the extension is safe to emit into a shell profile that
///    may be run under any terminal. It is also A8's framing question on a payload-carrying
///    OSC that no engine recognises, which is a harder case than one they all do.
/// 2. **The protocol contract round-trips inside `mt-core`** — parser to consumer, including
///    the boundaries where a malformed report must be refused rather than half-applied. That
///    half is a **self-witness**, the exact shape `REMEDIATION.md` §0 fact 3 records Pass 2's
///    own `report()` probes for, and it is therefore recorded as internal consistency rather
///    than as correctness against an oracle. Confidence in the table is set accordingly.
///
/// Same evidence class as the R4e rows, and as H7's renderer half.
#[test]
fn j13_osc_7784_is_inert_on_every_other_engine_and_round_trips_on_ours() {
    // 1. Inert everywhere. The payload carries text that would be unmistakable if any engine
    // painted it, and a `;` structure a naive OSC handler could mis-split.
    let report = b"before\x1b]7784;buf;5;cargo build\x07after";
    let seen = four_rows(report, SWEEP_COLS, SWEEP_ROWS);
    seen.report("J13 OSC 7784 among printable text");
    assert!(
        seen.unanimous(),
        "J13: a private OSC must be consumed by every engine and paint nothing — {seen:?}"
    );
    assert_eq!(
        seen.mt[0], "beforeafter",
        "J13: the OSC must not displace the text around it"
    );

    // The ST-terminated spelling too: a private OSC that is only consumed under one
    // terminator would still corrupt a screen under the other.
    let st = four_rows(
        b"before\x1b]7784;buf;5;cargo build\x1b\\after",
        SWEEP_COLS,
        SWEEP_ROWS,
    );
    st.report("J13 OSC 7784, ST-terminated");
    assert!(
        st.unanimous(),
        "J13: ST-terminated 7784 must be consumed everywhere — {st:?}"
    );

    // The control the pair needs: `four_rows` must be able to see this payload if it *were*
    // painted, or "consumed by everyone" would be unfalsifiable here.
    let painted = four_rows(b"beforecargo buildafter", SWEEP_COLS, SWEEP_ROWS);
    assert_ne!(
        painted.mt, seen.mt,
        "J13: the reader cannot tell a consumed OSC from a painted payload — it is measuring \
         nothing"
    );

    // 2. The contract, inside `mt-core`. A self-witness, and labelled as one.
    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
    t.advance(b"\x1b]7784;buf;5;cargo build\x07", 0);
    let line = t
        .edit_line()
        .expect("J13: the report must reach the consumer");
    assert_eq!(line.text(), "cargo build", "J13: the buffer text");
    assert_eq!(
        line.cursor(),
        5,
        "J13: the cursor offset the shell reported"
    );
    let after_report = t.edit_line_revision();
    assert_ne!(
        after_report, 0,
        "J13: the revision must move, or no redraw is gated on it"
    );

    // `off` retires the report, so the dock stops owning input.
    t.advance(b"\x1b]7784;off\x07", 0);
    assert!(t.edit_line().is_none(), "J13: `off` must retire the buffer");
    assert_ne!(
        after_report,
        t.edit_line_revision(),
        "J13: retiring must move the revision"
    );

    // A sub-command that is neither `buf` nor `off` is ignored rather than half-applied: a
    // future spelling must not empty the dock on a terminal that predates it.
    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
    t.advance(b"\x1b]7784;buf;5;cargo build\x07", 0);
    t.advance(b"\x1b]7784;something-new;1;x\x07", 0);
    assert_eq!(
        t.edit_line().map(mt_core::editline::EditLine::text),
        Some("cargo build"),
        "J13: an unknown sub-command must leave the reported buffer alone"
    );

    // A new prompt forgets the buffer rather than emptying it — the `exec bash` case
    // `term.rs:2712-2719` documents, where the next shell may never report again.
    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
    t.advance(b"\x1b]7784;buf;5;cargo build\x07", 0);
    t.advance(b"\x1b]133;A\x07", 0);
    assert!(
        t.edit_line().is_none(),
        "J13: a new prompt must forget the previous buffer"
    );
}

/// What wezterm puts on the wire for a paste, with bracketed paste already set or not.
fn wez_paste(modes: &[u8], text: &str) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(modes);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.0.lock().expect("sole other holder").len();
    term.send_paste(text).expect("wezterm rejected the paste");

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.len() > mark {
                return buf[mark..].to_vec();
            }
        }
        if std::time::Instant::now() >= deadline {
            return Vec::new();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// ghostty's own paste encoder.
fn gh_paste(text: &str, bracketed: bool) -> Option<Vec<u8>> {
    #[cfg(not(feature = "ghostty"))]
    {
        let _ = (text, bracketed);
        None
    }
    #[cfg(feature = "ghostty")]
    {
        let mut data = text.as_bytes().to_vec();
        let mut buf = vec![0u8; data.len() * 4 + 64];
        let n = libghostty_vt::paste::encode(&mut data, bracketed, &mut buf)
            .expect("ghostty paste encode");
        Some(buf[..n].to_vec())
    }
}

/// **Positive control for the paste encoders**, and the only one they can have: each must be
/// seen wrapping *and* not wrapping, or a reader that returned the payload unchanged would
/// make every comparison below vacuous.
#[test]
fn control_the_paste_encoders_bracket_and_do_not_bracket() {
    let plain = wez_paste(b"", "hi");
    let wrapped = wez_paste(b"\x1b[?2004h", "hi");
    assert_eq!(plain, b"hi", "wezterm's paste encoder is not wired");
    assert_eq!(
        wrapped, b"\x1b[200~hi\x1b[201~",
        "wezterm did not bracket under `?2004h`"
    );

    if let (Some(a), Some(b)) = (gh_paste("hi", false), gh_paste("hi", true)) {
        assert_eq!(
            a, b"hi",
            "ghostty's paste encoder produced nothing recognisable"
        );
        assert_ne!(a, b, "ghostty's paste encoder ignores the `bracketed` flag");
    }
}

/// **H4's consumer half — and the one place this session's ten rows are not all `CORRECT`.**
///
/// **What is measured here is the witnesses, not us**, and the distinction is the row's whole
/// caveat: MetalTerm's `encode_paste` lives in `mt-shell`, which depends on `objc2-app-kit`
/// and cannot be linked into a headless suite (`R4d-04`). So the two independent input
/// lineages are compared against each other, and our answer is a **reading** of
/// `crates/mt-shell/src/keys.rs:391-408` — three lines, unconditional, unambiguous — not a run.
/// `ADDENDUM.md` §3.4 says so in those words and H4's confidence is set accordingly.
///
/// **The finding, and it is now fixed.** Inside a bracketed paste both witnesses delivered the
/// payload literally and we rewrote it: `encode_paste` normalised `\r\n` and `\n` to `\r`
/// **before** the `if bracketed` branch, so a multi-line paste reached the child as `CR` on
/// MetalTerm and as `LF` on wezterm and on ghostty. The normalisation's own comment — *"a pty
/// expects CR, and a paste from a browser often carries CRLF or bare LF"* — is an argument
/// about the **unbracketed** path, where the bytes arrive as if typed; a program that turned
/// `?2004` on has asked to receive the payload raw. That the rationale did not reach the branch
/// it governed is why it was filed as a defect (`R4d-05`) rather than as a difference of design.
///
/// **Session R3f moved the normalisation into the `else` branch** and guarded both directions
/// in `mt-shell`'s own tests — `a_bracketed_paste_delivers_the_payload_s_own_line_endings`
/// (bracketed keeps `\n` and `\r\n`) beside the standing
/// `pasted_newlines_become_carriage_returns` (unbracketed still converts). Ours was **run**
/// before the fix, not read: `encode_paste("one\ntwo", true)` returned byte `13` where both
/// witnesses return `10`. **Nothing in this test inverted**, because nothing in it asserts our
/// answer — it measures the witnesses, and it stays as written so that the fix's premise
/// reddens if either lineage ever starts normalising. `ADDENDUM.md` §1.6 carries H4's re-grade.
///
/// **REMEDIATION §1.9 does not gate it**: that rule applies where *we* hold the majority
/// reading, and here we hold no part of it — two lineages against one. Recorded anyway,
/// because it is cheap: the two agree for **one rule, not two** — "inside the brackets the
/// payload is literal" — which ghostty spells as an explicit conditional (`paste::encode`
/// replaces newlines *"only when `bracketed` is false"*) and wezterm by not transforming at
/// all. One principle, two implementations, not two unrelated routes to the same bytes.
///
/// **And the case is unguarded on our side too**, which is the sharper half: every
/// `encode_paste` assertion in the repository is at `keys.rs:769-787`, and the two that carry
/// a newline both pass `bracketed = false`. Nothing anywhere asserts what a multi-line
/// bracketed paste produces.
#[test]
fn h4_both_input_lineages_deliver_a_bracketed_paste_payload_literally() {
    for (name, text) in [("bare LF", "one\ntwo"), ("CRLF", "one\r\ntwo")] {
        let wez = wez_paste(b"\x1b[?2004h", text);
        let gh = gh_paste(text, true);
        println!(
            "H4 bracketed paste, {name}: wez {} · gh {:?}",
            show(&wez),
            gh.as_deref().map(show)
        );

        // Both witnesses keep the payload's own line endings inside the brackets.
        assert!(
            wez.contains(&b'\n'),
            "H4 {name}: wezterm has started rewriting a bracketed payload's newlines — the \
             divergence `R4d-05` records is gone, and its witness count with it"
        );
        if let Some(gh) = gh {
            assert!(
                gh.contains(&b'\n'),
                "H4 {name}: ghostty has started rewriting a bracketed payload's newlines"
            );
            assert_eq!(
                wez, gh,
                "H4 {name}: the two input lineages must agree byte for byte"
            );
        }
    }

    // The neighbouring case, and it is a **witness split** rather than a second finding: the
    // embedded end-marker. wezterm removes it; ghostty neutralises the ESC and leaves
    // `[201~` visible. MetalTerm removes it, as wezterm does (`keys.rs:400`). No consensus
    // exists here, so nothing is charged to anyone — printed so the next session does not
    // re-derive it.
    let wez = wez_paste(b"\x1b[?2004h", "a\x1b[201~b");
    let gh = gh_paste("a\x1b[201~b", true);
    println!(
        "H4 embedded end-marker: wez {} · gh {:?}",
        show(&wez),
        gh.as_deref().map(show)
    );
    if let Some(gh) = gh {
        assert_ne!(
            wez, gh,
            "H4: the two lineages used to disagree about an embedded `\\e[201~` — if they now \
             agree there is a consensus to compare ourselves against, and this row must be \
             re-graded rather than left as a split"
        );
    }
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_the_paste_encoders() {
    for text in ["one\ntwo", "one\r\ntwo", "a\x1b[201~b", "a\x1bb"] {
        for bracketed in [false, true] {
            let modes: &[u8] = if bracketed { b"\x1b[?2004h" } else { b"" };
            println!(
                "paste {text:?} bracketed={bracketed}: wez {:?} · gh {:?}",
                show(&wez_paste(modes, text)),
                gh_paste(text, bracketed).as_deref().map(show)
            );
        }
    }
}

// ============================== the reader registry — R4b-05, R4c-03, R4d-03 ===
//
// Session **R4e**. Three rows, one design, as all three of their "what done means" fields
// require: `R4b-05` wants a comparison with too few live witnesses to be **loud**, `R4c-03`
// wants a reader that cannot see an axis to be **absent from it**, and `R4d-03` wants **our
// own** reader answering a constant to be an error in its own right. Two half-answers would
// be the drift `REMEDIATION.md` opens with.
//
// Appended past the end for the reason R4c's and R4d's sections state: Rust items are
// order-independent, so the apparatus can live here and be used 2 000 lines above it without
// shifting a single anchor on the way.

/// One reader's reading of one axis, and the **three distinct reasons** a reader that is in
/// the room can still witness nothing.
///
/// This is [`Bit`] generalised over `T`, with its `Unmodelled` split in two — and that split
/// is the whole of `R4c-03`. `Three`, `Four` and `Lineages` all spell "no reading" as
/// `gh: None`, and that one spelling covers two different facts: a reader that **does not
/// exist** (the crate was built without `--features ghostty`) and a reader that exists, runs,
/// and **cannot express the axis**. They need different repairs — one is a build flag, the
/// other is a binding — and only the first is a capability fact about the *engine*.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Seen<T> {
    /// The reader answered.
    Is(T),
    /// **No reader here at all.** Built without the feature, or this axis has no binding for
    /// this engine. What `Option::None` means in the three older containers.
    Absent,
    /// **A reader is present and running, and cannot express this axis** — `R4c-03`.
    /// `gh_rows` builds a row from `cell.codepoint()`, so no combining mark can survive it
    /// however well libghostty stores one. Not the engine's limit: the binding's. Declared
    /// per axis, and checked against a measured [`Seen::Pinned`] by
    /// `the_registrys_blind_declaration_agrees_with_the_measured_pin`.
    Blind,
    /// **The reader answered, and answered the same thing on two probe inputs that must
    /// differ** — `R4b-05`'s harder case, `R4d-03`'s detector, and `Bit::Pinned` for any `T`.
    /// A constant is not a reading, and this is the only one of the four states that can be
    /// *measured* rather than declared.
    Pinned,
}

/// The five readers of one axis, each carrying **why** it is or is not witnessing.
///
/// `Lineages` counts witnesses by lineage; `ModeBits` filters non-witnesses out and refuses to
/// speak below two of them. This is the two put together and made generic, so one guard serves
/// a grid axis, a cursor axis, a mode bit — and an axis with no oracle at all, which is nine of
/// R4e's eighteen rows.
///
/// **Which guard each call site needs.** `R4b-05`'s field asks for this to be said rather than
/// left to be inferred:
///
/// | call site | needs | why |
/// | --- | --- | --- |
/// | `report_sweep`, `report_lineage_sweep`, `report_cursor_sweep`, `oracle.rs`'s random-op sweeps | the **lineage count** and the **blind list** | one input per case, so no pin can be computed there — a sweep can only ever ask "were there two live lineages?" and "is this reader able to see the axis?" |
/// | every aimed probe with an `h`/`l`, set/reset or before/after pair (`mode_axis`, `c10`–`c12`, `h1`–`h8`, `f4`) | **all three** | the pair is exactly what a pin needs, and it costs one extra read |
/// | the mark axes (B3, B4) and any axis with a declared blind reader | the **blind list**, first | without it the lineage count is wrong before it is consulted |
/// | the nine MT-only rows (M10, M12, O6, O7, P5–P7, R3, R4) | the **pin, alone** | there is no witness set to count; `R4d-03`'s detector is the only one of the three that still applies, and it is why that row is separable from the other two |
///
/// **What this does not do.** `Three` and `Four` are unchanged and still conflate `Absent` with
/// `Blind` at their remaining call sites. Converting ~100 assertions was outside this session's
/// budget and would have put existing evidence at risk for no new measurement; the axes where
/// the conflation was *measured* to change a verdict — the mark axes, `R4c-03` — are converted,
/// and the rest is named here rather than left to be discovered.
struct Panel<T> {
    mt: Seen<T>,
    /// Counted only on [`Surface::Text`], the rule `Lineages` already states: on a parser axis
    /// rio's agreement is our own vte agreeing with itself.
    rio: Seen<T>,
    wez: Seen<T>,
    qw: Seen<T>,
    gh: Seen<T>,
}

impl<T: PartialEq + std::fmt::Debug> Panel<T> {
    fn report(&self, label: &str) {
        println!(
            "{label}\n  mt   {:?}\n  rio  {:?}  (a witness only on the text layer)\n  wez  {:?}\n  qw   {:?}\n  gh   {:?}",
            self.mt, self.rio, self.wez, self.qw, self.gh
        );
    }

    /// The ghostty lineage's vote: one entry when its two readers agree or only one answers,
    /// **both** when they answer and disagree. `Lineages::ghostty_family`'s rule, for the same
    /// reason — a split lineage cannot support a consensus.
    fn ghostty_family(&self) -> Vec<&T> {
        match (&self.qw, &self.gh) {
            (Seen::Is(a), Seen::Is(b)) if a != b => vec![a, b],
            (Seen::Is(a), _) => vec![a],
            (_, Seen::Is(b)) => vec![b],
            _ => vec![],
        }
    }

    /// Every witness **reading** on this surface — the readers that answered, in lineage order.
    /// A `Blind`, `Absent` or `Pinned` reader contributes nothing, which is the difference
    /// between this and `Three::witnesses`.
    fn witnesses(&self, surface: Surface) -> Vec<&T> {
        let mut w = Vec::new();
        if surface == Surface::Text {
            if let Seen::Is(v) = &self.rio {
                w.push(v);
            }
        }
        if let Seen::Is(v) = &self.wez {
            w.push(v);
        }
        w.extend(self.ghostty_family());
        w
    }

    /// How many **independent lineages** are actually witnessing. `qwertty` and `libghostty`
    /// are one architecture and vote once (`MATRIX:28-37`); a family that answers two
    /// different things votes **zero**, because it cannot support a consensus.
    ///
    /// Distinct from `Three::live_witnesses`, which counts readers *present* and is right for
    /// what `d10_the_fourth_witness_…` uses it for. This counts readers *answering*, by
    /// lineage. The two numbers differ exactly where `R4b-05` and `R4c-03` live.
    fn live_lineages(&self, surface: Surface) -> usize {
        let answering = |s: &Seen<T>| matches!(s, Seen::Is(_));
        usize::from(surface == Surface::Text && answering(&self.rio))
            + usize::from(answering(&self.wez))
            + usize::from(self.ghostty_family().len() == 1)
    }

    /// The lineages that are witnessing, named — so a row's own assertion message can say
    /// which, rather than leaving it in a comment.
    fn witnessing_lineages(&self, surface: Surface) -> Vec<&'static str> {
        let answering = |s: &Seen<T>| matches!(s, Seen::Is(_));
        let mut out = Vec::new();
        if surface == Surface::Text && answering(&self.rio) {
            out.push("rio");
        }
        if answering(&self.wez) {
            out.push("wez");
        }
        if self.ghostty_family().len() == 1 {
            out.push("ghostty");
        }
        out
    }
}

impl<T: PartialEq + std::fmt::Debug> Panel<T> {
    /// The consensus rule, restricted to the lineages that are actually witnessing, and
    /// **refusing to speak below two of them** — `R4b-05`. `None` is "no verdict can form
    /// here", and a caller that reads it as acquittal has made the mistake the row records.
    ///
    /// It also returns `None` when **our own** slot is not answering: a verdict about a
    /// subject whose reader is pinned is a verdict about the instrument. That is R4d's
    /// measurement reproduced generically — `ours_alone` went `None` on `?66` and `?2026`
    /// while the `mt` slot read `Pinned`, and what reddens is
    /// [`Panel::assert_our_reader_is_not_stuck`], not this.
    fn ours_alone(&self, surface: Surface) -> Option<bool> {
        let ours = match &self.mt {
            Seen::Is(v) => v,
            _ => return None,
        };
        if self.live_lineages(surface) < 2 {
            return None;
        }
        let w = self.witnesses(surface);
        let first = *w.first()?;
        Some(w.iter().all(|x| *x == first) && ours != first)
    }

    /// Everything that is witnessing agrees, us included. Same refusal below two lineages.
    fn unanimous(&self, surface: Surface) -> Option<bool> {
        let ours = match &self.mt {
            Seen::Is(v) => v,
            _ => return None,
        };
        if self.live_lineages(surface) < 2 {
            return None;
        }
        let w = self.witnesses(surface);
        let first = *w.first()?;
        Some(w.iter().all(|x| *x == first) && ours == first)
    }

    /// **`R4d-03` — the detector that needs no witness at all.** Our own reader answering the
    /// same thing on two probe inputs that must differ means the code under test is not
    /// reading the input; that is visible in the subject's own answer, at three witnesses, at
    /// one, and at none.
    ///
    /// Asserted first and separately wherever it is used, so the `failures:` block names the
    /// cause rather than whichever downstream equality happened to be checked first.
    fn assert_our_reader_is_not_stuck(&self, row: &str) {
        assert_ne!(
            self.mt,
            Seen::Pinned,
            "{row}: OUR OWN reader answered the same thing on both probe inputs — the code \
             under test is not reading them. No witness is involved in noticing this"
        );
    }

    /// **`R4b-05` — the guard that makes a degraded comparison loud.** A comparison over an
    /// axis with fewer than two witnessing lineages must say so rather than pass quietly.
    ///
    /// The message names every reader and why it is not counted, because the three causes have
    /// three different repairs: `Absent` wants a build flag or a binding, `Blind` wants a
    /// richer reader, `Pinned` wants an engine that models the axis.
    fn assert_a_verdict_is_possible(&self, surface: Surface, row: &str) {
        let n = self.live_lineages(surface);
        assert!(
            n >= 2,
            "{row}: only {n} witnessing lineage(s) on the {surface:?} surface — {:?}. A \
             comparison here cannot convict however wrong we are, and a quiet pass is \
             indistinguishable from agreement (`R4b-05`). readers: mt {:?} · rio {:?} · \
             wez {:?} · qw {:?} · gh {:?}",
            self.witnessing_lineages(surface),
            self.mt,
            self.rio,
            self.wez,
            self.qw,
            self.gh
        );
    }
}

/// Read one axis on **two probe inputs whose answers must differ**, and mark every reader
/// whose answer did not move as [`Seen::Pinned`] — ours included.
///
/// `mode_axis_spelled`'s pin pass, lifted off `Bit` and off modes. That pass is what turned
/// `?2026` from "two modelling lineages" into one, and its useful half turned out to be the
/// `mt` slot: a dead setter is visible in **our own** answer not moving, with no oracle in the
/// room at all.
fn pinned_pair<T: PartialEq + Clone>(a: Panel<T>, b: Panel<T>) -> (Panel<T>, Panel<T>) {
    let pin = |x: &Seen<T>, y: &Seen<T>| -> Seen<T> {
        match (x, y) {
            (Seen::Is(p), Seen::Is(q)) if p == q => Seen::Pinned,
            _ => x.clone(),
        }
    };
    let one = Panel {
        mt: pin(&a.mt, &b.mt),
        rio: pin(&a.rio, &b.rio),
        wez: pin(&a.wez, &b.wez),
        qw: pin(&a.qw, &b.qw),
        gh: pin(&a.gh, &b.gh),
    };
    let two = Panel {
        mt: pin(&b.mt, &a.mt),
        rio: pin(&b.rio, &a.rio),
        wez: pin(&b.wez, &a.wez),
        qw: pin(&b.qw, &a.qw),
        gh: pin(&b.gh, &a.gh),
    };
    (one, two)
}

/// The grid axis as a `Panel`, with the blind readers **declared** rather than hand-set to
/// `None` at each call site. `blind_to_marks` is `R4c-03`'s registry entry: the one axis in
/// this file where a present, running reader cannot express the question.
fn panel_rows(bytes: &[u8], blind_to_marks: bool) -> Panel<Vec<String>> {
    let gh = match gh_rows(bytes, SWEEP_COLS, SWEEP_ROWS) {
        None => Seen::Absent,
        Some(_) if blind_to_marks => Seen::Blind,
        Some(r) => Seen::Is(trimmed(&r)),
    };
    Panel {
        mt: Seen::Is(trimmed(&our_rows(bytes, SWEEP_COLS, SWEEP_ROWS))),
        rio: Seen::Is(trimmed(&rio_rows(bytes, SWEEP_COLS, SWEEP_ROWS))),
        wez: Seen::Is(trimmed(&wez_rows(bytes, SWEEP_COLS, SWEEP_ROWS))),
        qw: Seen::Is(trimmed(&qw_rows(bytes, SWEEP_COLS, SWEEP_ROWS))),
        gh,
    }
}

/// One mode read as a `Panel<bool>`, from the same five readings `mode_bits` takes.
///
/// **This is the bridge that keeps the two rules from being two counters.** `ModeBits` is the
/// narrow, `Bit`-shaped instance R4d built and ten H rows already rest on; `Panel` is the
/// general one. `the_general_registry_agrees_with_the_narrow_one_on_the_axis_it_was_built_for`
/// asserts they answer the same thing on `?2026`, which is the case `ModeBits` exists for.
fn panel_of_mode(m: &ModeRef, setup: &[u8]) -> Panel<bool> {
    let seen = |b: Bit| match b {
        Bit::Is(v) => Seen::Is(v),
        // `Unmodelled` is the engine having no such mode: no reader for this axis on this
        // engine, which is `Absent`. `Pinned` carries across unchanged.
        Bit::Unmodelled => Seen::Absent,
        Bit::Pinned => Seen::Pinned,
    };
    let bits = mode_bits(m, setup);
    Panel {
        mt: seen(bits.mt),
        rio: seen(bits.rio),
        wez: seen(bits.wez),
        qw: seen(bits.qw),
        gh: bits.gh.map_or(Seen::Absent, seen),
    }
}

// ------------------------------------ positive controls, the reader registry ---
// METHOD §6. The registry is a new *rule*, not only a new reader, so a control has to show it
// can reach every one of its four states and **both** of its verdicts on live bytes. A guard
// stuck at "loud" is exactly as useless as one stuck at "quiet", and each state below is taken
// on a case whose cause is established elsewhere in this repository, so the control cannot
// drift with the code under test.

/// All four [`Seen`] states, each from a different, independently established cause.
#[test]
fn control_the_reader_registry_reaches_all_four_of_its_states() {
    // `Is` — three engines answer the mark axis. Established by `b3_…` and `b4_…`.
    let marks = panel_rows("e\u{300}\u{301}\u{302}\u{303}X".as_bytes(), true);
    marks.report("control: the mark axis, ghostty declared blind");
    assert!(
        matches!(marks.rio, Seen::Is(_)),
        "rio stopped answering the mark axis"
    );
    assert!(
        matches!(marks.wez, Seen::Is(_)),
        "wezterm stopped answering the mark axis"
    );
    assert!(
        matches!(marks.qw, Seen::Is(_)),
        "qwertty stopped answering the mark axis"
    );

    // `Blind` with the feature, `Absent` without — and the container must not confuse them.
    // Cause: `control_the_ghostty_row_reader_cannot_see_a_combining_mark`.
    #[cfg(feature = "ghostty")]
    assert_eq!(
        marks.gh,
        Seen::Blind,
        "the mark axis must declare libghostty's row reader blind"
    );
    #[cfg(not(feature = "ghostty"))]
    assert_eq!(
        marks.gh,
        Seen::Absent,
        "without the feature there is no ghostty reader at all"
    );

    // `Absent` — rio has no `?2026` bit in its mode word at all. Cause:
    // `control_the_mode_bit_reader_says_unmodelled_only_where_the_engine_says_so`.
    let (sync_h, sync_l) = pinned_pair(
        panel_of_mode(&M_SYNC, b"\x1b[?2026h"),
        panel_of_mode(&M_SYNC, b"\x1b[?2026l"),
    );
    sync_h.report("control: ?2026 after h, after the pin pass");
    assert_eq!(
        sync_h.rio,
        Seen::Absent,
        "rio has grown a ?2026 bit — this control's premise moved"
    );

    // `Pinned` — wezterm answers `?2026` from a hard-coded `false`, so its reply does not move
    // between `h` and `l`. **Measured here by this container's own pin pass**, not inherited
    // from `mode_axis_spelled`: `panel_of_mode` reads `mode_bits`, which does no pinning.
    assert_eq!(
        sync_h.wez,
        Seen::Pinned,
        "wezterm's ?2026 answer moved between h and l — it used to be a constant, and if it is \
         one no longer this control and `R4d`'s `Bit::Pinned` both need re-grading"
    );
    assert_eq!(
        sync_l.wez,
        Seen::Pinned,
        "the pin must mark both readings, not only the first"
    );

    // And our own slot is *not* pinned on the same axis, or "pinned" would just mean "this
    // probe does not move anything" and the detector would convict every row it touched.
    assert_eq!(
        sync_h.mt,
        Seen::Is(true),
        "our ?2026 bit does not follow `h`"
    );
    assert_eq!(
        sync_l.mt,
        Seen::Is(false),
        "our ?2026 bit does not follow `l`"
    );
    sync_h.assert_our_reader_is_not_stuck("control ?2026");
}

/// The guard says **both** things: it refuses a verdict where too few lineages are witnessing,
/// and it produces one where enough are. A rule that only ever declines is `0 vs 0` one layer
/// out — METHOD §6.
#[test]
fn control_the_registry_guard_is_loud_below_two_lineages_and_quiet_above() {
    // Quiet: the mark axis past our cap. rio, wezterm and the ghostty family all carry a
    // fourth mark; ghostty's *row reader* is blind and is excluded rather than counted, so
    // three lineages are witnessing and the conviction forms. This is `R4c-03` closed: the
    // answer no longer depends on a build flag.
    let past_cap = panel_rows("e\u{300}\u{301}\u{302}\u{303}X".as_bytes(), true);
    assert_eq!(
        past_cap.live_lineages(Surface::Text),
        3,
        "the mark axis should have three witnessing lineages — {:?}",
        past_cap.witnessing_lineages(Surface::Text)
    );
    past_cap.assert_a_verdict_is_possible(Surface::Text, "control mark cap");
    assert_eq!(
        past_cap.ours_alone(Surface::Text),
        Some(true),
        "past the three-mark cap every witnessing lineage carries a fourth mark and we do not \
         — the rule must convict, and it must do so with or without `--features ghostty`"
    );

    // Loud: `?2026` after the pin pass. rio has no such bit, wezterm's answer is a constant,
    // and the ghostty family is all that is left — one lineage, no verdict.
    let (sync_h, _) = pinned_pair(
        panel_of_mode(&M_SYNC, b"\x1b[?2026h"),
        panel_of_mode(&M_SYNC, b"\x1b[?2026l"),
    );
    assert_eq!(
        sync_h.live_lineages(Surface::Text),
        1,
        "?2026 is witnessed by exactly one lineage — {:?}",
        sync_h.witnessing_lineages(Surface::Text)
    );
    assert_eq!(
        sync_h.ours_alone(Surface::Text),
        None,
        "with one witnessing lineage the rule must decline, not return a quiet `false` — a \
         quiet `false` reads as an acquittal and is `R4b-05`'s failure exactly"
    );
    assert_eq!(
        sync_h.unanimous(Surface::Text),
        None,
        "unanimity must decline for the same reason"
    );
}

/// The other half of the same control: the guard **panics** rather than passing. Asserting
/// that `ours_alone` returns `None` proves the rule declines; only this proves a caller who
/// forgets to check is stopped.
#[test]
#[should_panic(expected = "only 1 witnessing lineage(s)")]
fn control_the_registry_guard_actually_stops_a_caller_that_does_not_check() {
    let (sync_h, _) = pinned_pair(
        panel_of_mode(&M_SYNC, b"\x1b[?2026h"),
        panel_of_mode(&M_SYNC, b"\x1b[?2026l"),
    );
    sync_h.assert_a_verdict_is_possible(Surface::Text, "control ?2026");
}

/// The subject-side detector reddens on a subject that is not moving — `R4d-03`, generically.
///
/// The stuck subject is **constructed rather than injected**, and that is deliberate: R4d
/// measured the real thing with `66 => {}` over `term.rs:2257` and `2026 => {}` over `:2270`,
/// and a control that needed a production edit to run could not live in the suite. What this
/// asserts is that the detector fires on the shape that injection produces, and that it does
/// **not** fire on the same axis when the setter works.
#[test]
fn control_the_subject_side_pin_fires_on_a_stuck_reader_and_not_on_a_live_one() {
    let live = panel_of_mode(&M_PASTE, b"\x1b[?2004h");
    let (live_h, _) = pinned_pair(
        panel_of_mode(&M_PASTE, b"\x1b[?2004h"),
        panel_of_mode(&M_PASTE, b"\x1b[?2004l"),
    );
    assert_eq!(live.mt, Seen::Is(true), "our ?2004 bit does not follow `h`");
    assert_eq!(
        live_h.mt,
        Seen::Is(true),
        "a working setter must survive the pin pass unmarked"
    );
    live_h.assert_our_reader_is_not_stuck("control ?2004 live");

    // The same axis with our own answer frozen — what a dead setter looks like from here.
    let frozen = pinned_pair(
        Panel {
            mt: Seen::Is(false),
            ..panel_of_mode(&M_PASTE, b"\x1b[?2004h")
        },
        Panel {
            mt: Seen::Is(false),
            ..panel_of_mode(&M_PASTE, b"\x1b[?2004l")
        },
    )
    .0;
    assert_eq!(
        frozen.mt,
        Seen::Pinned,
        "the pin pass did not mark a frozen subject reader"
    );
    assert_eq!(
        frozen.ours_alone(Surface::Text),
        None,
        "a verdict about a subject whose own reader is pinned is a verdict about the instrument"
    );
}

/// **One rule, not two counters.** `ModeBits` is the narrow, `Bit`-shaped instance R4d built,
/// and ten H rows already rest on it; `Panel` is the general one this session added. If the
/// two disagreed anywhere, the file would carry two answers to `R4b-05` and the next session
/// would have to find out which. So they are asserted equal on the axis `ModeBits` was built
/// for — `?2026`, the case that produced `Bit::Pinned` in the first place.
#[test]
fn the_general_registry_agrees_with_the_narrow_one_on_the_axis_it_was_built_for() {
    let narrow = mode_axis(&M_SYNC);
    let (general, _) = pinned_pair(
        panel_of_mode(&M_SYNC, b"\x1b[?2026h"),
        panel_of_mode(&M_SYNC, b"\x1b[?2026l"),
    );
    assert_eq!(
        narrow.after_h.modelling_lineages(),
        general.live_lineages(Surface::Text),
        "the two lineage counters disagree — narrow {:?} · general {:?}",
        narrow.after_h.witnessing_lineages(),
        general.witnessing_lineages(Surface::Text)
    );
    assert_eq!(
        narrow.after_h.ours_alone(),
        general.ours_alone(Surface::Text),
        "the two consensus rules disagree on the axis the narrow one was built for"
    );
    // And the pin agrees about *who* is pinned, which is the half a lineage count would hide.
    assert_eq!(
        narrow.after_h.wez,
        Bit::Pinned,
        "the narrow rule stopped pinning wezterm's ?2026"
    );
    assert_eq!(
        general.wez,
        Seen::Pinned,
        "the general rule stopped pinning wezterm's ?2026"
    );
}

/// **`Blind` is a declaration; `Pinned` is a measurement — and on the one axis where both are
/// available they must agree.** Without this, `blind_to_marks` is an assertion this file makes
/// about a reader rather than a fact about it, and the day `gh_rows` learns to read a mark the
/// declaration would keep the reader excluded for no reason.
#[cfg(feature = "ghostty")]
#[test]
fn the_registrys_blind_declaration_agrees_with_the_measured_pin() {
    // Two inputs that differ **only** in which combining mark is applied. Any reader that can
    // express a mark answers differently; `gh_rows` answers "eX" both times.
    let (one, _) = pinned_pair(
        panel_rows("e\u{301}X".as_bytes(), false),
        panel_rows("e\u{302}X".as_bytes(), false),
    );
    one.report("the blind declaration, measured: two inputs differing only in the mark");
    assert_eq!(
        one.gh,
        Seen::Pinned,
        "libghostty's row reader now answers differently for two different marks — it is no \
         longer blind to this axis, `R4c-03` is closed, and `panel_rows(_, true)` must go"
    );
    // The readers that are not blind all moved, or "pinned" would mean "this probe does not
    // distinguish anything" rather than "this reader cannot see the axis".
    for (who, slot) in [
        ("mt", &one.mt),
        ("rio", &one.rio),
        ("wez", &one.wez),
        ("qw", &one.qw),
    ] {
        assert!(
            matches!(slot, Seen::Is(_)),
            "{who} did not distinguish two different combining marks — the probe, not the reader"
        );
    }
}

impl<T: std::fmt::Debug> Seen<T> {
    /// The reading, for the slots a test has already established do answer.
    ///
    /// Panics with the slot's actual state rather than returning a default: a probe reaching
    /// for an answer a reader did not give has had its premise move, and a silent default is
    /// METHOD §6's `0 vs 0` — a reader that sees nothing, reported as agreement.
    fn answer(&self, who: &str) -> &T {
        match self {
            Seen::Is(v) => v,
            other => panic!("{who} is not answering this axis: {other:?}"),
        }
    }
}

// ============================== R3e-01 — a combining mark in scrollback ===
//
// Session **R3f**. One row, and the reason it needed a section of its own is stated at
// `:4648-4649`: the history readers ported from `oracle.rs` read **one `char` per column**,
// so "combining marks in scrollback are outside what this axis can say". That narrowing is
// **ours alone** — `rio_history_of` already goes through `rio_cell`, which appends the
// zero-width chars `cell_text` yields, and `wez_history_of` already reads `cell.str()`,
// which is the whole grapheme cluster. Only our side was blind, and only because
// `LineRef::write_chars` is the fixed-width shape a search needs.
//
// The fix is a second reader, not a change to the first: `LineRef::write_text` is the
// public accessor that folds marks in, and it has been there all along.
//
// Appended past the end, as R4c's, R4d's and R4e's sections were: **no anchor above this
// line moved by this section.**

/// Our history, one string per column, **marks folded in** — the shape `rio_history_of` and
/// `wez_history_of` already answer in.
///
/// `write_text` over a single column is the per-cell form of the accessor: it appends the
/// base character and then that column's marks. Two of its documented behaviours matter
/// here and neither is incidental. It **trims a trailing blank**, so a column holding an
/// unmarked space comes back empty and is folded to `" "` — which is exactly how `ours`,
/// `rio_cell` and wezterm's `cell.str()` spell an untouched cell. And a column holding a
/// space that *carries a mark* does not end with a blank, so it survives the trim: the one
/// case this axis exists to read. A continuation column emits nothing and folds to `" "`
/// too, which is a reader limit rather than a reading — there are no wide characters on
/// this axis.
fn our_history_text_of(term: &Term, cols: u16) -> Vec<Vec<String>> {
    let range = term.line_range();
    let history_end = range.end.saturating_sub(u64::from(term.rows()));
    let mut out = Vec::new();
    for number in range.start..history_end {
        let line = term
            .absolute_line(number)
            .expect("absolute_line answers over exactly the domain line_range names");
        let mut row = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            let mut text = String::new();
            line.write_text(col, col + 1, &mut text);
            row.push(if text.is_empty() {
                " ".to_string()
            } else {
                text
            });
        }
        out.push(row);
    }
    out
}

/// The three engines' history with a reader that can express a mark on each.
///
/// `gh: None`, and for two independent reasons: this file has no `gh_history` at all
/// (`:4636-4641`), and `control_the_ghostty_row_reader_cannot_see_a_combining_mark` measured
/// that the ghostty row reader returns `cell.codepoint()` and cannot express a mark anywhere.
/// So this is a **two-witness** axis and REMEDIATION §1.9 governs any conviction on it.
fn three_history_text(bytes: &[u8]) -> Three<Vec<Vec<String>>> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);

    Three {
        mt: our_history_text_of(&mine, SWEEP_COLS),
        rio: rio_history_of(&rio, SWEEP_COLS),
        wez: wez_history_of(&mut wez, SWEEP_COLS),
        gh: None,
    }
}

/// Twelve lines on six rows, as `LADDER`, with line 2 replaced by the payload under test —
/// so the marked line is the second oldest thing in history on every engine.
fn mark_ladder(second_line: &str) -> Vec<u8> {
    format!(
        "L01\r\n{second_line}\r\nL03\r\nL04\r\nL05\r\nL06\r\nL07\r\nL08\r\nL09\r\nL10\r\nL11\r\nL12"
    )
    .into_bytes()
}

/// **The resize path had no witness reading at all until `R3g`** — `r3e01_…` above measures
/// the *scroll* into history, and `R3f-04` was the discovery that the two paths in our own
/// engine answered the same settled question differently. This is the reading the rewrap side
/// never had, and it was cheap: all three engines' `resize` calls already stand in this file
/// (`o5_f6_…`), and the three history readers are the ones `r3e01_…` uses.
///
/// **Positive control, run rather than assumed** (METHOD §6): with `reflow.rs`'s mark
/// dimension removed this same reader answers `mt "X"` against `rio "X \u{301}"` and
/// `wez "X \u{301}"` — so it is not stuck at agreement, and the 3-0 below is a measurement.
/// Before the fix: 2 lineages against us. After: all three.
#[test]
fn r3g_a_marked_trailing_space_survives_a_resize_into_scrollback() {
    // Six rows that fit the screen exactly, so nothing scrolls: the only thing that puts a
    // line into history here is the shrink, which is the rewrap path `R3f-04` is about.
    let bytes = b"L01\r\nX \xcc\x81\r\nL03\r\nL04\r\nL05\r\nL06";

    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    mine.resize(SWEEP_COLS, 2);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    rio.resize(Size {
        cols: SWEEP_COLS as usize,
        rows: 2,
    });

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    wez.resize(TerminalSize {
        rows: 2,
        cols: SWEEP_COLS as usize,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });

    let row = |rows: &Vec<Vec<String>>| {
        rows.get(1)
            .map(|r| r.concat().trim_end().to_string())
            .unwrap_or_default()
    };
    let mt = row(&our_history_text_of(&mine, SWEEP_COLS));
    let rio = row(&rio_history_of(&rio, SWEEP_COLS));
    let wez = row(&wez_history_of(&mut wez, SWEEP_COLS));
    println!(
        "R3g marked trailing space through a resize: mt {mt:?} · rio {rio:?} · wez {wez:?} · gh None"
    );

    assert_eq!(
        rio, wez,
        "the two witnesses no longer agree about a marked trailing space across a resize — \
         this row's consensus is gone and the verdict must be re-taken: rio {rio:?} wez {wez:?}"
    );
    assert!(
        rio.contains('\u{301}'),
        "both witnesses have stopped keeping the mark through a rewrap — the direction of this \
         fix rested on them keeping it: {rio:?}"
    );
    assert_eq!(
        mt, rio,
        "the rewrap dropped the marked trailing space again — `R3f-04`. The extent is computed \
         in `reflow::rewrap`, not in `trim_trailing`, and only the mark dimension belongs there"
    );
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_a_combining_mark_in_scrollback() {
    for (name, payload) in [
        ("mid-line mark", "e\u{301}X"),
        ("mark on a trailing space", "X \u{301}"),
        ("no mark at all", "X"),
    ] {
        let three = three_history_text(&mark_ladder(payload));
        let row = |rows: &Vec<Vec<String>>| rows.get(1).map(|r| r.concat().trim_end().to_string());
        println!(
            "{name}: mt {:?} · rio {:?} · wez {:?}",
            row(&three.mt),
            row(&three.rio),
            row(&three.wez)
        );
    }
}

/// **Positive control for the mark-in-scrollback reader** — METHOD §6, and on this axis the
/// `0 vs 0` failure would be three readers that cannot express a mark anywhere agreeing that
/// no line in history carries one.
///
/// Two directions, because a reader stuck at "yes" passes as quietly as one stuck at "no":
/// a mark **mid-line** must be visible in every engine's history, and a line with no mark
/// must come back without one. The mid-line case is also what proves our own history
/// *representation* can carry a mark at all — `push_history` copies the marks slice — so a
/// verdict about the trailing column is about the trimming rule and not about storage.
#[test]
fn control_the_history_readers_can_see_a_combining_mark_and_its_absence() {
    let marked = three_history_text(&mark_ladder("e\u{301}X"));
    let plain = three_history_text(&mark_ladder("eX"));
    let row = |rows: &Vec<Vec<String>>| {
        rows.get(1)
            .map(|r| r.concat().trim_end().to_string())
            .unwrap_or_default()
    };
    for (name, m, p) in [
        ("mt", row(&marked.mt), row(&plain.mt)),
        ("rio", row(&marked.rio), row(&plain.rio)),
        ("wez", row(&marked.wez), row(&plain.wez)),
    ] {
        assert!(
            m.contains('\u{301}'),
            "{name}: the history reader cannot see a mark even mid-line — every reading below \
             it is the instrument, not the engine: {m:?}"
        );
        assert!(
            !p.contains('\u{301}'),
            "{name}: the history reader reports a mark on a line that has none — it is stuck \
             at yes: {p:?}"
        );
    }
    println!(
        "control marks in history: mt {:?}/{:?} · rio {:?}/{:?} · wez {:?}/{:?}  (marked/plain)",
        row(&marked.mt),
        row(&plain.mt),
        row(&marked.rio),
        row(&plain.rio),
        row(&marked.wez),
        row(&plain.wez)
    );
}

/// **`R3e-01` — a combining mark on a trailing space survives into history.**
///
/// The measurement, taken before the fix: `mt "X"` against `rio "X \u{301}"` and
/// `wez "X \u{301}"`. Ours trimmed the line at the last cell `Cell::occupies_row` calls
/// occupied, and the mark on the blank past it went with the column. **Two lineages against
/// one and we held no part of the reading** — the position `R4c-01` and `R4d-05` are in — so
/// REMEDIATION §1.9 does not gate it. Run anyway, because it is cheap: the two agree for one
/// rule, *a cell that carries a mark is not a blank*, which rio reaches through `cell_text`
/// yielding the column's zero-width chars and wezterm through `Cell::str` returning the whole
/// grapheme cluster. Two spellings of one rule, not two unrelated routes.
///
/// **What the fix is not.** `Cell::occupies_row` was left exactly as it was: it is the live
/// grid's content boundary through `row_content` and `last_content_row`, which is what reflow
/// and resize measure, and `R4c-02` kept it narrow on purpose.
/// `a_marked_trailing_space_does_not_extend_the_line` in `screen.rs` holds both halves — the
/// extent readers still ignore the mark, and the history trim no longer does.
#[test]
fn r3e01_a_marked_trailing_space_survives_into_scrollback() {
    let three = three_history_text(&mark_ladder("X \u{301}"));
    let row = |rows: &Vec<Vec<String>>| {
        rows.get(1)
            .map(|r| r.concat().trim_end().to_string())
            .unwrap_or_default()
    };
    let (mt, rio, wez) = (row(&three.mt), row(&three.rio), row(&three.wez));
    println!(
        "R3e-01 marked trailing space in history: mt {mt:?} · rio {rio:?} · wez {wez:?} · gh None"
    );
    assert_eq!(
        rio, wez,
        "the two witnesses no longer agree about a marked trailing space in scrollback — this \
         row's consensus is gone and the verdict must be re-taken: rio {rio:?} wez {wez:?}"
    );
    assert!(
        rio.contains('\u{301}'),
        "both witnesses have stopped keeping the mark through history — the direction of this \
         fix rested on them keeping it: {rio:?}"
    );
    assert_eq!(
        mt, rio,
        "a combining mark on a trailing space is trimmed out of our history and kept in both \
         witnesses' — `R3e-01`"
    );
}

// ------------------ R3h: ink on a trailing space through a rewrap ---
//
// Appended past the end, as R4c's, R4d's, R4e's and R3g's sections were: **no anchor above
// this line moved by this section.**
//
// `R3g` closed the *marks* axis of the rewrap's narrow content predicate and filed the axis
// beside it as `R3g-01`: `Cell::occupies_row` (`screen.rs:376-381`) counts
// `OVERLINE | UNDERLINE | STRIKE | CURSOR_CELL | WIDE_TRAIL`, `reflow::rewrap`'s own extent
// (`reflow.rs:202-206`) counts `WIDE_TRAIL` alone. This is the reading that decides whether
// that difference is a defect or a deliberate divergence.
//
// **The reader is the round trip, not a history reader, and that is a choice with a reason.**
// `LineRef` exposes `len`, `wrapped`, `write_text` and `write_chars` and no per-cell
// attribute at all, so our history cannot be asked "is column 1 underlined" from outside the
// crate; rio's and wezterm's can. Rather than widen production API for a test, the window is
// shrunk so the payload row is pushed into history *through the rewrap*, then grown back so
// the row returns to the live grid — where all three engines' existing `Attrs` readers
// already stand. It also states the defect in the form a user meets it: shrink the window and
// grow it back, and the ink is gone for good.

/// One engine's grid after the round trip: per row, its text and the `Attrs` of each column.
type RoundTrip = Vec<(String, Vec<Ink>)>;

/// The row carrying the payload, located by its `X` rather than by index — the number of
/// lines an engine restores on the way back up is exactly what this harness must not assume.
fn r3h_payload_row(grid: &RoundTrip) -> Option<(usize, &(String, Vec<Ink>))> {
    grid.iter()
        .enumerate()
        .find(|(_, (text, _))| text.starts_with('X'))
}

/// Overline and the six shared axes together. Overline is read here rather than through the
/// shared `Attrs` because `attrs/mod.rs:44-47` excludes it by name — rio's `StyleFlags` has no
/// overline bit at all — so it is a **one-witness** axis and folding it into the shared struct
/// would manufacture the permanent one-sided divergence that comment refuses. `rio: None` below
/// is that absence stated, not a reading.
#[derive(Debug, Clone, Copy)]
struct Ink {
    attrs: Attrs,
    overline: Option<bool>,
}

fn r3h_ours(bytes: &[u8], round_trip: bool) -> RoundTrip {
    use mt_core::screen::flags;
    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
    t.advance(bytes, 0);
    if round_trip {
        t.resize(SWEEP_COLS, 2);
        t.resize(SWEEP_COLS, SWEEP_ROWS);
    }
    (0..SWEEP_ROWS)
        .map(|row| {
            (
                (0..SWEEP_COLS)
                    .map(|col| ours(&t, col, row))
                    .collect::<String>(),
                (0..SWEEP_COLS)
                    .map(|col| Ink {
                        attrs: our_attrs(&t, col, row),
                        overline: Some(
                            t.cell(col, row)
                                .is_some_and(|c| c.flags & flags::OVERLINE != 0),
                        ),
                    })
                    .collect(),
            )
        })
        .collect()
}

fn r3h_rio(bytes: &[u8], round_trip: bool) -> RoundTrip {
    let mut t = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut t, bytes);
    if round_trip {
        t.resize(Size {
            cols: SWEEP_COLS as usize,
            rows: 2,
        });
        t.resize(Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        });
    }
    (0..SWEEP_ROWS)
        .map(|row| {
            (
                (0..SWEEP_COLS)
                    .map(|col| rio_cell(&t, col as usize, i32::from(row)))
                    .collect::<String>(),
                (0..SWEEP_COLS)
                    .map(|col| Ink {
                        attrs: rio_attrs(&t, col as usize, row as usize),
                        overline: None,
                    })
                    .collect(),
            )
        })
        .collect()
}

fn r3h_wez(bytes: &[u8], round_trip: bool) -> RoundTrip {
    let mut t = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    t.advance_bytes(bytes);
    let size = |rows: usize| TerminalSize {
        rows,
        cols: SWEEP_COLS as usize,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    if round_trip {
        t.resize(size(2));
        t.resize(size(SWEEP_ROWS as usize));
    }
    let screen = t.screen_mut();
    (0..SWEEP_ROWS)
        .map(|row| {
            let cells: Vec<Option<wezterm_term::Cell>> = (0..SWEEP_COLS)
                .map(|col| screen.get_cell(col as usize, i64::from(row)).cloned())
                .collect();
            (
                cells
                    .iter()
                    .map(|c| match c {
                        Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                        _ => " ".to_string(),
                    })
                    .collect::<String>(),
                cells
                    .iter()
                    .map(|c| Ink {
                        attrs: c.as_ref().map_or_else(Attrs::default, wez_attrs),
                        overline: Some(c.as_ref().is_some_and(|cell| cell.attrs().overline())),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Six rows that fit the screen exactly, so nothing scrolls: the only thing that puts a line
/// into history is the shrink, which is the rewrap path `R3g-01` is about.
fn r3h_ladder(payload: &str) -> Vec<u8> {
    format!("L01\r\n{payload}\r\nL03\r\nL04\r\nL05\r\nL06").into_bytes()
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_r3h_ink_on_a_trailing_space_through_a_rewrap() {
    let axis = |ink: &Ink| {
        format!(
            "u{} s{} i{} h{} o{}",
            u8::from(ink.attrs.underline),
            u8::from(ink.attrs.strike),
            u8::from(ink.attrs.italic),
            u8::from(ink.attrs.hidden),
            ink.overline
                .map_or("?".to_string(), |v| u8::from(v).to_string()),
        )
    };
    for (name, payload) in [
        ("control: underline mid-line", "\x1b[4mXY\x1b[m"),
        ("control: no ink at all", "XY"),
        ("underline on the trailing space", "\x1b[4mX \x1b[m"),
        ("strike on the trailing space", "\x1b[9mX \x1b[m"),
        ("overline on the trailing space", "\x1b[53mX \x1b[m"),
        ("italic on the trailing space", "\x1b[3mX \x1b[m"),
        ("hidden on the trailing space", "\x1b[8mX \x1b[m"),
    ] {
        let bytes = r3h_ladder(payload);
        for engine in ["mt", "rio", "wez"] {
            let read = |round_trip: bool| match engine {
                "mt" => r3h_ours(&bytes, round_trip),
                "rio" => r3h_rio(&bytes, round_trip),
                _ => r3h_wez(&bytes, round_trip),
            };
            let before = read(false);
            let after = read(true);
            let col1 = |g: &RoundTrip| {
                r3h_payload_row(g)
                    .map(|(_, (_, ink))| axis(&ink[1]))
                    .unwrap_or("GONE".into())
            };
            println!(
                "{name} · {engine}: col1 before {} → after {}   (row {:?})",
                col1(&before),
                col1(&after),
                r3h_payload_row(&after).map(|(_, (t, _))| t.trim_end().to_string())
            );
        }
    }
}

/// The payload column's ink on all three engines, before and after the round trip.
fn r3h_col1(payload: &str, round_trip: bool) -> (Ink, Ink, Ink) {
    let bytes = r3h_ladder(payload);
    let pick = |g: RoundTrip| {
        r3h_payload_row(&g)
            .map(|(_, (_, ink))| ink[1])
            .expect("the payload row did not come back from the round trip at all")
    };
    (
        pick(r3h_ours(&bytes, round_trip)),
        pick(r3h_rio(&bytes, round_trip)),
        pick(r3h_wez(&bytes, round_trip)),
    )
}

/// **Positive control for the round-trip reader** — METHOD §6, and on this axis the `0 vs 0`
/// failure is a reader that reports no ink anywhere because the payload row never came back
/// from the shrink, which is indistinguishable from three engines agreeing that the ink was
/// dropped.
///
/// Two directions, because a reader stuck at "no" passes as quietly as one stuck at "yes": an
/// underline **mid-line** must survive the identical shrink-and-grow on every engine, and a
/// line written with no ink at all must come back without any. The mid-line half also proves
/// each engine restores the row from scrollback on the way back up — without it every reading
/// below would be about the harness.
#[test]
fn control_the_round_trip_readers_see_ink_and_its_absence() {
    let (mt, rio, wez) = r3h_col1("\x1b[4mXY\x1b[m", true);
    for (name, ink) in [("mt", mt), ("rio", rio), ("wez", wez)] {
        assert!(
            ink.attrs.underline,
            "{name}: an underline mid-line did not survive the round trip — every reading on \
             this axis is the instrument, not the engine: {ink:?}"
        );
    }
    let (mt, rio, wez) = r3h_col1("XY", true);
    for (name, ink) in [("mt", mt), ("rio", rio), ("wez", wez)] {
        assert!(
            !ink.attrs.underline && !ink.attrs.strike,
            "{name}: the reader reports ink on a column written without any — it is stuck at \
             yes: {ink:?}"
        );
    }
    println!(
        "control R3h round trip: mid-line underline kept by all three, bare line clean on all three"
    );
}

/// **`R3g-01` — ink on a trailing space survives a resize, as it already survived a scroll.**
///
/// The measurement, taken before the fix, per axis and each with its own before→after so the
/// control is inside the reading: on the trailing column of `"X "`, ours read `u1 → u0` and
/// `s1 → s0` and `o1 → o0`, while rio read `u1 → u1` / `s1 → s1` and wezterm `u1 → u1` /
/// `s1 → s1` / `o1 → o1`. **Two lineages against one and we held no part of the reading** —
/// R3e-01's and R4c-01's position — so REMEDIATION §1.9 does not gate it.
///
/// **Why the two witnesses agree, stated because §1.9 asks even when it does not gate.** They
/// agree by *one* mechanism, not two, and it is not the mechanism one might assume: neither
/// trims a trailing blank on the way into scrollback at all. Measured rather than reasoned —
/// both also keep **italic** and **hidden** on that same column, attributes that draw nothing
/// on a blank and that no content rule would count. So their agreement witnesses the
/// user-visible outcome (the ink survives) and not the rule; the rule ours takes is its own
/// scroll path's, which has counted `OVERLINE | UNDERLINE | STRIKE` since before this row.
/// Copying the witnesses instead would mean trimming nothing, which is the 40 MB of stored
/// spaces `trim_trailing` exists to refuse.
///
/// Overline is asserted against **wezterm alone** and is labelled so: rio's `StyleFlags` has
/// no overline bit (`attrs/mod.rs:44-47`), so `Ink::overline` is `None` there — an absence,
/// not a reading.
///
/// **What this test can and cannot distinguish, because the reach is narrower than it looks.**
/// It reads our live grid *after* the regrow, and a line coming back out of history was stored
/// through `screen.rs:1441`, where `trim_trailing` composes over the rewrap's extent. So what
/// reddens here is the **composition** of `reflow::rewrap`'s predicate with `occupies_row`, not
/// the rewrap's predicate on its own: it catches the rewrap narrowing *below* `occupies_row`,
/// which is exactly `R3g-01`, and it is blind to the rewrap widening *past* it. The predicate
/// itself is read where nothing composes over it —
/// `mt_core`'s `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor`.
#[test]
fn r3h_ink_on_a_trailing_space_survives_a_resize_into_scrollback() {
    let (mt, rio, wez) = r3h_col1("\x1b[4mX \x1b[m", true);
    assert_eq!(
        (rio.attrs.underline, wez.attrs.underline),
        (true, true),
        "the two witnesses no longer agree that an underlined trailing space survives a \
         rewrap — this row's consensus is gone and the verdict must be re-taken: rio {rio:?} \
         wez {wez:?}"
    );
    assert!(
        mt.attrs.underline,
        "the rewrap dropped the underlined trailing space again — `R3g-01`. The extent this \
         reads is `reflow::rewrap`'s composed with `trim_trailing`'s, and the narrowing is \
         `rewrap`'s: only the three ink flags belong in it: {mt:?}"
    );

    let (mt, rio, wez) = r3h_col1("\x1b[9mX \x1b[m", true);
    assert_eq!(
        (rio.attrs.strike, wez.attrs.strike),
        (true, true),
        "the two witnesses no longer agree about a struck trailing space: rio {rio:?} wez {wez:?}"
    );
    assert!(
        mt.attrs.strike,
        "the rewrap dropped the struck trailing space — `R3g-01`: {mt:?}"
    );

    let (mt, _, wez) = r3h_col1("\x1b[53mX \x1b[m", true);
    assert_eq!(
        wez.overline,
        Some(true),
        "the one witness that can express an overline has stopped keeping it through a \
         rewrap — this axis had one and now has none: {wez:?}"
    );
    assert_eq!(
        mt.overline,
        Some(true),
        "the rewrap dropped the overlined trailing space — `R3g-01`, and this axis rests on \
         wezterm alone plus our own scroll path, which counts `OVERLINE`: {mt:?}"
    );

    // The other side of the decision: the witnesses keep italic on that column too, and we
    // deliberately do not. Asserted so that "copy what they do" reddens rather than passing.
    let (mt, rio, wez) = r3h_col1("\x1b[3mX \x1b[m", true);
    assert!(
        rio.attrs.italic && wez.attrs.italic,
        "the witnesses stopped keeping italic on the trailing column — the mechanism claim in \
         this test's comment was that they trim nothing, and it no longer holds: rio {rio:?} \
         wez {wez:?}"
    );
    // Deliberately nothing is asserted about `mt` here. `GridSource::cell` answers `None`
    // for an italic space whatever the rewrap did with the column — `occupies_row` does not
    // count `ITALIC` either — so an assertion on our side of this payload is green in both
    // directions and would witness nothing (METHOD §5). Our half of the italic decision is
    // read in `mt-core` instead, at `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_
    // and_not_the_cursor`, where the predicate is isolated from everything downstream of it.
    println!(
        "R3h ink on a trailing space through a resize: mt/rio/wez agree on underline and strike, mt/wez on overline, and italic stays ours-alone by decision"
    );
}

// ============================== G6 — SGR 58/59, the underline colour ===
// Session R7-02c. `BEHAVIOR-MATRIX.md`'s G6, the row REMEDIATION §1.6 Group 2 reopened: the
// terminfo deliberately stayed silent because `apply_sgr` had no arm for 58/59 and dropped
// the colour on the floor. It has one now, and this is the differential reading that says
// what it does agrees with the engines that carried the capability all along.
//
// **Aimed and cell-local, in R4a's shape, and `attrs/mod.rs` is not widened** (REMEDIATION
// §1.9). That module's doc comment excludes colour by name, and eight of group G's verdicts
// rest on the exclusion: `Attrs` is grid-wide and palette-dependent — `mt-core` resolves a
// colour at write time against the active theme while rio and wezterm store the instruction
// — so a colour axis inside it would measure whose default palette is whose. Everything
// below sidesteps that by comparing **truecolour**, which every engine stores as the exact
// bytes the program sent, and by comparing the indexed spellings only for *presence*.

/// One engine's answer about one cell's underline colour, in the only vocabulary all of them
/// share.
///
/// `Indexed` is deliberately not resolved: resolving it is what would make this a comparison
/// of palettes rather than of engines.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum UlColour {
    /// No override — the underline is drawn in the cell's own foreground.
    None,
    /// `SGR 58;2;r;g;b` or `58:2::r:g:b`, byte-exact in every engine here.
    Rgb(u8, u8, u8),
    /// `SGR 58;5;n`, kept as the index. **`mt-core` can never answer this** — see
    /// `ours_resolve_the_indexed_form_and_that_is_the_axis_we_are_blind_on`, which states the
    /// blindness rather than letting it pass as agreement.
    Indexed(u8),
}

/// Ours, off the cell the renderer would draw.
fn our_ul_colour(term: &Term, col: u16, row: u16) -> UlColour {
    let Some(cell) = term.cell(col, row) else {
        return UlColour::None;
    };
    match cell.ul_colour {
        mt_core::screen::NO_UL_COLOUR => UlColour::None,
        packed => UlColour::Rgb(
            ((packed >> 24) & 0xff) as u8,
            ((packed >> 16) & 0xff) as u8,
            ((packed >> 8) & 0xff) as u8,
        ),
    }
}

/// rio's, through the interned style set its own renderer reads — `style.underline_color`,
/// the field `Attr::UnderlineColor` writes (`crosswords/style.rs:56`).
fn rio_ul_colour(term: &Crosswords<VoidListener>, col: usize, row: usize) -> UlColour {
    use rio_vt::config::colors::AnsiColor;
    let square = term.grid[Line(row as i32)][Column(col)];
    let styles = term.grid.style_set.styles();
    let Some(style) = styles.get(square.style_id() as usize) else {
        return UlColour::None;
    };
    match style.underline_color {
        None => UlColour::None,
        Some(AnsiColor::Spec(rgb)) => UlColour::Rgb(rgb.r, rgb.g, rgb.b),
        Some(AnsiColor::Indexed(n)) => UlColour::Indexed(n),
        Some(AnsiColor::Named(named)) => UlColour::Indexed(named as u8),
    }
}

/// wezterm's, off the cell's own attributes. Stored in its **lazily boxed** `fat` half
/// (`wezterm-cell/src/lib.rs:99, 412`) — a cell with no underline colour allocates nothing,
/// which is the same trade `Screen::ul_colours` makes one level up and is worth noting where
/// the storage question was the row's first job.
fn wez_ul_colour(cell: &wezterm_term::Cell) -> UlColour {
    use wezterm_term::color::ColorAttribute;
    match cell.attrs().underline_color() {
        ColorAttribute::Default => UlColour::None,
        ColorAttribute::PaletteIndex(n) => UlColour::Indexed(n),
        ColorAttribute::TrueColorWithDefaultFallback(c)
        | ColorAttribute::TrueColorWithPaletteFallback(c, _) => {
            let (r, g, b, _) = c.to_srgb_u8();
            UlColour::Rgb(r, g, b)
        }
    }
}

/// qwertty's — the third lineage, ghostty's architecture — through the engine's own snapshot,
/// the same walk `attrs::qw_attrs` uses.
fn qw_ul_colour(style: &qwertty_term_vt::snapshot::CellStyle) -> UlColour {
    use qwertty_term_vt::snapshot::SnapshotColor;
    match style.underline_color {
        SnapshotColor::Default => UlColour::None,
        SnapshotColor::Palette(n) => UlColour::Indexed(n),
        SnapshotColor::Rgb { r, g, b } => UlColour::Rgb(r, g, b),
    }
}

/// Four engines' answer about column 0 of row 0, after `bytes`.
///
/// **Four, not six.** libghostty is dark without `--features ghostty` (D-08) and is not read
/// here at all rather than being read as an agreeing `None`; `alacritty_terminal` *can*
/// express the axis — `cell.underline_color()`, its own lazily-`Arc`ed `extra` — and is left
/// out because it is rio's own ancestor and would widen the majority without widening the
/// alphabet, which is the reason `oracle.rs`'s R5-03 row gives for its own use of it. The
/// three lineages that answer here are ours, rio/alacritty's, and ghostty's through qwertty.
fn four_ul_colours(bytes: &[u8]) -> [UlColour; 4] {
    const COLS: u16 = 20;
    const ROWS: u16 = 4;

    let mut mt = Term::new(COLS, ROWS);
    mt.advance(bytes, 0);

    let mut rio = rio_term(COLS, ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, bytes);

    let mut wez = wez_term_raw(COLS, ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let wez_answer = {
        let screen = wez.screen_mut();
        screen
            .get_cell(0, 0)
            .map_or(UlColour::None, |cell| wez_ul_colour(&cell))
    };

    let mut qw = qw_stream(COLS, ROWS);
    qw.feed(bytes);
    let snap = qw.handler.terminal.snapshot();
    let qw_answer = snap.all_rows[snap.active_start]
        .cells
        .first()
        .map_or(UlColour::None, |cell| qw_ul_colour(&cell.style));

    [
        our_ul_colour(&mt, 0, 0),
        rio_ul_colour(&rio, 0, 0),
        wez_answer,
        qw_answer,
    ]
}

/// **The positive control, and it is the one METHOD §6 asks for by name: the readers must be
/// able to say both things.**
///
/// A reader stuck at `None` and a correct reader over a terminal that dropped the colour are
/// the same green. So each of the four is shown answering `Rgb` on a cell that has one and
/// `None` on a cell beside it that does not, in the same buffer and in the same run.
#[test]
fn control_the_underline_colour_readers_can_see_both_on_and_off() {
    // `x` under a red underline colour, then 59, then `y` under none. Read at column 0 and,
    // for the off half, from a second buffer aimed the same way.
    let on = four_ul_colours(b"\x1b[4;58;2;255;0;0mx");
    let off = four_ul_colours(b"\x1b[4;58;2;255;0;0m\x1b[59mx");
    println!("G6 control: on {on:?} off {off:?}");
    for (n, engine) in ["mt", "rio", "wez", "qw"].iter().enumerate() {
        assert_eq!(
            on[n],
            UlColour::Rgb(255, 0, 0),
            "{engine}'s reader cannot see an underline colour that is there"
        );
        assert_eq!(
            off[n],
            UlColour::None,
            "{engine}'s reader answers a colour on a cell that has none — it is stuck at yes"
        );
    }
    // And the plain-underline case, which is what a reader keyed off the wrong field would
    // fail: an underline with no 58 must read `None` everywhere, not "the foreground".
    let plain = four_ul_colours(b"\x1b[4mx");
    println!("G6 control, plain underline: {plain:?}");
    assert_eq!(
        plain,
        [UlColour::None; 4],
        "an SGR 4 with no 58 is not a colour"
    );
}

/// **G6's verdict: `SGR 58/59` agree with three lineages over every spelling they share.**
///
/// The truecolour forms are compared byte for byte, which is possible precisely because none
/// of the four resolves them — a `58;2;r;g;b` is the same three bytes in every engine here,
/// so this is a comparison of engines and not of palettes (`attrs/mod.rs`'s exclusion, and
/// the reason this probe is here rather than there).
///
/// The colon spellings matter as much as the semicolon ones and are not a formality: `58:2::
/// r:g:b` — with the empty colour-space id — is what neovim actually emits for an LSP
/// undercurl, and it is the form a *second* colour parser would be free to get wrong. Ours is
/// the same `extended_colour` that reads `38`/`48`, which is why it cannot be.
#[test]
fn g6_sgr_58_and_59_agree_with_three_lineages() {
    for (name, bytes, want) in [
        (
            "58;2 semicolon",
            &b"\x1b[4;58;2;255;0;0mx"[..],
            UlColour::Rgb(255, 0, 0),
        ),
        (
            "58:2:: colon, empty colour space",
            &b"\x1b[4;58:2::0:255:0mx"[..],
            UlColour::Rgb(0, 255, 0),
        ),
        (
            "58:2: colon, no colour space",
            &b"\x1b[4;58:2:0:0:255mx"[..],
            UlColour::Rgb(0, 0, 255),
        ),
        (
            "59 resets",
            &b"\x1b[4;58;2;255;0;0m\x1b[59mx"[..],
            UlColour::None,
        ),
        (
            "SGR 0 resets",
            &b"\x1b[4;58;2;255;0;0m\x1b[0m\x1b[4mx"[..],
            UlColour::None,
        ),
        ("no 58 at all", &b"\x1b[4mx"[..], UlColour::None),
    ] {
        let four = four_ul_colours(bytes);
        println!(
            "G6 {name}: mt {:?} rio {:?} wez {:?} qw {:?}",
            four[0], four[1], four[2], four[3]
        );
        assert_eq!(
            four, [want; 4],
            "G6 {name}: the four engines do not agree, or do not agree on {want:?}"
        );
    }
}

/// **The one axis we are blind on, stated rather than filtered — REMEDIATION §1.9.**
///
/// `SGR 58;5;n` names a palette entry. rio, wezterm and qwertty keep the *index* and resolve
/// it when they draw; `mt-core` resolves at write time, through the same `palette_colour`
/// that `38;5;n` uses, and the cell holds the resulting colour. So on this spelling the four
/// cannot be compared by value at all — not because anyone is wrong, but because two of the
/// three things a reader could report (index, resolved colour, presence) are not held by
/// everybody.
///
/// What *is* comparable is presence, and that is asserted: all four agree there is an
/// override, and all four agree it is gone after `59`. The rest is recorded as blindness. It
/// is the same shape as `attrs/mod.rs`'s excluded axes and the same shape as rio's missing
/// overline bit — an absence with a name, never a case quietly dropped from a sweep.
#[test]
fn ours_resolve_the_indexed_form_and_that_is_the_axis_we_are_blind_on() {
    let four = four_ul_colours(b"\x1b[4;58;5;1mx");
    println!(
        "G6 58;5;1 (indexed): mt {:?} rio {:?} wez {:?} qw {:?}",
        four[0], four[1], four[2], four[3]
    );
    // Presence, which every engine can answer.
    for (n, engine) in ["mt", "rio", "wez", "qw"].iter().enumerate() {
        assert_ne!(
            four[n],
            UlColour::None,
            "{engine} lost an indexed underline colour"
        );
    }
    // The three witnesses keep the index itself.
    for (n, engine) in [(1, "rio"), (2, "wez"), (3, "qw")] {
        assert_eq!(
            four[n],
            UlColour::Indexed(1),
            "{engine} stopped keeping the index"
        );
    }
    // And ours is the resolved colour — the *same* one `\e[38;5;1m` resolves to, which is the
    // property that actually matters and the one a program can see. Read off our own palette
    // rather than asserted as a constant: `OSC 4` can retint index 1 per session.
    let mut probe = Term::new(20, 4);
    probe.advance(b"\x1b[38;5;1mx", 0);
    let fg_of_index_1 = probe.cell(0, 0).expect("a written cell").fg;
    assert_eq!(
        four[0],
        UlColour::Rgb(
            ((fg_of_index_1 >> 24) & 0xff) as u8,
            ((fg_of_index_1 >> 16) & 0xff) as u8,
            ((fg_of_index_1 >> 8) & 0xff) as u8,
        ),
        "our 58;5;n and 38;5;n disagree about index 1 — they must go through one palette"
    );
    // After 59 the presence agreement holds in the other direction, which is what stops this
    // test passing on a reader stuck at "there is something there".
    let cleared = four_ul_colours(b"\x1b[4;58;5;1m\x1b[59mx");
    assert_eq!(
        cleared,
        [UlColour::None; 4],
        "59 must clear the indexed form on every engine"
    );
}

/// **The second axis we are narrower on, and it is a *read* mask rather than a storage gap.**
///
/// `SGR 58` with no `SGR 4` anywhere: rio, wezterm and qwertty all report the colour, and we
/// report `None`. The colour **is** stored — `print_char` stamps it unconditionally — but
/// `Screen`'s accessor masks it behind `flags::UNDERLINE`, because that is the only path that
/// draws it: `cell_rule_vertex` reads the array inside `which == 0u` and past `CF_UNDERLINE`,
/// so a colour on a cell with no rule cannot reach a pixel in any engine. The mask is what
/// keeps the fetch off the plain-glyph path, which is the session block's own requirement.
///
/// **What it costs is a readback difference, not a picture difference** — and the case that
/// says so is the second one below: set the colour first, turn the underline on afterwards,
/// and all four agree again, because by then the cell has both. The mask can only hide a
/// colour on a cell that would draw nothing with it.
///
/// Characterised rather than filtered (REMEDIATION §1.9), and it is also the **only** guard on
/// the mask: delete the `flags & UNDERLINE` branch in `view_cell_with_birth` and nothing else
/// in the tree reddens — `Screen::ul_colour_at` is unmasked and every other probe sends
/// underlined payloads.
#[test]
fn a_colour_with_no_underline_is_stored_and_not_reported() {
    let bare = four_ul_colours(b"\x1b[58;2;255;0;0mx");
    println!(
        "G6 58 with no 4: mt {:?} rio {:?} wez {:?} qw {:?}",
        bare[0], bare[1], bare[2], bare[3]
    );
    assert_eq!(
        bare[0],
        UlColour::None,
        "our reader stopped masking the colour"
    );
    assert_eq!(
        &bare[1..],
        &[UlColour::Rgb(255, 0, 0); 3],
        "a witness stopped reporting a colour on a cell with no underline — the divergence \
         this case characterises has changed shape"
    );

    // The same cell, underlined afterwards: the mask lifts and the four agree.
    let underlined = four_ul_colours(b"\x1b[58;2;255;0;0m\x1b[4mx");
    println!(
        "G6 58 then 4: mt {:?} rio {:?} wez {:?} qw {:?}",
        underlined[0], underlined[1], underlined[2], underlined[3]
    );
    assert_eq!(
        underlined,
        [UlColour::Rgb(255, 0, 0); 4],
        "the pen must carry the colour across an intervening SGR 4 — if this fails the mask \
         is hiding something a program can see drawn"
    );
}

/// **A scroll under an underlining pen: 2–2, and we are on a side rather than alone.**
///
/// `scroll_up` hands the pen through whole, so the row exposed at the bottom is an underlined
/// blank in every engine here. What differs is whether the pen's *underline colour* rides
/// along: rio and wezterm carry it, and **qwertty does not — nor do we**, because
/// `clear_side_range` blanks the colour with the rest of the side arrays.
///
/// Our exposed cell is underlined (asserted below), so this is not the read mask of the test
/// above showing through; it is the storage decision. Putting the colour into `Blank` would
/// add a per-cell store to the hottest blanking path in `screen.rs` — the one a line feed
/// takes — to change what an invisible blank reports. Left as it is, deliberately, and the
/// count is why: at 2–2 there is no majority to be on the wrong side of, and the engine that
/// shares our reading is the third lineage.
#[test]
fn a_scroll_exposed_row_keeps_the_underline_and_drops_its_colour_as_qwertty_does() {
    const COLS: u16 = 20;
    const ROWS: u16 = 4;
    let bytes: &[u8] = b"a\r\nb\r\nc\r\nd\x1b[4;58;2;255;0;0m\x1b[S";

    let mut mt = Term::new(COLS, ROWS);
    mt.advance(bytes, 0);
    let exposed = mt.cell(0, ROWS - 1).expect("the exposed row");
    assert!(
        exposed.flags & mt_core::screen::flags::UNDERLINE != 0,
        "the scroll stopped carrying the pen's attributes, so this case no longer measures \
         what it says it does"
    );

    let mut rio = rio_term(COLS, ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, bytes);
    let mut wez = wez_term_raw(COLS, ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let wez_answer = {
        let screen = wez.screen_mut();
        screen
            .get_cell(0, i64::from(ROWS - 1))
            .map_or(UlColour::None, |cell| wez_ul_colour(&cell))
    };
    let mut qw = qw_stream(COLS, ROWS);
    qw.feed(bytes);
    let snap = qw.handler.terminal.snapshot();
    let qw_answer = snap.all_rows[snap.active_start + usize::from(ROWS - 1)]
        .cells
        .first()
        .map_or(UlColour::None, |cell| qw_ul_colour(&cell.style));

    let four = [
        our_ul_colour(&mt, 0, ROWS - 1),
        rio_ul_colour(&rio, 0, usize::from(ROWS - 1)),
        wez_answer,
        qw_answer,
    ];
    println!(
        "G6 scroll-exposed row: mt {:?} rio {:?} wez {:?} qw {:?}",
        four[0], four[1], four[2], four[3]
    );
    assert_eq!(
        four,
        [
            UlColour::None,
            UlColour::Rgb(255, 0, 0),
            UlColour::Rgb(255, 0, 0),
            UlColour::None,
        ],
        "the 2–2 split this case records has moved — re-count before changing `Blank`"
    );
}

// ================================================ J8 — OSC colour resets (R7-02e) ===
// `MATRIX:325` grades J8 `NO`/`MISSING`: *"`reset_color` in R and A; `ResetColors`/
// `ResetDynamicColor` in W. RIS does restore the palette, but the OSC spellings are
// unhandled."* The set halves landed with D-02 (`R3-10`); this is their inverse.
//
// **Only one of the two oracles can witness this axis, and saying so is the point.** rio's
// OSC-colour readback in this embedding answers a *constant* — `8080/8080/8080` for
// `OSC 10`/`11`/`12` and `1111/0909/0505` for palette index 1 — **including after a set it
// should reflect**, which the controls below assert outright. A witness answering a constant
// cannot distinguish a reset from a refusal (METHOD §6), so rio is recorded as blind here
// rather than counted as agreeing. wezterm's controls move, so wezterm is the witness.
//
// The differential is not byte equality: the two engines have different default palettes, so
// the shared claim is **"a reset returns each engine to its own baseline"**, measured on both.

/// The reply an engine gives to `query` after `prefix`, for the three engines.
fn reset_probe(prefix: &[u8], query: &[u8]) -> Three<Vec<u8>> {
    let mut bytes = prefix.to_vec();
    bytes.extend_from_slice(query);
    three_replies(&bytes)
}

/// **The controls first** (METHOD §6): each engine's reader must be shown able to say
/// *"changed"* before any of its *"back to the default"* readings is worth anything.
#[test]
fn control_the_osc_colour_readback_can_see_a_set() {
    let mut rio_blind = Vec::new();
    for (name, set, query) in [
        (
            "palette index 1",
            &b"\x1b]4;1;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]4;1;?\x1b\\"[..],
        ),
        (
            "default foreground",
            &b"\x1b]10;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]10;?\x1b\\"[..],
        ),
        (
            "default background",
            &b"\x1b]11;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]11;?\x1b\\"[..],
        ),
        (
            "cursor colour",
            &b"\x1b]12;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]12;?\x1b\\"[..],
        ),
    ] {
        let base = reset_probe(b"", query);
        let after = reset_probe(set, query);
        println!(
            "J8 control {name:>20}: mt {:?} -> {:?} | rio {:?} -> {:?} | wez {:?} -> {:?}",
            show(&base.mt),
            show(&after.mt),
            show(&base.rio),
            show(&after.rio),
            show(&base.wez),
            show(&after.wez)
        );
        assert_ne!(
            base.mt, after.mt,
            "{name}: our own readback cannot see a set — it is measuring nothing"
        );
        assert_ne!(
            base.wez, after.wez,
            "{name}: wezterm's readback cannot see a set — the witness is blind"
        );
        if base.rio == after.rio {
            rio_blind.push(name);
        }
    }
    // Recorded, not asserted away: this is *why* the J8 verdict rests on one oracle. If rio
    // ever starts reflecting a set here, this list shrinks and the row gains a second witness.
    assert_eq!(
        rio_blind,
        [
            "palette index 1",
            "default foreground",
            "default background",
            "cursor colour"
        ],
        "rio's OSC-colour readback moved on an axis it used to answer a constant on — \
         re-take J8's differential, it now has two witnesses"
    );
}

/// **J8 — `OSC 104` and `OSC 110`/`111`/`112`.** Each reset returns the engine to its own
/// baseline, and an *indexed* `104` leaves every other index alone — the case that separates
/// a real reset from a blanket one.
#[test]
fn j8_osc_colour_resets_return_each_engine_to_its_own_default() {
    for (name, set, reset, query) in [
        (
            "104 bare",
            &b"\x1b]4;1;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]104\x1b\\"[..],
            &b"\x1b]4;1;?\x1b\\"[..],
        ),
        (
            "104;1",
            &b"\x1b]4;1;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]104;1\x1b\\"[..],
            &b"\x1b]4;1;?\x1b\\"[..],
        ),
        (
            "110",
            &b"\x1b]10;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]110\x1b\\"[..],
            &b"\x1b]10;?\x1b\\"[..],
        ),
        (
            "111",
            &b"\x1b]11;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]111\x1b\\"[..],
            &b"\x1b]11;?\x1b\\"[..],
        ),
        (
            "112",
            &b"\x1b]12;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]112\x1b\\"[..],
            &b"\x1b]12;?\x1b\\"[..],
        ),
    ] {
        let baseline = reset_probe(b"", query);
        let mut prefix = set.to_vec();
        prefix.extend_from_slice(reset);
        let after = reset_probe(&prefix, query);
        println!(
            "J8 {name:>9}: mt {:?} (baseline {:?}) | wez {:?} (baseline {:?})",
            show(&after.mt),
            show(&baseline.mt),
            show(&after.wez),
            show(&baseline.wez)
        );
        assert_eq!(
            after.mt, baseline.mt,
            "{name}: our reset must land back on our own default"
        );
        assert_eq!(
            after.wez, baseline.wez,
            "wezterm's {name} must land back on its default — the witness moved"
        );
    }

    // The discriminating case: resetting index 2 must not touch index 1. Both engines agree,
    // and here they agree byte for byte because the value under test is the one *we* set.
    let indexed = reset_probe(
        b"\x1b]4;1;rgb:ff/00/00\x1b\\\x1b]104;2\x1b\\",
        b"\x1b]4;1;?\x1b\\",
    );
    println!(
        "J8 104;2 leaves index 1: mt {:?} | wez {:?}",
        show(&indexed.mt),
        show(&indexed.wez)
    );
    assert_eq!(
        indexed.mt, b"\x1b]4;1;rgb:ffff/0000/0000\x1b\\",
        "104;2 reset an index it was not given"
    );
    assert_eq!(
        indexed.mt, indexed.wez,
        "104;2 must leave index 1 exactly where wezterm leaves it"
    );

    // A reset with nothing to undo is a no-op, not a change — the other half of the control.
    let untouched = reset_probe(b"\x1b]110\x1b\\", b"\x1b]10;?\x1b\\");
    assert_eq!(
        untouched.mt,
        reset_probe(b"", b"\x1b]10;?\x1b\\").mt,
        "110 moved a default nobody had set"
    );
}

/// **RIS restores the dynamic colours too, and it did not before `R7-02e`.** The palette was
/// already restored (`t.ansi = t.theme.ansi()`); `theme.fg`/`theme.bg`/`cursor_colour` were
/// not, so a program that set `OSC 11` and died holding it left every later program on a
/// background the user never chose and `reset` could not undo it. wezterm restores all of
/// them, which is what makes this a defect of ours rather than a difference.
#[test]
fn j8_ris_restores_the_dynamic_colours_on_both_engines() {
    for (name, set, query) in [
        (
            "foreground",
            &b"\x1b]10;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]10;?\x1b\\"[..],
        ),
        (
            "background",
            &b"\x1b]11;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]11;?\x1b\\"[..],
        ),
        (
            "cursor",
            &b"\x1b]12;rgb:ff/00/00\x1b\\"[..],
            &b"\x1b]12;?\x1b\\"[..],
        ),
    ] {
        let baseline = reset_probe(b"", query);
        let mut prefix = set.to_vec();
        prefix.extend_from_slice(b"\x1bc");
        let after = reset_probe(&prefix, query);
        println!(
            "J8 RIS {name:>10}: mt {:?} (baseline {:?}) | wez {:?} (baseline {:?})",
            show(&after.mt),
            show(&baseline.mt),
            show(&after.wez),
            show(&baseline.wez)
        );
        assert_eq!(after.mt, baseline.mt, "RIS must restore the default {name}");
        assert_eq!(
            after.wez, baseline.wez,
            "wezterm's RIS must restore the default {name} — the witness moved"
        );
    }
}
