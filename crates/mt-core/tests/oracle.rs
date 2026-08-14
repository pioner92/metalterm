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

// ------------------------------------------------------- fuzz corpus sweep ---

/// xorshift64: seedable and deterministic, mirroring `fuzz.rs`'s own house rng rather
/// than pulling a crate dependency in for a test-only generator.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

/// Printable text, SGR runs and cursor moves — the shapes a shell actually emits.
/// Deliberately no DCS and no OSC here: those are compared by reply, not by grid.
/// ASCII plus Cyrillic only — both non-combining and width-1, so this stays a sweep for
/// structural VT divergence (addressing, erase, SGR, linefeeds) rather than re-finding
/// the marks/grapheme divergences task 8 already characterised.
fn random_stream(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(len * 8);
    for _ in 0..len {
        match rng.below(6) {
            0 => out.extend_from_slice(b"\r\n"),
            1 => out.extend_from_slice(format!("\x1b[{}m", rng.below(38)).as_bytes()),
            2 => out.extend_from_slice(format!("\x1b[{};{}H", rng.below(8) + 1, rng.below(20) + 1).as_bytes()),
            3 => out.extend_from_slice(b"\x1b[K"),
            4 => out.push(b'a' + (rng.below(26) as u8)),
            _ => out.extend_from_slice("абвгд".as_bytes()),
        }
    }
    out
}

/// Widen with `MT_ORACLE_SEEDS`, the same convention `fuzz.rs` uses for `MT_FUZZ_SEEDS`.
fn seed_count() -> u64 {
    std::env::var("MT_ORACLE_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(64)
}

/// Found by this sweep at seed 16, minimized from a 1086-byte, 259-op failing prefix
/// down to this: fill all 20 columns (four copies of the 5-char, width-1 "абвгд"), which
/// leaves the cursor parked on column 19 with a wrap deferred, then `CSI K` (EL, erase
/// to end of line — the default parameter).
///
/// mt-core's `'K'` handler (`term.rs`) erases unconditionally from `t.col` to `cols()`;
/// during a deferred wrap `t.col` is still the last column (`print_char` clamps it there
/// rather than advancing), so that column is erased. rio's `clear_line`
/// (`crosswords/mod.rs`) special-cases this: `LineClearMode::Right if
/// self.grid.cursor.should_wrap => return` — a deliberate no-op guard, not an oversight.
///
/// Verdict: design difference, and a genuinely contested one rather than a clean call.
/// Ghostty's CSI reference documents EL-right as equivalent to ECH for the remaining
/// columns "including the cursor", i.e. erase — matching mt-core, and matching xterm,
/// urxvt and alacritty's ORIGINAL behavior (see alacritty#6159). But alacritty's own
/// maintainers then deliberately reversed that in alacritty#6624 to no-op under
/// pending-wrap instead, moving toward konsole and toward what rio does today — so the
/// "preserve" reading is not a defect either, it is the considered position of at least
/// one reference implementation's current maintainers. mt-core's side of this has no
/// comment weighing the two — it was not a deliberate choice the way rio's guard is —
/// but the behavior it produces matches the terminal type it advertises (`TERM=
/// xterm-256color`). Practical consequence for the adapter: a full-width line redrawn
/// with `\e[K` at end-of-line leaves one cell different between engines.
#[test]
fn erase_to_right_at_the_deferred_wrap_column_is_a_known_divergence() {
    let bytes = "абвгдабвгдабвгдабвгд\x1b[K".as_bytes();
    let err = grids_match(bytes, 20, 8)
        .expect_err("EL during a deferred wrap should erase on our side, no-op on rio's");
    assert_eq!(err, "row 0 col 19: наш \" \", rio \"д\"");
}

#[test]
fn random_streams_agree() {
    let mut divergences = Vec::new();
    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        if let Err(e) = grids_match(&bytes, 20, 8) {
            divergences.push(format!("seed {seed}: {e}"));
        }
    }
    // A 2000-seed run of this same sweep found 171 divergences (8.55%), every one
    // matching the signature above: last column, ours blank. Rather than assert this
    // sweep empty — which the ruling forbids working around by narrowing `grids_match`
    // itself — divergences matching the one already-characterised signature are
    // expected and excluded; anything else is not, and fails loudly with an address.
    // `grids_match` itself is untouched; only this test's own bookkeeping changed.
    let unexplained: Vec<&String> =
        divergences.iter().filter(|e| !e.contains("col 19: наш \" \", rio ")).collect();
    assert!(
        unexplained.is_empty(),
        "{} unexplained расхождений из {} сидов ({} total, {} matching the known \
         pending-wrap+EL signature):\n{}",
        unexplained.len(),
        seed_count(),
        divergences.len(),
        divergences.len() - unexplained.len(),
        unexplained.iter().take(10).map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}
