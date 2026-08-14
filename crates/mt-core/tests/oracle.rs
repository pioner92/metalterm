//! Differential oracle: our model against `rio-vt` on the same bytes.
//!
//! Grid comparison only. Replies to queries (DA, DSR) are compared in a separate test —
//! a matching grid says nothing about what went back to the child.

use mt_core::screen::DEFAULT_SCROLLBACK_LIMIT;
use mt_core::{GridSource, Term};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::grid::Dimensions;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::event::{VoidListener, WindowId};
use rio_vt::performer::handler::Processor;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    /// The trait doc says "includes scrollback and visible lines". rio's own reference
    /// impl, `CrosswordsSize` (`crosswords/mod.rs:5438`), returns `screen_lines()` here too
    /// — but that struct is a resize *target* with no fixed scrollback to report. Ours is
    /// different: it's 1:1 with a `Crosswords::new(..., scrollback_lines)` call that always
    /// passes the same cap, so we can give the honest answer instead of copying the same
    /// gap. Confirmed inert either way — neither `Crosswords::new` nor `Crosswords::resize`
    /// (nor `Graphics::new`/`resize`, which they call) reads `.total_lines()` off the
    /// `Dimensions` argument in 0.5.24; only `.columns()`, `.screen_lines()`, and the square
    /// dimensions. The dependency is a caret range, and a version that starts reading it
    /// should get the real cap, not the screen size.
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

/// A cell's full text: base character plus combining marks. Comparing `.ch`/`c()` alone
/// (the original version of this function) drops marks silently — both engines could
/// disagree about a combining accent and this comparison would never see it. A blank base
/// folds to a space; marks, which never occur without one, pass through unchanged.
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

/// As `ours`, via `Grid::cell_text` rather than `Square::c()` — `c()`'s own doc comment
/// says combining marks, ZWJ joiners and variation selectors live in `Extras::zerowidth`
/// and reading only `c()` drops them. `cell_text` yields the base char followed by those
/// marks and already guards the bg-only/extras-id aliasing `Square::extras_id` warns about.
fn theirs(term: &Crosswords<VoidListener>, col: usize, row: usize) -> String {
    let mut chars = term.grid.cell_text(Pos::new(Line(row as i32), Column(col)));
    let mut out = String::new();
    match chars.next() {
        Some(c) if c != '\0' => out.push(c),
        _ => out.push(' '),
    }
    out.extend(chars);
    out
}

fn grids_match(bytes: &[u8], cols: u16, rows: u16) -> Result<(), String> {
    let mut ours_term = Term::new(cols, rows);
    ours_term.advance(bytes, 0);

    let size = Size { cols: cols as usize, rows: rows as usize };
    let mut theirs_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut theirs_term, bytes);

    for row in 0..rows {
        for col in 0..cols {
            let a = ours(&ours_term, col, row);
            let b = theirs(&theirs_term, col as usize, row as usize);
            if a != b {
                return Err(format!(
                    "row {row} col {col}: наш {a:?}, rio {b:?}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn plain_text_and_sgr_agree() {
    let cases: &[&[u8]] = &[
        b"hello world",
        b"\x1b[1;32mgreen bold\x1b[0m plain",
        b"one\r\ntwo\r\nthree",
        b"abc\x1b[2Dx",
    ];
    for case in cases {
        grids_match(case, 20, 6).unwrap_or_else(|e| panic!("{:?}: {e}", String::from_utf8_lossy(case)));
    }
}

/// Fix round 1, Finding 1's positive check: the original `ours`/`theirs` compared only the
/// base character, so a divergence confined to marks was invisible — `grids_match` could
/// not tell a matching accent from a missing one. Proof it now can: both sides carry the
/// mark (measured directly, not inferred from `grids_match` alone, since two blanks would
/// also agree), and the byte sequence still matches end to end.
#[test]
fn a_combining_mark_agrees_and_is_actually_seen() {
    let bytes = "e\u{0301}".as_bytes(); // e + combining acute
    let mut term = Term::new(20, 6);
    term.advance(bytes, 0);
    assert_eq!(ours(&term, 0, 0), "e\u{0301}", "the comparison must read the mark, not just the base char");
    grids_match(bytes, 20, 6).expect("base + one combining accent, both sides");
}

/// A real divergence in the marks Finding 1 made visible — not manufactured to satisfy a
/// prediction. A lone combining accent (above) agrees on both sides; this one doesn't,
/// because it is past our own documented limit. `MAX_MARKS = 2` (screen.rs): "a base plus
/// an accent, or Vietnamese base plus tone plus diacritic. Anything past that is dropped."
/// rio's `Extras::zerowidth` is an unbounded `Vec<char>`. Three stacked accents exceed our
/// cap, so the third survives only on rio's side.
///
/// Verdict: design difference — our fixed 2-mark cap versus rio's unbounded mark storage.
/// Recorded in `docs/superpowers/plans/oracle-divergences.md`.
#[test]
fn marks_past_our_cap_are_a_known_divergence() {
    let bytes = "e\u{0300}\u{0301}\u{0302}".as_bytes(); // grave + acute + circumflex: 3 marks
    let err = grids_match(bytes, 20, 6).expect_err("MAX_MARKS = 2 should drop the third accent on our side, not rio's");
    let expected = format!("row 0 col 0: наш {:?}, rio {:?}", "e\u{0300}\u{0301}", "e\u{0300}\u{0301}\u{0302}");
    assert_eq!(err, expected);
}

/// Finding 2: rio defaults `Mode::GRAPHEME_CLUSTER` on (`crosswords/mod.rs:521` in 0.5.24);
/// mt-core has no clustering, only per-codepoint width (`width.rs`). Ruling: do not disable
/// rio's clustering to make this agree — two engines segmenting Unicode differently is a
/// real difference the migration has to account for, so this test characterises it instead.
///
/// mt-core treats each emoji as its own wide cell and glues a following ZWJ onto it as a
/// mark; rio folds the whole 4-emoji/3-ZWJ family sequence into one grapheme cluster at a
/// single cell. Divergence starts at cell 0 itself, not where the emoji "should" continue:
/// rio's cell 0 carries the entire cluster's text via `Extras::zerowidth`, ours carries only
/// the first emoji plus its one attached mark.
///
/// Coordinate moved from the review's own proof (row 0 col 2, on the pre-fix base-char-only
/// comparison) to col 0 here: under `.ch`/`c()` alone, col 0 happened to agree — both engines'
/// base char there is the same first emoji — so the old comparison's first visible mismatch
/// was col 2, where our second emoji and rio's blank cell differ by base char alone. Comparing
/// full text catches the real divergence one cell earlier, at the cluster itself. Not a
/// regression; a more complete comparison finding an earlier disagreement.
///
/// Verdict: design difference — rio clusters graphemes, mt-core does not. Recorded in
/// `docs/superpowers/plans/oracle-divergences.md`.
#[test]
fn zwj_emoji_sequence_is_a_known_divergence() {
    let bytes = "👨\u{200D}👩\u{200D}👧\u{200D}👦".as_bytes(); // family: man, woman, girl, boy
    let err = grids_match(bytes, 20, 6).expect_err("rio should cluster the sequence, mt-core should not");
    let expected = format!(
        "row 0 col 0: наш {:?}, rio {:?}",
        "👨\u{200D}",
        "👨\u{200D}👩\u{200D}👧\u{200D}👦"
    );
    assert_eq!(err, expected);
}
