//! Differential oracle: our model against `rio-vt` and `wezterm-term` on the same bytes.
//!
//! Two witnesses, not one, and that is the point. `rio-vt`'s `crosswords` carries
//! alacritty's architecture, so agreement between them proves nothing about either;
//! `wezterm-term` is an unrelated lineage. Only with both does the consensus rule mean
//! anything — differ from both while they agree, and the bug is ours.
//!
//! The pairwise `rio` comparisons below are per-cell and exact. The three-way section at
//! the end compares the same cells and applies the rule. Replies to queries (DA, DSR) are a
//! separate test — a matching grid says nothing about what went back to the child.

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

/// A cell's full text: base character plus combining marks, **or the grapheme cluster it
/// carries**. Comparing `.ch`/`c()` alone (the original version of this function) drops
/// marks silently — both engines could disagree about a combining accent and this
/// comparison would never see it. A blank base folds to a space; marks, which never occur
/// without one, pass through unchanged.
///
/// **The cluster arm is `R7-02g`'s and it is not cosmetic.** Once a family emoji is stored
/// as one cell with an id into the screen's cluster table, `cell.ch` is the first scalar and
/// `cell.marks` is empty — so a reader that stops there reports `"👨"` for a cell holding
/// the whole family, and the oracle would convict us of a divergence the model does not
/// have. This is the same fold `LineRef::write_text` does for a ⌘C, applied to the
/// comparison: it reads what the cell *holds*, which is what rio's `Extras::zerowidth` arm
/// on the other side reads too.
fn ours(term: &Term, col: u16, row: u16) -> String {
    let mut out = String::new();
    match term.cell(col, row) {
        Some(cell) if cell.ch != '\0' => {
            let cluster = mt_core::GridSource::cluster(term, cell.cluster);
            if cluster.is_empty() {
                out.push(cell.ch);
                out.extend(cell.marks.into_iter().filter(|&m| m != '\0'));
            } else {
                out.extend(cluster);
            }
        }
        _ => out.push(' '),
    }
    out
}

/// As `ours`, via `Grid::cell_text` rather than `Square::c()` — `c()`'s own doc comment
/// says combining marks, ZWJ joiners and variation selectors live in `Extras::zerowidth`
/// and reading only `c()` drops them. `cell_text` yields the base char followed by those
/// marks and already guards the bg-only/extras-id aliasing `Square::extras_id` warns about.
///
/// `row` is rio's own `Line` index and is signed on purpose: `0` is the top visible row and
/// a negative row reaches into scrollback, `-1` being the line directly above the viewport.
/// A3 reads history through this same function rather than a second one, so the visible grid
/// and the history behind it can never drift apart in how a cell is spelled. Rio's
/// `Storage::compute_index` carries a `debug_assert` on the far end, so callers must stay
/// within `-grid.history_size()..grid.screen_lines()`.
fn theirs(term: &Crosswords<VoidListener>, col: usize, row: i32) -> String {
    let mut chars = term.grid.cell_text(Pos::new(Line(row), Column(col)));
    let mut out = String::new();
    match chars.next() {
        Some(c) if c != '\0' => out.push(c),
        _ => out.push(' '),
    }
    out.extend(chars);
    out
}

/// One mismatching cell, in the same shape `grids_match`'s error string carries.
struct Mismatch {
    row: u16,
    col: u16,
    ours: String,
    theirs: String,
}

impl Mismatch {
    fn describe(&self) -> String {
        format!(
            "row {} col {}: наш {:?}, rio {:?}",
            self.row, self.col, self.ours, self.theirs
        )
    }
}

/// Every mismatching cell in row-major order — not just the first. `grids_match` stopped
/// at the first, which is right for a single case but wrong for a sweep: a second,
/// unrelated divergence hiding behind an already-known one in the same grid would never
/// be seen (fix round 1, Finding 1). Built once here so `grids_match` and the sweep's
/// classifier walk the identical comparison and can't drift apart from each other.
fn all_mismatches(bytes: &[u8], cols: u16, rows: u16) -> Vec<Mismatch> {
    let mut ours_term = Term::new(cols, rows);
    ours_term.advance(bytes, 0);

    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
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

    let mut mismatches = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let a = ours(&ours_term, col, row);
            let b = theirs(&theirs_term, col as usize, i32::from(row));
            if a != b {
                mismatches.push(Mismatch {
                    row,
                    col,
                    ours: a,
                    theirs: b,
                });
            }
        }
    }
    mismatches
}

/// First mismatch only — right for a single hand-built case, where one clear error beats
/// an exhaustive dump. Built on `all_mismatches` rather than its own walk (below cost:
/// grids here are at most 4800 cells, microseconds either way) so the early-return
/// behavior every existing caller relies on can never silently diverge from what the
/// sweep sees.
fn grids_match(bytes: &[u8], cols: u16, rows: u16) -> Result<(), String> {
    match all_mismatches(bytes, cols, rows).into_iter().next() {
        Some(m) => Err(m.describe()),
        None => Ok(()),
    }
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
        grids_match(case, 20, 6)
            .unwrap_or_else(|e| panic!("{:?}: {e}", String::from_utf8_lossy(case)));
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
    assert_eq!(
        ours(&term, 0, 0),
        "e\u{0301}",
        "the comparison must read the mark, not just the base char"
    );
    grids_match(bytes, 20, 6).expect("base + one combining accent, both sides");
}

/// A real divergence in the marks Finding 1 made visible — not manufactured to satisfy a
/// prediction. A lone combining accent (above) agrees on both sides; this one doesn't,
/// because it is past our own documented limit. rio's `Extras::zerowidth` is an unbounded
/// `Vec<char>`, ours is a fixed array, so past the cap the extra mark survives only on
/// rio's side.
///
/// **Moved from three marks to four (B2, 2026-08-14).** The three-mark case used to sit
/// here and now agrees: `MAX_MARKS` went 2 → 3 because real text needs three — Biblical
/// Hebrew with cantillation, measured on Genesis 1:1, where two of eighteen bases carry
/// three marks. The divergence did not vanish, it moved up by one, which is what a cap
/// does; the test follows it rather than being deleted, since the *shape* — fixed array
/// against unbounded vector — is unchanged and still worth a witness.
///
/// Verdict: design difference — our fixed cap versus rio's unbounded mark storage.
/// Recorded in `docs/superpowers/plans/oracle-divergences.md`.
#[test]
fn marks_past_our_cap_are_a_known_divergence() {
    // grave + acute + circumflex + tilde: four marks, one past the cap.
    let bytes = "e\u{0300}\u{0301}\u{0302}\u{0303}".as_bytes();
    let err = grids_match(bytes, 20, 6)
        .expect_err("the cap should drop the fourth accent on our side, not rio's");
    let expected = format!(
        "row 0 col 0: наш {:?}, rio {:?}",
        "e\u{0300}\u{0301}\u{0302}", "e\u{0300}\u{0301}\u{0302}\u{0303}"
    );
    assert_eq!(err, expected);
}

/// The other half of the same change, and the one that makes it worth having: three marks
/// now **agree** with both witnesses, where before we dropped the third.
#[test]
fn three_marks_now_agree_with_both_witnesses() {
    // The cantillated Hebrew base from Genesis 1:1: shin + shin-dot + hiriq + tipeha.
    let bytes = "\u{05E9}\u{05C1}\u{05B4}\u{0596}".as_bytes();
    grids_match(bytes, 20, 6).expect("three marks on one base, ours against rio");

    // Asserted against the sequence itself, not merely against each other: two readers that
    // both fold marks away would be equal and both wrong, which is the exact failure this
    // file exists to prevent. `wez_cells`'s reading was checked for single marks in A8 and
    // never for three.
    let want = "\u{05E9}\u{05C1}\u{05B4}\u{0596}";
    let wez = wez_cells(bytes, 20, 6);
    let mine = our_cells(bytes, 20, 6);
    assert_eq!(mine[0][0], want, "our reader lost a mark");
    assert_eq!(wez[0][0], want, "wezterm's reader lost a mark");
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
fn zwj_emoji_sequence_agrees_with_rio() {
    let bytes = "👨\u{200D}👩\u{200D}👧\u{200D}👦".as_bytes(); // family: man, woman, girl, boy
    grids_match(bytes, 20, 6).expect("mt-core and rio must now fold the family into one cell");
}

/// The written corpus the inversion above needs, and it is written rather than seeded.
///
/// **METHOD §6 is the whole reason.** `random_ops` emits three CSI finals plus ASCII and
/// Cyrillic and **no wide characters at any seed count**, so "N seeds, 0 divergences" says
/// nothing whatever about clusters — it is `0 vs 0`, the signature of a reader that sees
/// nothing. Every sequence below is named.
///
/// The families are the three the row names plus the two the original test never reached:
/// a subdivision flag, whose payload is tag characters, and a profession sequence, which is
/// the shape a `gh` review comment actually prints.
#[test]
fn the_emoji_families_agree_with_rio_cell_for_cell() {
    let product_grids_match = |bytes: &[u8], cols: u16, rows: u16| {
        let mut ours_term = Term::new(cols, rows);
        ours_term.apply_metalterm_profile();
        ours_term.advance(bytes, 0);

        let size = Size {
            cols: cols as usize,
            rows: rows as usize,
        };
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
                let b = theirs(&theirs_term, col as usize, i32::from(row));
                if a != b {
                    return Err(Mismatch {
                        row,
                        col,
                        ours: a,
                        theirs: b,
                    }
                    .describe());
                }
            }
        }
        Ok(())
    };

    for (name, text) in [
        ("family", "👨\u{200D}👩\u{200D}👧\u{200D}👦"),
        ("skin tone", "👍\u{1F3FD}"),
        ("profession + tone", "\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}"),
        ("flag", "🇺🇸"),
        ("two flags", "🇺🇸🇬🇧"),
        (
            "subdivision flag",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}",
        ),
        // The negative half, and it is the half that makes the rest mean something: an
        // ordinary base with a combining mark must **not** become a cluster, and a ZWJ
        // after a letter is a shaping control that must not drag the emoji after it in.
        ("letter + acute", "e\u{0301}"),
        ("CJK + acute", "中\u{0301}"),
        ("ZWJ after a letter", "a\u{200D}👩"),
        (
            "mixed line",
            "feat: 👨\u{200D}👩\u{200D}👧\u{200D}👦 and 🇺🇸",
        ),
    ] {
        if let Err(diff) = product_grids_match(text.as_bytes(), 20, 6) {
            panic!("{name}: {diff}");
        }
    }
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
    random_ops(seed, len).concat()
}

/// The largest `n` the editing arm ever asks for. Named because the divergence signatures
/// below are keyed on "within `n` columns of the right edge" and would silently stop matching
/// if this moved.
const MAX_EDIT_COUNT: u16 = 4;

/// The same stream, still one op at a time — the shape a minimizer needs, since dropping a
/// byte from the middle of a CSI sequence turns one op into a different one rather than
/// removing it. `random_stream` is this concatenated, so the corpus is unchanged by the
/// split: every sweep number recorded in `oracle-divergences.md` reproduces across it.
fn random_ops(seed: u64, len: usize) -> Vec<Vec<u8>> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(match rng.below(10) {
            0 => b"\r\n".to_vec(),
            1 => format!("\x1b[{}m", rng.below(38)).into_bytes(),
            2 => format!("\x1b[{};{}H", rng.below(8) + 1, rng.below(20) + 1).into_bytes(),
            3 => b"\x1b[K".to_vec(),
            4 => vec![b'a' + (rng.below(26) as u8)],
            5 => "абвгд".as_bytes().to_vec(),
            // The editing primitives ORA-01 found the sweep could not reach: DCH deleting
            // nothing at all left every axis unchanged, because no seed ever emitted `CSI P`.
            6 => {
                let n = rng.below(MAX_EDIT_COUNT as usize) + 1;
                match rng.below(4) {
                    0 => format!("\x1b[{n}P"),
                    1 => format!("\x1b[{n}@"),
                    2 => format!("\x1b[{n}M"),
                    _ => format!("\x1b[{n}L"),
                }
                .into_bytes()
            }
            // DECSTBM, the second reach ORA-01 named. The one recorded stream carries a
            // single `CSI r` and it is the bare reset, wrapped in DECSC/DECRC — so the
            // cursor homing DECSTBM performs is put back before anything is drawn, which
            // is why injection 5 (homing removed) was invisible. A real region, set while
            // the cursor is somewhere else and followed by content that scrolls, is not.
            //
            // **`top` starts at 1 since R3c closed R2x-03, and the hole it used to leave is
            // worth keeping written down.** A region anchored at the screen's own top row is
            // where R2x-03 lived: both witnesses fed the scrollback when such a region
            // scrolled and mt-core fed nothing, so every seed carrying `CSI 1;Nr` diverged on
            // history *depth*, and a depth mismatch also misaligns the bottom-aligned wrap and
            // content comparisons — one defect reddening three axes and drowning anything else
            // the arm reaches. So the corpus was held at `top >= 2`, where all three agree that
            // nothing is fed (measured: `\e[2;3r` then four line feeds gives 0/0/0), and the
            // defect was pinned instead by
            // `a_scroll_region_at_the_top_of_the_screen_feeds_history_as_both_witnesses_do`.
            // With the fix landed the arm reaches `top == 1`, which is the case real
            // full-screen programs emit, and the three agree on the depth there.
            //
            // Half of this arm is the reset, and that ratio is measured rather than chosen:
            // while a region is in force no engine feeds the scrollback at all, so a corpus
            // that sets one and never puts it back starves the A3 and A4 axes of the very
            // lines they compare. Measured over 64 seeds: the pre-R1c corpus, which had no
            // regions at all, compared 1242 history lines; at `below(4)` for the reset that
            // fell to 285, at `below(2)` it holds 537. The remaining halving is the price of
            // reaching DECSTBM and is paid deliberately, not overlooked.
            7 => {
                if rng.below(2) == 0 {
                    b"\x1b[r".to_vec()
                } else {
                    let top = rng.below(4) + 1;
                    let bottom = top + 1 + rng.below(SWEEP_ROWS as usize - top);
                    format!("\x1b[{top};{bottom}r").into_bytes()
                }
            }
            // The third reach ORA-01 named: **no wide character anywhere in a generated
            // stream**, at any seed count. Injections 3 and 4 — the wide pair losing its
            // second column — were caught only incidentally, by a characterisation test
            // that pins the exact spelling of cell (0,0) and happened to notice.
            //
            // East Asian ideographs, not emoji: width 2, no combining marks, no ZWJ, no
            // variation selectors. That keeps this a reach for the *pair* logic — the
            // trail cell, the last-column straddle, the split a shift leaves behind — and
            // out of the grapheme-cluster family task 8 characterised separately, whose
            // divergences would otherwise arrive mixed in with these.
            8 => {
                const WIDE: [&str; 3] = ["日", "本", "語"];
                WIDE[rng.below(WIDE.len())].as_bytes().to_vec()
            }
            // ORA-26's seventh arm, built rather than injected. `random_ops` had six arms
            // and none of them emitted OSC, which is why the claim "adding OSC here would
            // move every count recorded for A1, A3, A4 and A8" had a leg — A8 — that read
            // 0 vs 0 both before and after the injection and could witness nothing either
            // way.
            //
            // Both terminators, because they are different states in the parser and a
            // corpus that only ever closes with BEL never visits the ST path.
            _ => {
                let osc = match rng.below(3) {
                    0 => format!("\x1b]8;;https://example.com/{}", rng.below(100)),
                    1 => "\x1b]8;;".to_string(),
                    _ => format!("\x1b]0;title {}", rng.below(100)),
                };
                let terminator = if rng.below(2) == 0 { "\x07" } else { "\x1b\\" };
                format!("{osc}{terminator}").into_bytes()
            }
        });
    }
    out
}

/// Widen with `MT_ORACLE_SEEDS`, the same convention `fuzz.rs` uses for `MT_FUZZ_SEEDS`.
///
/// **`MT_ORACLE_SEEDS=2000` was red on purpose from R1c until `R5-04`, and is green as of it.**
/// The default 64 is green too, and has been throughout.
///
/// The paragraph below is kept because it is the record of what the red was and how it shrank;
/// what closed it is `R5-04`'s content axis (`row_aligned`), which gave the sweep a way to say
/// that a witness displaced *inside* a row is unreadable there. Measured after that landed:
/// `test result: ok. 50 passed; 0 failed; 15 ignored` at `MT_ORACLE_SEEDS=2000`, with
/// `random_streams_agree` reporting `rio alone … 59, wezterm blind to depth 3, wezterm blind
/// to row content 3, unexplained 0`.
///
/// **What was red at 2000 shrank to one test, then to none.** This paragraph said four until
/// `R4f` re-ran it. It read: *"at 2000 the widened alphabet reaches four further divergences —
/// R2x-04 (a pen left on a blank cell the witnesses cleared), R2x-05 (a wide character at the
/// last column, wezterm against the other two), R2x-06 (a wrap flag `DCH` drops and `ICH`
/// does not restore) and six R2x-01 cells whose wezterm cross-check R2x-05 defeats."* Three of
/// those four have since been characterised and bucketed — `attributes_agree_…`,
/// `the_wrap_flag_agrees_…` and `scrollback_agrees_…` all report *our bugs 0* at 2000
/// seeds — and `R4f` moved the fourth from six cells to **three** by declaring a witness at a
/// different buffer depth `Blind` (`R2x-05`). The remainder was the three seeds whose depths
/// agree and whose wezterm cross-check fails on a column shift inside the row instead
/// (`R4f-06`); `R5-04` reads that shift and those three now sit in their own printed bucket.
///
/// **The knob's control never rested on the red, which is why closing it costs nothing** —
/// every sweep below prints a count that moves with it (5 945 attribute ties at 64 against
/// 170 897 at 2000, 1 078 wrap-flag rows against 33 785), and `random_streams_agree`'s own
/// `rio_alone` reads 5 at 64 against 59 at 2000. That is the day this sentence was written for.
fn seed_count() -> u64 {
    std::env::var("MT_ORACLE_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
}

// ------------------------------------------------ the minimiser (D-04, R1e-01) ---
//
// Decision **D-04**, taken 2026-08-17: build it, and keep it. `R1-24` priced this at "more
// than a third of a session" (`LEDGER.md:71`, ORA-50) and was `⛔`'d on that estimate; R1c
// then wrote an ad-hoc version in ~25 lines that cut 400 ops to between 3 and 10 in all six
// cases it needed, at 1–3 s a seed. The estimate was wrong by an order of magnitude, so the
// row was re-decided against the measurement. `R1-24` stays `⛔` in the archive — it is never
// edited — and this carries the work.
//
// **Op-wise, not byte-wise, and that is the whole design constraint.** Dropping a byte out of
// the middle of `\x1b[3;7H` does not remove an op, it turns one op into a *different* op:
// `\x1b[37H`, a cursor move to a row that changes what every later op addresses. A byte-wise
// shrinker therefore wanders off into streams that fail for reasons unrelated to the one
// being investigated, and its "minimal" answer is evidence about nothing. `random_ops`
// already returns the stream one op at a time for exactly this reason.

/// The smallest subsequence of `ops` that still satisfies `fails`.
///
/// **Contract, and it is load-bearing for the controls below: if `fails` does not hold on the
/// whole input, this returns an empty list.** A reducer whose loop only ever *keeps*
/// removals that preserve the failure will, on a stream that does not fail at all, keep no
/// removals and hand back its input unchanged — which is indistinguishable from "this
/// 400-op stream is already minimal" and is the single most likely way for this tool to lie.
/// Returning nothing says "nothing here reproduces it", which is the truth and is checkable.
///
/// Classic delta debugging on partitions: try to drop each of `g` equal chunks, doubling `g`
/// when a full pass removes nothing, up to one-op granularity. The chunk passes are what keep
/// this near a second rather than quadratic in the op count.
fn minimise_ops(ops: &[Vec<u8>], fails: &dyn Fn(&[Vec<u8>]) -> bool) -> Vec<Vec<u8>> {
    if !fails(ops) {
        return Vec::new();
    }
    let mut cur = ops.to_vec();
    let mut granularity = 2usize;
    while cur.len() > 1 {
        let chunk = cur.len().div_ceil(granularity);
        let mut removed_any = false;
        let mut start = 0usize;
        while start < cur.len() {
            let end = (start + chunk).min(cur.len());
            let mut candidate = Vec::with_capacity(cur.len() - (end - start));
            candidate.extend_from_slice(&cur[..start]);
            candidate.extend_from_slice(&cur[end..]);
            if !candidate.is_empty() && fails(&candidate) {
                cur = candidate;
                removed_any = true;
                // `start` now indexes the op that followed the removed chunk.
            } else {
                start = end;
            }
        }
        if !removed_any {
            if granularity >= cur.len() {
                break;
            }
            granularity = (granularity * 2).min(cur.len());
        }
    }
    cur
}

/// The sweep's own failure, as a predicate over an op list: does `mt-core` disagree with
/// `rio` about any cell of the rendered grid?
fn grid_diverges(ops: &[Vec<u8>]) -> bool {
    !all_mismatches(&ops.concat(), SWEEP_COLS, SWEEP_ROWS).is_empty()
}

/// **The seed→cell locator `ORA-50` names**, and the other half of `R1e-01`.
///
/// Answers the question a red sweep actually poses — *which seed, which ops, which cell* —
/// in one call: the reduced op list plus the first cell the two engines disagree about, in
/// the reduced stream rather than in the 400-op original. `None` when the seed does not
/// diverge, which is the common case and is not a failure.
fn locate_divergence(seed: u64, len: usize) -> Option<(Vec<Vec<u8>>, Mismatch)> {
    let ops = random_ops(seed, len);
    let reduced = minimise_ops(&ops, &grid_diverges);
    if reduced.is_empty() {
        return None;
    }
    let cell = all_mismatches(&reduced.concat(), SWEEP_COLS, SWEEP_ROWS)
        .into_iter()
        .next()?;
    Some((reduced, cell))
}

/// Renders a reduced op list the way a row or a bug report wants to read it.
fn describe_ops(ops: &[Vec<u8>]) -> String {
    ops.iter()
        .map(|op| String::from_utf8_lossy(op).escape_debug().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// **Positive control 1 of 2 — the reduction must find a needle that is genuinely buried.**
///
/// METHOD §6, and `R1e-01`'s row says the control *is* the row. A reducer with no control
/// silently returns whatever it was handed, and 400 ops returned unchanged looks exactly like
/// 400 ops that were all necessary.
///
/// The needle is real, not synthetic: `R2x-01`'s `\e[1;19Hc\e[2P` — rio's `delete_chars`
/// blanks the last `count` cells of the row whatever column the cursor is on, so the `c` at
/// column 18 survives on our side and dies on rio's. Starting from a stream that is **known
/// not to diverge on its own**, splicing those three ops into the middle, and requiring the
/// reduction to come back short *and still containing the DCH* is a test of the reducer
/// rather than of the engines: if it returns the whole stream, or drops the `CSI P`, it has
/// failed even though the predicate it was given never changed.
#[test]
fn the_minimiser_reduces_a_buried_divergence_to_the_op_that_causes_it() {
    // A seed the sweep is green on, so the only divergence in the stream is the one planted.
    let mut carrier = None;
    for seed in 0..64u64 {
        let ops = random_ops(seed, 400);
        if !grid_diverges(&ops) {
            carrier = Some((seed, ops));
            break;
        }
    }
    let (seed, ops) = carrier.expect("no green seed in 0..64 to carry the needle");

    let needle: Vec<Vec<u8>> = vec![b"\x1b[1;19H".to_vec(), b"c".to_vec(), b"\x1b[2P".to_vec()];

    // **Where the needle goes is measured, not assumed.** Planting it at a fixed offset and
    // trusting it to survive is how this control would quietly stop testing anything: the
    // ops that follow it keep writing to the same 20x8 grid, and one `CSI H` + text over row
    // 0 erases the evidence completely. So try successively later positions and take the
    // earliest that actually still diverges — then report how many ops are buried on top of
    // it, which is the number that makes "buried" a claim rather than a word.
    let (planted, at) = (0..8)
        .map(|k| {
            let at = 200 + k * 25;
            let mut planted = ops.clone();
            for (i, op) in needle.iter().enumerate() {
                planted.insert(at.min(planted.len()) + i, op.clone());
            }
            (planted, at)
        })
        .find(|(planted, _)| grid_diverges(planted))
        .expect("the needle survives at no position — R2x-01 has moved, or the carrier overwrites row 0 everywhere");
    println!(
        "minimiser control: needle planted at op {at}, {} ops written over it",
        planted.len() - at - needle.len()
    );

    let reduced = minimise_ops(&planted, &grid_diverges);
    println!(
        "minimiser: seed {seed}, {} ops -> {} ops: {}",
        planted.len(),
        reduced.len(),
        describe_ops(&reduced)
    );

    assert!(
        reduced.len() < 20,
        "the reduction did not shrink: {} ops of {} survived — {}",
        reduced.len(),
        planted.len(),
        describe_ops(&reduced)
    );
    assert!(
        reduced.iter().any(|op| op.ends_with(b"P")),
        "the reduction dropped the `CSI P` the divergence depends on, so whatever it kept is \
         not the cause: {}",
        describe_ops(&reduced)
    );
    assert!(
        grid_diverges(&reduced),
        "the reduced stream no longer reproduces the divergence"
    );
}

/// **Positive control 2 of 2 — a failure that does not reproduce must reduce to nothing.**
///
/// The inverse mutation of control 1, and the one that catches the reducer returning its
/// input. Two predicates that never hold: one that is constant `false`, and one that is a
/// real comparison over a stream with no divergence in it. Both must come back **empty** — an
/// arbitrary residue would be a "minimal reproduction" of a bug that does not exist, which is
/// worse than no tool at all because it would be believed.
#[test]
fn the_minimiser_returns_nothing_when_the_failure_does_not_reproduce() {
    let ops = random_ops(7, 400);

    let never = minimise_ops(&ops, &|_: &[Vec<u8>]| false);
    assert!(
        never.is_empty(),
        "a never-failing predicate left a {}-op residue",
        never.len()
    );

    // The honest version of the same check: a real green stream under the real predicate.
    let green = (0..64u64)
        .map(|s| random_ops(s, 400))
        .find(|o| !grid_diverges(o));
    let green = green.expect("no green seed in 0..64");
    let reduced = minimise_ops(&green, &grid_diverges);
    assert!(
        reduced.is_empty(),
        "a stream with no divergence reduced to {} ops: {}",
        reduced.len(),
        describe_ops(&reduced)
    );

    // And the locator agrees with its own reducer rather than answering separately.
    assert!(locate_divergence(7, 400).is_none() || grid_diverges(&random_ops(7, 400)));
}

/// The locator on the corpus as it stands. At the default 64 seeds the sweep is green, so
/// this asserts the *negative* — and says so, rather than printing nothing and passing.
/// Widen with `MT_ORACLE_SEEDS` to make it work: at 2000 the widened alphabet reaches the
/// `R2x-*` family and this prints a reduced reproduction for each.
#[test]
fn the_locator_names_the_seed_the_ops_and_the_cell() {
    let mut found = 0usize;
    let mut unexplained: Vec<String> = Vec::new();
    for seed in 0..seed_count() {
        if let Some((ops, cell)) = locate_divergence(seed, 400) {
            found += 1;
            println!(
                "seed {seed}: {} ops -> {}\n    {}",
                ops.len(),
                cell.describe(),
                describe_ops(&ops)
            );
            let wez = wez_cells(&ops.concat(), SWEEP_COLS, SWEEP_ROWS);
            if !is_known_pending_wrap_el_divergence(&cell)
                && !is_rio_dch_right_edge_overerase(&cell, &wez)
            {
                unexplained.push(format!(
                    "seed {seed}: {} — {}",
                    cell.describe(),
                    describe_ops(&ops)
                ));
            }
        }
    }
    println!(
        "locator: {found} divergent seed(s) of {} seeds, {} of them unexplained",
        seed_count(),
        unexplained.len()
    );
    // **Not "found == 0".** `grid_diverges` is the *raw* mt-vs-rio comparison, while
    // `random_streams_agree` excludes two characterised signatures before it judges — so at
    // the default 64 seeds this legitimately finds the known `R2x-01` family and a green
    // sweep is not a claim that it would not. Asserting zero here would make the locator
    // red for the sweep's own accepted state; asserting that everything found is *known* is
    // the guard that actually bites, because a new divergence reddens it.
    assert!(
        unexplained.is_empty(),
        "the locator found {} divergence(s) matching neither characterised signature:\n    {}",
        unexplained.len(),
        unexplained.join("\n    ")
    );
}

/// Found by this sweep at seed 16, minimized from a 1086-byte, 259-op failing prefix
/// down to this: fill all 20 columns with four copies of a five-character, width-1 Cyrillic
/// sample, which
/// leaves the cursor parked on column 19 with a wrap deferred, then `CSI K` (EL, erase
/// to end of line — the default parameter).
///
/// mt-core's `'K'` handler (`term.rs`) erases unconditionally from `t.col` to `cols()`;
/// during a deferred wrap `t.col` is still the last column (`print_char` clamps it there
/// rather than advancing), so that column is erased. rio's `clear_line`
/// (`crosswords/mod.rs`) special-cases this: `LineClearMode::Right if
/// self.grid.cursor.should_wrap => return` — a deliberate no-op guard, not an oversight.
///
/// Verdict as of 2026-08-15: **closed — we joined them.** The history below is kept because
/// it is what the decision was made on, but the divergence itself is gone; this test now
/// asserts agreement. Per DEC STD 070
/// p. 5-141 (quoted by GitHub user j4james on alacritty#6159): printing a character in
/// the last column doesn't advance the column, it only sets a "last column" flag — the
/// deferred-wrap state — and EL at that point is specified to erase the character
/// sitting there. Erasing (mt-core's behavior) is, in j4james's words, "technically the
/// correct behavior" per the original DEC standard; alacritty maintainer chrisduerr
/// agreed and named it as likely why xterm does the same. mt-core produces that answer
/// by accident of a generic `'K'` handler with no comment on the case at all — not by
/// deliberately following the standard. rio's no-op guard is the deliberate departure:
/// chrisduerr called erasing "technically correct and likely the simpler
/// implementation", then still shipped alacritty#6624 to stop doing it, because real
/// shells lean on `\e[K` to paint a whole line's background — impossible without knowing
/// the terminal width otherwise — and strict erasure eats the last visible character out
/// from under that idiom. kitty makes the same deliberate choice (chrisduerr, same
/// thread: "`\e[0K` is ignored after the last column"); konsole always did.
///
/// **What settled it (2026-08-15).** The count of engines on the other side reached seven,
/// and four of those are measured rather than quoted: rio and wezterm through this oracle,
/// Ghostty and Warp through a probe on the shipped builds — including a control proving all
/// of them park the cursor on the last column exactly as the spec says, and then special-case
/// `EL` anyway. So the departure is not carelessness about the wrap, and "we are precise,
/// they are sloppy" stopped being available as a reading. The conformance nobody can observe
/// lost to the eaten character everybody can. Full write-up: `oracle-divergences.md`, B3.
#[test]
fn erase_to_right_at_the_deferred_wrap_column_now_agrees_with_rio() {
    let bytes = "абвгдабвгдабвгдабвгд\x1b[K".as_bytes();
    assert_eq!(
        grids_match(bytes, 20, 8),
        Ok(()),
        "EL during a deferred wrap must now be a no-op on both sides"
    );
}

/// The sweep's fixed grid — named so the signature check below can reference `cols - 1`
/// instead of a bare `19` that would silently stop matching if this ever changed
/// (fix round 1, Minor).
const SWEEP_COLS: u16 = 20;
const SWEEP_ROWS: u16 = 8;

/// Structural test for the one characterised signature (deferred-wrap `CSI K`, see
/// `erase_to_right_at_the_deferred_wrap_column_is_a_known_divergence`): last column,
/// ours erased it, rio didn't. Checks the parsed `Mismatch` fields rather than a
/// substring of a formatted string (fix round 1, Minor) — a coordinate or value check
/// can't be fooled by incidental text inside a different divergence's Debug output the
/// way a substring match could.
fn is_known_pending_wrap_el_divergence(m: &Mismatch) -> bool {
    m.col == SWEEP_COLS - 1 && m.ours == " " && m.theirs != " "
}

/// **rio alone, and the third lineage says so.** `rio-vt-0.5.24`'s `delete_chars`
/// (`crosswords/mod.rs:3232-3237`) ends with `let end = columns - count; for cell in &mut
/// row[end..] { *cell = blank; }` — it blanks the last `count` cells of the row
/// *unconditionally*, whatever column the cursor is on. So a `DCH n` issued within `n`
/// columns of the right edge destroys characters sitting to the **left** of the cursor,
/// which no shift ever vacated. mt-core blanks only what the shift emptied, and wezterm —
/// the unrelated lineage — reads the same as we do.
///
/// This is a two-witness check inside a two-way test on purpose. `random_streams_agree`
/// compares us against rio only, so on its own it cannot tell "rio is the outlier" from
/// "we are". Requiring wezterm to spell the cell exactly as we do is what makes the
/// exclusion safe: were the bug ours, wezterm would be sitting with rio and this returns
/// false. Filed as **R2x-01**; nothing here is a defect of ours.
fn is_rio_dch_right_edge_overerase(m: &Mismatch, wez: &[Vec<String>]) -> bool {
    m.col >= SWEEP_COLS - MAX_EDIT_COUNT
        && m.theirs == " "
        && m.ours != " "
        && wez[m.row as usize][m.col as usize] == m.ours
}

/// **`R2x-05`: a witness whose buffer is a different depth is unreadable on a row-aligned
/// axis, and that is `Blind`, not disagreement.**
///
/// Restated locally rather than shared — R4e's `Seen`/`Panel` registry lives in
/// `semantics.rs`, a separate integration test target (`R4f-01`).
///
/// A wide character printed at the last column splits the three engines: mt-core and rio blank
/// the column and wrap the pair to the next row, **wezterm places it in the last column
/// itself** (`a_wide_character_at_the_last_column_splits_all_three_engines`). That convicts
/// nobody — 2-1 in our favour and one-sided on every axis — but it shifts wezterm's buffer by a
/// row against the other two, and every comparison that lines rows up by position then lines up
/// rows that are not each other. The reading that catches it already exists: the history depth,
/// which `scrollback_agrees_under_the_consensus_rule` has printed beside its content tally all
/// along. What was missing was that the *content* comparisons never consulted it.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Aligned {
    /// Same depth as ours, so row `n` is row `n` and the comparison means something.
    Is,
    /// A different depth: the rows this witness holds are offset against ours and it can say
    /// nothing about a cell at a given coordinate. Not a disagreement — no reading at all.
    Blind,
}

/// Whether a witness's buffer lines up with ours for this stream.
fn aligned(mine: usize, witness: usize) -> Aligned {
    if mine == witness {
        Aligned::Is
    } else {
        Aligned::Blind
    }
}

/// **`R5-04`: alignment has two axes and `aligned` measures one of them.**
///
/// `aligned` compares history *depth*, so it answers "is row `n` row `n`". It cannot answer
/// "is column `c` column `c`", and `R4f-06` is three cells where the second question is the
/// one that matters: the depths agree on all three engines, and wezterm's row is our row
/// displaced along itself — two columns on seeds 878 and 1386, and on seed 292 not a
/// displacement at all but a different line, because wezterm wraps differently at the bottom
/// row with the cursor below a `DECSTBM` region. Measured, `probe_the_r4f06_rows_as_ink`:
///
/// ```text
/// seed 1386 row 4: the models disagree after a CJK/Cyrillic mixed-content sequence.
/// seed  292 row 4: the models disagree again, with a different row displacement.
/// ```
///
/// So the reading below is about **content**: a witness's row is in our coordinate frame at
/// column `c` only if it spells every column *left of* `c` exactly as we do. One disagreement
/// to the left and the two rows have already stopped naming the same cells, and a reading
/// taken at `c` is not a reading of our cell — in either direction.
///
/// **The prefix, not the whole row, and that is deliberate.** Comparing whole rows would
/// return `Blind` for a divergence at the cell itself, which is the reading we are trying to
/// take; the prefix is what establishes the frame the cell is named in.
fn row_aligned(ours: &[String], witness: &[String], col: u16) -> Aligned {
    if (0..usize::from(col)).all(|x| ours[x] == witness[x]) {
        Aligned::Is
    } else {
        Aligned::Blind
    }
}

/// The coordinates and cell values of `R2x-01` — rio's `delete_chars` over-erase — with the
/// wezterm clause dropped. Named because three branches of the sweep's classifier now ask for
/// it and a fourth copy would be a fourth chance to drift.
fn is_rio_over_erase_shape(m: &Mismatch) -> bool {
    m.col >= SWEEP_COLS - MAX_EDIT_COUNT && m.theirs == " " && m.ours != " "
}

/// The three engines' history depths for one stream — the reading every row-aligned axis
/// below consults before it compares.
fn history_depths(bytes: &[u8], cols: u16, rows: u16) -> (usize, usize, usize) {
    (
        our_history(bytes, cols, rows).len(),
        rio_history(bytes, cols, rows).len(),
        wez_history(bytes, cols, rows).len(),
    )
}

#[test]
fn random_streams_agree() {
    // `all_mismatches`, not `grids_match`: a seed can carry more than one mismatching
    // cell, and `grids_match`'s first-match-only return would let a second, unrelated
    // divergence hide behind an already-known one in the same grid — invisible to a
    // classifier built on `grids_match` alone (fix round 1, Finding 1).
    let mut seeds_diverged = 0u64;
    let mut unexplained: Vec<String> = Vec::new();
    let mut known = 0usize;
    let mut rio_alone = 0usize;
    let mut wez_blind = 0usize;
    let mut wez_displaced = 0usize;
    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        let mismatches = all_mismatches(&bytes, SWEEP_COLS, SWEEP_ROWS);
        if mismatches.is_empty() {
            continue;
        }
        seeds_diverged += 1;
        // The third reading is built only when a seed already carries a mismatch that is
        // not the characterised EL signature — rare, so the sweep does not pay for a
        // wezterm parse per seed.
        let wez = mismatches
            .iter()
            .any(|m| !is_known_pending_wrap_el_divergence(m))
            .then(|| wez_cells(&bytes, SWEEP_COLS, SWEEP_ROWS));
        // **`R2x-05`.** The cross-check below reads wezterm's viewport at the *same row
        // number* as ours. A wide character at the last column shifts wezterm's buffer by a
        // row against the other two, and from then on that coordinate names a different line
        // in the two engines — so a wezterm reading taken across a depth mismatch is not
        // evidence, in either direction. Asked once per diverging seed, and only for seeds
        // that already carry a mismatch the EL signature does not explain, so the sweep pays
        // for three history parses on 45 seeds of 2000 rather than on all of them.
        // Built at most once per diverging seed, and only if the content branch below is
        // reached — the depth reading and the `rio_alone` corroboration answer first.
        let mut our_grid: Option<Vec<Vec<String>>> = None;
        let wez_alignment = wez.as_ref().map(|_| {
            let (mine, _rio, w) = history_depths(&bytes, SWEEP_COLS, SWEEP_ROWS);
            aligned(mine, w)
        });
        for m in &mismatches {
            if is_known_pending_wrap_el_divergence(m) {
                known += 1;
            } else if wez_alignment == Some(Aligned::Blind) && is_rio_over_erase_shape(m) {
                // **The shape is required before the blindness excuses anything, and that is
                // §1.9's warning turned on this filter.** This sweep compares us against
                // *rio*; wezterm is only the cross-check that tells "rio is the outlier" from
                // "we are". So a wezterm buffer offset by a row makes the *exclusion*
                // unreadable — it cannot make an mt-vs-rio disagreement unreadable. Excusing
                // every mismatch on a blind seed would let a bug of ours with nothing to do
                // with wezterm's offset out of the gate; requiring `is_rio_dch_right_edge_
                // overerase`'s own coordinates and cell values, with only its wezterm clause
                // dropped, excuses exactly the cells whose evidence went missing.
                wez_blind += 1;
            } else if wez
                .as_ref()
                .is_some_and(|w| is_rio_dch_right_edge_overerase(m, w))
            {
                rio_alone += 1;
            } else if wez.as_ref().is_some_and(|w| {
                // **`R5-04`, the content axis of the branch three lines up.** Same bucket,
                // same reason — the witness's evidence at this coordinate went missing — and
                // a different way of going missing: not a buffer at another depth but a row
                // whose columns have stopped naming our columns (`row_aligned`).
                //
                // Three conditions, and the second is what keeps this from being
                // `is_known_blank_pen_divergence`'s mistake one axis over (`R4f-02`,
                // `REMEDIATION` §1.9). (1) the cell carries rio's over-erase shape; (2)
                // **every** mismatch rio has on this row carries it too, so rio agrees with
                // us about the rest of the line and the disagreement is localised to its own
                // known defect — a bug of ours anywhere else on the row puts an unshaped
                // mismatch in this list and the branch does not fire; (3) wezterm's row is
                // out of frame left of the column, so it can corroborate neither engine.
                //
                // What this bucket asserts is therefore **unreadable**, not *rio's fault*:
                // `rio_alone` above is the conviction, this is the abstention. It is counted
                // and printed separately for exactly that reason.
                is_rio_over_erase_shape(m)
                    && mismatches
                        .iter()
                        .filter(|x| x.row == m.row)
                        .all(is_rio_over_erase_shape)
                    && row_aligned(
                        &our_grid.get_or_insert_with(|| our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS))
                            [m.row as usize],
                        &w[m.row as usize],
                        m.col,
                    ) == Aligned::Blind
            }) {
                wez_displaced += 1;
            } else {
                unexplained.push(format!("seed {seed}: {}", m.describe()));
            }
        }
    }
    eprintln!(
        "rio grid over {} сидов: расхождений известной сигнатуры EL {known}, rio один против \
         нас и wezterm (DCH у правого края, R2x-01) {rio_alone}, wezterm слеп по глубине \
         буфера (R2x-05) {wez_blind}, wezterm слеп по содержимому строки (R5-04) \
         {wez_displaced}, необъяснённых {}",
        seed_count(),
        unexplained.len()
    );
    // A 2000-seed run of this same sweep, scanned exhaustively (every cell, not just
    // the first per seed), found 177 mismatching cells across 171 diverging seeds — five
    // seeds carry more than one (four with two, one with three) — every one matching the
    // signature above. Rather than assert this sweep empty — which the ruling forbids
    // working around by narrowing `grids_match` itself — mismatches matching the one
    // already-characterised signature are expected and excluded; anything else is not,
    // and fails loudly with seed and coordinate. `all_mismatches` itself does no
    // filtering; only this test's own bookkeeping does.
    assert!(
        unexplained.is_empty(),
        "{} unexplained mismatch(es) across {} of {} сидов ({} matching the known \
         pending-wrap+EL signature):\n{}",
        unexplained.len(),
        seeds_diverged,
        seed_count(),
        known,
        unexplained
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ------------------------------------- what widening the alphabet found (R1c) ---
//
// Divergences the narrow corpus could not reach, each reduced op-wise from the seed that
// first produced it and pinned here as a hand-built case. Three of them assert the
// **measured, wrong** state on purpose, in the same idiom `semantics.rs` uses for the Pass-2
// defects: the suite stays green while the defect stands and each test reddens the day it is
// fixed, which is METHOD §5's inverse mutation obtained for free. R1c files; it fixes none of
// them.

/// **R2x-01 — rio's `DCH` over-erases at the right edge; we and wezterm do not.** Reduced
/// from seed 27 to three ops. See `is_rio_dch_right_edge_overerase` for the mechanism in
/// rio's own source. Not a defect of ours: the independent lineage is with us, so under the
/// consensus rule this is a question put to rio, and the answer is in its code.
#[test]
fn rios_dch_blanks_columns_left_of_the_cursor_and_the_third_lineage_says_it_is_wrong() {
    // Cursor to column 19 (1-based), print `c` there, cursor advances to column 20 — the
    // last column, and the only one a `DCH 2` from there can vacate.
    let bytes = b"\x1b[1;19Hc\x1b[2P";
    let mine = our_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let col = SWEEP_COLS as usize - 2;

    assert_eq!(
        mine[0][col], "c",
        "the character is to the LEFT of the cursor; DCH cannot reach it"
    );
    assert_eq!(
        wez[0][col], "c",
        "wezterm, the unrelated lineage, keeps it too"
    );
    assert_eq!(
        rio[0][col], " ",
        "rio blanks the last `count` cells of the row whatever the cursor"
    );
}

/// **R2x-02 — closed.** `ICH`/`IL`/`DL` vacated a wrapped row's last column without clearing
/// `Screen::wrapped`, while `erase_cells_inner` cleared it for the identical blank
/// (`erase_cells_inner`, whose comment claimed to be "the only place that needs to say so" —
/// the sentence this disproved). Both witnesses keep the flag on the cell and lose it with the
/// cell. Reduced from seed 50.
///
/// **Inverted by session R3c in the same change as the fix**, together with R2x-06: the
/// continuation is no longer maintained by a premise at each mutation site. `Screen` stores it
/// as `wrap_col` — *which column* carries the row's continuation, `NO_WRAP` when none — read
/// back by `Screen::is_wrapped` and carried sideways with the cells by `Screen::shift_wrap`.
/// That closes both directions at once. The assertion below read
/// `assert!(mine[0], "we keep the wrap bit on a row with a blank tail")`; the `blank_tail`
/// bucket in `the_wrap_flag_agrees_under_the_consensus_rule` went with it.
#[test]
fn ich_vacating_the_last_column_clears_our_wrap_flag() {
    // The first two characters land on columns 18–19 of row 0; the remaining three wrap onto
    // row 1. Then `ICH 4` at
    // column 4 pushes both off the row, leaving row 0 blank — and unwrapped, as it should.
    let bytes = "\x1b[1;19Hабвгд\x1b[1;5H\x1b[4@".as_bytes();
    let mine = our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let text = our_cells(bytes, SWEEP_COLS, SWEEP_ROWS);

    assert_eq!(
        text[0].concat().trim_end(),
        "",
        "the fixture must leave row 0 blank"
    );
    assert_eq!(
        text[1].concat().trim_end(),
        "вгд",
        "and its continuation must still be there"
    );
    assert!(
        !mine[0],
        "R2x-02: a shift that empties the last column ends the line for us too"
    );
    assert!(!rio[0], "rio's flag rode on the cell ICH pushed off");
    assert!(!wez[0], "wezterm's flag rode on the cell ICH pushed off");
}

/// **R2x-03 — closed.** A scroll region anchored at the screen's top row scrolls its content
/// out of the grid; both witnesses put the departing line into the scrollback and mt-core
/// discarded it. Reduced from seed 2 to three ops.
///
/// This was not an exotic corner: `CSI 1;<rows-1>r` is what every full-screen program that
/// reserves a bottom status line emits, so on MetalTerm their output left no history at all.
/// The control is the second half — a region that does **not** start at the top row feeds
/// nothing in any of the three, so the readers are not stuck at a constant and the rule being
/// measured is "top-anchored", not "region".
///
/// **Inverted by session R3c in the same change as the fix** — it read `our_history(…).len()
/// == 0, "mt-core discards what scrolls out of a top-anchored region"` and now reads `== 1`
/// beside the two witnesses. `Screen::scroll_up` fed history on `top == 0 && bottom == rows-1`
/// and now feeds it on `top == 0`; the generator's DECSTBM arm, held at `top >= 2` for exactly
/// as long as this defect stood, was widened to `1` in the same change.
#[test]
fn a_scroll_region_at_the_top_of_the_screen_feeds_history_as_both_witnesses_do() {
    let top_anchored = b"\x1b[1;2r\r\n\r\n";
    assert_eq!(
        rio_history(top_anchored, SWEEP_COLS, SWEEP_ROWS).len(),
        1,
        "rio saves the line"
    );
    assert_eq!(
        wez_history(top_anchored, SWEEP_COLS, SWEEP_ROWS).len(),
        1,
        "wezterm saves it too"
    );
    assert_eq!(
        our_history(top_anchored, SWEEP_COLS, SWEEP_ROWS).len(),
        1,
        "R2x-03: a top-anchored region feeds history, as both witnesses do"
    );

    // Control: the same stream with the region moved off the top row. All three agree that
    // nothing is fed, so the zero above is a rule about the anchor, not a blind reader.
    let inset = b"\x1b[2;3r\r\n\r\n\r\n\r\n";
    for (name, depth) in [
        ("наш", our_history(inset, SWEEP_COLS, SWEEP_ROWS).len()),
        ("rio", rio_history(inset, SWEEP_COLS, SWEEP_ROWS).len()),
        ("wez", wez_history(inset, SWEEP_COLS, SWEEP_ROWS).len()),
    ] {
        assert_eq!(
            depth, 0,
            "{name}: an inset region must feed nothing in any engine"
        );
    }
}

/// **R2x-06 — ours, asserting the wrong state on purpose, and the one finding here that the
/// consensus rule convicts outright.** `Screen::delete_cells` ends with `set_wrapped(row,
/// false)` under the comment "the row shifted left, so its last column is blank and nothing
/// continues". The premise holds at that instant and stops holding the moment anything shifts
/// content back: an `ICH` after a `DCH` restores the last column, the continuation on the next
/// row was never touched, and mt-core alone has forgotten that the line continues. Both
/// witnesses keep the flag; this is the gate's own direction — a fact about the line two other
/// engines kept and we lost.
///
/// Reduced from seed 1476 to six ops. Only reachable at `MT_ORACLE_SEEDS=2000`, which is why
/// the default sweep was green and the widened one was not.
///
/// **Inverted by session R3c in the same change as R2x-02 and as the fix.** `delete_cells` no
/// longer clears the flag at all; it moves it with the cells (`Screen::shift_wrap`) and
/// `Screen::is_wrapped` asks whether `wrap_col` still names the last column, so this row
/// reads unwrapped while the `DCH`'s blank tail stands and wrapped again the moment the `ICH`
/// refills it. The assertion read `assert!(!mine[2], "mt-core dropped the flag at the DCH and
/// never put it back")`.
#[test]
fn dch_then_ich_keeps_our_wrap_flag() {
    let bytes = "\x1b[3;16Hабвгдабвгд\x1b[3;8H\x1b[3P\x1b[3@".as_bytes();
    let mine = our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let text = our_cells(bytes, SWEEP_COLS, SWEEP_ROWS);

    // The premise `delete_cells` relied on is gone: the last column holds a character again
    // and the continuation is still on the row below.
    assert_eq!(
        text[2].concat(),
        "               абвгд",
        "the row must be full again"
    );
    assert_eq!(
        text[3].concat().trim_end(),
        "абвгд",
        "and its continuation still present"
    );
    assert!(rio[2], "rio keeps the flag");
    assert!(wez[2], "wezterm keeps it too");
    assert!(
        mine[2],
        "R2x-06: the last column holds a character again, so the line continues again"
    );
}

/// **R2x-09 — the witness, and deliberately nothing beyond it.** The row's own instruction:
/// *"step one is the witness, before any mechanism work and long before any fix"*. At
/// `MT_ORACLE_SEEDS=2000` the attrs consensus gate convicts us on five blank cells — seed
/// 1014, row 2, columns 1–5 — where we hold `bold` and both witnesses agree it is off, while
/// `strike` and `hidden` match on all three.
///
/// **The stream is a committed fixture rather than `random_stream(1014, 400)`, and that is the
/// whole reason this test exists.** R2x-03's fix widens the generator's DECSTBM arm from
/// `top >= 2` to `top >= 1` in this same session, which reshuffles every op after the first
/// `CSI r` in every seed. R2x-09's reduction was a throwaway probe R1c deleted, so the
/// reproduction lived in one seed number of one corpus — and that corpus was about to move.
/// `tests/fixtures/r2x09-seed-1014.vt` is seed 1014 of the pre-widening generator, 2189 bytes,
/// captured before the arm was touched.
///
/// **A reading, not a verdict.** The mechanism is not established: the row records two controls
/// that disprove the two nearest explanations — `\e[1m\e[21mX` reads 2-1 *in our favour*, and
/// the pen-on-a-blank direction runs the other way — so this asserts what all three engines
/// answer and says nothing about which is right. Fixing it is not this session's work.
#[test]
fn r2x09_seed_1014_holds_bold_on_five_blank_cells_the_witnesses_call_plain() {
    let bytes = include_bytes!("fixtures/r2x09-seed-1014.vt");
    assert_eq!(
        bytes.len(),
        2189,
        "the fixture *is* the reproduction; a different length is a different stream"
    );

    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);
    let size = Size {
        cols: SWEEP_COLS as usize,
        rows: SWEEP_ROWS as usize,
    };
    let mut rio_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut rio_term, bytes);
    let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);

    // The convicted cells: blank, and the only attribute the three disagree on is `bold`.
    for col in 1..=5u16 {
        let mine = our_attrs(&mine_term, col, 2);
        let rio = rio_attrs(&rio_term, col as usize, 2);
        let wez = wez[2][col as usize];
        assert_eq!(
            ours(&mine_term, col, 2),
            " ",
            "col {col}: the convicted cell is blank"
        );
        assert!(
            mine.bold,
            "col {col}: ours holds bold — the measured state R2x-09 filed"
        );
        assert!(!rio.bold, "col {col}: rio says plain");
        assert!(
            !wez.bold,
            "col {col}: wezterm says plain, so the two witnesses agree"
        );
        for (name, other) in [("rio", rio), ("wez", wez)] {
            assert_eq!(
                (mine.strike, mine.hidden),
                (other.strike, other.hidden),
                "col {col}: {name} — everything except bold matches, which is what makes this narrow"
            );
        }
    }

    // The shape either side of the run, which is why it is five cells and not eight: at
    // columns 0, 6 and 7 wezterm sides with us, so the consensus rule never reaches them.
    for col in [0u16, 6, 7] {
        let mine = our_attrs(&mine_term, col, 2);
        let wez = wez[2][col as usize];
        assert!(
            mine.bold && wez.bold,
            "col {col}: wezterm holds bold with us — one-sided, not a conviction"
        );
    }
    // The wide character the row names as part of the interacting set, still where it landed.
    assert_eq!(
        ours(&mine_term, 0, 2),
        "日",
        "the mechanism involves a wide character on this row"
    );

    // METHOD §6: a reader stuck at "bold" would pass every assertion above. Row 0 column 0 of
    // the same stream, through the same reader, answers the other way on all three engines.
    let control = (
        our_attrs(&mine_term, 0, 0).bold,
        rio_attrs(&rio_term, 0, 0).bold,
        wez[0][0].bold,
    );
    assert_eq!(
        control.0, false,
        "control: our reader can say `not bold` on this very stream"
    );
    assert_eq!(control.1, false, "control: so can rio's");
    assert_eq!(
        control.2, true,
        "control: wezterm's answers differently again — none of the three is stuck"
    );
}

/// **R2x-09's mechanism, and it is not a bug of ours.** The row above pins the *reading*;
/// this pins *why the gate convicted us*, which is the deliverable R3c left open.
///
/// Reduced op-wise against the fixture (not against a seed number — R2x-03's widening moved
/// the corpus under seed 1014), 610 ops → 9:
/// the minimized stream below. `IL 3` paints three blank rows with the
/// pen, the wide character at the last column wraps and scrolls one of them to the bottom,
/// and the consensus rule convicts us on one cell of it.
///
/// **Three engines, three different readings of `SGR 21`, no two alike:** we ignore it, rio
/// (alacritty's lineage) cancels **bold**, wezterm adds a **double underline**. On both axes
/// the majority is with us — bold 2-1 (ORA-46), underline 2-1 — so no pen agrees with any
/// other after that byte, and neither witness's *pen* can be the thing convicting us.
///
/// **What convicts us is a coincidence of two unrelated routes.** rio reaches `{strike,
/// hidden}` on the blank because its pen lost bold. wezterm's pen still holds bold, so its
/// own blanks side with us — except at the one column where a character stood before the
/// insert: there wezterm keeps the *old cell's* attributes, and that character was written
/// under `{strike, hidden}`, before the bold. The two arrive at the same six bits from
/// different directions and the two-witness rule reads it as agreement.
///
/// **This is R2x-04's family, measured rather than hypothesised** — the row filed it as a
/// candidate and said so. The controls below are what makes it a finding: the convicted
/// column *follows* the earlier character, and removing any one of the three ingredients —
/// the character, its early pen, or the `SGR 21` — removes the conviction entirely.
#[test]
fn the_seed_1014_conviction_is_two_divergences_arriving_at_one_answer() {
    /// The pen each engine holds after a prefix, read off a printed character.
    fn pens(stream: &str) -> (Attrs, Attrs, Attrs) {
        let bytes = stream.as_bytes();
        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(bytes, 0);
        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio, bytes);
        let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);
        (our_attrs(&mine, 0, 0), rio_attrs(&rio, 0, 0), wez[0][0])
    }

    /// Every cell the attrs gate would convict us on in R2x-09's direction: a blank cell
    /// where the two witnesses agree and we hold `bold` where they do not.
    fn convicted(stream: &str) -> Vec<(u16, u16)> {
        let bytes = stream.as_bytes();
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(bytes, 0);
        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, bytes);
        let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);

        let mut out = Vec::new();
        for row in 0..SWEEP_ROWS {
            for col in 0..SWEEP_COLS {
                let mine = our_attrs(&mine_term, col, row);
                let rio = rio_attrs(&rio_term, col as usize, row as usize);
                if rio != wez[row as usize][col as usize] || mine == rio {
                    continue;
                }
                if ours(&mine_term, col, row).trim().is_empty() && mine.bold && !rio.bold {
                    out.push((row, col));
                }
            }
        }
        out
    }

    // 1. Before `SGR 21` all three pens are identical — the positive control that makes the
    //    line below a reading about that byte and not about the two before it.
    let (mine, rio, wez) = pens("\x1b[8m\x1b[9m\x1b[1mX");
    let bsh = Attrs {
        bold: true,
        strike: true,
        hidden: true,
        ..Attrs::default()
    };
    assert_eq!(
        (mine, rio, wez),
        (bsh, bsh, bsh),
        "control: without SGR 21 the three pens agree"
    );

    // 2. And after it, no two agree.
    let (mine, rio, wez) = pens("\x1b[8m\x1b[9m\x1b[1m\x1b[21mX");
    assert_eq!(mine, bsh, "we ignore SGR 21 — the pen is unchanged");
    assert_eq!(
        rio,
        Attrs {
            bold: false,
            strike: true,
            hidden: true,
            ..Attrs::default()
        },
        "rio reads SGR 21 as cancel-bold, which is the whole of its side of this"
    );
    assert_eq!(
        wez,
        Attrs {
            bold: true,
            underline: true,
            strike: true,
            hidden: true,
            ..Attrs::default()
        },
        "wezterm reads it as a double underline and keeps bold — so its pen sides with us"
    );
    assert!(
        mine != rio && mine != wez && rio != wez,
        "three engines, three readings: the majority is with us on bold and on underline alike"
    );

    // 3. The reduced stream, and the single cell it convicts us on.
    let reduced = "\x1b[8m\x1b[9m\x1b[5;15Hд\x1b[1m\x1b[21m\x1b[3L\x1b[8;20H日";
    assert_eq!(
        convicted(reduced),
        vec![(7, 14)],
        "the reduction reproduces the conviction"
    );

    // 4. The convicted column follows the character that stood there — which is what shows
    //    wezterm's reading is the old cell's, not its pen's.
    assert_eq!(
        convicted("\x1b[8m\x1b[9m\x1b[5;10Hд\x1b[1m\x1b[21m\x1b[3L\x1b[8;20H日"),
        vec![(7, 9)],
        "move the character five columns left and the conviction moves with it"
    );
    assert_eq!(
        convicted("\x1b[8m\x1b[9m\x1b[5;5Hддд\x1b[1m\x1b[21m\x1b[3L\x1b[8;20H日"),
        vec![(7, 4), (7, 5), (7, 6)],
        "three characters, three convicted cells — the run in the fixture is five for the \
         same reason"
    );

    // 5. Remove any one of the three ingredients and there is nothing to convict.
    for (why, stream) in [
        (
            "no earlier character",
            "\x1b[8m\x1b[9m\x1b[5;15H\x1b[1m\x1b[21m\x1b[3L\x1b[8;20H日",
        ),
        (
            "the character written under the *later* pen, so wezterm retains bold too",
            "\x1b[8m\x1b[9m\x1b[1m\x1b[21m\x1b[5;15Hд\x1b[3L\x1b[8;20H日",
        ),
        (
            "no SGR 21, so rio keeps bold as well",
            "\x1b[8m\x1b[9m\x1b[5;15Hд\x1b[1m\x1b[3L\x1b[8;20H日",
        ),
    ] {
        assert!(convicted(stream).is_empty(), "{why}: no conviction");
    }
}

/// **R2x-05 — wezterm splits a wide pair at the last column where mt-core and rio wrap it.**
/// Not a verdict against us: the consensus is 2-1 in our favour and it is one-sided on every
/// axis. It matters here for a second-order reason — it shifts wezterm's buffer by a row
/// relative to the other two, and the bottom-aligned history and wrap comparisons then line up
/// rows that are not each other. That is how six R2x-01 cells at `MT_ORACLE_SEEDS=2000` came
/// out "unexplained": their wezterm cross-check was reading a row that had moved, not a
/// wezterm that had sided with rio. Characterised so a later reader does not rediscover this
/// as a defect of ours.
#[test]
fn a_wide_character_at_the_last_column_splits_all_three_engines() {
    let bytes = "\x1b[1;20H本".as_bytes();
    let mine = our_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);

    // mt-core and rio both refuse to split the pair: the last column is blanked and the
    // character goes to the next row.
    assert_eq!(mine[0].concat().trim_end(), "", "ours: last column blanked");
    assert_eq!(
        mine[1].concat().trim_end(),
        "本",
        "ours: the pair moved to the next row"
    );
    assert_eq!(rio[1].concat().trim_end(), "本", "rio: the same");
    // wezterm keeps it on the row it was printed on, in the last column itself.
    assert_eq!(
        wez[0][SWEEP_COLS as usize - 1],
        "本",
        "wezterm: kept at the last column"
    );
    assert_eq!(
        wez[1].concat().trim_end(),
        "",
        "wezterm: nothing moved to the next row"
    );

    // The flag follows the placement, so the split is 2-1 the same way: we and rio call the
    // vacated row wrapped, wezterm has nothing to continue and does not.
    assert!(
        our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)[0],
        "ours: the vacated row is wrapped"
    );
    assert!(rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)[0], "rio: the same");
    assert!(
        !wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)[0],
        "wezterm: nothing wrapped"
    );
}

// ---------------------------------------------------------- reply oracle ---

/// Collects what the model wants to write back to the child. rio delivers pty replies
/// through `EventListener::send_event`, boxed as `RioEvent::PtyWrite(route_id, text)` —
/// there is no `state.reply`-shaped field to read on rio's side, so this stands in for one.
#[derive(Clone, Default)]
struct Collector(Rc<RefCell<Vec<u8>>>);

impl EventListener for Collector {
    fn send_event(&self, event: RioEvent, _id: WindowId) {
        if let RioEvent::PtyWrite(_route, text) = event {
            self.0.borrow_mut().extend_from_slice(text.as_bytes());
        }
    }
}

fn replies_match(bytes: &[u8]) -> Result<(), String> {
    let mut ours = Term::new(20, 6);
    ours.advance(bytes, 0);
    let ours_reply = ours.state.reply.clone();

    let collector = Collector::default();
    let mut theirs = Crosswords::new(
        Size { cols: 20, rows: 6 },
        CursorShape::Block,
        collector.clone(),
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut theirs, bytes);
    let theirs_reply = collector.0.borrow().clone();

    if ours_reply == theirs_reply {
        Ok(())
    } else {
        Err(format!(
            "наш {:?}, rio {:?}",
            String::from_utf8_lossy(&ours_reply),
            String::from_utf8_lossy(&theirs_reply)
        ))
    }
}

/// Four query/reply pairs, each read from both sides before writing its assertion —
/// `term.rs`'s `csi_dispatch` (`'c'`, `'n'`, `'p'` arms) against rio's `identify_terminal`,
/// `device_status` and `report_private_mode` (`crosswords/mod.rs`).
///
/// **DA1** (`CSI c`, primary device attributes) is the one accepted divergence: the two
/// engines honestly advertise different capabilities, which is the entire point of the
/// query. Ours answers VT220 + ANSI colour only (`'c' if intermediates.is_empty()`) —
/// deliberately no `4` (sixel) or `9`: "claiming a capability we have not implemented is
/// worse than staying quiet — the program then sends sequences we drop on the floor." Rio
/// answers VT220 + sixel(4) + selective erase(6) + ANSI colour(22) + OSC-52 clipboard(52)
/// (`identify_terminal`, `crosswords/mod.rs:3904`) — it implements sixel, so it says so.
/// Pinned via `expect_err` rather than asserted away, the same way divergences 1–3 in
/// `oracle-divergences.md` are.
///
/// **DSR status** (`CSI 5n`, "are you OK") agrees: both sides answer the fixed `\x1b[0n`
/// (`term.rs`; `device_status`, `crosswords/mod.rs:3991`).
///
/// **DSR cursor position** (`CSI 6n`, CPR) is the blocking case, not just another data
/// point: `readline` sends it to work out where a wrapped prompt landed, and a wrong
/// answer breaks line editing while the grid still looks correct — see `TermState::reply`'s
/// own doc comment in `term.rs`. It agrees: both format `\x1b[{row+1};{col+1}R` off the
/// live cursor position (`term.rs`; `device_status`, `crosswords/mod.rs:3996`), and after
/// "hello" both cursors are at the same place. That agreement holds only as far as the
/// cursor itself tracks identically between engines — which is what the grid sweep (Task 9)
/// already stress-tests for the structural cases (addressing, wrapping) that would move it.
///
/// **DECRQM autowrap** (`CSI ?7$p`, "is DECAWM set") agrees: default autowrap is on on both
/// sides, so both answer "set" — ours `\x1b[?7;1$y` (`'p' if intermediates == b"?$"`, mode 7
/// → `t.autowrap`, `Some(true) => 1`), rio `\x1b[?7;1$y` (`report_private_mode`; mode 7 is
/// `NamedPrivateMode::LineWrap`, `ansi/mode.rs:58,110`; `ModeState::Set as u8 == 1`).
#[test]
fn replies_to_queries_agree() {
    let da1 = replies_match(b"\x1b[c")
        .expect_err("DA1 should still diverge — both engines honestly advertise real capabilities");
    let expected_da1 = format!("наш {:?}, rio {:?}", "\x1b[?62;22c", "\x1b[?62;4;6;22;52c");
    assert_eq!(da1, expected_da1);

    replies_match(b"\x1b[5n").expect("DSR status (\"are you OK\") must agree");
    replies_match(b"hello\x1b[6n").expect(
        "DSR cursor position must agree: readline uses it to find where a wrapped prompt \
         landed, and a wrong answer breaks line editing while the grid looks perfect",
    );
    replies_match(b"\x1b[?7$p").expect("DECRQM autowrap must agree");
}

// ------------------------------------------------------ recorded fixtures ---

/// A real Claude Code welcome frame, already used by `mt-gpu`'s golden test
/// (`claude_welcome_replay_has_a_continuous_rounded_frame`, `crates/mt-gpu/tests/golden.rs`).
///
/// The brief for this task names the fixture path as `crates/mt-gpu/tests/claude-
/// welcome.bytes` and the dimensions as 100×30 — neither is right. The file lives at
/// `crates/mt-shell/tests/fixtures/claude-welcome.bytes` (confirmed: `find` for
/// `claude-welcome.bytes` across the whole worktree returns exactly this one path, nothing
/// under `mt-gpu/tests`). The dimensions are 120×40, confirmed three independent ways: (1)
/// `golden.rs`'s own `const COLS: u16 = 120; const ROWS: u16 = 40;` for this exact fixture,
/// (2) commit fa7948e's message, "replayed 6263 bytes at 120x40", and (3) `wc -c` on the
/// fixture file itself reports exactly 6263 bytes, matching (2). Feeding the wrong grid
/// size would measure this test's own choice of dimensions, not the two engines — a replay
/// this deep into cursor addressing and SGR state depends on the same column width the
/// original recording wrapped against.
#[test]
fn recorded_frames_agree() {
    let bytes = include_bytes!("../../mt-shell/tests/fixtures/claude-welcome.bytes");
    grids_match(bytes, 120, 40).expect("claude welcome frame");
}

/// Both engines reflow their whole scrollback on resize: `Term::resize` on ours,
/// `Crosswords::resize::<Size>` on rio's (rio's scrollback limit is a line count, same
/// unit `DEFAULT_SCROLLBACK_LIMIT` already uses elsewhere in this file). 40 lines of
/// 51-column content into a 40-column screen is 2 visible rows of history per input line
/// before the resize, so this exercises real rewrapping, not just a narrower viewport.
#[test]
fn reflow_after_resize_agrees() {
    let mut bytes = Vec::new();
    for i in 0..40 {
        bytes.extend_from_slice(
            format!("L{i:03}-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghij\r\n").as_bytes(),
        );
    }
    let mut ours_term = Term::new(40, 10);
    ours_term.advance(&bytes, 0);
    ours_term.resize(20, 10);

    let size = Size { cols: 40, rows: 10 };
    let mut theirs_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut theirs_term, &bytes);
    theirs_term.resize::<Size>(Size { cols: 20, rows: 10 });

    let mut divergences = Vec::new();
    for row in 0..10u16 {
        for col in 0..20u16 {
            let a = ours(&ours_term, col, row);
            let b = theirs(&theirs_term, col as usize, i32::from(row));
            if a != b {
                divergences.push(format!("row {row} col {col}: наш {a:?}, rio {b:?}"));
            }
        }
    }
    assert!(divergences.is_empty(), "{}", divergences.join("\n"));
}

// ===================== R3h-01 / O2 / O4: the rewrap, actually compared =====================
//
// `reflow_after_resize_agrees` above is the witness `BEHAVIOR-MATRIX.md:398` names for **O2**
// *"Rewrap on width change"* and `:400` for **O4** *"Scrollback rewrapped too"*, both graded
// `FULL` across six engines. Read at its re-derived anchor (`oracle.rs:1346-1387`; the row
// cites `:1271-1310` at `e44423a`, so it has moved **+75 lines**), what it actually does is:
// compare `ours(...)` against `theirs(...)` — **one `String` per cell, text only** — over
// `row 0..10 · col 0..20`, **the viewport and never history**, against **rio alone**, on a
// payload of 40 lines of bare alphanumerics **containing no SGR byte at all**.
//
// So three of the four things O2 and O4 claim were never read: no attribute, no second
// witness, no history. Three defects have since been found inside that `FULL` — `R3f-04`,
// `R3g-01` and `R3g-02` — and none was reachable through it.
//
// **What is widened here, per axis and per engine, because "six engines" is the part of the
// grade that is not true.**
//
// | engine | can it resize | attribute reader in this repository | on this axis |
// | --- | --- | --- | --- |
// | `mt-core` | `Term::resize` | `our_attrs` | **`Is`** |
// | rio | `Crosswords::resize::<Size>` | `rio_attrs` | **`Is`** |
// | wezterm | `Terminal::resize` | `wez_attrs` | **`Is`** |
// | libghostty | `Terminal::resize` (reflows when wraparound is on — its own doc says so) | `ghostty_attrs` | **`Is`**, and new here |
// | qwertty | `Terminal::resize` exists | `qw_attrs` (`attrs/mod.rs`) — the engine's own `snapshot()` performs the `style_id` → `styles()` walk | **`Is`**, R5-03 |
// | alacritty | `Term::resize` exists | `ala_attrs` (`attrs/mod.rs`) | **`Is`**, R5-03 |
//
// Six of six since R5-03 (this table said "four of six" until then, and said it rather than
// implied it — the two `Absent` rows above are the ones that row closed). Overline is carried as `Option<bool>` for the
// reason `attrs/mod.rs:44-47` gives and `R3h-01`'s row repeats: rio's `StyleFlags` has no
// overline bit, so folding it into the shared `Attrs` would manufacture a permanent one-sided
// divergence. `None` below is that absence stated, not a reading.

/// One engine's viewport after the width round trip: per row, its text and each column's ink.
type Rewrapped = Vec<(String, Vec<RewrapInk>)>;

/// Which of the three states of the round trip to read.
///
/// **`Narrow` exists as the control and is the whole reason this is an enum.** Every engine
/// below returns the same grid at `Wide` and at `RoundTrip`, and a harness whose two resizes
/// silently did nothing would return exactly that too — METHOD §6's reader stuck at "yes".
/// Reading the middle state proves the shrink rewrapped and that the payload row left the
/// viewport for history, so the grow-back had to bring it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RewrapStage {
    Wide,
    Narrow,
    RoundTrip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RewrapInk {
    attrs: Attrs,
    /// `None` where the engine cannot express overline at all (rio).
    overline: Option<bool>,
}

/// The rewrap round trip's geometry. Wide enough that the payload lines wrap at the narrow
/// width and unwrap at the wide one, and short enough that the shrink pushes rows into
/// history — which is what makes this O4 as well as O2.
const REWRAP_WIDE: u16 = 40;
const REWRAP_NARROW: u16 = 20;
const REWRAP_ROWS: u16 = 6;

/// Six ladder lines, one of which carries the payload and is found by its leading `X`.
///
/// The index is deliberately **not** how the payload row is located after the round trip:
/// how many rows an engine restores on the way back up is exactly the thing this harness
/// must not assume (R3h's harness makes the same choice for the same reason).
fn rewrap_ladder(payload: &str) -> Vec<u8> {
    format!("L01\r\nX{payload}\r\nL03\r\nL04\r\nL05\r\nL06").into_bytes()
}

fn rewrap_payload_row(grid: &Rewrapped) -> Option<&(String, Vec<RewrapInk>)> {
    grid.iter().find(|(text, _)| text.starts_with('X'))
}

/// The width the reader walks: the narrow stage is genuinely a narrower grid.
fn rewrap_width(stage: RewrapStage) -> u16 {
    if stage == RewrapStage::Narrow {
        REWRAP_NARROW
    } else {
        REWRAP_WIDE
    }
}

fn rewrap_ours(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    use mt_core::screen::flags;
    let mut t = Term::new(REWRAP_WIDE, REWRAP_ROWS);
    t.advance(bytes, 0);
    if stage != RewrapStage::Wide {
        t.resize(REWRAP_NARROW, REWRAP_ROWS);
    }
    if stage == RewrapStage::RoundTrip {
        t.resize(REWRAP_WIDE, REWRAP_ROWS);
    }
    let w = rewrap_width(stage);
    (0..REWRAP_ROWS)
        .map(|row| {
            (
                (0..w).map(|col| ours(&t, col, row)).collect::<String>(),
                (0..w)
                    .map(|col| RewrapInk {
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

fn rewrap_rio(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    let mut t = Crosswords::new(
        Size {
            cols: REWRAP_WIDE as usize,
            rows: REWRAP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut t, bytes);
    if stage != RewrapStage::Wide {
        t.resize::<Size>(Size {
            cols: REWRAP_NARROW as usize,
            rows: REWRAP_ROWS as usize,
        });
    }
    if stage == RewrapStage::RoundTrip {
        t.resize::<Size>(Size {
            cols: REWRAP_WIDE as usize,
            rows: REWRAP_ROWS as usize,
        });
    }
    let w = rewrap_width(stage);
    (0..REWRAP_ROWS)
        .map(|row| {
            (
                (0..w)
                    .map(|col| theirs(&t, col as usize, i32::from(row)))
                    .collect::<String>(),
                (0..w)
                    .map(|col| RewrapInk {
                        attrs: rio_attrs(&t, col as usize, row as usize),
                        overline: None,
                    })
                    .collect(),
            )
        })
        .collect()
}

fn rewrap_wez(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    let mut t = wez_term(bytes, REWRAP_WIDE, REWRAP_ROWS);
    let size = |cols: usize| TerminalSize {
        rows: REWRAP_ROWS as usize,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    if stage != RewrapStage::Wide {
        t.resize(size(REWRAP_NARROW as usize));
    }
    if stage == RewrapStage::RoundTrip {
        t.resize(size(REWRAP_WIDE as usize));
    }
    let w = rewrap_width(stage);
    let screen = t.screen_mut();
    (0..REWRAP_ROWS)
        .map(|row| {
            let cells: Vec<Option<wezterm_term::Cell>> = (0..w)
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
                    .map(|c| RewrapInk {
                        attrs: c.as_ref().map_or_else(Attrs::default, wez_attrs),
                        overline: Some(c.as_ref().is_some_and(|cell| cell.attrs().overline())),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// The fourth witness, and the one this axis has never had.
#[cfg(feature = "ghostty")]
fn rewrap_ghostty(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    use libghostty_vt::terminal::{
        Options as GhosttyOptions, Point, PointCoordinate, Terminal as GhosttyTerminal,
    };

    let mut t = GhosttyTerminal::new(GhosttyOptions {
        cols: REWRAP_WIDE,
        rows: REWRAP_ROWS,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    t.vt_write(bytes);
    if stage != RewrapStage::Wide {
        t.resize(REWRAP_NARROW, REWRAP_ROWS, 8, 16)
            .expect("ghostty narrow");
    }
    if stage == RewrapStage::RoundTrip {
        t.resize(REWRAP_WIDE, REWRAP_ROWS, 8, 16)
            .expect("ghostty wide");
    }
    let w = rewrap_width(stage);
    // `ghostty_ink_row` is a **colour** reader (`fg/bg/inverse` tokens), not a text one — the
    // codepoint is a separate call, the shape `semantics.rs`'s `gh_rows` uses.
    (0..REWRAP_ROWS)
        .map(|row| {
            (
                (0..w)
                    .map(|col| {
                        let cell = t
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
                    .collect::<String>(),
                (0..w)
                    .map(|col| RewrapInk {
                        attrs: ghostty_attrs(&t, col, row),
                        // libghostty's `style` carries no overline bit through this ABI, so
                        // the axis is `Absent` here for the same reason it is on rio.
                        overline: None,
                    })
                    .collect(),
            )
        })
        .collect()
}

/// alacritty asks for the grid shape through a trait; a resize is expressed by handing it a
/// different one — the cursor test's own pattern, shared by R5-03's witnesses and readers.
struct AlaShape(u16, u16);
impl alacritty_terminal::grid::Dimensions for AlaShape {
    fn total_lines(&self) -> usize {
        usize::from(self.1) + DEFAULT_SCROLLBACK_LIMIT
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.1)
    }
    fn columns(&self) -> usize {
        usize::from(self.0)
    }
}

/// A fed alacritty terminal — R5-03's constructor, one per grid read.
fn ala_term_of(
    bytes: &[u8],
    cols: u16,
    rows: u16,
) -> alacritty_terminal::term::Term<alacritty_terminal::event::VoidListener> {
    let mut t = alacritty_terminal::term::Term::new(
        alacritty_terminal::term::Config {
            scrolling_history: DEFAULT_SCROLLBACK_LIMIT,
            ..Default::default()
        },
        &AlaShape(cols, rows),
        alacritty_terminal::event::VoidListener,
    );
    let mut parser: alacritty_terminal::vte::ansi::Processor<
        alacritty_terminal::vte::ansi::StdSyncHandler,
    > = alacritty_terminal::vte::ansi::Processor::new();
    parser.advance(&mut t, bytes);
    t
}

/// One resolved qwertty snapshot — R5-03's constructor. The engine's own `snapshot()` is the
/// `style_id()` → `styles()` walk, performed once per grid; every per-cell read after it is
/// field access on the resolved `CellStyle`, no set lookups and no allocation.
fn qw_snapshot_of(bytes: &[u8], cols: u16, rows: u16) -> qwertty_term_vt::snapshot::Snapshot {
    let mut qw =
        qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
            qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
                cols: cols as _,
                rows: rows as _,
                ..Default::default()
            }),
        ));
    qw.feed(bytes);
    qw.handler.terminal.snapshot()
}

/// The fifth witness — backlog row **R5-03**. alacritty is rio's own ancestor, so it widens
/// the majority rather than the alphabet (the row says so in as many words); it is read here
/// because a fork that has drifted from its parent is worth seeing, the same reason the
/// cursor test gives. Its `Flags` has no overline bit, so that axis is `None` — the same
/// stated absence rio carries.
fn rewrap_alacritty(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    use alacritty_terminal::index::{Column as AlaColumn, Line as AlaLine};

    let mut t = ala_term_of(bytes, REWRAP_WIDE, REWRAP_ROWS);
    if stage != RewrapStage::Wide {
        t.resize(AlaShape(REWRAP_NARROW, REWRAP_ROWS));
    }
    if stage == RewrapStage::RoundTrip {
        t.resize(AlaShape(REWRAP_WIDE, REWRAP_ROWS));
    }
    let w = rewrap_width(stage);
    let grid = t.grid();
    (0..REWRAP_ROWS)
        .map(|row| {
            (
                (0..w)
                    .map(|col| {
                        let cell = &grid[AlaLine(i32::from(row))][AlaColumn(usize::from(col))];
                        let mut s = String::new();
                        s.push(cell.c);
                        if let Some(marks) = cell.zerowidth() {
                            s.extend(marks);
                        }
                        s
                    })
                    .collect::<String>(),
                (0..w)
                    .map(|col| RewrapInk {
                        attrs: ala_attrs(
                            &grid[AlaLine(i32::from(row))][AlaColumn(usize::from(col))],
                        ),
                        overline: None,
                    })
                    .collect(),
            )
        })
        .collect()
}

/// The sixth witness — backlog row **R5-03**, and the reader this axis was owed: qwertty is
/// the page-list lineage, and until now `semantics.rs`'s `qw_rows` read its text only. The
/// `style_id()` → `styles()` walk the row cites is done by the engine's own `snapshot()`
/// (`qw_attrs`'s doc names the exact path), taken **once per grid** and indexed per cell.
fn rewrap_qwertty(bytes: &[u8], stage: RewrapStage) -> Rewrapped {
    let mut qw =
        qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
            qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
                cols: REWRAP_WIDE as _,
                rows: REWRAP_ROWS as _,
                ..Default::default()
            }),
        ));
    // Not `qw_snapshot_of`: the resize happens between the feed and the read.
    qw.feed(bytes);
    if stage != RewrapStage::Wide {
        qw.handler
            .terminal
            .resize(REWRAP_NARROW as _, REWRAP_ROWS as _);
    }
    if stage == RewrapStage::RoundTrip {
        qw.handler
            .terminal
            .resize(REWRAP_WIDE as _, REWRAP_ROWS as _);
    }
    let w = rewrap_width(stage);
    let snap = qw.handler.terminal.snapshot();
    let active = &snap.all_rows[snap.active_start..];
    (0..usize::from(REWRAP_ROWS))
        .map(|row| {
            let cells = active.get(row).map(|r| r.cells.as_slice()).unwrap_or(&[]);
            (
                (0..usize::from(w))
                    .map(|col| {
                        let mut s = String::new();
                        match cells.get(col) {
                            None => s.push(' '),
                            Some(c) => {
                                s.push(c.ch);
                                s.extend(c.combining.iter());
                            }
                        }
                        s
                    })
                    .collect::<String>(),
                (0..usize::from(w))
                    .map(|col| RewrapInk {
                        attrs: cells
                            .get(col)
                            .map_or_else(Attrs::default, |c| qw_attrs(&c.style)),
                        // qwertty *can* express overline — its resolved style carries the bit.
                        overline: Some(cells.get(col).is_some_and(|c| c.style.overline)),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Every axis a rewrap could drop, one payload each. `X` leads every one so the row can be
/// found after the round trip however many lines an engine restores.
fn rewrap_payloads() -> &'static [(&'static str, &'static str)] {
    &[
        (
            "control: no ink at all",
            "Y ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        ),
        (
            "bold mid-line",
            "\x1b[1mY\x1b[m ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        ),
        (
            "underline mid-line",
            "\x1b[4mY\x1b[m ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        ),
        (
            "italic mid-line",
            "\x1b[3mY\x1b[m ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        ),
        (
            "strike mid-line",
            "\x1b[9mY\x1b[m ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        ),
        // The ink is **past the narrow width**, so it is on the half of the line the shrink
        // moves onto a continuation row and the grow-back pulls out of history. That is the
        // half O4 is about and the half no test in this file has ever read.
        (
            "underline past the fold",
            "Y ABCDEFGHIJKLMNOPQRSTUVW\x1b[4mZZZZ\x1b[m0123456789abcd",
        ),
        (
            "bold past the fold",
            "Y ABCDEFGHIJKLMNOPQRSTUVW\x1b[1mZZZZ\x1b[m0123456789abcd",
        ),
        (
            "strike past the fold",
            "Y ABCDEFGHIJKLMNOPQRSTUVW\x1b[9mZZZZ\x1b[m0123456789abcd",
        ),
        // Overline is a **two-witness** axis — `mt-core` and wezterm express it, rio's
        // `StyleFlags` has no bit for it and libghostty's style carries none through this ABI.
        // Carried as `Option` and compared only among the engines that answer `Some`.
        (
            "overline past the fold",
            "Y ABCDEFGHIJKLMNOPQRSTUVW\x1b[53mZZZZ\x1b[m0123456789abcd",
        ),
        // A combining mark, which is the *other* half of "an attribute-and-mark sweep" and the
        // axis `R3f-04` lived on. Three witnesses: `semantics.rs:5243` records that libghostty
        // cannot see one at all through `codepoint()`, so it is `Blind` here and its text is
        // excluded from the mark comparison rather than counted as a disagreement.
        (
            "combining mark past the fold",
            "Y ABCDEFGHIJKLMNOPQRSTUVWZ\u{0301}ZZZ0123456789abcd",
        ),
    ]
}

/// The engines that can express this axis at all, as `(name, reader)`.
///
/// **Five without the Zig toolchain, six with it, and the sweep below is not gated on the
/// feature.** A widening that only exists in the ghostty build would leave the featureless
/// gate exactly as blind as the single-witness test it replaces, which is the failure this row
/// is about. alacritty and qwertty are R5-03's addition: `MATRIX:398`/`:400` grade six
/// engines, and with these two the sweep reads every engine the grade names.
#[allow(clippy::type_complexity)]
fn rewrap_witnesses() -> Vec<(
    &'static str,
    &'static dyn Fn(&[u8], RewrapStage) -> Rewrapped,
)> {
    #[cfg_attr(not(feature = "ghostty"), allow(unused_mut))]
    let mut w: Vec<(
        &'static str,
        &'static dyn Fn(&[u8], RewrapStage) -> Rewrapped,
    )> = vec![
        ("mt ", &rewrap_ours),
        ("rio", &rewrap_rio),
        ("wez", &rewrap_wez),
        ("ala", &rewrap_alacritty),
        ("qw ", &rewrap_qwertty),
    ];
    #[cfg(feature = "ghostty")]
    w.push(("gh ", &rewrap_ghostty));
    w
}

/// The rewrap axis, printed for every witness at each stage of the width round trip.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_rewrap_carries_ink_across_four_witnesses() {
    for (name, payload) in rewrap_payloads() {
        let bytes = rewrap_ladder(payload);
        println!("--- {name}");
        for (engine, read) in rewrap_witnesses() {
            let before = read(&bytes, RewrapStage::Wide);
            let narrow = read(&bytes, RewrapStage::Narrow);
            let after = read(&bytes, RewrapStage::RoundTrip);
            let show = |g: &Rewrapped| match rewrap_payload_row(g) {
                None => "ROW GONE".to_string(),
                Some((text, ink)) => format!(
                    "{:?} ink@[{}]",
                    text.trim_end(),
                    ink.iter()
                        .enumerate()
                        .filter(|(_, i)| i.attrs != Attrs::default() || i.overline == Some(true))
                        .map(|(c, i)| format!("{c}:{}", rewrap_axes(*i)))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            };
            println!("  {engine} before {}", show(&before));
            println!("  {engine} narrow {}", show(&narrow));
            println!("  {engine} after  {}", show(&after));
        }
    }
}

/// One column's ink as letters, so a row of them reads at a glance.
fn rewrap_axes(i: RewrapInk) -> String {
    let mut s = String::new();
    for (on, ch) in [
        (i.attrs.bold, 'B'),
        (i.attrs.dim, 'D'),
        (i.attrs.italic, 'I'),
        (i.attrs.underline, 'U'),
        (i.attrs.strike, 'S'),
        (i.attrs.hidden, 'H'),
    ] {
        s.push(if on { ch } else { '.' });
    }
    s.push(match i.overline {
        Some(true) => 'O',
        Some(false) => '.',
        None => '?',
    });
    s
}

/// **`R3h-01` / O2 / O4 — the grade, earned or not, measured rather than named.**
///
/// `BEHAVIOR-MATRIX.md:398` grades O2 `FULL` across six engines and `:400` grades O4 the same,
/// both naming `reflow_after_resize_agrees` as the witness. That test reads text, one witness,
/// no attributes and no history. This one reads **text and six attribute flags plus overline
/// and combining marks**, over **three witnesses without the Zig toolchain and four with it**,
/// and it goes **through history**: at the narrow width the payload row is not in the viewport
/// on any engine, so the grow-back has to bring it back out of scrollback. That is O4 as well
/// as O2, and it is the first time either has been compared rather than asserted.
///
/// **The `Narrow` stage is the control and it is load-bearing.** Every engine returns the same
/// grid at `Wide` and at `RoundTrip`; a harness whose two resizes silently did nothing would
/// return exactly that too, and the sweep would pass witnessing nothing. Asserting that the
/// payload row is **absent from the narrow viewport** on every witness is what makes the green
/// mean the rewrap happened.
///
/// **Six of six since R5-03.** The paragraph that stood here — qwertty and alacritty have a
/// `resize` and no attribute reader, `Absent` not `Is`, four of six — is closed: `qw_attrs`
/// and `ala_attrs` live in `attrs/mod.rs` beside the other three, `rewrap_qwertty` and
/// `rewrap_alacritty` read them, and this sweep now walks every engine `MATRIX:398`/`:400`
/// grades. Five witnesses without the Zig toolchain, six with it.
#[test]
fn o2_and_o4_the_rewrap_carries_ink_and_history_across_the_witnesses() {
    let witnesses = rewrap_witnesses();
    assert!(
        witnesses.len() >= 5,
        "R5-03 widened this sweep to every engine the matrix grades; fewer than five \
         witnesses means a reader was lost, not that the sweep may proceed"
    );

    for (name, payload) in rewrap_payloads() {
        let bytes = rewrap_ladder(payload);
        let mut readings: Vec<(&str, Vec<RewrapInk>, String)> = Vec::new();

        for (engine, read) in &witnesses {
            let before = read(&bytes, RewrapStage::Wide);
            let narrow = read(&bytes, RewrapStage::Narrow);
            let after = read(&bytes, RewrapStage::RoundTrip);

            // The control: the shrink really did put the row into history.
            assert!(
                rewrap_payload_row(&narrow).is_none(),
                "{name} · {engine}: the payload row is still in the narrow viewport, so the \
                 round trip never went through scrollback and this sweep is measuring nothing"
            );

            let (before_text, before_ink) = rewrap_payload_row(&before)
                .unwrap_or_else(|| panic!("{name} · {engine}: no payload row before the resize"));
            let (after_text, after_ink) = rewrap_payload_row(&after).unwrap_or_else(|| {
                panic!("{name} · {engine}: the payload row did not come back from history")
            });

            assert_eq!(
                before_text, after_text,
                "{name} · {engine}: the rewrap changed the row's text"
            );
            assert_eq!(
                before_ink, after_ink,
                "{name} · {engine}: the rewrap changed the row's ink"
            );
            readings.push((engine, after_ink.clone(), after_text.clone()));
        }

        // And the witnesses against each other, per axis. `attrs` is the six flags every
        // engine here can express; `overline` is compared only among the engines that answer
        // `Some`; text is compared only among engines that can see a combining mark, which
        // excludes libghostty on the mark payload.
        let (first_name, first_ink, first_text) = &readings[0];
        for (engine, ink, text) in &readings[1..] {
            let flags: Vec<Attrs> = ink.iter().map(|i| i.attrs).collect();
            let first_flags: Vec<Attrs> = first_ink.iter().map(|i| i.attrs).collect();
            assert_eq!(
                first_flags, flags,
                "{name}: {first_name} and {engine} disagree about the ink of the rewrapped row"
            );
            let comparable_overline = first_ink[0].overline.is_some() && ink[0].overline.is_some();
            if comparable_overline {
                let a: Vec<Option<bool>> = first_ink.iter().map(|i| i.overline).collect();
                let b: Vec<Option<bool>> = ink.iter().map(|i| i.overline).collect();
                assert_eq!(
                    a, b,
                    "{name}: {first_name} and {engine} disagree about overline"
                );
            }
            if !(name.contains("combining mark") && *engine == "gh ") {
                assert_eq!(
                    first_text, text,
                    "{name}: {first_name} and {engine} disagree about the rewrapped row's text"
                );
            }
        }
    }
}

/// **Positive control for the sweep above — METHOD §6, both directions.**
///
/// A reader stuck at "no ink anywhere" would agree with itself across the round trip on every
/// payload and pass the whole sweep. So: the ink payloads must actually *read* as inked on
/// every witness that can express the axis, and the control payload must read clean. Without
/// this the sweep's green is `0 vs 0`.
#[test]
fn control_the_rewrap_readers_see_ink_and_its_absence() {
    let witnesses = rewrap_witnesses();

    let inked = rewrap_ladder("Y ABCDEFGHIJKLMNOPQRSTUVW\x1b[4mZZZZ\x1b[m0123456789abcd");
    for (engine, read) in &witnesses {
        let g = read(&inked, RewrapStage::RoundTrip);
        let (_, ink) = rewrap_payload_row(&g)
            .unwrap_or_else(|| panic!("{engine}: no payload row after the round trip"));
        assert!(
            ink.iter().any(|i| i.attrs.underline),
            "{engine}: the reader reports no underline on a row written with one — every \
             reading in the sweep is the instrument, not the engine"
        );
    }

    let bare = rewrap_ladder("Y ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd");
    for (engine, read) in &witnesses {
        let g = read(&bare, RewrapStage::RoundTrip);
        let (_, ink) = rewrap_payload_row(&g)
            .unwrap_or_else(|| panic!("{engine}: no payload row after the round trip"));
        assert!(
            ink.iter().all(|i| i.attrs == Attrs::default()),
            "{engine}: the reader reports ink on a row written without any — it is stuck at yes"
        );
    }

    println!(
        "control O2/O4: {} witnesses, underline seen on all, bare row clean on all",
        witnesses.len()
    );
}

/// **R5-03's own positive control — METHOD §6, per axis and in both directions.** The two
/// new readers must see each of the six axes *on* where it was planted and *off* everywhere
/// else, or every reading they contribute to the sweep above is the instrument. One column
/// per axis, then a plain column; each column also serves as the "off" reading for the five
/// axes not planted in it, and the plain column is the "off" for all six at once. qwertty's
/// overline — which `rewrap_qwertty` reports as `Some` — gets the same treatment.
#[test]
fn the_qwertty_and_alacritty_attribute_readers_see_each_axis_on_and_off() {
    let bytes: &[u8] =
        b"\x1b[1mB\x1b[0m\x1b[2mD\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0m\x1b[9mS\x1b[0m\x1b[8mH\x1b[0mP";
    let expected = |col: usize| Attrs {
        bold: col == 0,
        dim: col == 1,
        italic: col == 2,
        underline: col == 3,
        strike: col == 4,
        hidden: col == 5,
    };

    // qwertty, through the same snapshot walk the rewrap witness uses.
    let snap = qw_snapshot_of(bytes, 20, 3);
    let row = &snap.all_rows[snap.active_start].cells;
    for col in 0..7 {
        assert_eq!(
            qw_attrs(&row[col].style),
            expected(col),
            "qwertty reader at col {col}: the axis planted there must be on and the others off"
        );
    }

    // qwertty's overline, both directions — the axis its rewrap reading answers `Some` on.
    let snap = qw_snapshot_of(b"\x1b[53mO\x1b[0mP", 20, 3);
    let row = &snap.all_rows[snap.active_start].cells;
    assert!(
        row[0].style.overline,
        "qwertty reader saw no overline where one was planted"
    );
    assert!(
        !row[1].style.overline,
        "qwertty reader reports overline on a plain cell"
    );

    // alacritty, straight off the cell flags the rewrap witness reads.
    let t = ala_term_of(bytes, 20, 3);
    let grid = t.grid();
    for col in 0..7 {
        let cell =
            &grid[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(col)];
        assert_eq!(
            ala_attrs(cell),
            expected(col),
            "alacritty reader at col {col}: the axis planted there must be on and the others off"
        );
    }
}

// ------------------------------------------- consensus: three engines at once ---

/// wezterm asks its embedder for the scrollback cap and the palette. Both are set to match
/// what the other two engines are given, because an oracle configured into agreement
/// witnesses nothing.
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

/// The visible grid as one string per cell, row-major — the same shape `ours` and `theirs`
/// are read in, kept per-cell rather than joined so a signature can name a column.
fn our_cells(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    (0..rows)
        .map(|row| (0..cols).map(|col| ours(&term, col, row)).collect())
        .collect()
}

fn rio_cells(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
    let mut term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| theirs(&term, col as usize, i32::from(row)))
                .collect()
        })
        .collect()
}

/// A wezterm terminal fed `bytes`, built the single way every axis in this file must build
/// one.
///
/// The `?7h` below is a **belt**, and the comment that used to be here was wrong about why.
/// It read "wezterm leaves DECAWM to its embedder … while the other two wrap by default",
/// generalised from wezterm's own tests sending `?7h` by hand. Measured at rev `fe3006ae`
/// (`probe_wez_autowrap_default`, A5): wezterm **wraps by default** — 25 characters into a
/// 20-column screen fill row 1 with no `?7h` at all — and answers DECRQM `?7` with "set"
/// before anything is sent. So the line corrects nothing today; it is kept because a witness
/// that silently changed this default would bias every grid axis at once, and one byte is
/// cheap insurance against that. Keeping it in one function is what stops a new reader from
/// omitting it and comparing three engines under two different wrap rules.
fn wez_term(bytes: &[u8], cols: u16, rows: u16) -> Terminal {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(b"\x1b[?7h");
    term.advance_bytes(bytes);
    term
}

/// The bare constructor: nothing fed, **no equaliser**, and the caller's own writer.
///
/// Split out for A5, where `wez_term`'s `?7h` would stop being a correction and become the
/// measurement itself — the mode axis asks what DECAWM's default *is*, and injecting it
/// first would have all three answer "set" and call the harness's own byte an agreement.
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

fn wez_cells(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let mut term = wez_term(bytes, cols, rows);
    wez_cells_of(&mut term, cols, rows)
}

/// The reading half, split from the feeding half so a test can read an engine it has already
/// resized (see `our_history_of`).
fn wez_cells_of(term: &mut Terminal, cols: u16, rows: u16) -> Vec<Vec<String>> {
    // `Screen::visible_lines` is `#[cfg(test)]` — it exists only inside wezterm's own test
    // builds, so an embedder reads cell by cell instead. A cell wezterm has never written
    // reads back as the empty string; the other two spell that blank as a space, so it is
    // normalised here rather than reported as a disagreement about nothing.
    let screen = term.screen_mut();
    let mut out = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut line = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            let text = match screen.get_cell(col as usize, i64::from(row)) {
                Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                _ => " ".to_string(),
            };
            line.push(text);
        }
        out.push(line);
    }
    out
}

/// The row-level spelling of the signature `is_known_pending_wrap_el_divergence` matches per
/// cell: every column agrees except the last, where we erased and the witness did not.
fn is_known_pending_wrap_el_row(mine: &[String], witness: &[String]) -> bool {
    let last = SWEEP_COLS as usize - 1;
    mine.len() == witness.len()
        && mine.len() == SWEEP_COLS as usize
        && mine[..last] == witness[..last]
        && mine[last] == " "
        && witness[last] != " "
}

/// The consensus rule, and the whole reason a second engine is here: **where we differ from
/// both witnesses and the two of them agree with each other, the bug is ours.** Where we
/// differ from only one, it is a question rather than a verdict — two conformant terminals
/// disagree about plenty.
///
/// rio cannot pose that question alone. Its `crosswords` carries alacritty's architecture
/// and vocabulary, so agreement between them is agreement between relatives. wezterm is an
/// independent lineage, which is the only property that makes a third reading worth
/// anything.
///
/// The one already-characterised signature is excluded here exactly as
/// `random_streams_agree` excludes it, and for the same reason: a gate that is permanently
/// red gates nothing. What this sweep established on its first run is recorded in
/// `oracle-divergences.md` — the deferred-wrap `CSI K` divergence is **not** rio being
/// idiosyncratic. wezterm reads the same way, from an unrelated lineage, and we are alone.
#[test]
fn the_consensus_rule_finds_no_bug_of_ours() {
    let mut ours_against_both = Vec::new();
    let mut known = 0usize;
    let mut one_sided = 0usize;

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        let mine = our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);

        for row in 0..SWEEP_ROWS as usize {
            if mine[row] == rio[row] && mine[row] == wez[row] {
                continue;
            }
            if rio[row] != wez[row] {
                one_sided += 1;
                continue;
            }
            if is_known_pending_wrap_el_row(&mine[row], &rio[row]) {
                known += 1;
                continue;
            }
            ours_against_both.push(format!(
                "seed {seed} row {row}:\n  наш       {:?}\n  оба они   {:?}",
                mine[row].concat().trim_end(),
                rio[row].concat().trim_end()
            ));
        }
    }

    // Printed on success too, not only in the failure message: the interesting number here
    // is `one_sided`. It is how often the two witnesses disagree with each other, which is
    // the measure of whether they are independent enough for the rule to mean anything.
    // Visible under `--nocapture`.
    eprintln!(
        "consensus over {} сидов: известных расхождений {known}, односторонних {one_sided}, \
         наших багов {}",
        seed_count(),
        ours_against_both.len()
    );

    assert!(
        ours_against_both.is_empty(),
        "{} строк(и), где мы расходимся с обоими эталонами, а они согласны между собой, и это \
         не известная сигнатура — по правилу консенсуса это наш баг. Известных расхождений: \
         {}. Расхождений с одним эталоном: {} — это вопросы, не баги.\n{}",
        ours_against_both.len(),
        known,
        one_sided,
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The consensus rule is only worth stating if the two witnesses are read like with like:
/// two engines whose readers disagree about how to spell a blank would make every verdict
/// meaningless before a single seed ran.
#[test]
fn the_two_witnesses_are_read_the_same_way() {
    let bytes = b"hello\r\nworld\x1b[1;32m!\x1b[0m";
    let rio = rio_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(rio, wez, "the two witnesses were not read the same way");
}

// ------------------------------------------------- A1: cell attributes ---
//
// `Attrs`, `our_attrs`, `rio_attrs` and `wez_attrs` moved to `tests/attrs/mod.rs` by session
// **R4a** under row **R4-02** — `semantics.rs` needs the same readers for group G, and the
// row's requirement is that they be *shared* rather than copied, because two copies of a
// reader drift and a drifted reader is a false witness. Nothing about them changed in the
// move; `Attrs`' doc comment, which is the recorded rationale for every axis it leaves out,
// travelled with it verbatim. The grid walker below stays here because it is built on
// `wez_term` — this file's constructor, with its `?7h` equaliser — which `semantics.rs`
// deliberately does not use.
//
// The declaration sits **here**, not at the top of the file, so that the deletion is the only
// thing that moves a line number: every `oracle.rs:<line>` anchor above this point — R2y-01
// cites `:787` — is still exact, and everything below shifts by one fixed amount, recorded in
// R4-02's row rather than left for the next session to discover.

mod attrs;
use attrs::{Attrs, ala_attrs, our_attrs, qw_attrs, rio_attrs, wez_attrs};

fn wez_attr_grid(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<Attrs>> {
    let mut term = wez_term(bytes, cols, rows);
    let screen = term.screen_mut();
    let mut out = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut line = Vec::with_capacity(cols as usize);
        for col in 0..cols {
            let attrs = match screen.get_cell(col as usize, i64::from(row)) {
                Some(cell) => wez_attrs(cell),
                None => Attrs::default(),
            };
            line.push(attrs);
        }
        out.push(line);
    }
    out
}

/// A1: the attribute axes swept exactly as the text axis is, under the same consensus rule.
///
/// Worth stating plainly why this test had to exist: `plain_text_and_sgr_agree` above is
/// named for SGR, but every comparison it makes goes through `ours`/`theirs`, which read
/// *text*. It proves the characters survive an SGR sequence, not that the attributes the
/// sequence set are the ones that landed. Until this sweep, agreement on bold, dim, italic,
/// underline, strike and conceal was established by nothing at all — one of the nine axes
/// the hardening plan calls unverified.
/// The characterised A1 signature: a **blank** cell where we carry no attributes and the
/// witnesses carry the pen's. Measured, not assumed — `probe_failing_seed_row` dumps the
/// grid that establishes it. On every cell that holds a character, all three engines agree
/// bit for bit; the divergence is confined to cells with nothing in them, which a line
/// scrolling in under a styled pen produces in quantity.
///
/// Excluded from the gate for the same reason the deferred-wrap signature is: a permanently
/// red test gates nothing. Recorded in `oracle-divergences.md` (A1) with a B-stream item —
/// it is a real difference, narrow and low-severity, not a thing to leave unnamed.
/// **`R2x-04` / `REMEDIATION` §1.9 — the limit, written where the rule is relied on, and it
/// is a measurement rather than a caution.** This filter takes a two-witness agreement out of
/// the gate, and §1.9's finding is that such an agreement can be a coincidence. Asked of the
/// third lineage by `attribute_agreement_is_corroborated_by_a_third_lineage` (A14 below), the
/// cells this signature excludes came back **759 of 768 at 64 seeds `WeAreNotAlone`** — which
/// A14 read as *"libghostty leaves the blank unpainted exactly as we do, a 2-2 split between
/// lineages"*. **R5-02 measured that reading and it was false**: on the scroll family
/// `mt-core` paints the pen and libghostty does not — our accessor declines to report the
/// painted cell (R4f-02's background control is the proof), so the two `default`s were two
/// unrelated routes, §1.9 on the adjudicator itself. A14 now classifies every one of those
/// cells reader-blind (**758 blind, 0 readable** on today's tree) and no longer reports them
/// as a lineage fact; the honest four-engine reading of the scroll family is **3-1 with us in
/// the majority**. The remaining **10 are `Corroborated`**: three lineages against us,
/// absorbed by this filter before the gate can see them. All numbers are from the default
/// corpus and are reported, not gated, for the reason A12 gives.
fn is_known_blank_pen_divergence(text: &str, mine: Attrs, witness: Attrs) -> bool {
    text.trim().is_empty() && mine == Attrs::default() && witness != Attrs::default()
}

/// **The A1 signature's other direction, which the narrow corpus never produced — and a live
/// case of two divergences cancelling into a false consensus.** Reduced from seed 58 to seven
/// ops: `\e[4m\e[4M\e[7;20H\e[3P\e[1L\e[8;10H\e[3P`.
///
/// `DL 4` blanks the rows it brings in under the underlined pen; mt-core and rio both carry
/// the pen into them and wezterm does not — one-sided, counted as such, gating nothing. Then
/// the first `DCH 3` lands on the last column, where rio's over-erase
/// (`is_rio_dch_right_edge_overerase`, R2x-01) blanks the last three cells whatever the
/// cursor, **clearing the pen out of columns 17-19 as a side effect**. The second `DCH 3`,
/// eight columns to the left, then shifts those already-cleared cells down into columns 14-15.
/// rio reads default there and so does wezterm — for two entirely unrelated reasons — and the
/// consensus rule sees two independent witnesses agreeing against us.
///
/// They are not agreeing, and this is METHOD §6 one layer up: a witness that reaches the right
/// answer by the wrong route is indistinguishable from a witness, so "both agree ⇒ our bug"
/// has a blind spot wherever two known divergences overlap. **Filed as R2x-04** — the finding
/// is about the rule, not about a defect in any engine.
///
/// Keyed by direction, not by column: an earlier attempt bounded this to the last
/// `MAX_EDIT_COUNT` columns and was wrong, because a later `DCH` shifts rio's over-erased
/// cells arbitrarily far left. What is left gated is a blank cell where our pen and the
/// witnesses' are *both* non-default and different, and every cell that holds a character.
/// **`R2x-04`'s own limit, and the answer to whether A14 subsumes this filter: it does not,
/// and the measurement says so rather than a reading of the mechanism.** The row asked that a
/// named filter a third lineage now decides properly should shrink or go. Asked of libghostty,
/// the two cells this row reduced to — `\e[4m\e[4M\e[7;20H\e[3P\e[1L\e[8;10H\e[3P`, row 7
/// columns 14-15 — come back **`Corroborated`**: libghostty reads them `default` with rio and
/// wezterm. Pinned in `the_corroboration_reader_tells_a_coincidence_from_a_three_way_agreement`.
///
/// **So the filter stays, and the reason is the instrument's limit rather than this row's
/// doubt.** A third lineage adjudicates the *answer*, never the *route*: the mechanism above —
/// `DL` under the pen meeting rio's over-erase — is still two unrelated routes to one reading,
/// and libghostty arriving at the same reading by a third route does not make it one. What the
/// adjudicator can settle is the negative (`WeAreNotAlone` ⇒ 2-2 ⇒ nobody is convicted); a
/// `Corroborated` verdict is a stronger majority and not a proof of shared mechanism. Deleting
/// this filter on the strength of A14 would therefore convict us on a coincidence with one more
/// witness in it — and would redden the featureless build besides, where A14 does not compile.
fn is_pen_on_a_blank_the_witnesses_cleared(text: &str, mine: Attrs, w: Attrs) -> bool {
    text.trim().is_empty() && w == Attrs::default() && mine != Attrs::default()
}

/// **The consensus rule, and the one thing it cannot do — `REMEDIATION` §1.9 / `R2x-04`.**
///
/// Everything below rests on "both witnesses agree and we differ ⇒ our bug". That inference
/// assumes the witnesses are *agreeing*; twice it has been measured that they can reach the
/// same six bits by unrelated routes (`R2x-04` here, `R2x-09` in
/// `the_seed_1014_conviction_is_two_divergences_arriving_at_one_answer`), and in both we held
/// the reading the majority of engines implement. The two exclusions below each narrow this
/// gate and each widen that blind spot, because a filtered divergence is one the next
/// coincidence can hide behind.
///
/// **What this sweep does about it: nothing, deliberately, and the adjudication is a separate
/// pass.** `attribute_agreement_is_corroborated_by_a_third_lineage` (A14) reads the same cells
/// with libghostty as a third lineage and separates a 3-1 from a 2-2. It is not folded in here
/// for two reasons: it is `#[cfg(feature = "ghostty")]` and this gate must stand in a build
/// without a Zig toolchain, and folding it in would move every count A1, A3, A4 and A8 have
/// recorded — the reason A6 gives for keeping the consensus rule itself unchanged.
///
/// **R5-03: this sweep now names six witnesses.** Wherever the two witnesses agree against us
/// it also reads qwertty and alacritty — `qw_attrs`/`ala_attrs`, the readers that row added —
/// and reports which side each takes. Reported and never folded, for exactly the two reasons
/// above; a conviction's failure message carries all six readings so a future red names the
/// full panel rather than three of it.
#[test]
fn attributes_agree_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut known = 0usize;
    let mut cancelled = 0usize;
    let mut one_sided = 0usize;
    // R5-03's lineage tallies over the against-us population, per engine: sided with the
    // witnesses / with us / with neither. Counters only — no count above moves on their account.
    // §1.9's caution applies to reading them: "with us" is agreement of *answers*, and on a
    // default-background blank our own answer can be the reader's silence rather than the
    // engine's (R4f-02's background control; A14 is where that split is made per cell).
    let (mut qw_with_witnesses, mut qw_with_us, mut qw_neither) = (0usize, 0usize, 0usize);
    let (mut ala_with_witnesses, mut ala_with_us, mut ala_neither) = (0usize, 0usize, 0usize);

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, &bytes);

        let wez = wez_attr_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);

        // R5-03: built lazily, once per seed that has an against-us cell — most seeds
        // never pay for it, and a seed that does pays one snapshot walk and one parse.
        let mut fifth_and_sixth: Option<(
            qwertty_term_vt::snapshot::Snapshot,
            alacritty_terminal::term::Term<alacritty_terminal::event::VoidListener>,
        )> = None;

        for row in 0..SWEEP_ROWS {
            for col in 0..SWEEP_COLS {
                let mine = our_attrs(&mine_term, col, row);
                let rio = rio_attrs(&rio_term, col as usize, row as usize);
                let wez = wez[row as usize][col as usize];

                if mine == rio && mine == wez {
                    continue;
                }
                if rio != wez {
                    one_sided += 1;
                    continue;
                }
                // Both witnesses agree against us — the population the filters and the
                // verdict share, and the one the fifth and sixth lineages now read.
                let (qw_snap, ala_term) = fifth_and_sixth.get_or_insert_with(|| {
                    (
                        qw_snapshot_of(&bytes, SWEEP_COLS, SWEEP_ROWS),
                        ala_term_of(&bytes, SWEEP_COLS, SWEEP_ROWS),
                    )
                });
                let qw = qw_snap
                    .all_rows
                    .get(qw_snap.active_start + usize::from(row))
                    .and_then(|r| r.cells.get(usize::from(col)))
                    .map_or_else(Attrs::default, |c| qw_attrs(&c.style));
                let ala = ala_attrs(
                    &ala_term.grid()[alacritty_terminal::index::Line(i32::from(row))]
                        [alacritty_terminal::index::Column(usize::from(col))],
                );
                for (reading, with_witnesses, with_us, neither) in [
                    (qw, &mut qw_with_witnesses, &mut qw_with_us, &mut qw_neither),
                    (
                        ala,
                        &mut ala_with_witnesses,
                        &mut ala_with_us,
                        &mut ala_neither,
                    ),
                ] {
                    if reading == rio {
                        *with_witnesses += 1;
                    } else if reading == mine {
                        *with_us += 1;
                    } else {
                        *neither += 1;
                    }
                }
                let text = ours(&mine_term, col, row);
                if is_known_blank_pen_divergence(&text, mine, rio) {
                    known += 1;
                    continue;
                }
                if is_pen_on_a_blank_the_witnesses_cleared(&text, mine, rio) {
                    cancelled += 1;
                    continue;
                }
                ours_against_both.push(format!(
                    "seed {seed} row {row} col {col} текст {:?}:\n  наш       {mine:?}\n  оба они   {rio:?}\n  qwertty   {qw:?}\n  alacritty {ala:?}",
                    ours(&mine_term, col, row)
                ));
            }
        }
    }

    eprintln!(
        "attrs over {} сидов: наших багов {}, известных {known}, пером на пустой ячейке, \
         которую эталоны очистили (R2x-04) {cancelled}, односторонних {one_sided}; \
         пятая и шестая линии по этим же ячейкам (R5-03) — qwertty с эталонами \
         {qw_with_witnesses} / с нами {qw_with_us} / сама по себе {qw_neither}, alacritty \
         {ala_with_witnesses} / {ala_with_us} / {ala_neither}",
        seed_count(),
        ours_against_both.len()
    );

    assert!(
        ours_against_both.is_empty(),
        "{} ячеек(и), где наши атрибуты расходятся с обоими эталонами при их согласии — по \
         правилу консенсуса это наш баг. Односторонних: {}.\n{}",
        ours_against_both.len(),
        one_sided,
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The positive control for the axis above. A sweep that reported zero divergences because
/// every reader always returned `Attrs::default()` would look exactly like a sweep that
/// found real agreement, and this whole file exists because that kind of vacuous pass is
/// what a comparison fails at silently.
#[test]
fn the_attribute_readers_actually_see_an_attribute() {
    let bytes = b"\x1b[1mB\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0m\x1b[9mS\x1b[0m\x1b[2mD\x1b[0m";
    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);

    let size = Size {
        cols: SWEEP_COLS as usize,
        rows: SWEEP_ROWS as usize,
    };
    let mut rio_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut rio_term, bytes);

    let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);

    // Column 0 bold, 1 italic, 2 underline, 3 strike, 4 dim — read back from all three.
    for (col, name) in [
        (0u16, "bold"),
        (1, "italic"),
        (2, "underline"),
        (3, "strike"),
        (4, "dim"),
    ] {
        let mine = our_attrs(&mine_term, col, 0);
        let rio = rio_attrs(&rio_term, col as usize, 0);
        let w = wez[0][col as usize];
        assert_ne!(
            mine,
            Attrs::default(),
            "our reader saw no {name} at col {col}"
        );
        assert_ne!(
            rio,
            Attrs::default(),
            "rio's reader saw no {name} at col {col}"
        );
        assert_ne!(
            w,
            Attrs::default(),
            "wezterm's reader saw no {name} at col {col}"
        );
        assert_eq!(mine, rio, "{name}: ours vs rio");
        assert_eq!(mine, w, "{name}: ours vs wezterm");
    }
}

/// Diagnostic probe for the attribute divergence, not a gate. Prints all three readings for
/// hand-built cases where the right answer is known by inspection, so a reader bug and an
/// engine difference can be told apart.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_attribute_readings() {
    let cases: &[(&str, &[u8])] = &[
        ("written italic then plain", b"\x1b[3mAB\x1b[0mCD"),
        ("underline then erase to end of line", b"\x1b[4m\x1b[K"),
        (
            "fill, then underline + EL from col 4",
            b"XXXXXXXXXX\x1b[1;5H\x1b[4m\x1b[K",
        ),
        ("italic, then newline onto a fresh row", b"\x1b[3mA\r\nB"),
        ("italic, then scroll a new row in", b"\x1b[3mA\x1b[8;1H\r\n"),
    ];

    for (name, bytes) in cases {
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(bytes, 0);

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, bytes);

        let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);

        println!("\n=== {name} ===");
        for row in 0..3u16 {
            for col in 0..6u16 {
                let mine = our_attrs(&mine_term, col, row);
                let rio = rio_attrs(&rio_term, col as usize, row as usize);
                let w = wez[row as usize][col as usize];
                if mine == rio && mine == w {
                    continue;
                }
                let flags = |a: Attrs| {
                    let mut s = String::new();
                    for (on, ch) in [
                        (a.bold, 'B'),
                        (a.dim, 'D'),
                        (a.italic, 'I'),
                        (a.underline, 'U'),
                        (a.strike, 'S'),
                        (a.hidden, 'H'),
                    ] {
                        s.push(if on { ch } else { '.' });
                    }
                    s
                };
                println!(
                    "  r{row} c{col} текст {:?}: наш {} | rio {} | wez {}",
                    ours(&mine_term, col, row),
                    flags(mine),
                    flags(rio),
                    flags(w)
                );
            }
        }
    }
}

/// Dumps one failing seed's grid in full — every cell, agreeing or not — so a
/// systematically wrong reader (which looks exactly like a disagreeing engine) can be told
/// apart from a real divergence.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_failing_seed_row() {
    let bytes = random_stream(0, 400);
    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(&bytes, 0);

    let size = Size {
        cols: SWEEP_COLS as usize,
        rows: SWEEP_ROWS as usize,
    };
    let mut rio_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut rio_term, &bytes);
    let wez = wez_attr_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);

    let flags = |a: Attrs| {
        let mut s = String::new();
        for (on, ch) in [
            (a.bold, 'B'),
            (a.dim, 'D'),
            (a.italic, 'I'),
            (a.underline, 'U'),
            (a.strike, 'S'),
            (a.hidden, 'H'),
        ] {
            s.push(if on { ch } else { '.' });
        }
        s
    };

    for row in 0..SWEEP_ROWS {
        println!("--- row {row} ---");
        for col in 0..6u16 {
            println!(
                "  c{col} {:?}: наш {} | rio {} | wez {}",
                ours(&mine_term, col, row),
                flags(our_attrs(&mine_term, col, row)),
                flags(rio_attrs(&rio_term, col as usize, row as usize)),
                flags(wez[row as usize][col as usize])
            );
        }
    }
}

// ----------------------------------------------------- A2: cursor position ---

/// Where each engine says the cursor is, as `(col, row)`, zero-based.
///
/// This is the axis `readline` stands on: it emits `CSI 6n` to find where a wrapped prompt
/// landed, and a wrong answer breaks line editing while the grid still looks perfectly
/// correct. `replies_to_queries_agree` already compares the CPR *reply* for one hand-built
/// case; this sweeps the underlying position across the whole corpus, and against both
/// witnesses rather than one.
fn our_cursor(term: &Term) -> (u16, u16) {
    term.cursor()
}

fn rio_cursor(term: &Crosswords<VoidListener>) -> (u16, u16) {
    let pos = term.grid.cursor.pos;
    (pos.col.0 as u16, pos.row.0 as u16)
}

fn wez_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let term = wez_term(bytes, cols, rows);
    let pos = term.cursor_pos();
    (pos.x as u16, pos.y as u16)
}

/// A2 under the consensus rule. Unlike the grid axes this is one reading per seed, not one
/// per cell, so the counts below are seeds rather than cells.
#[test]
fn cursor_position_agrees_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut one_sided = 0usize;

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, &bytes);

        let mine = our_cursor(&mine_term);
        let rio = rio_cursor(&rio_term);
        let wez = wez_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);

        if mine == rio && mine == wez {
            continue;
        }
        if rio != wez {
            one_sided += 1;
            continue;
        }
        ours_against_both.push(format!(
            "seed {seed}: наш {mine:?}, оба они {rio:?}  (col, row)"
        ));
    }

    eprintln!(
        "cursor over {} сидов: наших багов {}, односторонних {one_sided}",
        seed_count(),
        ours_against_both.len()
    );

    assert!(
        ours_against_both.is_empty(),
        "{} сид(ов), где курсор расходится с обоими эталонами при их согласии — по правилу \
         консенсуса это наш баг. Односторонних: {}.\n{}",
        ours_against_both.len(),
        one_sided,
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Positive control: a sweep reporting zero divergences because all three readers return a
/// constant would be indistinguishable from real agreement. Cursor addressing, a wrap, and
/// the deferred-wrap column — where the three could legitimately differ — read explicitly.
#[test]
fn the_cursor_readers_actually_follow_the_cursor() {
    let cases: &[(&str, &[u8], (u16, u16))] = &[
        ("home", b"\x1b[H", (0, 0)),
        ("absolute address", b"\x1b[3;5H", (4, 2)),
        ("after five characters", b"hello", (5, 0)),
        ("after a newline", b"hi\r\nx", (1, 1)),
    ];

    for (name, bytes, want) in cases {
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(bytes, 0);
        assert_eq!(our_cursor(&mine_term), *want, "{name}: our reader");

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, bytes);
        assert_eq!(rio_cursor(&rio_term), *want, "{name}: rio's reader");

        assert_eq!(
            wez_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
            *want,
            "{name}: wezterm's reader"
        );
    }
}

// --------------------------------------- A3: scrollback behind the viewport ---

/// The lines that have scrolled off the top, oldest first, one string per column.
///
/// Every axis above this one stops at the viewport: `our_cells`, `rio_cells`, `wez_cells`
/// and `wez_attr_grid` all walk `0..rows`. What scrolled off was compared by nothing at
/// all — and it is not a lesser part of the buffer. It is what a search reads, what a
/// selection taller than the window copies, and what the user scrolls back to. It is also
/// reached by a different code path than the live grid: a line is written on screen and
/// *moved* into history afterwards, so a divergence in the move itself is invisible to
/// every axis measured so far, however green they are.
///
/// One deliberate narrowing, stated so it is not mistaken for coverage. Combining marks are
/// not folded in here the way `ours` folds them: `LineRef` hands a history line back one
/// `char` per column (`write_chars`), which is the shape that keeps a column number
/// meaningful against the witnesses. Its sibling `write_text` does carry marks, but drops
/// continuation columns and trims, so its offsets are text offsets rather than columns. The
/// sweep generator emits no combining marks by construction, so nothing this corpus produces
/// goes unseen; a corpus that does emit them needs a per-cell reader on `LineRef` before
/// this axis can say anything about marks in history.
fn our_history(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    our_history_of(&term, cols)
}

/// The reading half, split from the feeding half so a test can read an engine it has already
/// resized — a rewrap is the one thing that cannot be expressed as "feed these bytes".
fn our_history_of(term: &Term, cols: u16) -> Vec<Vec<String>> {
    // `line_range` spans history *and* the live screen; the live rows are the last `rows`
    // of it, so history ends where they begin.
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

fn rio_history(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
    let mut term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    rio_history_of(&term, cols)
}

fn rio_history_of(term: &Crosswords<VoidListener>, cols: u16) -> Vec<Vec<String>> {
    // `Line(-1)` is the line directly above the viewport and `Line(-history_size)` the
    // oldest, so counting down from the far end yields oldest-first — the order the other
    // two readers produce. `history_size` comes off the `Dimensions` trait: rio's own
    // `total_lines() - screen_lines()`, not a count this file keeps for itself.
    let history = term.grid.history_size();
    (1..=history)
        .rev()
        .map(|back| {
            let row = -(back as i32);
            (0..cols)
                .map(|col| theirs(term, col as usize, row))
                .collect()
        })
        .collect()
}

fn wez_history(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let mut term = wez_term(bytes, cols, rows);
    wez_history_of(&mut term, cols)
}

fn wez_history_of(term: &mut Terminal, cols: u16) -> Vec<Vec<String>> {
    let screen = term.screen_mut();

    // wezterm keeps history and screen in one deque with the visible rows at the end, and
    // `get_cell` — what every other wezterm reader here uses — cannot reach past the
    // viewport at all: `phys_row` clamps a negative row to zero, so asking for "one line
    // above the top" silently answers with the top line itself. History is read by physical
    // index instead, `0` being the oldest line still held.
    let count = screen
        .scrollback_rows()
        .saturating_sub(screen.physical_rows);
    let mut out = Vec::with_capacity(count);
    for phys in 0..count {
        let line = screen.line_mut(phys);
        out.push(
            (0..cols)
                .map(|col| match line.get_cell(col as usize) {
                    // A cell wezterm never wrote reads back as the empty string; the other
                    // two spell that blank as a space, as `wez_cells` also normalises.
                    Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                    _ => " ".to_string(),
                })
                .collect(),
        );
    }
    out
}

/// Rows of per-column strings as one trimmed line each — for eyeballing a failure and for
/// the control below, never for the comparison itself, which stays per column.
fn rows_as_text(rows: &[Vec<String>]) -> Vec<String> {
    rows.iter()
        .map(|row| row.concat().trim_end().to_string())
        .collect()
}

/// A3 under the consensus rule, over the same corpus and the same grid as every axis before
/// it. Two things are measured, not one: what the shared lines say, and how many lines each
/// engine has.
#[test]
fn scrollback_agrees_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut depth_ours_against_both = Vec::new();
    let mut known = 0usize;
    let mut one_sided = 0usize;
    let mut depth_one_sided = 0usize;
    let mut lines_compared = 0usize;
    let mut seeds_blind = 0usize;
    let mut full_width_agreeing = 0usize;

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        let mine = our_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_history(&bytes, SWEEP_COLS, SWEEP_ROWS);

        // Depth is an axis of its own, and the one a per-line comparison cannot see: three
        // engines can agree on every line they share and still disagree about how many
        // lines the same stream produced.
        if mine.len() != rio.len() || mine.len() != wez.len() {
            if rio.len() != wez.len() {
                depth_one_sided += 1;
            } else {
                depth_ours_against_both.push(format!(
                    "seed {seed}: у нас {} строк(и) истории, у обоих них {}",
                    mine.len(),
                    rio.len()
                ));
            }
        }

        // Bottom-aligned. The newest history line sits directly above the viewport in all
        // three, and that is the only end that lines up without first assuming the depths
        // match; aligning from the top would report a one-line offset as a content
        // divergence on every line at once.
        //
        // **`R2x-05`: bottom alignment is not enough, and until this it was all there was.**
        // A wide character at the last column shifts wezterm's buffer by a row, and then even
        // the *newest* history line is not the same line in the two engines — the shared tail
        // is a tail of different sequences. The depth reading directly above already knows
        // this; the content comparison simply did not consult it. A witness at a different
        // depth is `Blind` on this axis for this seed, and with fewer than two readable
        // witnesses the consensus rule declines rather than comparing across the offset.
        if aligned(mine.len(), rio.len()) == Aligned::Blind
            || aligned(mine.len(), wez.len()) == Aligned::Blind
        {
            seeds_blind += 1;
            continue;
        }
        let depth = mine.len().min(rio.len()).min(wez.len());
        for back in 1..=depth {
            let mine = &mine[mine.len() - back];
            let rio = &rio[rio.len() - back];
            let wez = &wez[wez.len() - back];
            lines_compared += 1;

            if mine == rio && mine == wez {
                // A line whose last column holds a character, kept by all three. Counted
                // because the known signature below cannot be trusted without it: our
                // history trims a line's blank tail on the way in (`HistoryLine`), so a
                // trim that ate a real trailing character would produce *exactly* the same
                // shape as the deferred-wrap `CSI K` divergence — ours blank in the last
                // column, the witnesses not. The two are told apart by whether full-width
                // lines survive at all, which is what this counts.
                if mine[SWEEP_COLS as usize - 1] != " " {
                    full_width_agreeing += 1;
                }
                continue;
            }
            if rio != wez {
                one_sided += 1;
                continue;
            }
            // The same deferred-wrap `CSI K` signature the visible grid carries: a line
            // erased at the last column does not stop being that line once it scrolls off.
            if is_known_pending_wrap_el_row(mine, rio) {
                known += 1;
                continue;
            }
            ours_against_both.push(format!(
                "seed {seed}, {back}-я строка от низа истории:\n  наш       {:?}\n  оба они   {:?}",
                mine.concat().trim_end(),
                rio.concat().trim_end()
            ));
        }
    }

    // `lines_compared` is printed for the same reason `one_sided` is: a sweep that compared
    // nothing looks exactly like a sweep that found agreement. Visible under `--nocapture`.
    eprintln!(
        "scrollback over {} сидов: строк истории сравнено {lines_compared}, наших багов {}, \
         известных {known}, односторонних {one_sided}, полноширинных совпавших \
         {full_width_agreeing}, сидов пропущено по слепоте свидетеля (R2x-05) {seeds_blind}; \
         глубина: наших багов {}, односторонних {depth_one_sided}",
        seed_count(),
        ours_against_both.len(),
        depth_ours_against_both.len()
    );

    // Not decoration: this is the discriminator for the exclusion above. If the known
    // signature were standing in for a general loss of the last column on the way into
    // history, no full-width line would ever survive and this would read zero.
    assert!(
        full_width_agreeing > 0,
        "ни одной полноширинной строки истории, совпавшей у всех трёх: тогда исключение по \
         известной сигнатуре нечем отличить от общей потери последней колонки при уходе \
         строки в историю"
    );

    assert!(
        depth_ours_against_both.is_empty(),
        "{} сид(ов), где история у нас другой глубины, чем у обоих эталонов при их согласии \
         — по правилу консенсуса это наш баг. Односторонних по глубине: {}.\n{}",
        depth_ours_against_both.len(),
        depth_one_sided,
        depth_ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        ours_against_both.is_empty(),
        "{} строк(и) истории, где мы расходимся с обоими эталонами при их согласии, и это не \
         известная сигнатура — по правилу консенсуса это наш баг. Известных: {}. \
         Односторонних: {}. Сравнено строк: {}.\n{}",
        ours_against_both.len(),
        known,
        one_sided,
        lines_compared,
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The positive control this axis cannot go without. Three readers that quietly return
/// nothing produce a sweep with zero divergences and zero lines compared, and only the
/// second number gives that away — so here is a case where the right answer is countable by
/// hand: twelve numbered lines into an eight-row screen. Eleven linefeeds, the first seven
/// of which only walk the cursor down to the last row, so four lines scroll off. History
/// must be exactly `L00..L03` and the screen exactly `L04..L11`, in all three engines.
///
/// The screen half is asserted too, not just history: it is what proves the two halves meet
/// without a gap or an overlap. A reader off by one line would still produce twelve lines
/// in total.
#[test]
fn the_scrollback_readers_actually_reach_past_the_viewport() {
    let mut bytes = Vec::new();
    for i in 0..12u32 {
        if i > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(format!("L{i:02}").as_bytes());
    }

    let want_history: Vec<String> = (0..4).map(|i| format!("L{i:02}")).collect();
    let want_screen: Vec<String> = (4..12).map(|i| format!("L{i:02}")).collect();

    let readings = [
        (
            "наш",
            our_history(&bytes, SWEEP_COLS, SWEEP_ROWS),
            our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS),
        ),
        (
            "rio",
            rio_history(&bytes, SWEEP_COLS, SWEEP_ROWS),
            rio_cells(&bytes, SWEEP_COLS, SWEEP_ROWS),
        ),
        (
            "wezterm",
            wez_history(&bytes, SWEEP_COLS, SWEEP_ROWS),
            wez_cells(&bytes, SWEEP_COLS, SWEEP_ROWS),
        ),
    ];

    for (name, history, screen) in &readings {
        assert_eq!(rows_as_text(history), want_history, "{name}: история");
        assert_eq!(rows_as_text(screen), want_screen, "{name}: экран");
    }
}

/// The second control, and the one the sweep's own bookkeeping leans on. Our history trims
/// a line's blank tail on the way in (`HistoryLine`: "10 000 lines at 200 columns would be
/// 40 MB of mostly spaces"), and `write_chars` pads the trimmed tail back with blanks — so a
/// trim that ate a *real* trailing character would be indistinguishable from the known
/// deferred-wrap `CSI K` divergence, which the sweep excludes by exactly that shape.
///
/// Here the shape is produced deliberately, without any `CSI K` involved: fill all twenty
/// columns, then scroll the line off with eight linefeeds. All three engines must show the
/// full twenty characters in history, last column included.
#[test]
fn a_full_width_line_keeps_its_last_column_in_history() {
    let filled = "абвгд".repeat(4);
    assert_eq!(
        filled.chars().count(),
        SWEEP_COLS as usize,
        "the case must fill the line exactly"
    );
    let mut bytes = filled.clone().into_bytes();
    bytes.extend(std::iter::repeat_n(b"\r\n", SWEEP_ROWS as usize).flatten());

    let want = vec![filled];
    for (name, history) in [
        ("наш", our_history(&bytes, SWEEP_COLS, SWEEP_ROWS)),
        ("rio", rio_history(&bytes, SWEEP_COLS, SWEEP_ROWS)),
        ("wezterm", wez_history(&bytes, SWEEP_COLS, SWEEP_ROWS)),
    ] {
        assert_eq!(
            rows_as_text(&history),
            want,
            "{name}: полноширинная строка в истории"
        );
    }
}

/// Diagnostic probe for the axis above, not a gate. Prints depth and the bottom of history
/// from all three engines side by side, agreeing lines included — the discipline the
/// hardening plan spells out after A1: dump the whole thing before calling anything a bug,
/// because "we lose the line" and "the witnesses keep a line we never had" look identical in
/// a diff of mismatches alone.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_history_readings() {
    for seed in 0..4 {
        let bytes = random_stream(seed, 400);
        let mine = our_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "seed {seed}: глубина наш {} | rio {} | wez {}",
            mine.len(),
            rio.len(),
            wez.len()
        );

        let mine = rows_as_text(&mine);
        let rio = rows_as_text(&rio);
        let wez = rows_as_text(&wez);
        let depth = mine.len().min(rio.len()).min(wez.len());
        for back in (1..=depth.min(6)).rev() {
            println!("  -{back:<3} наш {:?}", mine[mine.len() - back]);
            println!("       rio {:?}", rio[rio.len() - back]);
            println!("       wez {:?}", wez[wez.len() - back]);
        }
    }
}

// ----------------------------------------------- A4: the per-row wrap flag ---

/// Whether each line continues onto the next one — history first, oldest line of it first,
/// then the live rows. One `bool` per line, in the order the buffer holds them.
///
/// The axis reflow stands on, and one that no amount of agreement about *content* can
/// stand in for: two engines can hold identical characters and still disagree about where a
/// logical line begins. Get it wrong and a resize rewraps the wrong lines together, a copy
/// puts a newline in the middle of a sentence or joins two lines the program meant to keep
/// apart, and a search for a phrase that straddles a wrap finds nothing. `mt-core` pays 80 KB
/// over a full 10 000-line scrollback to store the answer (`HistoryLine::wrapped`), which is
/// worth checking against someone.
///
/// The three spell it in three places: ours is a flag on the line
/// (`LineRef::wrapped`), rio's is `WRAPLINE` on the row's **last cell** — deliberately kept
/// there so it survives a clear-to-end-of-line (`square.rs`) — and wezterm's is the `wrapped`
/// attribute of the last cell the line actually holds (`Line::last_cell_was_wrapped`).
fn our_wraps(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    term.line_range()
        .map(|number| {
            term.absolute_line(number)
                .expect("absolute_line answers over exactly the domain line_range names")
                .wrapped()
        })
        .collect()
}

fn rio_wraps(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
    let mut term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);

    let history = term.grid.history_size() as i32;
    (-history..i32::from(rows))
        .map(|row| term.grid[Line(row)][Column(cols as usize - 1)].wrapline())
        .collect()
}

fn wez_wraps(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    let mut term = wez_term(bytes, cols, rows);
    let screen = term.screen_mut();
    // The deque is history followed by the visible rows, so its physical order is already
    // the order the other two are read in.
    (0..screen.scrollback_rows())
        .map(|phys| screen.line_mut(phys).last_cell_was_wrapped())
        .collect()
}

/// The characterised A4 signature, hand-built rather than quoted from a seed: a wrapped row
/// whose **last column is overwritten**, its continuation left untouched. We keep the flag,
/// both witnesses drop it — and that follows from where each engine keeps the answer rather
/// than from any decision about what a logical line is. Theirs rides on the last cell
/// (`WRAPLINE` in rio, the `wrapped` attribute in wezterm), so writing that cell replaces the
/// flag with the pen's; ours is a bit on the row (`Screen::wrapped`), cleared where content
/// is erased through the last column (`erase_cells_inner`) and nowhere else.
///
/// Neither reading is a defect. By our own definition — "this line's logical line continues
/// on the next one" — the continuation is still sitting there, unerased, so `true` is the
/// consistent answer; by theirs the claim belonged to a cell that no longer exists. The
/// asymmetry it creates is what the sweep leans on: a cell-borne flag can only be *lost*
/// relative to a row-borne one, never gained.
#[test]
fn overwriting_the_last_column_of_a_wrapped_row_is_a_known_divergence() {
    // 21 characters into 20 columns: row 0 wraps, row 1 holds the 21st. Then a single
    // character is written over row 0's last column, and nothing else is touched.
    let bytes = format!("{}\x1b[1;20HZ", "a".repeat(SWEEP_COLS as usize + 1)).into_bytes();

    let mine = our_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);

    // The continuation is still there — without it this would be a different case.
    assert_eq!(
        rows_as_text(&our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS))[1],
        "a"
    );
    assert!(
        mine[0],
        "our flag should survive an overwrite of the row's last column"
    );
    assert!(
        !rio[0],
        "rio's flag rides on that cell and should have gone with it"
    );
    assert!(
        !wez[0],
        "wezterm's flag rides on that cell and should have gone with it"
    );
}

/// A4 under the consensus rule. Bottom-aligned like A3, and for the same reason: the last
/// live row is the one end that lines up in all three without first assuming the buffers are
/// the same depth.
///
/// The gate is **directional**, and that is the whole content of the test. Where both
/// witnesses hold the flag and we alone dropped it, we have lost a fact about the line that
/// two other engines kept — that direction is the gate, and it is what caught the line-feed
/// defect above. The other direction is the characterised signature pinned by
/// `overwriting_the_last_column_of_a_wrapped_row_is_a_known_divergence`: a flag kept on the
/// last cell cannot survive that cell being rewritten, and a flag kept on the row can.
///
/// The exclusion names the mechanism, not just the direction. Being rewritten means the last
/// column now holds a character, so a row we call wrapped whose last column is **blank** is
/// excused by nothing and still fails — which is exactly `erase_cells_inner`'s own rule ("a
/// row whose final cell is blank has no continuation") and exactly what a regression there
/// would look like. Note for a future corpus: this generator never writes a literal space, so
/// a corpus that does will need this signature revisited — an overwrite *with* a blank would
/// clear the witnesses' flag while landing on the blank side of this check.
///
/// **R1c: that note came true, and paying it costs one direction of this gate.** The editing
/// arm added to `random_ops` vacates columns without writing anything into them, so `ICH`,
/// `IL` and `DL` now push a wrapped row's last column off the end and leave a blank there.
/// Both witnesses keep the flag on that cell and lose it with the cell; ours is a bit on the
/// row and survives — the *same* mechanism the signature above names, in its blank spelling.
/// Minimal case, reduced op-wise from seed 50: the first two characters land on columns 18–19
/// of row 0 and the remaining three wrap onto row 1, then `ICH 4` at column 4 pushes both
/// off the row, and row 0 reads `wrapped = true` with an all-blank last column.
///
/// mt-core was **internally inconsistent** here, which is why it was filed as ours rather
/// than accepted: `erase_cells_inner` cleared `wrapped` when an erase reached through the last
/// column, and `insert_cells`/the scrolls did not, though both leave the same blank. Filed as
/// **R2x-02** and **closed by session R3c**, which stopped maintaining the flag by a premise
/// at each site. `Screen` stores the continuation as `wrap_col` — the column that carries it,
/// `NO_WRAP` when the logical line ends with the row — and `Screen::shift_wrap` moves it with
/// the cells it is a fact about (`R2x-06`); `Screen::is_wrapped` is the read-back.
///
/// **So the `blank_tail` bucket is gone** — twice now, R3c's fix and then `R3e-02`'s reversal
/// of R4b-03 — and with it the direction the exclusion cost: an `erase_cells_inner` regression
/// that stopped clearing the flag reddens this test again, rather than landing in a bucket. The two hand-built tests that carried that direction
/// meanwhile — `an_erase_through_the_last_column_still_clears_our_wrap_flag` for `EL` and `ED`,
/// `a_recycled_row_does_not_inherit_a_wrap_flag` for both scroll paths — stay: they are
/// hand-built cases no bucketing can dilute, and closing R2x-02 removed the need for the
/// bucket, not for them.
///
/// The *overwrite* signature above is untouched and still excluded: writing a character into
/// the last column replaces the witnesses' flag with the pen's while ours, being a fact about
/// the line, stands. `we_hold_it_alone` counts those.
#[test]
fn the_wrap_flag_agrees_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut we_hold_it_alone = 0usize;
    // The same divergence with a blanked tail rather than a written one — `R4b-03`. Counted
    // apart from `we_hold_it_alone` so the log still tells the two spellings apart.
    let mut one_sided = 0usize;
    let mut seeds_blind = 0usize;
    let mut lines_compared = 0usize;
    let mut wrapped_seen = 0usize;

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        let mine = our_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);

        // Our own buffer as text in the same order and length `our_wraps` walks it, so the
        // exclusion below can ask what a line's last column actually holds.
        let mut text = our_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
        text.extend(our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS));
        assert_eq!(
            mine.len(),
            text.len(),
            "seed {seed}: флаги и текст разошлись по длине"
        );

        // **`R2x-05`, the same reading as the scrollback axis above.** This comparison is
        // bottom-aligned over history *and* the live rows, so a witness whose buffer is a
        // different depth has every row offset against ours and is `Blind` here for this
        // seed rather than disagreeing.
        if aligned(mine.len(), rio.len()) == Aligned::Blind
            || aligned(mine.len(), wez.len()) == Aligned::Blind
        {
            seeds_blind += 1;
            continue;
        }
        let depth = mine.len().min(rio.len()).min(wez.len());
        for back in 1..=depth {
            // **A wide pair's continuation column counts as written**, and the sweep has to say
            // so itself: `our_cells` renders that column as a space, so a wrapped row whose last
            // two columns hold one CJK character looked blank-tailed here while the last column
            // was in fact written — by the *lead* beside it. That put a plain instance of the
            // accepted overwrite divergence below (`overwriting_the_last_column_…`) into the
            // conviction list instead of into `we_hold_it_alone`. Seed 14 was the case:
            // a mixed Cyrillic/CJK sample row, ours holding the flag, both witnesses having lost it to
            // the write.
            let line = &text[text.len() - back];
            let last = SWEEP_COLS as usize - 1;
            let last_column_written = line[last] != " "
                || line[last - 1]
                    .chars()
                    .next()
                    .is_some_and(|c| mt_core::char_width(c) == 2);
            let mine = mine[mine.len() - back];
            let rio = rio[rio.len() - back];
            let wez = wez[wez.len() - back];
            lines_compared += 1;
            if mine {
                wrapped_seen += 1;
            }

            if mine == rio && mine == wez {
                continue;
            }
            if rio != wez {
                one_sided += 1;
                continue;
            }
            if mine && !rio && last_column_written {
                we_hold_it_alone += 1;
                continue;
            }
            // **The blank spelling of the same divergence — `R4b-03`'s bucket, removed again by
            // `R3e-02`.** It existed for R2x-02, was deleted when R3c fixed it, came back when
            // R3e made a partial erase preserve the flag, and goes now that the owner has put
            // the erase path back to dropping it: with the erase axis unanimous there is
            // nothing left for it to hold, and it was measured at **16 rows of 1078 over 64
            // seeds** while it stood.
            //
            // **Removing it is the point, not tidying (REMEDIATION §1.9): the vacated-tail
            // direction comes back to the gate.** While the bucket stood, a `shift_wrap`
            // regression that left the flag on a row whose last column an `ICH`/`DL` had pushed
            // away landed in it instead of convicting. It convicts again. The hand-built guards
            // that carried that class meanwhile stay —
            // `inserting_cells_pushes_the_flag_off_the_edge` and `deleting_cells_clears_the_flag`
            // in `screen.rs`'s `wrap_flag_tests`, and `a_recycled_row_does_not_inherit_a_wrap_flag`
            // below for the two scroll paths — because no bucketing can dilute them and their
            // removal is not what this row bought.
            ours_against_both.push(format!(
                "seed {seed}, {back}-я строка от низа буфера: наш {mine}, оба они {rio}"
            ));
        }
    }

    // `wrapped_seen` is the plausibility number here: a corpus where nothing ever wrapped
    // would agree on every line while measuring nothing at all.
    eprintln!(
        "wrap flag over {} сидов: строк сравнено {lines_compared}, из них перенесённых у нас \
         {wrapped_seen}, наших багов {}, известных (держим мы одни, последняя колонка \
         перезаписана) {we_hold_it_alone}, односторонних {one_sided}, сидов пропущено по слепоте \
         свидетеля (R2x-05) {seeds_blind}",
        seed_count(),
        ours_against_both.len()
    );

    assert!(
        ours_against_both.is_empty(),
        "{} строк(и), где оба эталона держат флаг переноса, а мы его потеряли — по правилу \
         консенсуса это наш баг. Известных (держим мы одни): {}. Односторонних: {}. \
         Сравнено строк: {}.\n{}",
        ours_against_both.len(),
        we_hold_it_alone,
        one_sided,
        lines_compared,
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The direction R2x-02's exclusion gives up, pinned on a hand-built case the sweep cannot
/// dilute. `erase_cells_inner` in `screen.rs` states the rule — a row whose final cell is
/// blank has no continuation, and `EL`, `ED` and both scrolls' blanking all arrive there — and
/// R2x-02 was that rule being false for the editing primitives, which reached the same blank by
/// another route. Until it is fixed, the sweep can no longer tell an `erase_cells_inner`
/// regression from R2x-02's blank tails; this can, because it erases and nothing else does.
///
/// **All the erasing paths that rule names, not one of them.** `EL`, `ED` and both scrolls'
/// blanking arrive at the same place, so a test covering only `EL` would leave two thirds of
/// the rule inside the R2x-02 bucket and guarded by nothing. `EL` and `ED` are both here; **the
/// two scroll paths are guarded by `a_recycled_row_does_not_inherit_a_wrap_flag`** above, which
/// drives them through `ESC M` and `CSI L` and asserts the recycled row is not wrapped. Between
/// the two tests every route to `set_wrapped(row, false)` has a witness that the sweep's
/// bucketing cannot dilute.
///
/// Both readings, per METHOD §6: the same row reads `true` one op earlier.
///
/// **Untouched by `R4b-03`, and the reason is the size of that change.** Both tails below cover
/// the whole row, and a row erased in its entirety stops being the line it was — every engine
/// ends the line there and so do we. What D-10's direction changed is the *partial* erase, an
/// `ECH` over the continuation column alone, which `semantics.rs`'s F12 measures against the
/// other lineages and `screen.rs`'s
/// `erasing_only_the_continuation_column_keeps_the_flag_as_a_print_does` pins here.
#[test]
fn an_erase_through_the_last_column_still_clears_our_wrap_flag() {
    let wrapped = "a".repeat(SWEEP_COLS as usize + 1);
    let before = our_wraps(wrapped.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert!(
        before[0],
        "the fixture must wrap, or the erases below witness nothing"
    );

    for (name, tail) in [("EL", "\x1b[1;1H\x1b[K"), ("ED", "\x1b[1;1H\x1b[J")] {
        let erased = format!("{wrapped}{tail}");
        let after = our_wraps(erased.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
        assert!(
            !after[0],
            "{name} through the last column must clear the row's wrap bit"
        );
    }
}

/// Positive control. A reader stuck on `false` — the easy failure, since most lines do not
/// wrap — would agree with the other two everywhere and witness nothing; a reader stuck on
/// `true` would do the same on a corpus of long lines. Both are ruled out here: a line long
/// enough to wrap must read `true` and its continuation `false`, and two short lines ended
/// by the program must read `false` on both.
#[test]
fn the_wrap_readers_actually_see_a_wrap() {
    let long = "a".repeat(SWEEP_COLS as usize + 5);
    let cases: &[(&str, &[u8], &[bool])] = &[
        ("перенос и его продолжение", long.as_bytes(), &[true, false]),
        (
            "две строки, законченные программой",
            b"abc\r\ndef",
            &[false, false],
        ),
    ];

    for (name, bytes, want) in cases {
        for (engine, flags) in [
            ("наш", our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)),
            ("rio", rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)),
            ("wezterm", wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)),
        ] {
            // Nothing has scrolled in these cases, so the buffer is the live screen alone
            // and the rows the case speaks about are its first ones.
            assert_eq!(&flags[..want.len()], *want, "{name}: {engine}");
        }
    }
}

/// Diagnostic probe for the wrap flag, not a gate. Hand-built sequences where the right
/// answer is arguable rather than obvious — which is the point: the sweep says we disagree,
/// and these separate "we never set the flag" from "we clear it where they keep it".
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_wrap_flag_readings() {
    let a20 = "a".repeat(20);
    let a25 = "a".repeat(25);
    let cases: &[(&str, Vec<u8>)] = &[
        ("перенос 25 символов", a25.clone().into_bytes()),
        ("ровно 20, отложенный перенос", a20.clone().into_bytes()),
        ("ровно 20 и CRLF", format!("{a20}\r\n").into_bytes()),
        (
            "перенос, затем EL в начале строки 0",
            format!("{a25}\x1b[1;1H\x1b[K").into_bytes(),
        ),
        (
            "перенос, затем EL в середине строки 0",
            format!("{a25}\x1b[1;5H\x1b[K").into_bytes(),
        ),
        (
            "перенос, затем EL на строке 1",
            format!("{a25}\x1b[2;1H\x1b[K").into_bytes(),
        ),
        ("20 символов, затем EL", format!("{a20}\x1b[K").into_bytes()),
        (
            "перенос, затем ED снизу",
            format!("{a25}\x1b[2;1H\x1b[J").into_bytes(),
        ),
        (
            "перенос, затем перезапись начала",
            format!("{a25}\x1b[1;1Hbbb").into_bytes(),
        ),
        (
            "перенос, затем прокрутка вниз",
            format!("{a25}\x1b[8;1H\r\n\r\n").into_bytes(),
        ),
        (
            "перенос, CUP на неё и CRLF",
            format!("{a25}\x1b[1;1H\r\n").into_bytes(),
        ),
        (
            "перенос, CUP на неё и CR",
            format!("{a25}\x1b[1;1H\r").into_bytes(),
        ),
        (
            "перенос, CUP на неё и LF",
            format!("{a25}\x1b[1;1H\n").into_bytes(),
        ),
        (
            "перенос, CUP в её середину и LF",
            format!("{a25}\x1b[1;7H\n").into_bytes(),
        ),
        (
            "перенос, LF со второй строки",
            format!("{a25}\n").into_bytes(),
        ),
    ];

    for (name, bytes) in cases {
        let mine = our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
        let take = |v: &[bool]| {
            v.iter()
                .take(3)
                .map(|b| if *b { 'W' } else { '.' })
                .collect::<String>()
        };
        println!(
            "{name:38} наш {} | rio {} | wez {}   (первые 3 строки буфера, W = перенос)",
            take(&mine),
            take(&rio),
            take(&wez)
        );
    }
}

/// The first line, counting from the bottom of the buffer, where our wrap flag differs from
/// both witnesses while they agree — the consensus rule's own question, as a function so a
/// minimizer can ask it.
fn wrap_divergence(bytes: &[u8]) -> Option<usize> {
    let mine = our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_wraps(bytes, SWEEP_COLS, SWEEP_ROWS);
    let depth = mine.len().min(rio.len()).min(wez.len());
    (1..=depth).find(|back| {
        let (m, r, w) = (
            mine[mine.len() - back],
            rio[rio.len() - back],
            wez[wez.len() - back],
        );
        m != r && r == w
    })
}

/// Minimizes a failing seed down to the shortest op sequence that still diverges, then dumps
/// the buffer around it with all three readings. Kept because the answer it produced is a
/// characterisation, and the next axis will need the same tool.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_minimal_wrap_divergence() {
    // The first seed that still diverges, so the probe stays useful after a fix moves the
    // finding somewhere else instead of pointing at a seed that has since gone quiet.
    let seed = (0..seed_count())
        .find(|&seed| wrap_divergence(&random_stream(seed, 400)).is_some())
        .expect("no seed diverges on the wrap flag; nothing to minimize");
    let full = random_ops(seed, 400);

    // Shortest prefix that still diverges: prefixes are nested, so this is a plain scan.
    let prefix = (1..=full.len())
        .find(|&n| wrap_divergence(&full[..n].concat()).is_some())
        .expect("seed 0 diverges at 400 ops, so some prefix must be the first");
    let mut ops: Vec<Vec<u8>> = full[..prefix].to_vec();
    println!("сид {seed}: первое расхождение на префиксе в {prefix} операций");

    // Greedy ddmin at op granularity: drop an op, keep the drop if it still diverges.
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < ops.len() {
            let mut candidate = ops.clone();
            candidate.remove(i);
            if wrap_divergence(&candidate.concat()).is_some() {
                ops = candidate;
                changed = true;
            } else {
                i += 1;
            }
        }
    }

    let bytes = ops.concat();
    println!(
        "минимум: {} операций, {} байт: {:?}",
        ops.len(),
        bytes.len(),
        String::from_utf8_lossy(&bytes)
    );

    let mine = our_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let rio = rio_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let wez = wez_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let text = our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let history = our_history(&bytes, SWEEP_COLS, SWEEP_ROWS);
    let all_text: Vec<String> = rows_as_text(&history)
        .into_iter()
        .chain(rows_as_text(&text))
        .collect();

    println!("буфер целиком (перенос: наш / rio / wez):");
    for i in 0..mine.len() {
        let flag = |b: bool| if b { 'W' } else { '.' };
        println!(
            "  {i:>3} {} {} {}  {:?}",
            flag(mine[i]),
            flag(rio[i]),
            flag(wez[i]),
            all_text.get(i).map_or("", String::as_str)
        );
    }
}

/// The regression guard the A4 fix needs, and the one the corpus cannot give it.
///
/// Removing the line feed's unconditional `set_wrapped(row, false)` left exactly one rule
/// for clearing the flag: erasing through the last column. Every path that *recycles* a row
/// has to reach that rule, or a fresh blank row inherits a wrap it never earned. `scroll_up`
/// does (its blanked rows go through `erase_cells_inner`), and so does `scroll_down` — which
/// is the one `ESC M` (reverse index) and `CSI L` (insert line) use. Neither appears in the
/// sweep generator, so no number in this file would notice if that stopped being true.
///
/// Both cases wrap a line first, then push a blank row into the place a wrapped row held.
#[test]
fn a_recycled_row_does_not_inherit_a_wrap_flag() {
    let wrapped_then = |tail: &str| {
        // 21 characters wrap row 0 into row 1; the cursor then goes home and `tail` inserts
        // a blank row at the top, so the wrapped content moves down and row 0 is new.
        format!("{}\x1b[1;1H{tail}", "a".repeat(SWEEP_COLS as usize + 1)).into_bytes()
    };
    for (name, bytes) in [
        ("reverse index", wrapped_then("\x1bM")),
        ("insert line", wrapped_then("\x1b[L")),
    ] {
        let mine = our_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_wraps(&bytes, SWEEP_COLS, SWEEP_ROWS);
        assert!(
            !mine[0],
            "{name}: свежая пустая строка унаследовала флаг переноса"
        );
        assert_eq!(mine[0], rio[0], "{name}: наш флаг против rio");
        assert_eq!(mine[0], wez[0], "{name}: наш флаг против wezterm");
        // And the row that really did wrap kept its flag through the shift.
        assert!(
            mine[1],
            "{name}: перенесённая строка потеряла флаг при сдвиге вниз"
        );
        assert_eq!(
            mine[1], rio[1],
            "{name}: сдвинутая строка, наш флаг против rio"
        );
        assert_eq!(
            mine[1], wez[1],
            "{name}: сдвинутая строка, наш флаг против wezterm"
        );
    }
}

/// The flag is only worth comparing because of what it does, and this is that: the exact
/// input that exposed the A4 defect, rewrapped narrower in all three engines.
///
/// `reflow_after_resize_agrees` cannot stand in for it. Its lines are written as text
/// followed by CRLF, so every line feed lands on the row the writer had just filled — never
/// on an older wrapped row, which is the only case the fix changed. This case is the
/// minimized 19-op sequence from `probe_minimal_wrap_divergence`, where a line feed is aimed
/// at a row two above the cursor's own.
///
/// **What this establishes, and what it does not.** Measured (`probe_rewrap_dump`): after
/// the narrowing our buffer is 8 rows ending in the five-character Cyrillic sample, wezterm's
/// is the same 8, and rio's
/// is 9 — it carries an extra trailing blank row. The witnesses disagree *with each other*
/// about this rewrap, so every line where they do falls into the one-sided branch and the
/// consensus rule rules nothing here. This test therefore reports agreement where the two
/// agree, and no more. The guard that actually holds the fix's consequence is
/// `a_line_feed_does_not_split_a_wrapped_line_at_the_next_rewrap` in `term.rs`, which asserts
/// our own rewrap outright and was checked by putting the defect back.
#[test]
fn the_rewrap_of_the_wrap_flag_case_agrees() {
    let bytes =
        "\x1b[2;20H\r\n\r\n\r\nабвгдабвгдабвгдабвгдjygабвгдvwbабвгдабвгд\x1b[6;1H\r\n".as_bytes();
    const NARROW: u16 = 12;

    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);
    mine_term.resize(NARROW, SWEEP_ROWS);

    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut rio_term, bytes);
    rio_term.resize::<Size>(Size {
        cols: NARROW as usize,
        rows: SWEEP_ROWS as usize,
    });

    let mut wez_term = wez_term(bytes, SWEEP_COLS, SWEEP_ROWS);
    wez_term.resize(TerminalSize {
        rows: SWEEP_ROWS as usize,
        cols: NARROW as usize,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });

    // The whole rewrapped buffer, not the viewport alone. The viewport is where this test
    // started, and it agreed with the defect still in place: the rows the flag changed had
    // already scrolled above it, so a screenful of the tail measured nothing. History is
    // where a rewrap puts the lines it joined.
    let mut mine = our_history_of(&mine_term, NARROW);
    mine.extend((0..SWEEP_ROWS).map(|row| {
        (0..NARROW)
            .map(|col| ours(&mine_term, col, row))
            .collect::<Vec<_>>()
    }));
    let mut rio = rio_history_of(&rio_term, NARROW);
    rio.extend((0..SWEEP_ROWS).map(|row| {
        (0..NARROW)
            .map(|col| theirs(&rio_term, col as usize, i32::from(row)))
            .collect::<Vec<_>>()
    }));
    let mut wez = wez_history_of(&mut wez_term, NARROW);
    wez.extend(wez_cells_of(&mut wez_term, NARROW, SWEEP_ROWS));

    let mine = rows_as_text(&mine);
    let rio = rows_as_text(&rio);
    let wez = rows_as_text(&wez);

    // A rewrap that produced an empty buffer would agree with anything.
    let non_blank = mine.iter().filter(|line| !line.is_empty()).count();
    assert!(
        non_blank >= 4,
        "перевёртка дала почти пустой буфер: {non_blank} непустых строк"
    );

    // Depth first, and it is the sharper of the two questions: joining two rows into one
    // logical line and rewrapping it produces a different number of rows than rewrapping
    // them separately, and a bottom-aligned comparison would leave that difference sitting
    // above the shortest buffer where it is invisible.
    assert!(
        !(mine.len() != rio.len() && rio.len() == wez.len()),
        "после перевёртки у нас {} строк(и), у обоих эталонов {} — по правилу консенсуса это \
         наш баг\nнаш: {:?}\nrio: {:?}",
        mine.len(),
        rio.len(),
        mine,
        rio
    );

    let depth = mine.len().min(rio.len()).min(wez.len());
    let mut divergences = Vec::new();
    for back in 1..=depth {
        let (m, r, w) = (
            &mine[mine.len() - back],
            &rio[rio.len() - back],
            &wez[wez.len() - back],
        );
        if m == r && m == w {
            continue;
        }
        if r != w {
            continue; // a question, not a verdict — the same rule the sweeps apply
        }
        divergences.push(format!("{back}-я строка от низа: наш {m:?}, оба они {r:?}"));
    }
    assert!(
        divergences.is_empty(),
        "{} строк(и) расходятся с обоими эталонами после перевёртки (глубина буфера: наш {}, \
         rio {}, wez {}):\n{}",
        divergences.len(),
        mine.len(),
        rio.len(),
        wez.len(),
        divergences.join("\n")
    );
}

/// How far down the buffer the cursor sits — history rows plus its own row — before and
/// after a narrowing. The one quantity in this file that all three engines can name about
/// a rewrap *and* that our absolute line numbers are made of: `cursor_line` is exactly
/// this offset from the oldest line held.
///
/// **Why this axis exists.** `a_regrid_keeps_the_scrollback_and_the_line_under_the_caret`
/// in `mt-gpu` went red on CI for asserting that a rewrap leaves the cursor's absolute
/// line alone. It does not, and must not: a line above the cursor that no longer fits
/// costs a row, and everything under it is renumbered by that much. `term.rs` asserts
/// our own arithmetic (`a_rewrap_moves_the_cursor_line_by_what_the_lines_above_it_cost`);
/// this asks whether the two other lineages move their cursors down the buffer by the
/// same amount, which is the half no self-assertion can reach.
///
/// The consensus rule as everywhere else: only where both witnesses agree with each other
/// and we differ is it our bug.
#[test]
fn the_rewrap_moves_the_cursor_down_the_buffer_as_far_as_the_oracles_move_theirs() {
    const NARROW: u16 = 12;

    /// Ten short lines and a prompt, optionally under one line that fits the wide grid
    /// and not the narrow one — 16 columns is one row at 20 and two at 12, so the rewrap
    /// owes exactly one row.
    fn feed(straddling: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        if straddling {
            bytes.extend_from_slice("ABCDEFGHIJKLMNOP\r\n".as_bytes());
        }
        for i in 0..10 {
            bytes.extend_from_slice(format!("s{i}\r\n").as_bytes());
        }
        bytes.extend_from_slice(b"prompt$ ");
        bytes
    }

    /// alacritty asks for the grid shape through a trait, and the narrowing is expressed
    /// by handing `resize` a different one.
    struct AlacrittyShape(u16, u16);
    impl alacritty_terminal::grid::Dimensions for AlacrittyShape {
        fn total_lines(&self) -> usize {
            usize::from(self.1) + DEFAULT_SCROLLBACK_LIMIT
        }
        fn screen_lines(&self) -> usize {
            usize::from(self.1)
        }
        fn columns(&self) -> usize {
            usize::from(self.0)
        }
    }

    let mut one_sided = Vec::new();
    let mut ours_against_the_rest = Vec::new();
    for (name, straddling, owed) in [
        ("одна строка не влезает", true, 1i64),
        ("переворачивать нечего", false, 0i64),
    ] {
        let bytes = feed(straddling);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);
        let mine_before = our_history_of(&mine_term, SWEEP_COLS).len() as i64
            + i64::from(our_cursor(&mine_term).1);
        mine_term.resize(NARROW, SWEEP_ROWS);
        let mine = our_history_of(&mine_term, NARROW).len() as i64
            + i64::from(our_cursor(&mine_term).1)
            - mine_before;

        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, &bytes);
        let rio_before =
            rio_history_of(&rio_term, SWEEP_COLS).len() as i64 + i64::from(rio_cursor(&rio_term).1);
        rio_term.resize::<Size>(Size {
            cols: NARROW as usize,
            rows: SWEEP_ROWS as usize,
        });
        let rio = rio_history_of(&rio_term, NARROW).len() as i64
            + i64::from(rio_cursor(&rio_term).1)
            - rio_before;

        let mut wez_term = wez_term(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez_before =
            wez_history_of(&mut wez_term, SWEEP_COLS).len() as i64 + wez_term.cursor_pos().y as i64;
        wez_term.resize(TerminalSize {
            rows: SWEEP_ROWS as usize,
            cols: NARROW as usize,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        });
        let wez = wez_history_of(&mut wez_term, NARROW).len() as i64
            + wez_term.cursor_pos().y as i64
            - wez_before;

        // The third and fourth witnesses. alacritty is rio's own ancestor, so it is not an
        // independent lineage and cannot break a tie by itself — it is here because a fork
        // that has drifted from its parent is worth seeing. `qwertty` is the one that adds
        // a lineage: a page-list engine of ghostty's architecture, with a reflow of its
        // own (`pagelist/reflow.rs`), and no relation to the other three.
        let mut ala_term = alacritty_terminal::term::Term::new(
            alacritty_terminal::term::Config {
                scrolling_history: DEFAULT_SCROLLBACK_LIMIT,
                ..Default::default()
            },
            &AlacrittyShape(SWEEP_COLS, SWEEP_ROWS),
            alacritty_terminal::event::VoidListener,
        );
        let mut ala_parser: alacritty_terminal::vte::ansi::Processor<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        > = alacritty_terminal::vte::ansi::Processor::new();
        ala_parser.advance(&mut ala_term, &bytes);
        let ala_above =
            |term: &alacritty_terminal::term::Term<alacritty_terminal::event::VoidListener>| {
                use alacritty_terminal::grid::Dimensions as _;
                term.grid().history_size() as i64 + i64::from(term.grid().cursor.point.line.0)
            };
        let ala_before = ala_above(&ala_term);
        ala_term.resize(AlacrittyShape(NARROW, SWEEP_ROWS));
        let ala = ala_above(&ala_term) - ala_before;

        let mut qw =
            qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
                qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
                    cols: SWEEP_COLS as _,
                    rows: SWEEP_ROWS as _,
                    ..Default::default()
                }),
            ));
        qw.feed(&bytes);
        let qw_above = |term: &qwertty_term_vt::terminal::Terminal| {
            // `scrollback_len` is the engine's own count of the rows above the active
            // area, and `cursor.y` is the row within it — the same two numbers the other
            // four are read as.
            term.snapshot().scrollback_len() as i64 + i64::from(term.screen().cursor.y)
        };
        let qw_before = qw_above(&qw.handler.terminal);
        qw.handler.terminal.resize(NARROW as _, SWEEP_ROWS as _);
        let qwertty = qw_above(&qw.handler.terminal) - qw_before;

        eprintln!(
            "{name}: наш {mine:+}, rio {rio:+}, wezterm {wez:+}, alacritty {ala:+}, \
             qwertty {qwertty:+} (перенос стоит {owed:+})"
        );
        let witnesses = [
            ("rio", rio),
            ("wezterm", wez),
            ("alacritty", ala),
            ("qwertty", qwertty),
        ];
        if witnesses.iter().all(|&(_, theirs)| theirs == mine) {
            continue;
        }
        // The consensus rule, widened to four: only a verdict when every witness agrees
        // with every other and we are the one standing apart. Any disagreement among them
        // is a question — and with two lineages on one side (rio, alacritty) a majority
        // would be a count of relatives, not of opinions.
        let agreed = witnesses[0].1;
        if witnesses.iter().any(|&(_, theirs)| theirs != agreed) {
            one_sided.push(format!(
                "{name}: наш {mine:+}, а они {}— расходятся между собой, это вопрос, а не \
                 приговор",
                witnesses
                    .iter()
                    .map(|(who, theirs)| format!("{who} {theirs:+}, "))
                    .collect::<String>()
            ));
            continue;
        }
        ours_against_the_rest.push(format!(
            "{name}: каретка уехала вниз по буферу на {mine:+} строк(и), у всех четырёх \
             эталонов {agreed:+}"
        ));
    }
    for line in &one_sided {
        eprintln!("односторонний: {line}");
    }
    assert!(
        ours_against_the_rest.is_empty(),
        "перевёртка двигает нашу каретку по буферу не так, как у всех четырёх эталонов:\n{}",
        ours_against_the_rest.join("\n")
    );
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_rewrap_dump() {
    let bytes =
        "\x1b[2;20H\r\n\r\n\r\nабвгдабвгдабвгдабвгдjygабвгдvwbабвгдабвгд\x1b[6;1H\r\n".as_bytes();
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(bytes, 0);
    let flags: String = our_wraps(bytes, SWEEP_COLS, SWEEP_ROWS)
        .iter()
        .map(|w| if *w { 'W' } else { '.' })
        .collect();
    println!("до ресайза, флаги по буферу: {flags}");
    term.resize(12, SWEEP_ROWS);
    let mut after = our_history_of(&term, 12);
    after.extend((0..SWEEP_ROWS).map(|row| {
        (0..12u16)
            .map(|col| ours(&term, col, row))
            .collect::<Vec<_>>()
    }));
    println!("после ресайза на 12 колонок, {} строк:", after.len());
    {
        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, bytes);
        rio_term.resize::<Size>(Size {
            cols: 12,
            rows: SWEEP_ROWS as usize,
        });
        let mut rio = rio_history_of(&rio_term, 12);
        rio.extend((0..SWEEP_ROWS).map(|row| {
            (0..12u16)
                .map(|col| theirs(&rio_term, col as usize, i32::from(row)))
                .collect::<Vec<_>>()
        }));
        let mut w = wez_term(bytes, SWEEP_COLS, SWEEP_ROWS);
        w.resize(TerminalSize {
            rows: SWEEP_ROWS as usize,
            cols: 12,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        });
        let mut wez = wez_history_of(&mut w, 12);
        wez.extend(wez_cells_of(&mut w, 12, SWEEP_ROWS));
        println!(
            "глубины после ресайза: наш {} | rio {} | wez {}",
            after.len(),
            rio.len(),
            wez.len()
        );
        println!(
            "rio хвост: {:?}",
            rows_as_text(&rio).last().cloned().unwrap_or_default()
        );
        println!(
            "wez хвост: {:?}",
            rows_as_text(&wez).last().cloned().unwrap_or_default()
        );
    }
    for (i, line) in rows_as_text(&after).iter().enumerate() {
        println!("  {i:>2} {line:?}");
    }
}

// ------------------------------------------------------------ A5: mode state ---

/// A writer wezterm can answer into. Its replies go to the `Box<dyn Write>` given to
/// `Terminal::new`, and `wez_term` passes a `Vec` it drops — right for the grid axes,
/// useless for one that reads answers.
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

/// What a DECRQM answer says, with each state's two spellings folded together.
///
/// Folding is not tidiness: wezterm answers **3** ("permanently set") where we and rio only
/// ever say 1 or 2, so comparing reply bytes would call one state in two words a divergence.
/// `Unrecognized` (status 0) stays apart from both — it is DA1's case, an engine honestly
/// saying it does not implement a mode. `Silent` is worse than either: a program that probes
/// and waits gets nothing.
#[derive(PartialEq, Eq, Debug, Clone)]
enum ModeAnswer {
    Silent,
    Unrecognized,
    Set,
    Reset,
    Other(String),
}

fn parse_mode_answer(reply: &[u8], mode: u16, private: bool) -> ModeAnswer {
    if reply.is_empty() {
        return ModeAnswer::Silent;
    }
    let text = String::from_utf8_lossy(reply).into_owned();
    let prefix = if private {
        format!("\x1b[?{mode};")
    } else {
        format!("\x1b[{mode};")
    };
    match text
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix("$y"))
    {
        Some("0") => ModeAnswer::Unrecognized,
        Some("1" | "3") => ModeAnswer::Set,
        Some("2" | "4") => ModeAnswer::Reset,
        _ => ModeAnswer::Other(text),
    }
}

fn our_mode_answer(bytes: &[u8], mode: u16, private: bool) -> ModeAnswer {
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(bytes, 0);
    parse_mode_answer(&term.state.reply, mode, private)
}

fn rio_mode_answer(bytes: &[u8], mode: u16, private: bool) -> ModeAnswer {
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
    let reply = collector.0.borrow().clone();
    parse_mode_answer(&reply, mode, private)
}

/// Built through `wez_term_raw`, never `wez_term`: the `?7h` that equalises autowrap for the
/// grid axes would, on this axis, *be* the measurement — mode 7's default row would report
/// three engines agreeing on a byte the harness had just sent.
fn wez_mode_answer(bytes: &[u8], mode: u16, private: bool) -> ModeAnswer {
    parse_mode_answer(&wez_reply(bytes), mode, private)
}

/// What wezterm sent back, once it has actually sent it.
///
/// **wezterm's replies are asynchronous, and this is the trap of the whole axis.** Its writer
/// is a `BufWriter<ThreadedWriter>`: every answer is handed to a background thread over a
/// channel, and nothing joins that thread. Read the buffer straight after `advance_bytes` and
/// you usually get nothing — measured, not feared: the first version of this reader returned
/// `Silent` for all 66 questions, the gate filed every row as "the witnesses disagree" and
/// passed while measuring nothing at all on a third of the evidence. That is the section-4
/// failure exactly: a green run over three readers, one of which sees nothing.
///
/// The fix is not a sleep. A DA1 request is appended after the real one, and the buffer is
/// waited on until its answer lands. The channel is FIFO and one thread drains it, so the
/// sentinel's answer arriving proves everything the real request was going to produce has
/// already arrived — **including nothing**, which is the honest answer for a mode wezterm
/// does not report. DA1 is safe as a sentinel because it changes no state, and its answer is
/// the only one here that ends in `c`.
fn wez_reply(bytes: &[u8]) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(bytes);
    term.advance_bytes(b"\x1b[c");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        {
            let buf = replies
                .0
                .lock()
                .expect("the writer thread is the only other holder");
            if buf.ends_with(b"c") {
                // Cut at the last escape: what is left is what the real request produced.
                let cut = buf.iter().rposition(|&b| b == 0x1b).unwrap_or(buf.len());
                return buf[..cut].to_vec();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wezterm never answered the DA1 sentinel — the reply thread is not running"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Every DEC-private mode `mt-core`'s own DECRQM arm answers for, plus two it does not
/// (`1005`, `2027`). Those two are the control for the classifier itself: without a row where
/// the engines really differ in what they implement, the "support" bucket would be one
/// nothing ever lands in, and its counter would prove nothing.
const PRIVATE_MODES: &[(u16, &str)] = &[
    (1, "DECCKM, курсорные клавиши"),
    (6, "DECOM, origin"),
    (7, "DECAWM, автоперенос"),
    (9, "мышь X10"),
    (12, "мигание курсора"),
    (25, "DECTCEM, курсор виден"),
    (47, "альтернативный буфер"),
    (66, "DECNKM, прикладной keypad"),
    (1000, "мышь: кнопки"),
    (1002, "мышь: протяжка"),
    (1003, "мышь: любое движение"),
    (1004, "события фокуса"),
    (1005, "мышь UTF-8 — у нас нет"),
    (1006, "мышь SGR"),
    (1007, "альтернативная прокрутка"),
    (1047, "альт. буфер без сохранения курсора"),
    (1049, "альт. буфер с сохранением курсора"),
    (2004, "скобочная вставка"),
    (2026, "синхронный вывод"),
    (2027, "кластеры графем — у нас нет"),
];

/// The ANSI (non-private) form, `CSI Pm $ p` with no `?` — a separate arm in every engine and
/// easy to leave untested. IRM and LNM are the two a program sets with the plain form, and a
/// terminal that tracks a mode but cannot report it is a real gap.
const ANSI_MODES: &[(u16, &str)] = &[(4, "IRM, вставка"), (20, "LNM, перевод строки")];

/// Puts a mode in a known state, then asks about it. An empty `setter` asks without touching
/// it — the only way to compare **defaults**, which is the state a program finds before it
/// sets anything and the one most likely to differ between engines.
fn mode_probe(mode: u16, private: bool, setter: &str) -> Vec<u8> {
    let p = if private { "?" } else { "" };
    let mut bytes = Vec::new();
    if !setter.is_empty() {
        bytes.extend_from_slice(format!("\x1b[{p}{mode}{setter}").as_bytes());
    }
    bytes.extend_from_slice(format!("\x1b[{p}{mode}$p").as_bytes());
    bytes
}

/// A5 under the consensus rule, read the way a program reads a mode: by asking.
///
/// **Why the reply and not the field.** Reading each engine's flags would need public getters
/// on `mt-core` written for a test, and would compare three private vocabularies. DECRQM is
/// one unit all three already speak, and it is what reaches a program — `term.rs` notes that
/// tmux and neovim probe `?2026` before using it, so the answer *is* the behaviour.
///
/// **Three readings per mode**, and the third is what makes the first two mean anything: a
/// terminal whose reporting is stuck answers the same after `h` and after `l`, which reads
/// exactly like a mode it does not track unless both are asked.
///
/// **Exhaustive, and the corpus is left alone.** Mode state is small and enumerable, so every
/// mode is asked in every state instead of hoping a random stream hits it. Adding mode ops to
/// `random_ops` would have moved every number recorded for A8, A1, A3 and A4 — a high price
/// for a worse measurement.
///
/// **R1c: the price was paid anyway, for a different reason, and the reasoning above still
/// holds.** Widening the corpus to reach ORA-01's three invisible injections moved all four
/// of those counts. That is an argument against widening *for a measurement mode state can
/// have exhaustively*, which is what this paragraph says; it was never an argument for
/// leaving the sweep unable to see `CSI P`.
#[test]
fn mode_state_agrees_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut one_sided = Vec::new();
    let mut support = Vec::new();
    let mut agreed = 0usize;
    let mut asked = 0usize;

    let mut deaf = Vec::new();
    let mut deaf_modes = Vec::new();

    for (private, table) in [(true, PRIVATE_MODES), (false, ANSI_MODES)] {
        for &(mode, name) in table {
            let answers = |setter: &str| {
                let bytes = mode_probe(mode, private, setter);
                (
                    our_mode_answer(&bytes, mode, private),
                    rio_mode_answer(&bytes, mode, private),
                    wez_mode_answer(&bytes, mode, private),
                )
            };
            let default = answers("");
            let after_h = answers("h");
            let after_l = answers("l");
            let named = format!("{}{mode} ({name})", if private { "?" } else { "" });

            // An engine whose answer is the same after `h` and after `l` is not reporting
            // this mode's state — it is answering a constant, and a constant cannot witness
            // anything. Measured, not assumed: wezterm answers `?2026` from a hard-coded
            // `false` with a source comment saying so ("handled in wezterm's mux; if we get
            // here, then it isn't enabled, so we always report false"), and rio's model does
            // not carry 2026 at all. Two engines answering the same constant look exactly
            // like two engines agreeing, and the consensus rule would have called our
            // correct answer a bug — the section-4 trap with the witnesses, not the reader,
            // as the thing that sees nothing. This is the third reading earning its keep:
            // without asking both `h` and `l`, a constant is indistinguishable from a state.
            let responds = |i: usize| match i {
                0 => after_h.0 != after_l.0,
                1 => after_h.1 != after_l.1,
                _ => after_h.2 != after_l.2,
            };
            // The rule needs *both* witnesses live. With one constant among them there is no
            // consensus to appeal to — only a single engine's opinion, which the plan calls a
            // question rather than a verdict. The mirror case needs no special arm: if both
            // of them track a mode and we do not, our answers differ from theirs case by
            // case, and the ordinary gate below says so with the detail attached.
            if !(responds(1) && responds(2)) {
                deaf.push(format!(
                    "{named}: следит за модой наш {}, rio {}, wez {} — эталон-константа \
                     свидетелем быть не может",
                    responds(0),
                    responds(1),
                    responds(2)
                ));
                deaf_modes.push(mode);
                continue;
            }

            for (case, (mine, rio, wez)) in [
                ("по умолчанию", default),
                ("после h", after_h),
                ("после l", after_l),
            ] {
                asked += 1;
                let at = format!("{named}, {case}");
                if mine == rio && mine == wez {
                    agreed += 1;
                    continue;
                }
                if rio != wez {
                    one_sided.push(format!("{at}: наш {mine:?}, rio {rio:?}, wez {wez:?}"));
                    continue;
                }
                // One side does not implement the mode at all — DA1's case, an engine
                // advertising what it really has, not a disagreement about state.
                if mine == ModeAnswer::Unrecognized || rio == ModeAnswer::Unrecognized {
                    support.push(format!("{at}: наш {mine:?}, оба они {rio:?}"));
                    continue;
                }
                ours_against_both.push(format!("{at}: наш {mine:?}, оба они {rio:?}"));
            }
        }
    }

    eprintln!(
        "modes: спрошено {asked}, согласны {agreed}, наших багов {}, различий в поддержке {}, \
         односторонних {}, мод без живого свидетеля {}",
        ours_against_both.len(),
        support.len(),
        one_sided.len(),
        deaf.len()
    );
    for line in deaf.iter().chain(support.iter()).chain(one_sided.iter()) {
        eprintln!("  {line}");
    }

    // The control for the guard itself, and this axis needs one more than the others do: the
    // guard decides *which modes are gated at all*, so a version of it that excluded
    // everything would still print "our bugs 0" and pass. The list is pinned by name
    // rather than counted, because `rio-vt = "0.5"` is a caret range — a bump that quietly
    // stopped reporting one more mode would shrink the gate instead of failing.
    deaf_modes.sort_unstable();
    assert_eq!(
        deaf_modes,
        vec![9, 12, 47, 66, 1007, 1047, 1049, 2026, 2027],
        "изменился набор мод, по которым эталоны отвечают константой. Это не обязательно \
         поломка — но гейт стал охватывать другое множество мод, и пока список здесь не \
         обновлён осознанно, счёт «наших багов 0» относится не к тому, к чему относился"
    );
    assert!(asked > 0, "гейт не задал ни одного вопроса");

    assert!(
        ours_against_both.is_empty(),
        "{} мод(ы), где наш ответ расходится с обоими эталонами при их согласии, и обе стороны \
         моду знают — по правилу консенсуса это наш баг. Различий в поддержке: {}. \
         Односторонних: {}.\n{}",
        ours_against_both.len(),
        support.len(),
        one_sided.len(),
        ours_against_both.join("\n")
    );
}

/// `?1007`'s **default**, which the consensus sweep above cannot reach.
///
/// The sweep files 1007 as "no live witness" and skips it, and the reason is worth stating
/// precisely, because it is not the usual one: `rio` reports the mode perfectly. It is
/// `wezterm` that abstains — `wezterm-escape-parser`'s `DecPrivateModeCode` has no 1007 at
/// all, so its wheel handling never passes through the VT layer. The sweep needs *both*
/// witnesses live and therefore drops the row; here the question is narrow enough that one
/// live reply plus two engines read directly is a measurement rather than an opinion.
///
/// **Read, not cited.** Each default comes off a constructed engine — rio through the same
/// DECRQM path a program would use, alacritty and qwertty off the mode word of a terminal
/// that has been fed nothing. Quoting `crosswords/mod.rs:145` would prove only that the
/// line was read correctly on the day it was read.
///
/// **Two lineages, not three engines.** `rio` carries alacritty's architecture, so their
/// agreement is one vote; `qwertty-term-vt` is ghostty's mode table and is the second.
/// They agree, and they are also the two that say what a *reset* restores — both go back
/// to the default rather than to zero, which is why `mt-core`'s DECSTR and RIS arms set
/// this to `true` and not to `false`.
#[test]
fn alternate_scroll_defaults_on_in_every_engine_that_models_it() {
    let probe = mode_probe(1007, true, "");

    // The live reply, and the one that carries the verdict.
    assert_eq!(
        our_mode_answer(&probe, 1007, true),
        ModeAnswer::Set,
        "наш ?1007 по умолчанию"
    );
    assert_eq!(
        rio_mode_answer(&probe, 1007, true),
        ModeAnswer::Set,
        "rio: ?1007 по умолчанию"
    );

    // Recorded, not asserted away: wezterm does not model the mode, so it can neither
    // confirm nor contradict. Pinned so a version that starts answering stops being read
    // here as an abstention.
    assert_eq!(
        wez_mode_answer(&probe, 1007, true),
        ModeAnswer::Unrecognized,
        "wezterm вдруг начал отвечать про ?1007 — он больше не воздерживается, и его \
         ответ нужно учитывать"
    );

    struct Shape(u16, u16);
    impl alacritty_terminal::grid::Dimensions for Shape {
        fn total_lines(&self) -> usize {
            usize::from(self.1) + DEFAULT_SCROLLBACK_LIMIT
        }
        fn screen_lines(&self) -> usize {
            usize::from(self.1)
        }
        fn columns(&self) -> usize {
            usize::from(self.0)
        }
    }
    let ala = alacritty_terminal::term::Term::new(
        alacritty_terminal::term::Config::default(),
        &Shape(SWEEP_COLS, SWEEP_ROWS),
        alacritty_terminal::event::VoidListener,
    );
    assert!(
        ala.mode()
            .contains(alacritty_terminal::term::TermMode::ALTERNATE_SCROLL),
        "alacritty: ALTERNATE_SCROLL в TermMode по умолчанию"
    );

    let qw = qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
        cols: SWEEP_COLS as _,
        rows: SWEEP_ROWS as _,
        ..Default::default()
    });
    assert!(
        qw.modes
            .get(qwertty_term_vt::modes::Mode::MouseAlternateScroll),
        "qwertty (родословная ghostty): mouse_alternate_scroll по умолчанию"
    );
}

/// Positive control. The vacuous pass on this axis is an **empty reply**: a capturing writer
/// wired to the wrong buffer gives wezterm `Silent` for everything, and three readers all
/// answering `Silent` would agree perfectly while measuring nothing. So one mode that
/// certainly flips is asked in both states, and every answer must be a real one.
#[test]
fn the_mode_readers_actually_see_a_mode_flip() {
    for (setter, want) in [("h", ModeAnswer::Set), ("l", ModeAnswer::Reset)] {
        let bytes = mode_probe(25, true, setter);
        for (engine, got) in [
            ("наш", our_mode_answer(&bytes, 25, true)),
            ("rio", rio_mode_answer(&bytes, 25, true)),
            ("wezterm", wez_mode_answer(&bytes, 25, true)),
        ] {
            assert_ne!(
                got,
                ModeAnswer::Silent,
                "{engine}: молчит на DECRQM ?25{setter}"
            );
            assert_eq!(got, want, "{engine}: ?25{setter}");
        }
    }
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_wez_replies() {
    for (name, bytes) in [
        ("DA1", &b"\x1b[c"[..]),
        ("DSR 5n", &b"\x1b[5n"[..]),
        ("DSR 6n", &b"\x1b[6n"[..]),
        ("DECRQM ?25", &b"\x1b[?25$p"[..]),
    ] {
        let replies = WezReplies::default();
        let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
        term.advance_bytes(bytes);
        let got = replies.0.lock().expect("single-threaded test").clone();
        eprintln!("{name:12} -> {:?}", String::from_utf8_lossy(&got));
    }
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_wez_autowrap_default() {
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    term.advance_bytes(&"a".repeat(SWEEP_COLS as usize + 5).into_bytes());
    let screen = term.screen_mut();
    let row1: String = (0..SWEEP_COLS)
        .map(|c| {
            screen
                .get_cell(c as usize, 1)
                .map_or(' ', |x| x.str().chars().next().unwrap_or(' '))
        })
        .collect();
    eprintln!("без ?7h: строка 1 = {:?}", row1.trim_end());
    eprintln!(
        "DECRQM ?7 по умолчанию = {:?}",
        wez_mode_answer(b"\x1b[?7$p", 7, true)
    );
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_wez_alt_screen() {
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    term.advance_bytes(b"primary\x1b[?1049h");
    term.advance_bytes(b"alternate");
    let read = |term: &mut Terminal| {
        let screen = term.screen_mut();
        (0..8u16)
            .map(|c| {
                screen
                    .get_cell(c as usize, 0)
                    .map_or(' ', |x| x.str().chars().next().unwrap_or(' '))
            })
            .collect::<String>()
    };
    let on_alt = read(&mut term);
    term.advance_bytes(b"\x1b[?1049l");
    let after = read(&mut term);
    eprintln!("на альтернативном экране {on_alt:?}, после выхода {after:?}");
    eprintln!(
        "DECRQM ?1049 после h = {:?}",
        wez_mode_answer(b"\x1b[?1049h\x1b[?1049$p", 1049, true)
    );
}

// ------------------------------------------ A6: semantic zones (OSC 133) ---

/// Whether each visible row is a **prompt row** — and that is the only question all three
/// engines can answer, which the survey below establishes before any comparison is built.
///
/// | engine | representation | classes |
/// | --- | --- | --- |
/// | ours | per row, from blocks (`RowSemantic`) | PROMPT, INPUT, OUTPUT + block state |
/// | rio | per row (`Row::semantic_prompt`) | None, Prompt, PromptContinuation |
/// | wezterm | per cell (pen), plus zones | Output (default), Input, Prompt |
///
/// rio parses `133;A` and `133;P` and **ignores `B`, `C` and `D` outright** (`performer/osc.rs`,
/// `_ => None`), so it has no notion of input or output at all. wezterm has all three, but its
/// `SemanticType` **defaults to `Output`**, so "output" from it is a default rather than an
/// observation — after `133;C` its reading is byte-identical to a cell that was never marked,
/// and a comparison there could confirm but never discriminate. So: prompt rows are gated
/// three ways; input and output are wezterm's word alone, recorded as questions.
///
/// The mapping is 1:1 on the gated axis, checked in both engines rather than assumed: ours
/// sets `PROMPT` on exactly `block.prompt_start.line`, rio marks exactly the cursor's row when
/// `A` arrives.
fn our_prompt_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    (0..rows)
        .map(|row| term.row_semantic(row).flags & mt_core::row_flags::PROMPT != 0)
        .collect()
}

fn rio_prompt_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use rio_vt::crosswords::grid::row::SemanticPrompt;
    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
    let mut term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    (0..rows)
        .map(|row| term.grid[Line(i32::from(row))].semantic_prompt != SemanticPrompt::None)
        .collect()
}

fn wez_prompt_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use wezterm_term::SemanticType;
    let mut term = wez_term(bytes, cols, rows);
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols).any(|col| {
                screen
                    .get_cell(col as usize, i64::from(row))
                    .is_some_and(|cell| cell.attrs().semantic_type() == SemanticType::Prompt)
            })
        })
        .collect()
}

/// A shell session's shape, which is the only way OSC 133 appears in the wild: prompt (`A`),
/// what the user typed (`B`), the command's output (`C`), and the exit status (`D`).
///
/// Its own generator and its own seed knob, for the reason A5 gives: `random_ops` emits no
/// OSC 133, and adding it there would move every count recorded for A8, A1, A3, A4.
///
/// **R1c: still true of OSC 133 specifically, and no longer true of OSC in general.**
/// `random_ops` grew an OSC arm (`OSC 8` and `OSC 0`) for R1-22, and it did move all four —
/// measured by A/B on that arm alone at 64 seeds: A1 known 651→801 and one-sided 5988→5813,
/// A3 rows 495→421 and one-sided 10→33, A4 rows 1007→933 and one-sided 10→19, **A8 one-sided
/// 18→34**. The shell-session shape below is still its own corpus, because what it needs is
/// prompts and commands in sequence, not the presence of an OSC byte.
///
/// Lengths vary so the corpus reaches the cases that actually separate the engines — a prompt
/// long enough to wrap onto a second row, output long enough to scroll the marked rows off the
/// top. `?1049` is deliberately absent: `Term::row_semantic` returns the default outright on
/// the alternate screen while both witnesses keep their marks, so a corpus that switched
/// screens would manufacture a divergence of our own making rather than find one.
fn prompt_stream(seed: u64, commands: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::new();
    for _ in 0..commands {
        out.extend_from_slice(b"\x1b]133;A\x07");
        // Deliberately able to exceed the 20-column grid: a prompt that wraps onto a second
        // row is where a per-row mark and a per-cell mark must part company, and a corpus
        // that never reaches it would report agreement it never tested.
        let prompt = "user@host:~/work$ ".repeat(2);
        out.extend_from_slice(&prompt.as_bytes()[..4 + rng.below(30)]);
        out.extend_from_slice(b"\x1b]133;B\x07");
        for _ in 0..rng.below(12) {
            out.push(b'a' + (rng.below(26) as u8));
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(b"\x1b]133;C\x07");
        for _ in 0..rng.below(3) {
            for _ in 0..rng.below(25) {
                out.push(b'x');
            }
            out.extend_from_slice(b"\r\n");
        }
        let status = if rng.below(4) == 0 { 1 } else { 0 };
        out.extend_from_slice(format!("\x1b]133;D;{status}\x07").as_bytes());
    }
    out
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_prompt_rows() {
    // 0 is the ordinary case; 37 and 62 continue a prompt on row 0 whose first row scrolled
    // past the top edge: the exact shape that broke the first signature implementation.
    for seed in [0u64, 37, 62] {
        let bytes = prompt_stream(seed, PROMPT_COMMANDS);
        let mine = our_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let text = rows_as_text(&our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS));
        eprintln!("--- сид {seed} ---");
        for row in 0..SWEEP_ROWS as usize {
            let f = |b: bool| if b { 'P' } else { '.' };
            eprintln!(
                "  {row} {} {} {}  {:?}",
                f(mine[row]),
                f(rio[row]),
                f(wez[row]),
                text[row]
            );
        }
    }
}

/// The row after a prompt row, where wezterm's per-cell mark shows through and the two
/// per-row engines' does not: a prompt that wrapped wrote cells on this row, so wezterm calls
/// it prompt, while ours and rio mark only the row `A` arrived on. Characterised so a second,
/// unrelated one-sided cause cannot hide inside the same counter.
fn is_wrapped_prompt_continuation(
    row: usize,
    mine: &[bool],
    rio: &[bool],
    wez: &[bool],
    wrapped_into: &[bool],
) -> bool {
    wez[row] && !mine[row] && !rio[row] && wrapped_into[row]
}

/// For each visible row, whether the line before it wrapped **into** it.
///
/// The first version of the signature above asked whether the row above was marked as a
/// prompt, which is not the mechanism and broke at the top edge: a prompt whose first row has
/// scrolled off leaves its continuation on row 0 with nothing above it to test, and three
/// seeds landed there. This asks the real question instead, and row 0's predecessor is the
/// last line of history — which is why it cannot be read off the viewport alone.
///
/// The flags come from A4, our own — sound here because that axis measured them against both
/// witnesses over 53 398 lines with no divergence of ours, and because this is a statement
/// about the shape of the input, not about the semantics being compared.
///
/// **The coupling is worth naming where it lives, not only in the write-up: if
/// `the_wrap_flag_agrees_under_the_consensus_rule` goes red, every signature built on this is
/// void** — a wrong wrap flag would quietly reclassify real divergences on A6 as known ones.
/// Fix A4 first; do not touch the signatures here.
fn wrapped_into_row(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    let flags = our_wraps(bytes, cols, rows);
    let first = flags.len().saturating_sub(rows as usize);
    (0..rows as usize)
        .map(|row| first + row > 0 && flags[first + row - 1])
        .collect()
}

/// A6: prompt rows under the consensus rule, input as a question, output not at all.
#[test]
fn prompt_rows_agree_under_the_consensus_rule() {
    let mut ours_against_both = Vec::new();
    let mut continuation = 0usize;
    let mut one_sided = Vec::new();
    let mut marked = 0usize;

    for seed in 0..seed_count() {
        let bytes = prompt_stream(seed, PROMPT_COMMANDS);
        let mine = our_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rio = rio_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wrapped_into = wrapped_into_row(&bytes, SWEEP_COLS, SWEEP_ROWS);

        for row in 0..SWEEP_ROWS as usize {
            if mine[row] {
                marked += 1;
            }
            if mine[row] == rio[row] && mine[row] == wez[row] {
                continue;
            }
            if rio[row] != wez[row] {
                if is_wrapped_prompt_continuation(row, &mine, &rio, &wez, &wrapped_into) {
                    continuation += 1;
                } else {
                    one_sided.push(format!(
                        "seed {seed} row {row}: наш {}, rio {}, wez {}",
                        mine[row], rio[row], wez[row]
                    ));
                }
                continue;
            }
            ours_against_both.push(format!(
                "seed {seed} row {row}: наш {}, оба они {}",
                mine[row], rio[row]
            ));
        }
    }

    // `marked` is the plausibility number: a corpus that stopped emitting OSC 133, or a
    // reader that stopped seeing it, would agree on every row while measuring nothing.
    eprintln!(
        "prompt rows over {} сидов: строк промпта у нас {marked}, наших багов {}, \
         продолжений перенесённого промпта (wez один) {continuation}, прочих односторонних {}",
        seed_count(),
        ours_against_both.len(),
        one_sided.len()
    );

    assert!(
        marked > 0,
        "корпус не дал ни одной строки промпта — сравнивать было нечего"
    );
    assert!(
        ours_against_both.is_empty(),
        "{} строк(и), где мы расходимся с обоими эталонами при их согласии — по правилу \
         консенсуса это наш баг. Продолжений: {}. Прочих односторонних: {}.\n{}",
        ours_against_both.len(),
        continuation,
        one_sided.len(),
        ours_against_both
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        one_sided.is_empty(),
        "{} односторонних расхождений вне описанной сигнатуры переноса — это вопросы, но \
         неописанные, и молча их считать нельзя.\n{}",
        one_sided.len(),
        one_sided
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// How many command blocks a seed's session runs. Named so the gate and the probe that has to
/// reproduce its failures cannot drift apart — they did, and a dump of a different stream than
/// the one that failed is worse than no dump.
const PROMPT_COMMANDS: usize = 6;

/// Rows our engine calls **input** — what the user typed, before output began.
///
/// `RowSemantic` sets `INPUT` on every row from `input_start` on, and `OUTPUT` from
/// `output_start` on, so a row past the output marker carries both. "Input" as wezterm means
/// it is the first without the second.
fn our_input_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use mt_core::row_flags::{INPUT, OUTPUT};
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    (0..rows)
        .map(|row| {
            let flags = term.row_semantic(row).flags;
            flags & INPUT != 0 && flags & OUTPUT == 0
        })
        .collect()
}

fn wez_input_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use wezterm_term::SemanticType;
    let mut term = wez_term(bytes, cols, rows);
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols).any(|col| {
                screen
                    .get_cell(col as usize, i64::from(row))
                    .is_some_and(|cell| cell.attrs().semantic_type() == SemanticType::Input)
            })
        })
        .collect()
}

/// Input rows: measured, printed, and deliberately **not gated**.
///
/// rio parses `133;B` and throws it away (`performer/osc.rs` maps only `A` and `P`), so this
/// axis has exactly one witness, and one witness is a question rather than a verdict — the
/// plan's own rule. What is asserted is only that neither side is silent, because a pair of
/// readers that both saw nothing would print perfect agreement.
///
/// Output is not compared at all, and that is a finding rather than an omission: wezterm's
/// `SemanticType` **defaults to `Output`**, so a cell after `133;C` reads exactly like a cell
/// that was never marked. Such a comparison could confirm agreement and never discriminate,
/// which is the same vacuous shape A5's deaf witnesses had.
#[test]
fn input_rows_are_a_question_not_a_verdict() {
    let (mut both, mut empty_command, mut wez_only, mut mine_total, mut wez_total) =
        (0, 0, 0, 0, 0);
    let mut unexplained = Vec::new();

    for seed in 0..seed_count() {
        let bytes = prompt_stream(seed, PROMPT_COMMANDS);
        let mine = our_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let prompt = our_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wrapped_into = wrapped_into_row(&bytes, SWEEP_COLS, SWEEP_ROWS);
        for row in 0..SWEEP_ROWS as usize {
            mine_total += usize::from(mine[row]);
            wez_total += usize::from(wez[row]);
            match (mine[row], wez[row]) {
                (true, true) => both += 1,
                // The empty-command shape, checked structurally rather than sampled: `B`
                // landed where the prompt ended and nothing was typed, so `input_start` sits
                // on a row where wezterm painted no Input cell to find. Two rows can be that
                // one — the prompt's own, or, when the prompt wrapped, its continuation, which
                // we do not count as a prompt row. The first version of this check named only
                // the former and left 199 of 545 unexplained, which is exactly what an
                // unstructured "I looked at one case" would have missed.
                (true, false) if prompt[row] || wrapped_into[row] => empty_command += 1,
                (true, false) => unexplained.push(format!("seed {seed} row {row}")),
                (false, true) => wez_only += 1,
                (false, false) => {}
            }
        }
    }

    eprintln!(
        "input rows over {} сидов: у нас {mine_total}, у wezterm {wez_total}, совпало {both}, \
         только наших {empty_command} (все — пустая команда), только его {wez_only}, \
         необъяснённых {} (свидетель один — это вопрос, не гейт)",
        seed_count(),
        unexplained.len()
    );
    assert!(
        mine_total > 0,
        "наш читатель ввода не увидел ни одной строки"
    );
    assert!(
        wez_total > 0,
        "читатель wezterm не увидел ни одной строки ввода"
    );
    // Not a consensus gate — one witness cannot convict. But an *uncharacterised* difference
    // is not the same as a characterised one, and the write-up may only claim the shape it
    // can count.
    assert!(
        unexplained.is_empty(),
        "{} строк(и), где мы говорим «ввод», wezterm нет, и это не строка приглашения — \
         значит причина вторая, и её надо назвать.\n{}",
        unexplained.len(),
        unexplained
            .iter()
            .take(10)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_empty_command_input_row() {
    for (name, command) in [("пустая команда", ""), ("непустая команда", "ls")]
    {
        let bytes = format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07"
        )
        .into_bytes();
        eprintln!(
            "{name:20} наш ввод {:?}, wezterm ввод {:?}",
            &our_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS)[..3],
            &wez_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS)[..3]
        );
    }
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_input_row_second_cause() {
    for seed in [21u64, 62] {
        let bytes = prompt_stream(seed, PROMPT_COMMANDS);
        let mine = our_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let prompt = our_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wrapped_into = wrapped_into_row(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let text = rows_as_text(&our_cells(&bytes, SWEEP_COLS, SWEEP_ROWS));
        eprintln!("--- сид {seed} (наш ввод / wez ввод / наш промпт / перенос в строку) ---");
        for row in 0..SWEEP_ROWS as usize {
            let f = |b: bool, c: char| if b { c } else { '.' };
            eprintln!(
                "  {row} {} {} {} {}  {:?}",
                f(mine[row], 'I'),
                f(wez[row], 'i'),
                f(prompt[row], 'P'),
                f(wrapped_into[row], '>'),
                text[row]
            );
        }
    }
}

#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_our_mode_answers() {
    for (private, table) in [(true, PRIVATE_MODES), (false, ANSI_MODES)] {
        for &(mode, name) in table {
            let ask =
                |setter: &str| our_mode_answer(&mode_probe(mode, private, setter), mode, private);
            eprintln!(
                "{}{mode:<5} умолчание {:<13?} после h {:<13?} после l {:<13?}  {name}",
                if private { "?" } else { " " },
                ask(""),
                ask("h"),
                ask("l")
            );
        }
    }
}

// ------------------------------------------------ A10: OSC 8 hyperlinks ---
//
// The twelfth axis of fifteen, and the last one where all three sides are ready: `rio` keeps
// a `Hyperlink` in the cell's extras, `wezterm` keeps one in `CellAttributes`, and since B4
// we carry an id on the cell that resolves through `LinkTable`. Nothing had ever compared
// them.
//
// **Why it is worth an axis even though the corpus will not help.** The exit-criterion
// measurement (section 7 of the plan) says the E2 corpus catches none of the eight bugs the
// oracle has found, so a new axis buys correctness rather than a step towards retiring the
// witnesses. What makes this one the pick anyway is that B4 is the newest carrier in the
// core and the least witnessed: the id has to survive an autowrap, a scroll into history, a
// rewrap on resize and a `put` that replaces the character under it — four places to come
// off, and B4 itself shipped after finding one of them (`write_reflowed_row` was not laying
// the ids back down, so the text survived a resize and every link on the screen was dead).

/// A stream that actually contains hyperlinks, with its own seed knob.
///
/// Its own generator for the reason A5 and A6 give: adding hyperlinks to `random_ops` moves
/// every count recorded for A1, A3, A4 and A8.
///
/// **R1c corrected the first half of that sentence and confirmed the second.** `random_ops`
/// now *does* emit `OSC 8` — ORA-26's seventh arm, built rather than injected, because the
/// claim's A8 leg read 0 vs 0 both before and after the injection and could witness nothing
/// (`LEDGER.md:47`). A/B on that arm alone, 64 seeds: A1 known 651→801, A3 history rows
/// 495→421, A4 lines 1007→933, **A8 one-sided 18→34** — four counts moved, none of them zero
/// on both sides, so the leg is measurable again. This generator stays separate for what it
/// was really for: a corpus shaped so an id can come off a cell, which a uniform arm is not.
///
/// Shaped for the places an id can come off the cell rather than for variety: runs long
/// enough to wrap onto the next row, enough line feeds to push marked rows off the top into
/// history, the same URI reopened so interning is exercised, and plain text between runs so
/// a reader that simply returns the last URI it saw disagrees with one that reads the cell.
fn link_stream(seed: u64, runs: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::new();
    for i in 0..runs {
        // Two URIs, alternating, so the corpus covers both a fresh intern and a repeat.
        let uri = if i % 3 == 0 {
            "https://example.com/a"
        } else {
            "file:///tmp/b"
        };
        out.extend_from_slice(b"\x1b]8;;");
        out.extend_from_slice(uri.as_bytes());
        out.push(0x07);
        // Deliberately able to exceed the grid width: a run that wraps is where a per-cell
        // id and a per-run span must agree, and a corpus that never reached it would report
        // an agreement it never tested.
        for _ in 0..1 + rng.below(28) {
            out.push(b'a' + (rng.below(26) as u8));
        }
        // The empty URI closes the run — the sequence every real emitter sends.
        out.extend_from_slice(b"\x1b]8;;\x07");
        // Unlinked text after the close: a reader that keeps the pen's link instead of
        // reading the cell will claim these are linked too.
        for _ in 0..rng.below(10) {
            out.push(b'.');
        }
        if rng.below(3) == 0 {
            out.extend_from_slice(b"\r\n");
        }
        // Address the cursor back onto what was just linked and print over it. This is the
        // case B4 exists for — the id rides the cell, so replacing the character has to take
        // the link with it — and without it the sweep only ever asks whether a link is
        // written, never whether it dies.
        if rng.below(4) == 0 {
            let col = 1 + rng.below(9);
            out.extend_from_slice(format!("\x1b[{col}G").as_bytes());
            for _ in 0..1 + rng.below(5) {
                out.push(b'#');
            }
            out.extend_from_slice(b"\r\n");
        }
    }
    out
}

/// The URI on one viewport cell, ours.
fn our_link(term: &Term, col: u16, row: u16) -> Option<String> {
    let (_, _, id) = term.screen().view_link_span(col, row)?;
    term.state.links.uri(id).map(str::to_string)
}

/// The URI on one viewport cell, rio's.
///
/// `is_bg_only` is the filter rio's own `cell_text` carries and the comment there explains
/// why: a background-only cell reuses the extras-id bits for its colour, so reading
/// `extras_id()` on one yields a colour channel rather than an id. Without it this reader
/// invents links out of background colours.
fn rio_link(term: &Crosswords<VoidListener>, col: usize, row: i32) -> Option<String> {
    let square = term.grid[Pos::new(Line(row), Column(col))];
    square
        .extras_id()
        .filter(|_| !square.is_bg_only())
        .and_then(|id| term.grid.extras_table.get(id))
        .and_then(|extras| extras.hyperlink.as_ref())
        .map(|link| link.uri().to_string())
}

/// The URI on one viewport cell, wezterm's.
fn wez_link(term: &mut Terminal, col: u16, row: u16) -> Option<String> {
    term.screen_mut()
        .get_cell(usize::from(col), i64::from(row))
        .and_then(|cell| cell.attrs().hyperlink().map(|link| link.uri().to_string()))
}

/// **The positive control, and this axis may not be read without it.**
///
/// Section 4's first rule: a sweep in which all three readers silently return `None` is
/// indistinguishable from perfect agreement, and it is the single most expensive trap this
/// plan has collected. So before any sweep, prove each reader sees a link on a case whose
/// right answer is visible by eye — and prove it sees the *absence* of one, or a reader
/// stuck at "yes" would pass just as quietly.
#[test]
fn the_link_readers_actually_see_a_link() {
    let bytes = b"\x1b]8;;https://example.com/a\x07link\x1b]8;;\x07plain";
    let (cols, rows) = (20u16, 3u16);

    let mut ours = Term::new(cols, rows);
    ours.advance(bytes, 0);
    let mut rio = Crosswords::new(
        Size {
            cols: cols as usize,
            rows: rows as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut rio, bytes);
    let mut wez = wez_term(bytes, cols, rows);

    // Column 0 is inside the run, column 8 is the unlinked text after the close.
    let expected = "https://example.com/a";
    assert_eq!(
        our_link(&ours, 0, 0).as_deref(),
        Some(expected),
        "our reader sees nothing"
    );
    assert_eq!(
        rio_link(&rio, 0, 0).as_deref(),
        Some(expected),
        "the rio reader sees nothing"
    );
    assert_eq!(
        wez_link(&mut wez, 0, 0).as_deref(),
        Some(expected),
        "the wez reader sees nothing"
    );

    assert_eq!(
        our_link(&ours, 8, 0),
        None,
        "our reader links unlinked text"
    );
    assert_eq!(
        rio_link(&rio, 8, 0),
        None,
        "the rio reader links unlinked text"
    );
    assert_eq!(
        wez_link(&mut wez, 8, 0),
        None,
        "the wez reader links unlinked text"
    );
}

/// The sweep: every viewport cell of every seed, three ways.
///
/// The consensus rule as everywhere else — we differ from both while they agree is our bug,
/// we differ from one is a question, they differ from each other is a case for
/// investigation. What is reported beside it is the plausibility number section 4 asks for:
/// **how many cells carry a link at all**. A corpus that stopped emitting OSC 8, or readers
/// that all went blind, would report perfect agreement over zero linked cells, and that is
/// the shape of false green this axis is most exposed to.
#[test]
fn hyperlinks_agree_under_the_consensus_rule() {
    let (cols, rows) = (20u16, 6u16);
    let (mut compared, mut ours_linked, mut rio_linked, mut wez_linked) = (0u64, 0u64, 0u64, 0u64);
    let (mut our_bugs, mut one_sided, mut witnesses_differ) = (0u64, 0u64, 0u64);
    let mut first_bug: Option<String> = None;

    for seed in 0..seed_count() {
        let bytes = link_stream(seed, 12);

        let mut ours = Term::new(cols, rows);
        ours.advance(&bytes, 0);
        let mut rio = Crosswords::new(
            Size {
                cols: cols as usize,
                rows: rows as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio, &bytes);
        let mut wez = wez_term(&bytes, cols, rows);

        for row in 0..rows {
            for col in 0..cols {
                let a = our_link(&ours, col, row);
                let b = rio_link(&rio, usize::from(col), i32::from(row));
                let c = wez_link(&mut wez, col, row);
                compared += 1;
                ours_linked += u64::from(a.is_some());
                rio_linked += u64::from(b.is_some());
                wez_linked += u64::from(c.is_some());

                if a == b && b == c {
                    continue;
                }
                if b == c {
                    our_bugs += 1;
                    if first_bug.is_none() {
                        first_bug = Some(format!(
                            "seed {seed}, row {row} col {col}: наш {a:?}, оба эталона {b:?}"
                        ));
                    }
                } else if a == b || a == c {
                    one_sided += 1;
                } else {
                    witnesses_differ += 1;
                }
            }
        }
    }

    println!(
        "hyperlinks over {} сидов: ячеек сравнено {compared}, со ссылкой у нас {ours_linked}, \
         у rio {rio_linked}, у wez {wez_linked}; наших багов {our_bugs}, односторонних \
         {one_sided}, эталоны расходятся между собой {witnesses_differ}",
        seed_count()
    );

    // The plausibility gate, not a formality: without it every assertion below passes on a
    // corpus that carries no links at all.
    assert!(
        ours_linked > compared / 20,
        "only {ours_linked} of {compared} cells carry a link — the corpus or the reader has \
         stopped producing them, and agreement over nothing is not agreement"
    );
    assert_eq!(
        our_bugs,
        0,
        "we differ from both witnesses where they agree — first: {}",
        first_bug.unwrap_or_default()
    );
}

// ------------------------------------- A11: libghostty as a third witness ---
//
// The oracle has had two witnesses since A8, and the consensus rule leans on their being
// independent lineages: `rio` carries alacritty's architecture, `wezterm` is its own. A
// third would strengthen every verdict, and the only candidate that is a *third* lineage is
// ghostty — `alacritty` itself would be `rio`'s relative and prove nothing.
//
// Feature-gated because it needs a Zig toolchain; a plain `cargo test` here must not demand
// one. See `tests/throughput.rs` for the recipe.

/// What `libghostty` reports for each cell of a shell-shaped OSC 133 stream.
///
/// **A probe, not a gate, and deliberately so.** A6 recorded that `C`, `D`, block boundaries,
/// the exit code and the prompt column are witnessed by nobody: `rio` has no semantic model
/// and `wezterm`'s default is indistinguishable from its mark. `libghostty` exposes
/// `CellSemanticContent` with an `Output` state, which *reads* like the missing witness for
/// `C` — and reading is not measuring. This prints what it actually reports so the question
/// is settled by the output rather than by the enum's spelling.
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run explicitly with --features ghostty -- --ignored --nocapture"]
fn probe_ghostty_semantic_zones() {
    use libghostty_vt::screen::CellSemanticContent;
    use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};

    let (cols, rows) = (20u16, 6u16);
    let mut term = Terminal::new(Options {
        cols,
        rows,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    // One command's worth of the four markers, in the order a shell emits them.
    term.vt_write(b"\x1b]133;A\x07$ \x1b]133;B\x07ls -l\r\n");
    term.vt_write(b"\x1b]133;C\x07file one\r\nfile two\r\n");
    term.vt_write(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");

    for row in 0..rows {
        let mut line = String::new();
        for col in 0..cols {
            let cell = term
                .grid_ref(Point::Active(PointCoordinate {
                    x: col,
                    y: u32::from(row),
                }))
                .and_then(|r| r.cell());
            let tag = match cell.and_then(|c| c.semantic_content()) {
                Ok(CellSemanticContent::Prompt) => 'P',
                Ok(CellSemanticContent::Input) => 'I',
                Ok(CellSemanticContent::Output) => 'O',
                Err(_) => '?',
            };
            line.push(tag);
        }
        println!("row {row}: {line}");
    }
    println!("P = prompt (133;A), I = input (133;B), O = output (133;C), ? = the reader errored.");

    // **The A5 test, and it is not optional.** `Output` reads like a verdict, but if it is
    // also what an untouched cell reports then it is a default wearing a verdict's name, and
    // a witness whose answer never changes is not a witness. Same stream shape, no OSC 133
    // in it at all.
    let mut bare = Terminal::new(Options {
        cols,
        rows,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    bare.vt_write(b"$ ls -l\r\nfile one\r\nfile two\r\n$ ");
    for row in 0..rows {
        let mut line = String::new();
        for col in 0..cols {
            let cell = bare
                .grid_ref(Point::Active(PointCoordinate {
                    x: col,
                    y: u32::from(row),
                }))
                .and_then(|r| r.cell());
            line.push(match cell.and_then(|c| c.semantic_content()) {
                Ok(CellSemanticContent::Prompt) => 'P',
                Ok(CellSemanticContent::Input) => 'I',
                Ok(CellSemanticContent::Output) => 'O',
                Err(_) => '?',
            });
        }
        println!("no-osc133 row {row}: {line}");
    }
    println!(
        "If these read O as well, `Output` is the default and witnesses nothing on its own — \
         the comparison must then be restricted to cells that hold text and to the P/I states, \
         exactly as A5 restricted the mode axis to engines whose answer moves."
    );
}

/// Input rows read by `libghostty` — the third witness, in the shape the other two use.
#[cfg(feature = "ghostty")]
fn ghostty_input_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use libghostty_vt::screen::CellSemanticContent;
    ghostty_semantic_rows(bytes, cols, rows, CellSemanticContent::Input)
}

/// The same reader asking for `Prompt`. R1c / ORA-41: the two plausibility assertions in
/// `input_rows_agree_under_two_witnesses` counted `Input` only, so half of what the test
/// claims to read — `Prompt` — was asserted by nothing and appeared solely in two `#[ignore]`d
/// probe dumps. Split out of `ghostty_input_rows` rather than copied, so the two states cannot
/// drift apart in how a row is read.
#[cfg(feature = "ghostty")]
fn ghostty_prompt_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<bool> {
    use libghostty_vt::screen::CellSemanticContent;
    ghostty_semantic_rows(bytes, cols, rows, CellSemanticContent::Prompt)
}

#[cfg(feature = "ghostty")]
fn ghostty_semantic_rows(
    bytes: &[u8],
    cols: u16,
    rows: u16,
    want: libghostty_vt::screen::CellSemanticContent,
) -> Vec<bool> {
    use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};

    let mut term = Terminal::new(Options {
        cols,
        rows,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    term.vt_write(bytes);
    (0..rows)
        .map(|row| {
            (0..cols).any(|col| {
                term.grid_ref(Point::Active(PointCoordinate {
                    x: col,
                    y: u32::from(row),
                }))
                .and_then(|r| r.cell())
                .and_then(|c| c.semantic_content())
                .is_ok_and(|s| s == want)
            })
        })
        .collect()
}

/// The `B` axis with two witnesses instead of one — which is what turns it into a gate.
///
/// `input_rows_are_a_question_not_a_verdict` says why it could not be gated: `rio` parses
/// `133;B` and discards it, so wezterm was the only witness, and one witness cannot convict.
/// `libghostty` is a second, and a *third lineage* — ghostty rather than alacritty's, which
/// is the property the consensus rule needs and which `alacritty` itself could never supply.
///
/// The consensus rule as everywhere: we differ from both while they agree is our bug. The
/// known shape is kept out of it explicitly — an empty command puts `B` where the prompt
/// ended, so `input_start` sits on a row with no Input cell for a per-cell reader to find,
/// and both witnesses miss it for the same structural reason rather than by accident.
#[cfg(feature = "ghostty")]
#[test]
fn input_rows_agree_under_two_witnesses() {
    let (mut compared, mut mine_total, mut wez_total, mut ghostty_total) = (0u64, 0u64, 0u64, 0u64);
    let (mut wez_prompt_total, mut ghostty_prompt_total) = (0u64, 0u64);
    let (mut our_bugs, mut witnesses_differ, mut empty_command) = (0u64, 0u64, 0u64);
    let mut first_bug: Option<String> = None;

    for seed in 0..seed_count() {
        let bytes = prompt_stream(seed, PROMPT_COMMANDS);
        let mine = our_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let ghostty = ghostty_input_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let prompt = our_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wrapped_into = wrapped_into_row(&bytes, SWEEP_COLS, SWEEP_ROWS);
        // R1c / ORA-41: the `Prompt` half, counted so it can be asserted below.
        let wez_prompt = wez_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let ghostty_prompt = ghostty_prompt_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);

        for row in 0..SWEEP_ROWS as usize {
            compared += 1;
            mine_total += u64::from(mine[row]);
            wez_total += u64::from(wez[row]);
            ghostty_total += u64::from(ghostty[row]);
            wez_prompt_total += u64::from(wez_prompt[row]);
            ghostty_prompt_total += u64::from(ghostty_prompt[row]);

            if wez[row] != ghostty[row] {
                witnesses_differ += 1;
                continue;
            }
            if mine[row] == wez[row] {
                continue;
            }
            // The characterised shape, excluded structurally rather than sampled.
            if mine[row] && (prompt[row] || wrapped_into[row]) {
                empty_command += 1;
                continue;
            }
            our_bugs += 1;
            if first_bug.is_none() {
                first_bug = Some(format!(
                    "seed {seed} row {row}: наш {}, оба эталона {}",
                    mine[row], wez[row]
                ));
            }
        }
    }

    eprintln!(
        "input rows, два свидетеля, {} сидов: строк сравнено {compared}, у нас {mine_total}, \
         у wezterm {wez_total}, у libghostty {ghostty_total}; промпта у wezterm \
         {wez_prompt_total}, у libghostty {ghostty_prompt_total}; наших багов {our_bugs}, \
         пустых команд {empty_command}, эталоны расходятся между собой {witnesses_differ}",
        seed_count()
    );

    // A11's finding, applied: `Output` is libghostty's default, so only `Input` and `Prompt`
    // carry information. If this reader stopped producing them the sweep would report
    // agreement over nothing, exactly as A5's deaf engines did.
    //
    // **R1c / ORA-41: both halves, not one.** Until now these two lines counted `Input` alone
    // — `Prompt` appeared only inside the two `#[ignore]`d probe dumps and no run asserted it,
    // so a reader that had gone blind to `Prompt` passed here in silence. Four assertions, one
    // per witness per state, and each is independently blindable: forcing any single reader to
    // a constant reddens exactly its own line and no other, which is the property that makes
    // four assertions worth more than two (verified by injection, R1-23).
    assert!(
        ghostty_total > 0,
        "читатель libghostty не увидел ни одной строки ввода"
    );
    assert!(
        wez_total > 0,
        "читатель wezterm не увидел ни одной строки ввода"
    );
    assert!(
        ghostty_prompt_total > 0,
        "читатель libghostty не увидел ни одной строки промпта"
    );
    assert!(
        wez_prompt_total > 0,
        "читатель wezterm не увидел ни одной строки промпта"
    );
    assert_eq!(
        our_bugs,
        0,
        "мы расходимся с обоими свидетелями там, где они согласны — первый: {}",
        first_bug.unwrap_or_default()
    );
}

// ------------------- A12: a third lineage breaks the attribute ties ---------
//
// `attributes_agree_under_the_consensus_rule` counts **177 699** cells over 2000 seeds where
// `rio` and `wezterm` disagree *with each other*. The rule is written for two witnesses and
// on those cells it cannot convict, so they carry no verdict at all — the oracle's largest
// blind spot, bigger than everything else it reports put together.
//
// A third independent lineage adjudicates them 2-1. The case that matters is the one the
// two-witness rule cannot reach however many seeds are added: `libghostty` siding with the
// witness **we** differ from. That is a bug of ours the existing structure is blind to by
// construction, not by sampling.
//
// A separate pass rather than a third arm of the existing rule, for the reason A6 gives:
// changing the consensus would move every count recorded for A1, A3, A4 and A8. (R1c moved
// all four by widening the alphabet instead; the argument for keeping the *consensus rule*
// itself unchanged is untouched by that.)

/// One cell's attributes as `libghostty` holds them, in the shape the other three use.
#[cfg(feature = "ghostty")]
fn ghostty_attrs(term: &libghostty_vt::terminal::Terminal, col: u16, row: u16) -> Attrs {
    use libghostty_vt::style::Underline;
    use libghostty_vt::terminal::{Point, PointCoordinate};

    let Ok(style) = term
        .grid_ref(Point::Active(PointCoordinate {
            x: col,
            y: u32::from(row),
        }))
        .and_then(|r| r.style())
    else {
        return Attrs::default();
    };
    Attrs {
        bold: style.bold,
        dim: style.faint,
        italic: style.italic,
        underline: style.underline != Underline::None,
        strike: style.strikethrough,
        hidden: style.invisible,
    }
}

/// **The positive control, and the pass may not be read without it.**
///
/// The whole point of this axis is the cells where the other two disagree, so a reader that
/// silently returns `Attrs::default()` would side with whichever witness happens to be
/// unstyled and manufacture verdicts out of its own blindness. Prove it sees each of the six
/// and prove it sees them off.
#[cfg(feature = "ghostty")]
#[test]
fn the_ghostty_attribute_reader_actually_sees_attributes() {
    use libghostty_vt::terminal::{Options, Terminal};
    let mut term = Terminal::new(Options {
        cols: 20,
        rows: 3,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    term.vt_write(b"\x1b[1;2;3;4;8;9mx\x1b[0my");

    let styled = ghostty_attrs(&term, 0, 0);
    assert!(styled.bold, "bold unseen");
    assert!(styled.dim, "dim unseen");
    assert!(styled.italic, "italic unseen");
    assert!(styled.underline, "underline unseen");
    assert!(styled.strike, "strike unseen");
    assert!(styled.hidden, "hidden unseen");
    assert_eq!(
        ghostty_attrs(&term, 1, 0),
        Attrs::default(),
        "the reader is stuck on — a cell after SGR 0 still reads styled"
    );
}

/// The adjudication: what the third witness makes of the cells the other two split on.
#[cfg(feature = "ghostty")]
#[test]
fn attribute_ties_are_broken_by_a_third_lineage() {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let (mut ties, mut we_are_with_the_majority, mut three_ways) = (0u64, 0u64, 0u64);
    let (mut known_sgr21, mut known_intensity, mut known_blank_pen) = (0u64, 0u64, 0u64);
    let mut against_us: Vec<String> = Vec::new();

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio_term, &bytes);

        let wez = wez_attr_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);

        let mut ghostty_term = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        ghostty_term.vt_write(&bytes);

        for row in 0..SWEEP_ROWS {
            for col in 0..SWEEP_COLS {
                let mine = our_attrs(&mine_term, col, row);
                let rio = rio_attrs(&rio_term, usize::from(col), usize::from(row));
                let wez = wez[usize::from(row)][usize::from(col)];
                // Only the ties. Everything else already has a verdict from the two-witness
                // rule, and re-deciding it here would be a second opinion on a settled case.
                if rio == wez {
                    continue;
                }
                ties += 1;

                let ghostty = ghostty_attrs(&ghostty_term, col, row);
                let majority = if ghostty == rio {
                    Some(rio)
                } else if ghostty == wez {
                    Some(wez)
                } else {
                    None
                };
                match majority {
                    None => three_ways += 1,
                    Some(m) if m == mine => we_are_with_the_majority += 1,
                    // The characterised A12 signature: the majority carries an underline we
                    // do not and everything else matches. Minimised to a single code by
                    // `probe_which_sgr_the_third_witness_splits_on` — `SGR 21`, which
                    // `term.rs` has no arm for at all. Excluded from the gate the way A1's
                    // blank-pen signature and B3's deferred-wrap one are: a permanently red
                    // test gates nothing, and the choice of *which* reading to implement is
                    // the owner's. Recorded in `oracle-divergences.md` (A12).
                    Some(m)
                        if m.underline
                            && !mine.underline
                            && Attrs {
                                underline: false,
                                ..m
                            } == mine =>
                    {
                        known_sgr21 += 1;
                    }
                    // **The second signature, and it is the reason this pass reports rather
                    // than convicts.** The majority carries `bold` beside `dim` where we
                    // carry `dim` alone — which is A1, a fix *this oracle produced*: ECMA-48
                    // spells intensity as three states (1 increased, 2 decreased, 22 normal)
                    // and `22` clearing both bits only makes sense under that reading, so
                    // `\e[1m\e[2m` must leave a cell faint and not both at once. wezterm
                    // agrees with us; `rio` and `libghostty` keep both bits.
                    //
                    // So two engines out of three outvote a change made *because* the
                    // standard says so. A majority is a question, not a verdict — the two
                    // are different lineages here, so this is not even shared ancestry, just
                    // two independent implementations making the same call. "A reference is
                    // not the truth" applies to a majority exactly as it applies to one witness.
                    Some(m)
                        if m.bold
                            && m.dim
                            && (mine.bold ^ mine.dim)
                            && Attrs {
                                bold: mine.bold,
                                dim: mine.dim,
                                ..m
                            } == mine =>
                    {
                        known_intensity += 1;
                    }
                    // A1's own blank-pen signature, asked here too. The two-witness rule
                    // only consults it once `rio == wez`, so on a tie it was never applied —
                    // and a tie is all this pass looks at.
                    // A1's blank-pen signature, asked here too — the two-witness rule only
                    // consults it once `rio == wez`, so on a tie it was never applied, and a
                    // tie is all this pass looks at. Both directions count: after B5 a
                    // scrolled-in blank carries our pen, so the mirror — we and `rio` hold
                    // the pen where the other two hold nothing — is the same difference seen
                    // from the other side.
                    Some(m)
                        if is_known_blank_pen_divergence(&ours(&mine_term, col, row), mine, m)
                            || is_known_blank_pen_divergence(
                                &ours(&mine_term, col, row),
                                m,
                                mine,
                            ) =>
                    {
                        known_blank_pen += 1;
                    }
                    Some(_) => {
                        if against_us.len() < 6 {
                            let text = ours(&mine_term, col, row);
                            against_us.push(format!(
                                "seed {seed} row {row} col {col} текст {text:?}\n     наш   {mine:?}\n     rio   {rio:?}\n     wez   {wez:?}\n     ghost {ghostty:?}"
                            ));
                        }
                    }
                }
            }
        }
    }

    let against = ties
        - we_are_with_the_majority
        - three_ways
        - known_sgr21
        - known_intensity
        - known_blank_pen;
    println!(
        "attribute ties over {} сидов: ничьих между rio и wezterm {ties}, из них большинство \
         за нас {we_are_with_the_majority}, известных (SGR 21) \
         {known_sgr21}, известных (интенсивность, A1) {known_intensity}, известных (перо на пустой, A1) \
         {known_blank_pen}, против нас \
         необъяснённых {against}, раскол на троих {three_ways}",
        seed_count()
    );

    // The plausibility gate: this pass exists to adjudicate ties, and a corpus or a reader
    // that stopped producing them would report a clean sweep over nothing.
    assert!(
        ties > 0,
        "ничьих не нашлось — свидетели перестали расходиться, и арбитраж пуст"
    );

    // **A gate, and only because every shape is now named.** Four separations account for
    // all 5675 ties: `SGR 21` (decided against implementing — A13), the intensity question
    // in both orders, the blank-cell pen, and the majority simply agreeing with us. Nothing
    // is left over, so an unnamed cell arriving here is new and is a bug of ours until
    // characterised.
    //
    // **Two of those are not verdicts against us, and that is the finding rather than a
    // softening.** On the intensity shape the majority stands against a change *this oracle
    // produced*: A1 established from ECMA-48 that intensity is one axis of three states, we
    // and `wezterm` implement it, `rio` and `libghostty` keep both bits. Convicting on 2-1
    // would have reverted A1. A majority is a question exactly as one witness was — the two
    // agreeing engines are independent lineages here, so it is not even shared ancestry.
    // **Reported, not gated, and the number says why — re-measured by `R4f`, because both
    // figures had gone stale and the second was the load-bearing one.** This paragraph read
    // *"at 64 seeds every tie is named and this would gate; at 2000 seeds 7 of 177 699 are
    // not"*. On the tree as of 2026-08-18 it is **3 uncharacterised of 5 945 at 64 seeds** and
    // **60 of 170 897 at 2000** — so the default corpus would *also* stand red were this
    // gated, and the case for reporting is stronger than when it was written, not weaker.
    // Gating would either stand red or need an allowance, and an allowance is the tool bent
    // to fit the answer, which section 1 forbids outright.
    //
    // The remainder was one shape when it was 7: we alone keep `bold` where `rio` and
    // `libghostty` have cleared it and `wezterm` is with us. A single follow-on code does not
    // reproduce it — the probe walks `\e[1m` against every candidate and nothing but `0` and
    // `22` clears bold anywhere — so it needs a multi-step minimisation, and that is still the
    // next piece of work. **At 60 it is no longer only that shape**: `R4f`'s run shows at
    // least an underline direction as well (`seed 18`, ours and wezterm underlined against rio
    // and libghostty). Re-characterising it is filed, not done here.
    //
    // **Two of the named shapes are not verdicts against us, which is the finding rather
    // than a softening.** On intensity the majority stands against a change *this oracle
    // produced*: A1 established from ECMA-48 that intensity is one axis of three states, we
    // and `wezterm` implement it, `rio` and `libghostty` keep both bits. Convicting on 2-1
    // would have reverted A1. A majority is a question exactly as one witness was, and the
    // two agreeing here are independent lineages, so it is not even shared ancestry.
    if !against_us.is_empty() {
        println!(
            "неохарактеризованные ({against}):\n{}",
            against_us.join("\n")
        );
    }
}

/// Which SGR the third witness splits us on — minimised, one code at a time.
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run with --features ghostty -- --ignored --nocapture"]
fn probe_which_sgr_the_third_witness_splits_on() {
    use libghostty_vt::terminal::{Options as GO, Terminal as GT};
    // `1;` first, so "21 clears bold" and "21 draws a double underline" are
    // distinguishable: without a bold to clear, both readings look like doing nothing.
    // `21` first, then each code in turn: what clears the double underline for them and
    // not for us is the question, and only a follow-on code can answer it.
    for code in [0u32, 2, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 39] {
        let bytes = format!("\x1b[1m\x1b[{code}mx").into_bytes();
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);
        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, &bytes);
        let wez = wez_attr_grid(&bytes, SWEEP_COLS, SWEEP_ROWS)[0][0];
        let mut g = GT::new(GO {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty");
        g.vt_write(&bytes);
        let mine = our_attrs(&mine_term, 0, 0);
        let rio = rio_attrs(&rio_term, 0, 0);
        let gh = ghostty_attrs(&g, 0, 0);
        let split = mine != wez || mine != gh || mine != rio;
        println!(
            "SGR {code:<3}{} наш u={} b={} | rio u={} b={} | wez u={} b={} | ghost u={} b={}",
            if split { " ★" } else { "  " },
            mine.underline as u8,
            mine.bold as u8,
            rio.underline as u8,
            rio.bold as u8,
            wez.underline as u8,
            wez.bold as u8,
            gh.underline as u8,
            gh.bold as u8,
        );
    }
    println!("★ = кто-то из четверых не согласен; u = underline, b = bold");
}

/// B7: a logical line whose text ends exactly at the new width, with the caret one past
/// it on a trailing blank. Narrow the window so it splits, widen it back, and ask each
/// engine where the caret is.
///
/// **This axis is decided by majority, not unanimity, and that is a deliberate departure
/// from the consensus rule the other axes use.** The witnesses split three to one — rio,
/// alacritty and qwertty put the caret back at the line's end, wezterm leaves it on the
/// row below — so "only when they all agree" would leave the case unowned forever. Two
/// of the three are one lineage (`rio-vt` is alacritty's fork), so by lineage it is two
/// to one; both countings give the same answer, which is why the departure costs nothing
/// here. `oracle-divergences.md`, B7, records the whole table.
#[test]
fn the_caret_comes_back_from_a_split_at_the_new_width_as_the_majority_brings_it() {
    for (name, body) in [
        ("last cell printable", "P".repeat(72)),
        ("last cell a space", format!("{} ", "P".repeat(71))),
    ] {
        let bytes = body.as_bytes();
        const W: u16 = 81;
        const N: u16 = 71;

        let mut mine = Term::new(W, 13);
        mine.advance(bytes, 0);
        mine.resize(N, 11);
        let mine_narrow = our_cursor(&mine);
        mine.resize(W, 13);
        let mine_cursor = our_cursor(&mine);
        let mine_row0 = (0..W)
            .map(|c| ours(&mine, c, 0))
            .collect::<Vec<_>>()
            .concat();

        let mut rio = Crosswords::new(
            Size {
                cols: W as usize,
                rows: 13,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        let mut parser = Processor::default();
        parser.advance(&mut rio, bytes);
        rio.resize::<Size>(Size {
            cols: N as usize,
            rows: 11,
        });
        let rio_narrow = rio_cursor(&rio);
        rio.resize::<Size>(Size {
            cols: W as usize,
            rows: 13,
        });
        let rio_cursor = rio_cursor(&rio);
        let rio_row0 = (0..W)
            .map(|c| theirs(&rio, c as usize, 0))
            .collect::<Vec<_>>()
            .concat();

        let mut wez = wez_term(bytes, W, 13);
        let mut wez_narrow = (0u16, 0u16);
        for (cols, rows) in [(N, 11u16), (W, 13)] {
            wez.resize(TerminalSize {
                rows: rows as usize,
                cols: cols as usize,
                pixel_width: 0,
                pixel_height: 0,
                dpi: 0,
            });
            if cols == N {
                let p = wez.cursor_pos();
                wez_narrow = (p.x as u16, p.y as u16);
            }
        }
        let wez_pos = wez.cursor_pos();
        let wez_row0 = wez_cells_of(&mut wez, W, 1)[0].concat();

        struct Shape(u16, u16);
        impl alacritty_terminal::grid::Dimensions for Shape {
            fn total_lines(&self) -> usize {
                usize::from(self.1) + DEFAULT_SCROLLBACK_LIMIT
            }
            fn screen_lines(&self) -> usize {
                usize::from(self.1)
            }
            fn columns(&self) -> usize {
                usize::from(self.0)
            }
        }
        let mut ala = alacritty_terminal::term::Term::new(
            alacritty_terminal::term::Config {
                scrolling_history: DEFAULT_SCROLLBACK_LIMIT,
                ..Default::default()
            },
            &Shape(W, 13),
            alacritty_terminal::event::VoidListener,
        );
        let mut ala_parser: alacritty_terminal::vte::ansi::Processor<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        > = alacritty_terminal::vte::ansi::Processor::new();
        ala_parser.advance(&mut ala, bytes);
        ala.resize(Shape(N, 11));
        let ala_narrow = ala.grid().cursor.point;
        ala.resize(Shape(W, 13));
        let ala_pos = ala.grid().cursor.point;

        let mut qw =
            qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
                qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
                    cols: W as _,
                    rows: 13,
                    ..Default::default()
                }),
            ));
        qw.feed(bytes);
        qw.handler.terminal.resize(N as _, 11);
        let qw_narrow = (
            qw.handler.terminal.screen().cursor.x,
            qw.handler.terminal.screen().cursor.y,
        );
        qw.handler.terminal.resize(W as _, 13);
        let qw_cursor = (
            qw.handler.terminal.screen().cursor.x,
            qw.handler.terminal.screen().cursor.y,
        );

        let _ = (
            mine_narrow,
            rio_narrow,
            ala_narrow,
            qw_narrow,
            wez_narrow,
            rio_row0,
            wez_row0,
        );
        let theirs = [
            ("rio", (rio_cursor.0, rio_cursor.1)),
            (
                "alacritty",
                (ala_pos.column.0 as u16, ala_pos.line.0 as u16),
            ),
            ("qwertty", (qw_cursor.0, qw_cursor.1)),
            ("wezterm", (wez_pos.x as u16, wez_pos.y as u16)),
        ];
        eprintln!(
            "{name}: наш {mine_cursor:?}{}",
            theirs
                .iter()
                .map(|(who, p)| format!(", {who} {p:?}"))
                .collect::<String>()
        );
        // The majority of the witnesses, and how many hold it.
        let mut best = (0usize, mine_cursor);
        for &(_, candidate) in &theirs {
            let votes = theirs
                .iter()
                .filter(|&&(_, other)| other == candidate)
                .count();
            if votes > best.0 {
                best = (votes, candidate);
            }
        }
        assert_eq!(
            mine_cursor,
            best.1,
            "{name}: {} of the four witnesses put the caret at {:?} and we put it at \
             {mine_cursor:?}; row0 {:?}",
            best.0,
            best.1,
            mine_row0.trim_end()
        );
    }
}

// ============ A14 (R2y-01): the consensus rule cannot tell agreement from ============
// ============            coincidence, so the third lineage is asked      ============
//
// `attribute_ties_are_broken_by_a_third_lineage` above reads the cells the two witnesses
// **split** on. This pass reads the other half — the cells they **agree** on, which is
// exactly where the consensus rule convicts us and exactly where `REMEDIATION` §1.9 says
// agreement and coincidence are indistinguishable. Two measured instances (`R2x-04`,
// `R2x-09`) reached the same six bits by unrelated routes, and in both we held the reading
// the majority of engines implement.
//
// **The vocabulary is restated here rather than shared.** `Seen`/`Panel` — R4e's reader
// registry, with `Is`/`Absent`/`Blind`/`Pinned` — lives in `semantics.rs`, and `oracle.rs`
// and `semantics.rs` are separate integration test targets: a type in one is not visible in
// the other. Moving the registry into `tests/attrs/mod.rs` would change what `semantics.rs`
// compiles, which is not this session's to do. Filed as `R4f-01`.
//
// **What corroboration is and is not, and the distinction is the whole of the instrument's
// limit.** A third lineage adjudicates the *answer*, never the *route*. `Corroborated`
// raises a 2-1 to a 3-1 and says nothing about whether the three arrived by one mechanism —
// `R2x-04`'s own cells are corroborated (measured below) and are still a coincidence of two
// mechanisms in the two witnesses. What the reader can say with authority is the negative:
// `WeAreNotAlone` means the "consensus" is 2-2 and convicts nobody, and `ThreeWays` means
// the two witnesses' agreement is not a shared reading of the standard.

/// How a two-witness agreement against us looks to the third lineage.
#[cfg(feature = "ghostty")]
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Corroboration {
    /// Three independent lineages hold one reading and we hold another. A real 3-1.
    Corroborated,
    /// The third lineage reads the cell the way **we** do. The witnesses' agreement is a
    /// 2-2 split, and the consensus rule would convict us on a tie.
    WeAreNotAlone,
    /// Three answers among the four. The two witnesses agree, but not as a shared reading —
    /// which is the shape `R2x-09` has.
    ThreeWays,
}

/// The adjudication, for one reading the two witnesses already agree on. Generic over the
/// axis: `Attrs` for A1's six flags, and a row's ink partition for `A15` below.
#[cfg(feature = "ghostty")]
fn corroborate<T: PartialEq>(mine: T, witnesses: T, third: T) -> Corroboration {
    if third == witnesses {
        Corroboration::Corroborated
    } else if third == mine {
        Corroboration::WeAreNotAlone
    } else {
        Corroboration::ThreeWays
    }
}

/// **R5-02: whether our reading of a cell is the engine's answer or the reader's silence.**
///
/// `our_attrs` answers `Attrs::default()` both when the engine holds a plain cell and when
/// `Term::cell` declines to report the cell at all — a space with a default background.
/// `occupies_row` admits `UNDERLINE`, `STRIKE` and `OVERLINE` on such a space, so for those
/// axes the accessor's silence *is* the engine's answer: had the bit been set, the cell
/// would have been reported. For `bold`, `dim`, `italic` and `hidden` it cannot see the bit
/// on such a cell at all (`attrs::our_attrs_expressible_on_an_unreported_blank` is the
/// per-axis statement; R4f-02's background control is the measurement behind it). So a
/// divergence from the witnesses is a fact about the engine iff the cell is reported, or
/// every axis the witnesses set is one the silence still answers for.
#[cfg(feature = "ghostty")]
fn our_reading_is_authoritative(term: &Term, col: u16, row: u16, witnesses: Attrs) -> bool {
    if term.cell(col, row).is_some() {
        return true;
    }
    let e = attrs::our_attrs_expressible_on_an_unreported_blank();
    // The part of the witnesses' reading that sits on axes the unreported blank cannot
    // answer for. Empty means the whole divergence is on axes where silence is an answer.
    let unanswerable = Attrs {
        bold: witnesses.bold && !e.bold,
        dim: witnesses.dim && !e.dim,
        italic: witnesses.italic && !e.italic,
        underline: witnesses.underline && !e.underline,
        strike: witnesses.strike && !e.strike,
        hidden: witnesses.hidden && !e.hidden,
    };
    unanswerable == Attrs::default()
}

/// **The pass `REMEDIATION` §1.9 asks for, over the cells where the two witnesses agree.**
///
/// It reads *every* such cell, including the ones the two named filters absorb before the
/// gate sees them — `is_known_blank_pen_divergence` and `is_pen_on_a_blank_the_witnesses_
/// cleared`. That is deliberate and it is METHOD §6: on the tree as it stands
/// `attributes_agree_under_the_consensus_rule` reports **0 bugs of ours**, so a reader that
/// looked only at cells surviving the filters would see nothing and report `0 vs 0`. The
/// filters are where the coincidences went; that is where the question lives.
///
/// **Reported, not gated, and it inherits the reason from the pass above** (`A12`): at 64
/// seeds this pass names every cell it sees, but the corpus is a moving thing and a gate that
/// reddens the default run for a remainder nobody has characterised is the tool bent to fit
/// the answer. What is asserted is that the reader reaches both verdicts on a real corpus —
/// a corroboration reader stuck on "corroborated" would silently green-light every future
/// conviction, and one stuck on "not alone" would silently excuse every real defect.
///
/// **R5-02 — `WeAreNotAlone` is reported as a lineage fact only where our reading is one.**
/// The count this pass published as *"libghostty leaves the blank unpainted exactly as we
/// do — a 2-2 split between lineages"* was measured against R4f-02's background control and
/// found to be §1.9's coincidence on the *adjudicator*: on the scroll family `mt-core`
/// **paints** the pen and libghostty does not, so `third == mine` held because our accessor
/// declined to report a cell the engine painted while libghostty painted nothing — two
/// unrelated routes to `default`. The split is per axis (`our_reading_is_authoritative`):
/// an unreported blank still answers for `underline`/`strike`, and cannot answer for
/// `bold`/`dim`/`italic`/`hidden`. Measured at 64 seeds the honest count is **0 readable,
/// 758 reader-blind** — the old 759 was never a lineage fact at all, and the four-engine
/// reading of the scroll family is 3-1 **with us in the majority**, exactly as the row said.
#[cfg(feature = "ghostty")]
#[test]
fn attribute_agreement_is_corroborated_by_a_third_lineage() {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let (mut agreements, mut corroborated, mut not_alone, mut three_ways) =
        (0u64, 0u64, 0u64, 0u64);
    // The same counts again, restricted to the cells the named filters take out of the gate.
    let (mut filtered_corroborated, mut filtered_not_alone, mut filtered_three_ways) =
        (0u64, 0u64, 0u64);
    // R5-02: `WeAreNotAlone` cells where our `default` is the reader's silence rather than
    // the engine's answer (`our_reading_is_authoritative`). Counted apart because they are
    // not a lineage fact — libghostty painted nothing and our accessor declined to report
    // what the engine painted, two unrelated routes to one reading (§1.9, on the adjudicator).
    let (mut not_alone_reader_blind, mut filtered_not_alone_reader_blind) = (0u64, 0u64);
    let mut corroborated_examples: Vec<String> = Vec::new();

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);

        let size = Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        };
        let mut rio_term = Crosswords::new(
            size,
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, &bytes);

        let wez = wez_attr_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);

        let mut ghostty_term = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        ghostty_term.vt_write(&bytes);

        for row in 0..SWEEP_ROWS {
            for col in 0..SWEEP_COLS {
                let mine = our_attrs(&mine_term, col, row);
                let rio = rio_attrs(&rio_term, usize::from(col), usize::from(row));
                let wez = wez[usize::from(row)][usize::from(col)];
                // Only the agreements against us. The splits are `A12`'s, above.
                if rio != wez || mine == rio {
                    continue;
                }
                agreements += 1;

                let text = ours(&mine_term, col, row);
                let filtered = is_known_blank_pen_divergence(&text, mine, rio)
                    || is_pen_on_a_blank_the_witnesses_cleared(&text, mine, rio);

                match corroborate(mine, rio, ghostty_attrs(&ghostty_term, col, row)) {
                    Corroboration::Corroborated => {
                        corroborated += 1;
                        filtered_corroborated += u64::from(filtered);
                        if corroborated_examples.len() < 6 {
                            corroborated_examples.push(format!(
                                "seed {seed} row {row} col {col} текст {text:?} фильтр {filtered}\n     наш   {mine:?}\n     трое  {rio:?}"
                            ));
                        }
                    }
                    Corroboration::WeAreNotAlone => {
                        if our_reading_is_authoritative(&mine_term, col, row, rio) {
                            not_alone += 1;
                            filtered_not_alone += u64::from(filtered);
                        } else {
                            not_alone_reader_blind += 1;
                            filtered_not_alone_reader_blind += u64::from(filtered);
                        }
                    }
                    Corroboration::ThreeWays => {
                        three_ways += 1;
                        filtered_three_ways += u64::from(filtered);
                    }
                }
            }
        }
    }

    println!(
        "attribute agreement over {} сидов: согласий эталонов против нас {agreements}, из них \
         подтверждено третьей линией {corroborated} (под фильтрами {filtered_corroborated}), \
         третья линия с нами — согласие мнимое {not_alone} (под фильтрами {filtered_not_alone}), \
         слепые для нашего читателя — не факт о линиях (R5-02) {not_alone_reader_blind} (под \
         фильтрами {filtered_not_alone_reader_blind}), \
         раскол на троих {three_ways} (под фильтрами {filtered_three_ways})",
        seed_count()
    );
    if !corroborated_examples.is_empty() {
        println!(
            "подтверждённые (3-1 против нас):\n{}",
            corroborated_examples.join("\n")
        );
    }

    // The plausibility gate. A corpus or a reader that stopped producing agreements would
    // report a clean sweep over nothing — METHOD §6's `0 vs 0`.
    assert!(
        agreements > 0,
        "эталоны ни разу не сошлись против нас — арбитражу нечего читать"
    );

    // **Both verdicts, from one corpus.** This is the control and it is structural rather
    // than hand-built: the same reader answers `Corroborated` on some cells of this corpus
    // and `WeAreNotAlone` on others, so it is stuck on neither. The hand-built pair with a
    // known cause is `the_corroboration_reader_tells_a_coincidence_from_a_three_way_agreement`.
    //
    // **R5-02 changed what this can ask of the corpus.** Measured at 64 seeds, *every*
    // `WeAreNotAlone` cell is in the reader-blind class — 758 blind, 0 authoritative — so
    // demanding a readable one here would gate on a cell the corpus does not contain. The
    // split classifier's own both-directions control is hand-built in the control test
    // below instead; what stays structural is that the corroboration reader reaches both
    // `Corroborated` and `WeAreNotAlone` (in either class) on one corpus.
    assert!(
        corroborated > 0 && not_alone + not_alone_reader_blind > 0,
        "арбитр застрял на одном ответе: подтверждено {corroborated}, согласие мнимое \
         {not_alone} (+ слепых {not_alone_reader_blind})"
    );
}

/// **The positive control, hand-built, and it is the deliverable rather than an extra**
/// (METHOD §6). An adjudicator that cannot say *"these two agree for unrelated reasons"* is
/// the same nothing as no adjudicator, and one that says it everywhere excuses every real
/// defect. Three streams, three causes, three verdicts, and each cause is established
/// independently by a test already in this file.
///
/// - **A coincidence, and the reader fires.** `\e[1;3;8m\e[1;1H\e[L` — `IL` under a pen.
///   rio and wezterm paint the pen into the row they insert; we do not, and neither does
///   libghostty. That is `A1`'s blank-pen signature, the one
///   `is_known_blank_pen_divergence` excludes from the gate — and the third lineage puts it
///   at **2-2**, not 2-1.
/// - **A genuine three-lineage agreement, and the reader stays quiet.** `R2x-04`'s own
///   reduced stream. The two witnesses reach `default` by unrelated routes — `DL` under the
///   pen meeting rio's `DCH` over-erase — and libghostty reaches it too. **So the mechanism
///   is still a coincidence and the answer is still 3-1**, which is precisely the limit
///   written above `Corroboration`: a third lineage adjudicates the answer, not the route.
/// - **Two witnesses agreeing without a shared reading.** `R2x-09`'s committed fixture,
///   where all four engines read `SGR 21` differently and libghostty agrees with neither
///   side. The row said extending this adjudicator *"would have called `R2x-09` in one
///   line"*; this is that line, and it names it `ThreeWays` rather than a conviction.
#[cfg(feature = "ghostty")]
#[test]
fn the_corroboration_reader_tells_a_coincidence_from_a_three_way_agreement() {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    /// All four readings of one cell, built the way every other axis in this file builds them.
    fn four(bytes: &[u8], col: u16, row: u16) -> (Attrs, Attrs, Attrs, Attrs) {
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(bytes, 0);
        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, bytes);
        let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS)[usize::from(row)][usize::from(col)];
        let mut g = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        g.vt_write(bytes);
        (
            our_attrs(&mine_term, col, row),
            rio_attrs(&rio_term, usize::from(col), usize::from(row)),
            wez,
            ghostty_attrs(&g, col, row),
        )
    }

    // 1. The coincidence. Three columns of the inserted row, so this cannot pass on one cell.
    let il_under_a_pen = b"\x1b[1;3;8m\x1b[1;1H\x1b[L";
    for col in 0..3u16 {
        let (mine, rio, wez, gh) = four(il_under_a_pen, col, 0);
        assert_eq!(
            mine,
            Attrs::default(),
            "col {col}: we leave the inserted blank unpainted"
        );
        assert_eq!(
            rio, wez,
            "col {col}: the two witnesses agree, which is what the rule reads"
        );
        assert_ne!(
            rio, mine,
            "col {col}: and they agree against us — the rule would convict"
        );
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::WeAreNotAlone,
            "col {col}: libghostty reads the inserted blank as we do, so the consensus is 2-2"
        );
    }

    // 2. The genuine three-lineage agreement — `R2x-04`'s own reduced stream.
    let r2x04 = b"\x1b[4m\x1b[4M\x1b[7;20H\x1b[3P\x1b[1L\x1b[8;10H\x1b[3P";
    for col in 14..=15u16 {
        let (mine, rio, wez, gh) = four(r2x04, col, 7);
        assert_ne!(
            mine, rio,
            "col {col}: R2x-04's cell is a conviction under the rule"
        );
        assert_eq!(rio, wez, "col {col}: and the two witnesses agree on it");
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::Corroborated,
            "col {col}: the third lineage is with the witnesses — the answer is 3-1 even though \
             the two witnesses reached it by unrelated routes"
        );
    }

    // 3. Two witnesses agreeing without a shared reading — `R2x-09`'s fixture.
    let r2x09 = include_bytes!("fixtures/r2x09-seed-1014.vt");
    for col in 2..=5u16 {
        let (mine, rio, wez, gh) = four(r2x09, col, 2);
        assert_ne!(mine, rio, "col {col}: R2x-09's convicted cell");
        assert_eq!(rio, wez, "col {col}: the witnesses agree");
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::ThreeWays,
            "col {col}: libghostty agrees with neither side, so the agreement is not a shared reading"
        );
    }

    // 4. **R5-02's classifier, both directions by hand** (METHOD §6) — the corpus cannot
    // supply the authoritative direction (0 of 758 at 64 seeds), so it is built here.
    // (a) The coincidence above is the blind class: the pen's bold/italic/hidden are exactly
    // the axes an unreported blank cannot answer for. (b) With a background in the pen the
    // accessor reports the cell and the same divergence becomes a fact about the engine.
    // (c) On an unreported blank a divergence confined to underline is still authoritative —
    // `occupies_row` admits the bit, so the silence itself answers "off". (d) And one on
    // bold is not, which is (a) restated as a single axis.
    let mut blind_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    blind_term.advance(il_under_a_pen, 0);
    let (_, rio, _, _) = four(il_under_a_pen, 0, 0);
    assert!(
        !our_reading_is_authoritative(&blind_term, 0, 0, rio),
        "the inserted blank under a bold/italic/hidden pen must classify as reader-blind"
    );
    let mut seeing_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    seeing_term.advance(b"\x1b[1;3;8;41m\x1b[1;1H\x1b[L", 0);
    assert!(
        our_reading_is_authoritative(&seeing_term, 0, 0, rio),
        "with a background in the pen the accessor reports the cell and the reading is the engine's"
    );
    let blank = Term::new(SWEEP_COLS, SWEEP_ROWS);
    assert!(
        our_reading_is_authoritative(
            &blank,
            0,
            0,
            Attrs {
                underline: true,
                ..Attrs::default()
            }
        ),
        "a divergence confined to underline is answered by the accessor's silence itself"
    );
    assert!(
        !our_reading_is_authoritative(
            &blank,
            0,
            0,
            Attrs {
                bold: true,
                ..Attrs::default()
            }
        ),
        "and one on bold is not"
    );
}

/// **R5 / `R4f-02` — which *mechanism* each lineage paints the pen into.** Diagnostic.
///
/// `is_known_blank_pen_divergence` is keyed on the *shape* of a cell — blank, ours default,
/// theirs not — and says nothing about how the blank got there. A14 then reports 759 cells at
/// 64 seeds where libghostty is with us and 11 where it is not, and the row asks which of the
/// two mt-core is. That question is about a mechanism, so it is answered by naming the
/// mechanisms one at a time rather than by reducing one seed.
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_which_mechanism_paints_the_pen_into_a_blank() {
    for (name, bytes, col, row) in blank_pen_mechanisms() {
        let (mine, rio, wez, gh) = four_attrs(bytes, *col, *row);
        let verdict = if rio == wez && mine != rio {
            format!("{:?}", corroborate(mine, rio, gh))
        } else {
            "witnesses split".to_string()
        };
        // Whether our **public accessor** reports the cell at all. `Screen::cell` returns
        // `None` for a space with a default background whose only attributes cannot be seen
        // on a space, so "we read default" has two causes and this column separates them.
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        let present = if t.cell(*col, *row).is_some() {
            "cell"
        } else {
            "None"
        };
        println!(
            "{name:34} ({col},{row})  наш {} [{present}]  rio {}  wez {}  gh {}   {verdict}",
            flags_of(mine),
            flags_of(rio),
            flags_of(wez),
            flags_of(gh)
        );
    }
}

/// Every way a blank cell is produced in this engine family, each with the cell to read.
/// Grid is `SWEEP_COLS` x `SWEEP_ROWS` = 20x8 throughout.
#[cfg(feature = "ghostty")]
#[allow(clippy::type_complexity)]
fn blank_pen_mechanisms() -> &'static [(&'static str, &'static [u8], u16, u16)] {
    &[
        // --- erasures: the cell is blanked in place, nothing moves ---
        ("EL  erase to end of line", b"ABCDE\x1b[1;3;8m\x1b[1;3H\x1b[K", 5, 0),
        ("ED  erase display", b"ABCDE\r\nFGHIJ\x1b[1;3;8m\x1b[2J", 2, 1),
        ("ECH erase n characters", b"XXXXXXXXXX\x1b[1;3;8m\x1b[1;1H\x1b[5X", 2, 0),
        // --- shifts: the blank arrives at the edge the shift vacates ---
        ("ICH insert n blanks", b"XXXXXXXXXX\x1b[1;3;8m\x1b[1;1H\x1b[5@", 2, 0),
        ("DCH delete n chars", b"XXXXXXXXXX\x1b[1;3;8m\x1b[1;1H\x1b[5P", 17, 0),
        // --- row-level inserts and deletes ---
        ("IL  insert line", b"\x1b[1;3;8m\x1b[1;1H\x1b[L", 2, 0),
        ("DL  delete line", b"\x1b[1;3;8m\x1b[1;1H\x1b[M", 2, 7),
        // --- scrolls: a row leaves the screen and a fresh one arrives ---
        ("LF  scroll up at the bottom", b"A\x1b[1;3;8m\x1b[8;1H\n", 2, 7),
        ("RI  scroll down at the top", b"A\x1b[1;3;8m\x1b[1;1H\x1bM", 2, 0),
        ("LF  scroll inside DECSTBM", b"A\x1b[1;3;8m\x1b[2;5r\x1b[5;1H\n", 2, 4),
        // --- the control: a cell that holds a character under the same pen ---
        ("(control) a written cell", b"\x1b[1;3;8mZ", 0, 0),
        // --- the same mechanisms again with a **non-default background** in the pen ---
        //
        // `Screen::cell` returns `None` for a space whose only attributes cannot be seen on
        // a space (`screen.rs`, `occupies_row`: `ch != ' ' || bg != 0 || flags &
        // {OVERLINE,UNDERLINE,STRIKE,CURSOR_CELL,WIDE_TRAIL}`), and `our_attrs` reads
        // `Attrs::default()` when the accessor says `None`. So bold, dim, italic and conceal
        // on a default-background blank are **invisible to the reader**, whatever the engine
        // stored. Adding `SGR 41` makes `bg != 0`, the accessor returns the cell, and the
        // same six bits become readable — which is how "we do not carry the pen" and "our
        // public accessor does not report it" are told apart.
        ("EL   + bg", b"ABCDE\x1b[1;3;8;41m\x1b[1;3H\x1b[K", 5, 0),
        ("ED   + bg", b"ABCDE\r\nFGHIJ\x1b[1;3;8;41m\x1b[2J", 2, 1),
        ("ECH  + bg", b"XXXXXXXXXX\x1b[1;3;8;41m\x1b[1;1H\x1b[5X", 2, 0),
        ("ICH  + bg", b"XXXXXXXXXX\x1b[1;3;8;41m\x1b[1;1H\x1b[5@", 2, 0),
        ("DCH  + bg", b"XXXXXXXXXX\x1b[1;3;8;41m\x1b[1;1H\x1b[5P", 17, 0),
        ("IL   + bg", b"\x1b[1;3;8;41m\x1b[1;1H\x1b[L", 2, 0),
        ("DL   + bg", b"\x1b[1;3;8;41m\x1b[1;1H\x1b[M", 2, 7),
        ("LF   + bg", b"A\x1b[1;3;8;41m\x1b[8;1H\n", 2, 7),
        ("RI   + bg", b"A\x1b[1;3;8;41m\x1b[1;1H\x1bM", 2, 0),
        ("DECSTBM LF + bg", b"A\x1b[1;3;8;41m\x1b[2;5r\x1b[5;1H\n", 2, 4),
        // --- the wide-pair straddle: seeds 5 and 41 reduced to three ops ---
        ("wide char will not fit at col 19", b"\x1b[8m\x1b[7;20H\xe6\x9c\xac", 19, 6),
        ("wide char will not fit, + bg", b"\x1b[8;41m\x1b[7;20H\xe6\x9c\xac", 19, 6),
        // --- an underline pen, which `occupies_row` *does* let through ---
        ("LF   under an underline pen", b"A\x1b[4m\x1b[8;1H\n", 2, 7),
        // --- the sweep's own corroborated cells, reduced, with and without the bg control ---
        (
            "seed 10 reduced",
            b"\x1b[8m \x1b[8;19H\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\x1b[2M\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\r\n",
            0,
            6,
        ),
        (
            "seed 10 reduced + bg",
            b"\x1b[8;41m \x1b[8;19H\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\x1b[2M\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\r\n",
            0,
            6,
        ),
        ("seed 11 reduced", b"\x1b[2;7r\x1b[2m\x1b[4;15H\x1b[4M\xe6\x97\xa5\x1b[2L", 0, 5),
        ("seed 11 reduced + bg", b"\x1b[2;7r\x1b[2;41m\x1b[4;15H\x1b[4M\xe6\x97\xa5\x1b[2L", 0, 5),
        ("seed 41 reduced", b"\x1b[8m\x1b[4;19Ho\xe6\x9c\xac", 19, 3),
        ("seed 41 reduced + bg", b"\x1b[8;41m\x1b[4;19Ho\xe6\x9c\xac", 19, 3),
    ]
}

/// All four readings of one cell. The same construction every axis in this file uses; kept
/// beside the table so the probe and the pinned test below cannot drift apart.
#[cfg(feature = "ghostty")]
fn four_attrs(bytes: &[u8], col: u16, row: u16) -> (Attrs, Attrs, Attrs, Attrs) {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);
    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio_term, bytes);
    let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS)[usize::from(row)][usize::from(col)];
    let mut g = GhosttyTerminal::new(GhosttyOptions {
        cols: SWEEP_COLS,
        rows: SWEEP_ROWS,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    g.vt_write(bytes);
    (
        our_attrs(&mine_term, col, row),
        rio_attrs(&rio_term, usize::from(col), usize::from(row)),
        wez,
        ghostty_attrs(&g, col, row),
    )
}

/// `Attrs` as six letters, so a table of them is readable at a glance.
#[cfg(feature = "ghostty")]
fn flags_of(a: Attrs) -> String {
    let mut s = String::new();
    for (on, ch) in [
        (a.bold, 'B'),
        (a.dim, 'D'),
        (a.italic, 'I'),
        (a.underline, 'U'),
        (a.strike, 'S'),
        (a.hidden, 'H'),
    ] {
        s.push(if on { ch } else { '.' });
    }
    s
}

/// **R5 / `R4f-02` — every corroborated blank-pen cell, reduced to the ops that cause it.**
///
/// The mechanism table above says no *single* mechanism produces a `Corroborated` blank: on
/// `ED`, `IL`, `DL`, `RI` and every flavour of scroll the third lineage leaves the blank
/// unpainted exactly as we do, and on `EL`/`ECH` the witnesses do not even agree. So whatever
/// makes the sweep's eleven cells 3-1 is a **composition**, and the minimiser is the tool that
/// names it (`D-04`, `R1e-01`).
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_reduce_the_corroborated_blank_pen_cells() {
    let mut seen: Vec<(u64, u16, u16)> = Vec::new();
    for seed in 0..seed_count() {
        for (row, col) in corroborated_cells(&random_stream(seed, 400)) {
            seen.push((seed, row, col));
        }
    }
    println!(
        "corroborated cells at {} сидов: {}",
        seed_count(),
        seen.len()
    );

    let mut reduced_seeds: Vec<u64> = Vec::new();
    for (seed, row, col) in &seen {
        println!("  seed {seed} row {row} col {col}");
        if reduced_seeds.contains(seed) {
            continue;
        }
        reduced_seeds.push(*seed);
        let (row, col) = (*row, *col);
        let ops = random_ops(*seed, 400);
        let fails = move |ops: &[Vec<u8>]| corroborated_cells(&ops.concat()).contains(&(row, col));
        let reduced = minimise_ops(&ops, &fails);
        if reduced.is_empty() {
            println!("    (did not reduce)");
            continue;
        }
        let (mine, rio, wez, gh) = four_attrs(&reduced.concat(), col, row);
        println!(
            "    {} ops -> {} ops: {}\n    наш {} rio {} wez {} gh {}  текст {:?}",
            ops.len(),
            reduced.len(),
            describe_ops(&reduced),
            flags_of(mine),
            flags_of(rio),
            flags_of(wez),
            flags_of(gh),
            ours(
                &{
                    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
                    t.advance(&reduced.concat(), 0);
                    t
                },
                col,
                row
            )
        );
    }
}

/// Every cell of one stream that A14 would count `Corroborated`: blank-or-not, the two
/// witnesses agree against us, and the third lineage is with them. Returns `(row, col)`.
#[cfg(feature = "ghostty")]
fn corroborated_cells(bytes: &[u8]) -> Vec<(u16, u16)> {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);
    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio_term, bytes);
    let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);
    let mut g = GhosttyTerminal::new(GhosttyOptions {
        cols: SWEEP_COLS,
        rows: SWEEP_ROWS,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    g.vt_write(bytes);

    let mut out = Vec::new();
    for row in 0..SWEEP_ROWS {
        for col in 0..SWEEP_COLS {
            let mine = our_attrs(&mine_term, col, row);
            let rio = rio_attrs(&rio_term, usize::from(col), usize::from(row));
            let w = wez[usize::from(row)][usize::from(col)];
            if rio != w || mine == rio {
                continue;
            }
            if corroborate(mine, rio, ghostty_attrs(&g, col, row)) == Corroboration::Corroborated {
                out.push((row, col));
            }
        }
    }
    out
}

/// **`R4f-02`, answered — and the answer is three different things, not one.**
///
/// The row asked whether the eleven cells `is_known_blank_pen_divergence` absorbs at 64 seeds
/// are a defect of `mt-core`'s or an intentional difference. Measured with the mechanism table
/// above, they are neither one thing nor the other: **seven are our reader, two are `R2x-04`
/// in its already-characterised direction, and two are a genuine 3-1 against us on a mechanism
/// nobody had named.** This test pins all three so none of them can rot back into "the filter
/// is too wide".
///
/// **The control that separates them is a background colour in the pen, and it is the whole
/// method.** `Screen::cell` returns `None` for a space with a default background whose only
/// attributes cannot be seen on a space — `occupies_row` admits `OVERLINE`, `UNDERLINE`,
/// `STRIKE`, `CURSOR_CELL`, `WIDE_TRAIL` and nothing else — and `our_attrs` reads
/// `Attrs::default()` whenever the accessor says `None`. So on bold, dim, italic and conceal
/// over a default-background blank, **`our_attrs` cannot express the axis at all**: it is
/// `Blind` in R4e's registry, not `Is`. Adding `SGR 41` to the same pen makes `bg != 0`, the
/// accessor returns the cell, and the same six bits become readable. Whatever the reading
/// changes to under that control was never a fact about `mt-core`.
///
/// **What that does to A14's own numbers, and it is the reason this is a test rather than a
/// note.** A14 reported 759 `WeAreNotAlone` at 64 seeds and read it as *"libghostty leaves the
/// blank unpainted exactly as we do, so the consensus behind A1 is a 2-2 split"*. Under the
/// control that is false: on the scroll family `mt-core` paints the pen **and libghostty does
/// not**, so we and libghostty were reading `default` for two unrelated reasons — ours because
/// the accessor declined to report a cell it had painted, libghostty's because it had painted
/// nothing. That is `REMEDIATION` §1.9's coincidence arriving one level out, on the
/// *adjudicator* rather than on the witnesses, and `WeAreNotAlone` is exactly as vulnerable to
/// it as `Corroborated` was. **Closed by R5-02**: A14 now runs this control's logic per cell
/// (`our_reading_is_authoritative`) and counts those cells reader-blind rather than as a
/// lineage fact — 758 blind, 0 readable on today's tree.
#[cfg(feature = "ghostty")]
#[test]
fn the_blank_pen_divergence_is_our_reader_except_where_a_wide_pair_straddles_the_margin() {
    // ---- 1. The scroll family: our reader, not our engine. ----
    //
    // Same mechanism, same pen, twice — once with a default background and once with `SGR 41`.
    // Every one of these flips from "we carry nothing" to "we carry exactly what both
    // witnesses carry", which is a statement about `Screen::cell` and not about the scroll.
    for (name, blind, seeing, col, row) in [
        (
            "IL",
            &b"\x1b[1;3;8m\x1b[1;1H\x1b[L"[..],
            &b"\x1b[1;3;8;41m\x1b[1;1H\x1b[L"[..],
            2,
            0,
        ),
        (
            "DL",
            &b"\x1b[1;3;8m\x1b[1;1H\x1b[M"[..],
            &b"\x1b[1;3;8;41m\x1b[1;1H\x1b[M"[..],
            2,
            7,
        ),
        (
            "LF",
            &b"A\x1b[1;3;8m\x1b[8;1H\n"[..],
            &b"A\x1b[1;3;8;41m\x1b[8;1H\n"[..],
            2,
            7,
        ),
        (
            "RI",
            &b"A\x1b[1;3;8m\x1b[1;1H\x1bM"[..],
            &b"A\x1b[1;3;8;41m\x1b[1;1H\x1bM"[..],
            2,
            0,
        ),
    ] {
        let (mine, rio, wez, gh) = four_attrs(blind, col, row);
        assert_eq!(
            mine,
            Attrs::default(),
            "{name}: the blind reading is A1's signature"
        );
        assert_eq!(rio, wez, "{name}: and the two witnesses agree against it");
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::WeAreNotAlone,
            "{name}: which A14 reads as a 2-2 split with libghostty on our side"
        );

        let (mine, rio, wez, gh) = four_attrs(seeing, col, row);
        assert_eq!(
            mine, rio,
            "{name}: with a background in the pen we carry exactly what rio carries — the \
             engine was never the difference"
        );
        assert_eq!(mine, wez, "{name}: and exactly what wezterm carries");
        assert_eq!(
            gh,
            Attrs::default(),
            "{name}: and libghostty is the one engine of the four that paints nothing — so the \
             `WeAreNotAlone` above is two unrelated routes to one reading, not agreement"
        );
    }

    // ---- 2. The wide pair that will not fit at the right margin: a real 3-1 against us. ----
    //
    // `term.rs`'s `print_char` blanks the odd column a deferred wide character leaves behind
    // with `put(col, row, ' ', fg, bg, 0, now)` — the pen's colours, attributes hard-zeroed,
    // and no `ext` at all. All three other lineages put the whole pen there. The background
    // control does **not** lift this one: with `SGR 41` the accessor returns the cell (the bg
    // did travel) and the flags are still empty, so the reader can express the axis and we are
    // still alone. This is the pass's first `INCORRECT` and it was filed as `R5-01` — the tense
    // of this paragraph is R5's measurement, not the tree today; the fix has landed, below.
    //
    // **Which two of these four rows actually guard, measured rather than assumed.** Injecting
    // the fix — `put_ext(col, row, ' ', fg, bg, self.pen.write_attrs(), self.pen.ext, now)` at
    // `term.rs`'s straddle blank — reddens `seed 5 + bg` and `seed 41 + bg` and leaves the two
    // bare rows **green**, because without a background the accessor still declines to report
    // the cell whatever the engine put in it. So the bare rows record what the sweep sees and
    // guard nothing; the `+ bg` rows are the guard. Stated because a row that passes its own
    // inverse mutation is the false green METHOD §5 exists to catch, and leaving all four
    // looking alike is how it survives.
    //
    // **`R5-01` has landed — session `R3i`, `term.rs` `print_char` — and the two `+ bg` rows
    // were inverted in the same change**, the Pass-2 convention (`REMEDIATION` §1.4). They sit
    // in their own loop below asserting `assert_eq!(mine, rio)`; the two bare rows stay here
    // asserting what the sweep still sees, because the accessor still declines to report them.
    for (name, bytes, col, row) in [
        ("seed 5", &b"\x1b[8m\x1b[7;20H\xe6\x9c\xac"[..], 19u16, 6u16),
        ("seed 41", &b"\x1b[8m\x1b[4;19Ho\xe6\x9c\xac"[..], 19, 3),
    ] {
        let (mine, rio, wez, gh) = four_attrs(bytes, col, row);
        assert_eq!(
            mine,
            Attrs::default(),
            "{name}: we leave the straddle spacer unpainted"
        );
        assert_eq!(rio, wez, "{name}: the two witnesses agree");
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::Corroborated,
            "{name}: and libghostty is with them — three lineages against us"
        );
    }

    // The same two cells with a background in the pen — **the two rows that actually guard**,
    // inverted with the fix (`R5-01`, session `R3i`). `mine == rio` is the assertion now: the
    // spacer carries the whole pen. `corroborate` still reads `Corroborated` because it compares
    // the third lineage against the witnesses and never against us — the same three lineages,
    // and we are one of them.
    for (name, bytes, col, row) in [
        (
            "seed 5 + bg",
            &b"\x1b[8;41m\x1b[7;20H\xe6\x9c\xac"[..],
            19u16,
            6u16,
        ),
        (
            "seed 41 + bg",
            &b"\x1b[8;41m\x1b[4;19Ho\xe6\x9c\xac"[..],
            19,
            3,
        ),
    ] {
        let (mine, rio, wez, gh) = four_attrs(bytes, col, row);
        assert_eq!(
            mine, rio,
            "{name}: the straddle spacer carries the pen rio carries"
        );
        assert_eq!(rio, wez, "{name}: and exactly what wezterm carries");
        assert_eq!(
            corroborate(mine, rio, gh),
            Corroboration::Corroborated,
            "{name}: and libghostty is with them — the reading is unanimous"
        );
    }
    // The half of the control that makes the paragraph above a measurement: with a background
    // in the pen the accessor *does* return the cell, so `Attrs::default()` there is the
    // engine's answer and not the reader's silence.
    let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
    t.advance(b"\x1b[8;41m\x1b[7;20H\xe6\x9c\xac", 0);
    assert!(
        t.cell(19, 6).is_some(),
        "the straddle spacer is reported by the accessor once the pen has a background — if it \
         is not, this row's verdict is about the reader after all"
    );

    // ---- 3. The blind cells really are blind, stated as its own assertion. ----
    //
    // METHOD §6: a control that can only say one thing is not a control. `occupies_row`
    // admits `UNDERLINE`, so the *same* scroll under an underline pen is readable with no
    // background at all — which proves the silence above is keyed on the attribute rather
    // than on the scroll.
    let (mine, _, _, _) = four_attrs(b"A\x1b[4m\x1b[8;1H\n", 2, 7);
    assert!(
        mine.underline,
        "an underline pen must survive the same scroll the bold pen disappeared through, or \
         the accessor is not the explanation"
    );
    let (mine, _, _, _) = four_attrs(b"A\x1b[1m\x1b[8;1H\n", 2, 7);
    assert!(
        !mine.bold,
        "and bold must not, or there is nothing here for the background control to reveal"
    );
}

/// **R5 / `R4f-06` — the three 2000-seed cells `random_streams_agree` still calls unexplained.**
///
/// `R4f` established what they are *not*: their history depths agree on all three engines, so
/// `R2x-05`'s row offset does not reach them. This reduces each to its ops and puts the cell to
/// every witness the tree has, which is what tells "rio is the outlier" from "we are".
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_reduce_the_three_unexplained_2000_seed_cells() {
    for (seed, row, col) in [(292u64, 4u16, 17u16), (878, 0, 18), (1386, 4, 16)] {
        let ops = random_ops(seed, 400);
        // **The predicate is the sweep's own classifier, not "a mismatch here".** Reducing
        // under the looser condition finds a shorter stream that reproduces *a* divergence at
        // the cell — which is very often an ordinary `R2x-01` the classifier does explain, and
        // the reduction then answers a question nobody asked. This mirrors
        // `random_streams_agree`'s three branches exactly.
        let fails = move |ops: &[Vec<u8>]| {
            let bytes = ops.concat();
            let mismatches = all_mismatches(&bytes, SWEEP_COLS, SWEEP_ROWS);
            if mismatches.is_empty() {
                return false;
            }
            let wez = mismatches
                .iter()
                .any(|m| !is_known_pending_wrap_el_divergence(m))
                .then(|| wez_cells(&bytes, SWEEP_COLS, SWEEP_ROWS));
            let wez_alignment = wez.as_ref().map(|_| {
                let (mine, _rio, w) = history_depths(&bytes, SWEEP_COLS, SWEEP_ROWS);
                aligned(mine, w)
            });
            mismatches.iter().any(|m| {
                m.row == row
                    && m.col == col
                    && !is_known_pending_wrap_el_divergence(m)
                    && !(wez_alignment == Some(Aligned::Blind)
                        && m.col >= SWEEP_COLS - MAX_EDIT_COUNT
                        && m.theirs == " "
                        && m.ours != " ")
                    && !wez
                        .as_ref()
                        .is_some_and(|w| is_rio_dch_right_edge_overerase(m, w))
            })
        };
        let reduced = minimise_ops(&ops, &fails);
        if reduced.is_empty() {
            println!("seed {seed}: did not reduce");
            continue;
        }
        let bytes = reduced.concat();
        println!(
            "seed {seed} row {row} col {col}: {} ops -> {} ops: {}",
            ops.len(),
            reduced.len(),
            describe_ops(&reduced)
        );
        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(&bytes, 0);
        let rio = rio_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_cells(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let gh = {
            use libghostty_vt::terminal::{
                Options as GhosttyOptions, Point, PointCoordinate, Terminal as GhosttyTerminal,
            };
            let mut t = GhosttyTerminal::new(GhosttyOptions {
                cols: SWEEP_COLS,
                rows: SWEEP_ROWS,
                max_scrollback: 1 << 20,
            })
            .expect("ghostty terminal");
            t.vt_write(&bytes);
            (0..SWEEP_ROWS)
                .map(|r| {
                    (0..SWEEP_COLS)
                        .map(|c| {
                            let cell = t
                                .grid_ref(Point::Active(PointCoordinate {
                                    x: c,
                                    y: u32::from(r),
                                }))
                                .and_then(|g| g.cell());
                            match cell.and_then(|c| c.codepoint()) {
                                Ok(0) | Err(_) => ' ',
                                Ok(cp) => char::from_u32(cp).unwrap_or(' '),
                            }
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let (m, r, w) = history_depths(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!("  глубина истории: наш {m}, rio {r}, wez {w}");
        for rr in 0..SWEEP_ROWS {
            let ours_row: String = (0..SWEEP_COLS).map(|c| ours(&mine, c, rr)).collect();
            let mark = if rr == row { '>' } else { ' ' };
            println!("  {mark}{rr} mt  {:?}", ours_row);
            println!("   {rr} rio {:?}", rio[usize::from(rr)].concat());
            println!("   {rr} wez {:?}", wez[usize::from(rr)].concat());
            println!("   {rr} gh  {:?}", gh[usize::from(rr)]);
        }
    }
}

/// **`R4f-06`, characterised — the three cells that keep the 2000-seed corpus red are all
/// `R2x-01`, and none of them is ours.**
///
/// `R4f` established what they are not: their history depths **agree** on all three engines, so
/// `R2x-05`'s row offset does not reach them and the `Aligned::Blind` branch of
/// `random_streams_agree` cannot fire. Reduced under the sweep's own classifier — not under
/// "a mismatch exists here", which finds a shorter stream reproducing an ordinary explained
/// `R2x-01` and answers a question nobody asked — all three come back with one shape:
///
/// 1. the stream carries a `CSI n P` within `n` columns of the right edge, so **rio's
///    `delete_chars` over-erase** (`R2x-01`) blanks a cell no shift ever vacated;
/// 2. **wezterm — the witness whose agreement is what `is_rio_dch_right_edge_overerase`
///    requires — has its row shifted two columns** by a wide character it placed at the last
///    column where we and rio wrapped it (`R2x-05`'s mechanism), so its reading at that column
///    names a different cell and the clause fails;
/// 3. the shift is **inside the row**. The history depths are equal, so `Aligned`, which
///    measures depth alone, reports `Is` and the blindness branch does not excuse it either;
/// 4. **libghostty, which the classifier never consults, reads exactly what we read.**
///
/// So the answer to the row's question — *"is the 2000-seed corpus now green, and if not what
/// else is left"* — was: **three cells, and nothing else is left.** Every one is rio's defect
/// with our reading corroborated by a third lineage. What stood between the corpus and green
/// was not a bug of ours but `Aligned`'s depth-only definition of alignment.
///
/// **`R5-04` closed it, and this test is now the characterisation rather than the remainder.**
/// `row_aligned` gives the sweep the content axis `Aligned` was missing, and these three land
/// in a bucket of their own — *wezterm blind to row content (R5-04) 3* — which is an
/// abstention, not a conviction of rio. Seed 292 is the one that shows why the bucket is worded
/// that way: wezterm's row 4 is not our row 4 displaced, it is a different line, because
/// wezterm wraps differently at the bottom row with the cursor below a `DECSTBM` region. Its
/// evidence at that coordinate is missing in a second way, and the reading says so rather than
/// convicting anyone. What keeps that from being `is_known_blank_pen_divergence`'s mistake
/// (`R4f-02`, `REMEDIATION` §1.9) is the localisation clause beside it: **every** mismatch rio
/// has on the row must carry rio's own over-erase signature. Measured cost, under a planted
/// `mt-core` defect in `delete_cells`: 97 defect cells, **80 unexplained and red**, 6 absorbed
/// by this bucket and 5 by the depth bucket that shipped before it.
#[test]
fn the_three_unexplained_2000_seed_cells_are_rios_over_erase_with_wezterm_shifted_inside_the_row() {
    for (name, bytes, row, col) in r4f06_cells() {
        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(bytes, 0);
        let rio = rio_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let (r, c) = (usize::from(*row), usize::from(*col));

        let ours_cell = ours(&mine, *col, *row);
        assert_ne!(
            ours_cell, " ",
            "{name}: we hold a character at the cell in question"
        );
        assert_eq!(
            rio[r][c], " ",
            "{name}: rio has blanked it — the `R2x-01` shape"
        );

        // The reason the existing classifier cannot fire: wezterm's row is offset **inside
        // the row**, so the column that would confirm us names something else.
        assert_ne!(
            wez[r][c], ours_cell,
            "{name}: wezterm's row is no longer shifted — `is_rio_dch_right_edge_overerase` \
             would now fire and this cell is not what this test characterises"
        );
        // And the offset really is a *column* one: wezterm still holds the row, displaced
        // along it, rather than agreeing with rio that the cell is empty. The displacement is
        // not one fixed number — seed 878 and seed 1386 are two columns out, seed 292 is
        // three and has lost characters to its own `DCH` besides — so what is asserted is
        // that the row is not ours cell-for-cell while its *depth* is, which is exactly the
        // condition `Aligned` cannot see.
        let wez_row = wez[r].concat();
        let our_row: String = (0..SWEEP_COLS).map(|x| ours(&mine, x, *row)).collect();
        assert_ne!(
            wez_row, our_row,
            "{name}: wezterm's row is ours after all, so the cross-check is readable and this              cell is not what this test characterises"
        );

        // The depth axis, which is what `Aligned` measures, agrees — which is precisely why
        // the `Blind` branch does not excuse these three.
        let (m, _rio_depth, w) = history_depths(bytes, SWEEP_COLS, SWEEP_ROWS);
        assert_eq!(
            aligned(m, w),
            Aligned::Is,
            "{name}: the depths disagree after all, and then this is `R2x-05` and not a new shape"
        );
    }
}

/// The third lineage on the same three cells — the reading that settles whose defect it is.
#[cfg(feature = "ghostty")]
#[test]
fn the_three_unexplained_2000_seed_cells_are_corroborated_against_rio_by_libghostty() {
    use libghostty_vt::terminal::{
        Options as GhosttyOptions, Point, PointCoordinate, Terminal as GhosttyTerminal,
    };
    for (name, bytes, row, col) in r4f06_cells() {
        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(bytes, 0);
        let mut g = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        g.vt_write(bytes);
        let gh = g
            .grid_ref(Point::Active(PointCoordinate {
                x: *col,
                y: u32::from(*row),
            }))
            .and_then(|r| r.cell())
            .and_then(|c| c.codepoint())
            .ok()
            .and_then(char::from_u32)
            .map_or_else(|| " ".to_string(), |c| c.to_string());
        assert_eq!(
            gh,
            ours(&mine, *col, *row),
            "{name}: libghostty no longer reads the cell as we do — the verdict that these are \
             rio's and not ours rests on this line"
        );
    }
}

/// The three streams, reduced from 400 ops each by `minimise_ops` under
/// `random_streams_agree`'s own classifier, with the cell each one is about.
#[allow(clippy::type_complexity)]
fn r4f06_cells() -> &'static [(&'static str, &'static [u8], u16, u16)] {
    &[
        (
            "seed 292",
            b"\x1b[3;7r\x1b[8;8H\xe6\x97\xa5\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\xe6\x9c\xac\x1b[3@\x1b[r\x1b[3M\x1b[5;19H\x1b[3P",
            4,
            17,
        ),
        (
            "seed 878",
            b"\x1b[2;4H\xe8\xaa\x9e\xe8\xaa\x9ej\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\xe6\x97\xa5xn\x1b[4P\x1b[3;8r\r\n\x1b[2@\x1b[1;3r\x1b[3;10H\r\n",
            0,
            18,
        ),
        (
            "seed 1386",
            b"\x1b[1;7r\x1b[5;20H\xe8\xaa\x9e\xe6\x9c\xac\xe6\x97\xa5\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\xd0\xb0\xd0\xb1\xd0\xb2\xd0\xb3\xd0\xb4\xe6\x97\xa5\x1b[4P\r\n\r\n",
            4,
            16,
        ),
    ]
}

/// **`R5-04`'s positive control: the content reading can say *both*, and the axis it reads is
/// the prefix.**
///
/// METHOD §6 — a reader stuck at "yes" passes as quietly as one stuck at "no". Three
/// constructed rows fix the three answers that matter, and then the three real `R4f-06` rows
/// are asserted onto the blind side, so the reading is pinned against data as well as against
/// literals.
#[test]
fn row_aligned_reads_the_prefix_and_says_both() {
    let row = |s: &str| s.chars().map(|c| c.to_string()).collect::<Vec<_>>();
    let ours_row = row("abcdefghij");

    // Same prefix, so column 9 is column 9 and the witness is readable there — even though
    // the two rows disagree *at* the column, which is the reading we are trying to take.
    assert_eq!(row_aligned(&ours_row, &row("abcdefghiZ"), 9), Aligned::Is);
    // Identical rows are readable too, trivially.
    assert_eq!(row_aligned(&ours_row, &row("abcdefghij"), 9), Aligned::Is);
    // One column out of frame to the left and the coordinate no longer names our cell.
    assert_eq!(
        row_aligned(&ours_row, &row("Xbcdefghij"), 9),
        Aligned::Blind
    );
    assert_eq!(
        row_aligned(&ours_row, &row("abcdefgHij"), 9),
        Aligned::Blind
    );
    // And the same displaced row is readable at a column left of the displacement.
    assert_eq!(row_aligned(&ours_row, &row("abcdefgHij"), 7), Aligned::Is);

    // The three cells the reading was built for. `wez` is out of frame on every one, and the
    // column where it first goes out of frame is strictly left of the cell (measured:
    // seed 292 col 0 of 17, seed 878 col 3 of 18, seed 1386 col 0 of 16).
    for (name, bytes, r, col) in r4f06_cells() {
        let mine = our_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let (mine_row, wez_row) = (&mine[usize::from(*r)], &wez[usize::from(*r)]);
        assert_eq!(
            row_aligned(mine_row, wez_row, *col),
            Aligned::Blind,
            "{name}: wezterm is in frame at column {col}, so its silence there is evidence \
             and this cell is not what `R5-04` excuses"
        );
        // The localisation clause, the half that keeps the excuse from being blanket: every
        // disagreement rio has on this row is rio's own over-erase signature, so rio agrees
        // with us about the rest of the line.
        let mismatches = all_mismatches(bytes, SWEEP_COLS, SWEEP_ROWS);
        let on_row: Vec<_> = mismatches.iter().filter(|m| m.row == *r).collect();
        assert!(!on_row.is_empty(), "{name}: no mismatch on the row at all");
        assert!(
            on_row.iter().all(|m| is_rio_over_erase_shape(m)),
            "{name}: rio disagrees with us off-signature on this row, and then the row is not \
             excusable however displaced wezterm is"
        );
    }
}

/// **`R5-04`'s measurement, taken before its predicate was written.** Prints the three
/// `R4f-06` rows as all three engines hold them, plus each row's *ink* — the row with its
/// blanks removed. The question the predicate turns on is whether wezterm's ink equals ours
/// on all three cells, i.e. whether the displacement is placement-only or has eaten content
/// as well; seed 292's own comment says it "has lost characters to its own `DCH` besides",
/// which is exactly why this is measured rather than assumed.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_the_r4f06_rows_as_ink() {
    for (name, bytes, row, col) in r4f06_cells() {
        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(bytes, 0);
        let rio = rio_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let wez = wez_cells(bytes, SWEEP_COLS, SWEEP_ROWS);
        let r = usize::from(*row);
        let our_row: String = (0..SWEEP_COLS).map(|x| ours(&mine, x, *row)).collect();
        let rio_row = rio[r].concat();
        let wez_row = wez[r].concat();
        let ink = |s: &str| s.chars().filter(|c| *c != ' ').collect::<String>();
        println!("{name}  row {row} col {col}");
        println!("  mt  {our_row:?}\n  rio {rio_row:?}\n  wez {wez_row:?}");
        println!("  ink mt  {:?}", ink(&our_row));
        println!("  ink rio {:?}", ink(&rio_row));
        println!("  ink wez {:?}", ink(&wez_row));
        println!(
            "  mt==wez ink {} | mt==rio ink {} | depths {:?}",
            ink(&our_row) == ink(&wez_row),
            ink(&our_row) == ink(&rio_row),
            history_depths(bytes, SWEEP_COLS, SWEEP_ROWS)
        );
        let first_diff = (0..SWEEP_COLS).find(|x| ours(&mine, *x, *row) != wez[r][usize::from(*x)]);
        println!(
            "  first column where wez differs from us on this row: {first_diff:?} (cell is {col})"
        );
        let last = usize::from(SWEEP_COLS - 1);
        for rr in 0..usize::from(SWEEP_ROWS) {
            let o = ours(&mine, SWEEP_COLS - 1, rr as u16);
            let w = &wez[rr][last];
            if o != *w {
                println!(
                    "    last column row {rr}: mt {o:?} rio {:?} wez {w:?}",
                    rio[rr][last]
                );
            }
        }
        let our_tail: String = (*col..SWEEP_COLS).map(|x| ours(&mine, x, *row)).collect();
        println!("  our tail from the cell: {:?}", our_tail.trim_end());
        for rr in 0..usize::from(SWEEP_ROWS) {
            println!(
                "    grid row {rr}: mt {:?} | wez {:?}",
                (0..SWEEP_COLS)
                    .map(|x| ours(&mine, x, rr as u16))
                    .collect::<String>(),
                wez[rr].concat()
            );
        }
        let wez_hist = wez_history(bytes, SWEEP_COLS, SWEEP_ROWS);
        for (i, h) in wez_hist.iter().enumerate() {
            println!("    wez history {i}: {:?}", h.concat());
        }
    }
}

/// **R5 / `R4f-05` — A12's uncharacterised remainder, grouped by shape and then minimised.**
///
/// The comment above A12's gate says the remainder *"was one shape when it was 7"* and that at 60
/// it is at least two. This answers the question the comment leaves open: it classifies every
/// remaining cell by **which axes differ and in which direction**, prints the histogram, and then
/// reduces one representative of each shape with `minimise_ops` (`D-04`, `R1e-01`).
#[cfg(feature = "ghostty")]
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_characterise_the_a12_tie_remainder() {
    use std::collections::BTreeMap;
    let mut shapes: BTreeMap<String, Vec<(u64, u16, u16)>> = BTreeMap::new();
    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        for (row, col, mine, m, blank) in a12_remainder(&bytes) {
            shapes
                .entry(format!(
                    "{:6} {}",
                    if blank { "blank" } else { "CHAR" },
                    a12_shape(mine, m)
                ))
                .or_default()
                .push((seed, row, col));
        }
    }
    println!(
        "A12 remainder over {} сидов: {} ячеек, {} форм",
        seed_count(),
        shapes.values().map(Vec::len).sum::<usize>(),
        shapes.len()
    );
    for (shape, cells) in &shapes {
        println!(
            "  {shape:52} x{:<5} first {:?}",
            cells.len(),
            &cells[..cells.len().min(3)]
        );
    }
    for (shape, cells) in &shapes {
        let (seed, row, col) = cells[0];
        let ops = random_ops(seed, 400);
        let fails = move |ops: &[Vec<u8>]| {
            a12_remainder(&ops.concat())
                .iter()
                .any(|(r, c, ..)| *r == row && *c == col)
        };
        let reduced = minimise_ops(&ops, &fails);
        if reduced.is_empty() {
            println!("\n{shape}: seed {seed} did not reduce");
            continue;
        }
        let bytes = reduced.concat();
        let one = a12_remainder(&bytes)
            .into_iter()
            .find(|(r, c, ..)| *r == row && *c == col);
        println!(
            "\n{shape}\n  seed {seed} row {row} col {col}: {} ops -> {} ops: {}\n  {:?}",
            ops.len(),
            reduced.len(),
            describe_ops(&reduced),
            one
        );
    }
}

/// One shape name for a remainder cell: which of the six axes differ, and which side holds each.
#[cfg(feature = "ghostty")]
fn a12_shape(mine: Attrs, m: Attrs) -> String {
    let axes = [
        ("bold", mine.bold, m.bold),
        ("dim", mine.dim, m.dim),
        ("italic", mine.italic, m.italic),
        ("underline", mine.underline, m.underline),
        ("strike", mine.strike, m.strike),
        ("hidden", mine.hidden, m.hidden),
    ];
    let mut parts: Vec<String> = Vec::new();
    for (name, a, b) in axes {
        if a != b {
            parts.push(format!("{name}:{}", if a { "ours" } else { "theirs" }));
        }
    }
    if parts.is_empty() {
        "identical?".to_string()
    } else {
        parts.join("+")
    }
}

/// Every cell of one stream that A12 counts as `unexplained against us`, as
/// `(row, col, ours, the majority's)`. A restatement of A12's own match arms — a second copy
/// would drift, so this is written once and the probe above is the only caller.
#[cfg(feature = "ghostty")]
fn a12_remainder(bytes: &[u8]) -> Vec<(u16, u16, Attrs, Attrs, bool)> {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(bytes, 0);
    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio_term, bytes);
    let wez = wez_attr_grid(bytes, SWEEP_COLS, SWEEP_ROWS);
    let mut g = GhosttyTerminal::new(GhosttyOptions {
        cols: SWEEP_COLS,
        rows: SWEEP_ROWS,
        max_scrollback: 1 << 20,
    })
    .expect("ghostty terminal");
    g.vt_write(bytes);

    let mut out = Vec::new();
    for row in 0..SWEEP_ROWS {
        for col in 0..SWEEP_COLS {
            let mine = our_attrs(&mine_term, col, row);
            let rio = rio_attrs(&rio_term, usize::from(col), usize::from(row));
            let w = wez[usize::from(row)][usize::from(col)];
            if rio == w {
                continue;
            }
            let gh = ghostty_attrs(&g, col, row);
            let Some(m) = (if gh == rio {
                Some(rio)
            } else if gh == w {
                Some(w)
            } else {
                None
            }) else {
                continue;
            };
            if m == mine {
                continue;
            }
            if m.underline
                && !mine.underline
                && (Attrs {
                    underline: false,
                    ..m
                }) == mine
            {
                continue; // SGR 21
            }
            if m.bold
                && m.dim
                && (mine.bold ^ mine.dim)
                && (Attrs {
                    bold: mine.bold,
                    dim: mine.dim,
                    ..m
                }) == mine
            {
                continue; // intensity, A1
            }
            let text = ours(&mine_term, col, row);
            if is_known_blank_pen_divergence(&text, mine, m)
                || is_known_blank_pen_divergence(&text, m, mine)
            {
                continue;
            }
            out.push((row, col, mine, m, text.trim().is_empty()));
        }
    }
    out
}

// ================== A15 (R4a-01): the ink partition, at the random-op sweep ==================
//
// **Before this, no sweep in this file read a cell's colour at all.** `Attrs` excludes it by
// design and correctly (`attrs/mod.rs`: we store `fg`/`bg` already resolved through the theme,
// rio stores an `AnsiColor` and wezterm a `ColorAttribute`, so comparing values *"would measure
// whose default palette is whose"*). Session R4a's answer for the aimed probes in
// `semantics.rs` was the **ink partition** — which cells of a row carry the same ink as which
// others — a reading every engine gives inside its own representation, whose answer is a
// sequence of small integers with no palette in it. `[0, 0, 1, 0]` means "cells 0, 1 and 3
// share an ink and cell 2 does not", and that sentence is true or false independently of what
// the ink is.
//
// `R4a-01` is the same reader one axis over: the random-op sweep walks every cell of every seed
// comparing text and six flags and **would not notice a colour regression on any of them**.
//
// **Restated here rather than shared, for the reason A14 gives**: `classes`/`our_inks`/
// `rio_inks`/`wez_inks` live in `semantics.rs`, and the two files are separate integration test
// targets. They are not moved into `tests/attrs/mod.rs` because that file compiles into both
// binaries and changing it changes what `semantics.rs` compiles. Filed as `R4f-01`.
//
// **What the partition cannot see, stated so it is not mistaken for coverage.** Two *distinct*
// SGR spellings resolving to one value — `\e[31m` and a `38;2` triple equal to the theme's red
// — is one class for us and two for the witnesses. `random_ops` emits `SGR` from a fixed small
// set and never mixes spellings inside a row, so this corpus cannot produce it; a corpus that
// does needs the value axis, which is `i9`'s subject in `semantics.rs` and not this reader's.

/// The equivalence classes of a sequence, in first-appearance order. The one comparison that
/// crosses engines: the keys never do, only the shape they induce.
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

/// One row's `(foreground, background)` pairs in our own vocabulary — only ever consumed by
/// [`classes`], never compared against another engine's spelling.
fn our_ink_row(term: &Term, cols: u16, row: u16) -> Vec<String> {
    (0..cols)
        .map(|col| match term.cell(col, row) {
            Some(cell) => format!("{:08x}/{:08x}", cell.fg, cell.bg),
            None => "none".to_string(),
        })
        .collect()
}

fn rio_ink_row(term: &Crosswords<VoidListener>, cols: u16, row: u16) -> Vec<String> {
    let styles = term.grid.style_set.styles();
    (0..cols)
        .map(|col| {
            let square = term.grid[Line(i32::from(row))][Column(usize::from(col))];
            match styles.get(square.style_id() as usize) {
                Some(style) => format!(
                    "{:?}/{:?}/{}",
                    style.fg,
                    style.bg,
                    style
                        .flags
                        .contains(rio_vt::crosswords::style::StyleFlags::INVERSE)
                ),
                None => "none".to_string(),
            }
        })
        .collect()
}

/// wezterm's whole grid at once, built through this file's `wez_term` — the constructor with
/// the `?7h` equaliser, the same one `wez_attr_grid` uses, so the two axes read one terminal
/// shape and a divergence cannot come from the harness.
fn wez_ink_grid(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<String>> {
    let mut term = wez_term(bytes, cols, rows);
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(
                    |col| match screen.get_cell(usize::from(col), i64::from(row)) {
                        Some(cell) => format!(
                            "{:?}/{:?}/{}",
                            cell.attrs().foreground(),
                            cell.attrs().background(),
                            cell.attrs().reverse()
                        ),
                        None => "none".to_string(),
                    },
                )
                .collect()
        })
        .collect()
}

/// The positive control the axis cannot go without, in both directions (METHOD §6). A reader
/// that returned one class for everything would agree with the other two on every row and
/// measure nothing; a reader that returned a fresh class per cell would do the same. Both are
/// ruled out here: a row painted in two inks must split for all three engines *at the same
/// columns*, and a row painted in one must not split at all.
#[test]
fn the_ink_partition_readers_actually_see_a_partition() {
    let two_inks = b"\x1b[31mAB\x1b[32mCD\x1b[0mEF";
    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(two_inks, 0);
    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio_term, two_inks);
    let wez = wez_ink_grid(two_inks, SWEEP_COLS, SWEEP_ROWS);

    for (name, row) in [
        ("наш", classes(&our_ink_row(&mine_term, SWEEP_COLS, 0))),
        ("rio", classes(&rio_ink_row(&rio_term, SWEEP_COLS, 0))),
        ("wez", classes(&wez[0])),
    ] {
        assert_eq!(row[0], row[1], "{name}: `\\e[31mAB` is one ink");
        assert_eq!(row[2], row[3], "{name}: `\\e[32mCD` is one ink");
        assert_ne!(
            row[0], row[2],
            "{name}: red and green are not the same class"
        );
        assert_ne!(row[2], row[4], "{name}: `SGR 0` starts a third class");
        assert!(
            row.iter().copied().max().unwrap_or(0) >= 2,
            "{name}: three inks on the row and the reader found fewer than three classes"
        );
    }

    // The other direction: a row written in one ink must read as one class everywhere. A
    // reader keyed on something that is not the ink — a cell's character, say — would split
    // here and pass everything above.
    let one_ink = b"\x1b[31mABCDEF";
    let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine_term.advance(one_ink, 0);
    let mut rio_term = Crosswords::new(
        Size {
            cols: SWEEP_COLS as usize,
            rows: SWEEP_ROWS as usize,
        },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    Processor::default().advance(&mut rio_term, one_ink);
    let wez = wez_ink_grid(one_ink, SWEEP_COLS, SWEEP_ROWS);
    for (name, row) in [
        ("наш", classes(&our_ink_row(&mine_term, SWEEP_COLS, 0))),
        ("rio", classes(&rio_ink_row(&rio_term, SWEEP_COLS, 0))),
        ("wez", classes(&wez[0])),
    ] {
        assert!(
            row[..6].iter().all(|&c| c == row[0]),
            "{name}: six cells written in one ink split into {row:?}"
        );
    }

    // **The fourth reader needs the same control and for the same reason `ghostty_attrs` does**
    // (`the_ghostty_attribute_reader_actually_sees_attributes`): a partition reader stuck at
    // one class is not distinguishable from one that read the row — and on the theme-collision
    // rows *our* partition is one class too, so a stuck `gh` would answer `WeAreNotAlone` and
    // look like a reading rather than a blindness.
    #[cfg(feature = "ghostty")]
    {
        use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};
        let mut g = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        g.vt_write(two_inks);
        let row = classes(&ghostty_ink_row(&g, SWEEP_COLS, 0));
        assert_eq!(row[0], row[1], "gh: `\\e[31mAB` is one ink");
        assert_eq!(row[2], row[3], "gh: `\\e[32mCD` is one ink");
        assert_ne!(row[0], row[2], "gh: red and green are not the same class");
        assert_ne!(row[2], row[4], "gh: `SGR 0` starts a third class");

        let mut g = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        g.vt_write(one_ink);
        let row = classes(&ghostty_ink_row(&g, SWEEP_COLS, 0));
        assert!(
            row[..6].iter().all(|&c| c == row[0]),
            "gh: six cells written in one ink split into {row:?}"
        );
    }
}

/// **The ink spellings rio tells apart and our own theme does not** — derived at run time, as
/// a set of *pairs*, and the pairing is what makes this narrow enough to be safe.
///
/// The partition reader's one real blind spot is a *theme* fact, not a code fact: `\e[37m`
/// (white), a bare `\e[38m` (no colour spec, so the pen is untouched) and `\e[39m` (default)
/// all resolve to one value in the shipped theme, while rio spells them `Named(White)` and
/// `Named(Foreground)`. On a row carrying both, the witnesses split where we merge, through no
/// fault of the engine.
///
/// **Keyed on the pair, not on our value, and that is the whole safety argument.** Excusing
/// every merge that lands on a colliding ink would excuse a regression too: an `SGR 31` arm
/// that stopped painting would put its cells at the *default* ink, which is one of the
/// colliding values, and the excuse would swallow it — exactly the failure `R2y-01` refuses
/// option (a) for. Requiring the two spellings the witnesses used to be a pair this theme is
/// measured to conflate means an unpainted red convicts, because `Named(Red)` is not in the
/// set. Verified by injection; see the row's evidence.
fn theme_collision_pairs() -> Vec<(String, String)> {
    let mut ours: Vec<String> = Vec::new();
    let mut theirs: Vec<String> = Vec::new();
    // **Both states of the inverse bit.** The witnesses spell an inverted cell differently
    // from an uninverted one and the ink key carries that bit (it has to — `SGR 7` is baked
    // into our `fg`/`bg` at write time), so the same theme collision appears twice under two
    // different pairs of strings. Deriving from the uninverted probe alone missed the
    // inverted half and left three rows of 16 000 convicted at 2000 seeds by the theme.
    for (prefix, code) in ["", "\x1b[7m"]
        .into_iter()
        .flat_map(|p| (30..=39u32).map(move |c| (p, c)))
    {
        let bytes = format!("{prefix}\x1b[{code}mX").into_bytes();
        let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        term.advance(&bytes, 0);
        ours.push(our_ink_row(&term, SWEEP_COLS, 0)[0].clone());
        let mut rio = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio, &bytes);
        theirs.push(rio_ink_row(&rio, SWEEP_COLS, 0)[0].clone());
    }
    let mut out = Vec::new();
    for i in 0..ours.len() {
        for j in (i + 1)..ours.len() {
            if ours[i] == ours[j] && theirs[i] != theirs[j] {
                let pair = if theirs[i] < theirs[j] {
                    (theirs[i].clone(), theirs[j].clone())
                } else {
                    (theirs[j].clone(), theirs[i].clone())
                };
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
        }
    }
    out
}

/// **A15: the ink partition swept exactly as text and the six flags are, under the same
/// consensus rule.** One reading per row: the sequence of equivalence classes over the row's
/// twenty cells. Two rows agree when their sequences are equal, which is a statement about
/// *shape* and carries no palette across the boundary.
#[test]
fn ink_partitions_agree_under_the_consensus_rule() {
    let mut ours_against_both: Vec<String> = Vec::new();
    let mut one_sided = 0usize;
    let mut known_collision = 0usize;
    let colliding = theme_collision_pairs();
    let mut rows_compared = 0usize;
    let mut rows_with_two_inks = 0usize;

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);

        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);
        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, &bytes);
        let wez = wez_ink_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);

        for row in 0..SWEEP_ROWS {
            // **Only the columns that hold a character**, and the restriction is the axis's
            // one named limit rather than a convenience. A *blank* cell's ink is a
            // representation choice — whether the pen is painted into a cell with nothing in
            // it — not a colour reading, and it is the same difference `A1`'s blank-pen
            // signature already measures on the flag axis. Measured before it was named:
            // unrestricted, this sweep reports **82 rows of 512 at 64 seeds**, every sampled
            // one a blank taking part of an inverted pen (`SGR 7` is applied by swapping
            // `fg`/`bg` at write time for us and stored as a bit by both witnesses), and
            // none of them a disagreement about a *written* cell's colour.
            let written: Vec<bool> = (0..SWEEP_COLS)
                .map(|col| !ours(&mine_term, col, row).trim().is_empty())
                .collect();
            let keep = |keys: &[String]| -> Vec<String> {
                keys.iter()
                    .zip(&written)
                    .filter(|(_, w)| **w)
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            let mine = classes(&keep(&our_ink_row(&mine_term, SWEEP_COLS, row)));
            let rio = classes(&keep(&rio_ink_row(&rio_term, SWEEP_COLS, row)));
            let wez = classes(&keep(&wez[usize::from(row)]));
            rows_compared += 1;
            // The plausibility number for this axis: a corpus whose every row is one ink
            // would agree everywhere while measuring nothing.
            if mine.iter().any(|&c| c != mine[0]) {
                rows_with_two_inks += 1;
            }

            if mine == rio && mine == wez {
                continue;
            }
            if rio != wez {
                one_sided += 1;
                continue;
            }
            // **The one excuse, and it is keyed on the cause rather than the direction.** We
            // may *merge* two classes the witnesses separate when — and only when — the cells
            // sit at an ink our own theme spells the same way for two SGR codes. We may never
            // *split* a class they hold together, and a merge at any other ink is not excused
            // either, so a regression that painted cells one colour is still convicted.
            let rio_keys = keep(&rio_ink_row(&rio_term, SWEEP_COLS, row));
            let mut we_split = false;
            let mut unexplained_merge = false;
            for i in 0..mine.len() {
                for j in (i + 1)..mine.len() {
                    if mine[i] != mine[j] && rio[i] == rio[j] {
                        we_split = true;
                    }
                    if mine[i] == mine[j] && rio[i] != rio[j] {
                        let (a, b) = (&rio_keys[i], &rio_keys[j]);
                        let pair = if a < b {
                            (a.clone(), b.clone())
                        } else {
                            (b.clone(), a.clone())
                        };
                        if !colliding.contains(&pair) {
                            unexplained_merge = true;
                        }
                    }
                }
            }
            if !we_split && !unexplained_merge {
                known_collision += 1;
                continue;
            }
            ours_against_both.push(format!(
                "seed {seed} строка {row}:\n  наш       {mine:?}\n  оба они   {rio:?}\n  текст     {:?}",
                ours_row(&mine_term, row)
            ));
        }
    }

    eprintln!(
        "ink partition over {} сидов: строк сравнено {rows_compared}, из них с более чем одной \
         краской {rows_with_two_inks}, наших багов {}, известных (краски \
         темы неразличимы, таких пар {}) {known_collision}, односторонних {one_sided}",
        seed_count(),
        ours_against_both.len(),
        colliding.len()
    );

    assert!(
        rows_with_two_inks > 0,
        "ни одной строки более чем в одну краску: разбиение измеряет пустоту"
    );
    assert!(
        ours_against_both.is_empty(),
        "{} строк(и), где наше разбиение по краскам расходится с обоими эталонами при их \
         согласии — по правилу консенсуса это наш баг. Односторонних: {}. Сравнено строк: \
         {}.\n{}",
        ours_against_both.len(),
        one_sided,
        rows_compared,
        ours_against_both
            .iter()
            .take(6)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// One row of our grid as text, for a failure message only.
fn ours_row(term: &Term, row: u16) -> String {
    (0..SWEEP_COLS)
        .map(|col| ours(term, col, row))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// One row's ink spellings as `libghostty` holds them, in the shape the other three use.
#[cfg(feature = "ghostty")]
fn ghostty_ink_row(term: &libghostty_vt::terminal::Terminal, cols: u16, row: u16) -> Vec<String> {
    use libghostty_vt::terminal::{Point, PointCoordinate};
    (0..cols)
        .map(|col| {
            match term
                .grid_ref(Point::Active(PointCoordinate {
                    x: col,
                    y: u32::from(row),
                }))
                .and_then(|r| r.style())
            {
                Ok(style) => format!(
                    "{:?}/{:?}/{}",
                    style.fg_color, style.bg_color, style.inverse
                ),
                Err(_) => "none".to_string(),
            }
        })
        .collect()
}

/// **A15 read through A14 — `R4a-01`'s own warning, discharged rather than repeated.** The row
/// says a partition reader convicts on agreement between two witnesses and therefore *"inherits
/// the same false-consensus blind spot"*, and that the two rows should be taken together and in
/// that order. This is the second half: every row where the two witnesses hold one partition
/// and we hold another is put to the third lineage, **including the rows the theme-collision
/// filter takes out of the gate** — for the reason A14 gives, that a reader looking only at
/// what survives the filters would report METHOD §6's `0 vs 0`.
///
/// Reported, not gated, exactly as A14 is.
#[cfg(feature = "ghostty")]
#[test]
fn ink_partition_agreement_is_corroborated_by_a_third_lineage() {
    use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

    let (mut agreements, mut corroborated, mut not_alone, mut three_ways) =
        (0u64, 0u64, 0u64, 0u64);

    for seed in 0..seed_count() {
        let bytes = random_stream(seed, 400);
        let mut mine_term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine_term.advance(&bytes, 0);
        let mut rio_term = Crosswords::new(
            Size {
                cols: SWEEP_COLS as usize,
                rows: SWEEP_ROWS as usize,
            },
            CursorShape::Block,
            VoidListener,
            WindowId::from(0u64),
            0,
            DEFAULT_SCROLLBACK_LIMIT,
        );
        Processor::default().advance(&mut rio_term, &bytes);
        let wez = wez_ink_grid(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let mut g = GhosttyTerminal::new(GhosttyOptions {
            cols: SWEEP_COLS,
            rows: SWEEP_ROWS,
            max_scrollback: 1 << 20,
        })
        .expect("ghostty terminal");
        g.vt_write(&bytes);

        for row in 0..SWEEP_ROWS {
            let written: Vec<bool> = (0..SWEEP_COLS)
                .map(|col| !ours(&mine_term, col, row).trim().is_empty())
                .collect();
            let keep = |keys: &[String]| -> Vec<String> {
                keys.iter()
                    .zip(&written)
                    .filter(|(_, w)| **w)
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            let mine = classes(&keep(&our_ink_row(&mine_term, SWEEP_COLS, row)));
            let rio = classes(&keep(&rio_ink_row(&rio_term, SWEEP_COLS, row)));
            let wez = classes(&keep(&wez[usize::from(row)]));
            if rio != wez || mine == rio {
                continue;
            }
            agreements += 1;
            let gh = classes(&keep(&ghostty_ink_row(&g, SWEEP_COLS, row)));
            match corroborate(mine, rio, gh) {
                Corroboration::Corroborated => corroborated += 1,
                Corroboration::WeAreNotAlone => not_alone += 1,
                Corroboration::ThreeWays => three_ways += 1,
            }
        }
    }

    println!(
        "ink partition agreement over {} сидов: согласий эталонов против нас {agreements}, \
         подтверждено третьей линией {corroborated}, третья линия с нами {not_alone}, \
         раскол на троих {three_ways}",
        seed_count()
    );
    assert!(
        agreements > 0,
        "эталоны ни разу не сошлись против нас по краскам — читать нечего"
    );
}

/// **`R2x-05`'s positive control, both directions (METHOD §6).** An alignment reader stuck on
/// `Is` would let every offset comparison through exactly as before it existed, and one stuck
/// on `Blind` would silently empty three sweeps while every one of them still reported green.
/// Two streams, one cause, and the cause is the one this row names.
#[test]
fn a_depth_mismatch_is_blind_and_an_agreeing_depth_is_not() {
    // A wide character at the last column: we and rio blank the column and wrap the pair to
    // the next row, wezterm keeps it where it was printed. One line more consumed on two
    // engines than on the third, so once the buffer scrolls the depths part.
    let shifting = format!("\x1b[1;20H本{}", "\n".repeat(12));
    let (mine, rio, wez) = history_depths(shifting.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(
        aligned(mine, rio),
        Aligned::Is,
        "rio wraps the pair as we do, so its buffer is the same depth: наш {mine}, rio {rio}"
    );
    assert_eq!(
        aligned(mine, wez),
        Aligned::Blind,
        "wezterm kept the pair on the row it was printed on, so its rows are offset against \
         ours from here on: наш {mine}, wez {wez}"
    );

    // The other direction, on a stream with nothing wide in it: the same reader must say the
    // buffers line up, or the three sweeps that consult it would skip every seed.
    let plain = "abc\n".repeat(12);
    let (mine, rio, wez) = history_depths(plain.as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(aligned(mine, rio), Aligned::Is, "наш {mine}, rio {rio}");
    assert_eq!(aligned(mine, wez), Aligned::Is, "наш {mine}, wez {wez}");
    assert!(
        mine > 0,
        "the fixture must scroll, or both readings are of an empty history"
    );
}
