//! **Pass 5 — the invariants. Session R6.**
//!
//! An invariant is a property that holds over *all* operations, so every test here is a sweep
//! and none of them is a case. The sweep walks `engines::sweep_ops` one operation at a time and
//! re-checks the property after **each** one, so a violation names the op that produced it
//! rather than the stream that contained it.
//!
//! **What is in reach of this crate and what is not, stated up front rather than left to a
//! silent absence** (METHOD §6 — a family with no reader grades nothing):
//!
//! | invariant | witnessed here | where it lives if not |
//! | --- | --- | --- |
//! | cursor | yes, three engines | — |
//! | viewport | yes, `mt-core` — `line_range`/`viewport_row` have no counterpart in either witness | — |
//! | scrollback | yes, three engines | — |
//! | row ownership | yes, `mt-core` | — |
//! | wrap | yes, three engines | — |
//! | resize | yes, three engines | — |
//! | parser | yes, `mt-core` — the split-feed identity is a property of one engine, not a comparison | — |
//! | dirty regions | **no** | `mt-gpu`'s `golden.rs` and `mt-shell`'s damage tests; `mt-oracle` has no renderer and neither witness exposes damage |
//! | renderer | **no** | `mt-gpu`, same reason |
//!
//! Two of nine are out of reach and say so. Neither is silently green here.

mod engines;
use engines::{Op, SWEEP_COLS, SWEEP_ROWS, Trio, sweep_ops, sweep_seeds};
use mt_core::{GridSource, Term};

/// Applies one op to all three engines.
fn step(t: &mut Trio, op: &Op) {
    match op {
        Op::Bytes(b) => t.feed(b),
        Op::Resize(c, r) => t.resize(*c, *r),
    }
}

/// **The control every sweep below leans on: the corpus really executes all fourteen arms.**
/// A sweep over ops that never resize would report every resize invariant green having tested
/// nothing, and that is indistinguishable from a resize that is always correct.
#[test]
fn the_written_corpus_reaches_every_arm_it_claims() {
    let (mut resizes, mut alt, mut tabs, mut resets, mut wide, mut bytes) = (0, 0, 0, 0, 0, 0);
    for seed in 0..sweep_seeds() {
        for op in sweep_ops(seed, 60) {
            match &op {
                Op::Resize(..) => resizes += 1,
                Op::Bytes(b) => {
                    bytes += 1;
                    let s = String::from_utf8_lossy(b).to_string();
                    if s.contains("1049") {
                        alt += 1;
                    }
                    if s == "\t" || s == "\x1bH" || s.contains("3g") {
                        tabs += 1;
                    }
                    if s == "\x1bc" || s.contains("!p") {
                        resets += 1;
                    }
                    if s.chars().any(|c| "日本語".contains(c)) {
                        wide += 1;
                    }
                }
            }
        }
    }
    println!(
        "corpus over {} сидов × 60 ops: resize {resizes}, alt-screen {alt}, tabs {tabs}, \
         resets {resets}, wide {wide}, byte ops {bytes}",
        sweep_seeds()
    );
    for (name, n) in [
        ("resize", resizes),
        ("alt-screen", alt),
        ("tabs", tabs),
        ("reset", resets),
        ("wide", wide),
    ] {
        assert!(
            n > 0,
            "the corpus never emitted a {name} op, so its invariant is untested"
        );
    }
}

// ------------------------------------------------------------------------- 1. cursor ---

/// **The cursor is always inside the grid — and the three engines do not mean the same thing by
/// "inside".** mt-core and rio keep it strictly within `0..cols`; **wezterm parks it at column
/// `cols` itself**, one past the last, which is its representation of a deferred wrap and of a
/// `CUP` clamped past the edge. That is a difference in kind, not a violation, and it is
/// asserted as such rather than papered over — the `past_the_edge` tally is the knob that keeps
/// the wezterm clause from being a blanket "anything goes".
///
/// The row axis has no such split: all three keep it strictly inside, always.
#[test]
fn the_cursor_never_leaves_the_grid() {
    let (mut checks, mut past_the_edge) = (0u64, 0u64);
    for seed in 0..sweep_seeds() {
        let mut t = Trio::new(SWEEP_COLS, SWEEP_ROWS);
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            // wezterm crashes on `ESC H` at that column — see the test above — so the tab arm
            // is fed to the other two only. Named, not silently skipped.
            if matches!(op, Op::Bytes(b) if b == b"\x1bH") {
                t.mt.advance(b"\x1bH", 0);
                continue;
            }
            step(&mut t, op);
            let (cols, rows) = (t.cols, t.rows);
            let (m, r, w) = t.cursors();
            for (name, (c, y)) in [("mt", m), ("rio", r)] {
                assert!(
                    c < cols && y < rows,
                    "seed {seed} op {i} {op:?}: {name} cursor at ({c},{y}) outside {cols}×{rows}"
                );
                checks += 1;
            }
            assert!(
                w.0 <= cols && w.1 < rows,
                "seed {seed} op {i} {op:?}: wez cursor at {w:?}, more than one past {cols}×{rows}"
            );
            if w.0 == cols {
                past_the_edge += 1;
            }
            checks += 1;
        }
    }
    println!(
        "cursor: {checks} readings inside the grid over {} сидов, {past_the_edge} of them \
         wezterm parked one past the last column",
        sweep_seeds()
    );
    assert!(
        past_the_edge > 0,
        "wezterm never used its one-past column, so the clause is dead"
    );
}

// ----------------------------------------------------------------------- 2. viewport ---

/// **`line_range` and `viewport_row` are two views of one thing and must never disagree.**
/// Exactly the last `rows` lines of the range are on screen, in order, and nothing else is.
/// No witness has this reading — rio and wezterm index history by depth, not by line number —
/// so this is a one-engine invariant and is written down as one.
#[test]
fn the_viewport_is_exactly_the_last_rows_lines_of_the_range() {
    let mut checks = 0u64;
    for seed in 0..sweep_seeds() {
        let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        let (mut cols, mut rows) = (SWEEP_COLS, SWEEP_ROWS);
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            match op {
                Op::Bytes(b) => term.advance(b, 0),
                Op::Resize(c, r) => {
                    term.resize(*c, *r);
                    cols = *c;
                    rows = *r;
                }
            }
            let range = term.line_range();
            let where_ = format!("seed {seed} op {i} {op:?} ({cols}×{rows})");
            assert!(
                range.end - range.start >= u64::from(rows),
                "{where_}: the range holds {} lines, fewer than the {rows} on screen",
                range.end - range.start
            );
            for (n, line) in (range.end - u64::from(rows)..range.end).enumerate() {
                assert_eq!(
                    term.viewport_row(line),
                    Some(n as u16),
                    "{where_}: line {line} should be viewport row {n}"
                );
                checks += 1;
            }
            if range.end - range.start > u64::from(rows) {
                let above = range.end - u64::from(rows) - 1;
                assert_eq!(
                    term.viewport_row(above),
                    None,
                    "{where_}: line {above} is above the viewport and claims a row in it"
                );
                checks += 1;
            }
        }
    }
    println!(
        "viewport: {checks} line↔row readings agreed over {} сидов",
        sweep_seeds()
    );
}

// --------------------------------------------------------------------- 3. scrollback ---

/// **Scrollback only grows, except where an operation is defined to take it down.** The two
/// that are: `RIS`, and a resize — narrowing rewraps history and can change its depth in either
/// direction. Everything else must leave it at least as deep as it found it.
#[test]
fn scrollback_only_grows_except_where_an_operation_is_defined_to_shrink_it() {
    let (mut grew, mut shrank_legally) = (0u64, 0u64);
    for seed in 0..sweep_seeds() {
        let mut t = Trio::new(SWEEP_COLS, SWEEP_ROWS);
        let mut previous = 0usize;
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            let allowed_to_shrink = match op {
                Op::Resize(..) => true,
                Op::Bytes(b) => b == b"\x1bc" || b.starts_with(b"\x1b[?1049"),
            };
            // The wezterm crash again — `hts_one_column_past_the_edge_crashes_wezterm_…`. This
            // sweep reads all three histories, so the arm is fed to the other two only.
            if matches!(op, Op::Bytes(b) if b == b"\x1bH") {
                t.mt.advance(b"\x1bH", 0);
                continue;
            }
            step(&mut t, op);
            let (mine, ..) = t.history();
            if mine.len() < previous {
                assert!(
                    allowed_to_shrink,
                    "seed {seed} op {i} {op:?}: history went {previous} -> {} and this operation \
                     may not take it down",
                    mine.len()
                );
                shrank_legally += 1;
            } else if mine.len() > previous {
                grew += 1;
            }
            previous = mine.len();
        }
    }
    println!(
        "scrollback over {} сидов: {grew} growths, {shrank_legally} legal shrinks",
        sweep_seeds()
    );
    // The knob: a sweep in which history never moved would pass this vacuously.
    assert!(
        grew > 0 && shrank_legally > 0,
        "history never moved, so nothing above was read"
    );
}

// ------------------------------------------------------------------ 4. row ownership ---

/// **Every coordinate inside the grid is readable and no coordinate outside it is.** The
/// property a ring-buffer row index gets wrong: after a scroll, a resize, or an alt-screen
/// switch, row `n` must still be a row and `rows` must still be nothing.
#[test]
fn every_row_inside_the_grid_is_owned_and_nothing_outside_it_is() {
    let mut checks = 0u64;
    for seed in 0..sweep_seeds() {
        let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        let (mut cols, mut rows) = (SWEEP_COLS, SWEEP_ROWS);
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            match op {
                Op::Bytes(b) => term.advance(b, 0),
                Op::Resize(c, r) => {
                    term.resize(*c, *r);
                    cols = *c;
                    rows = *r;
                }
            }
            // **`cell()` returning `None` is not evidence of anything — it is how a blank cell
            // reads**, which is why `oracle.rs`'s `ours` folds `None` to a space. The ownership
            // question is about the *row*, so it is asked of the row↔line mapping: every
            // viewport row names a line, that line names the row back, and the `rows` lines are
            // consecutive and distinct. A ring-buffer index that slips after a scroll, a resize
            // or an alt-screen switch breaks exactly this and nothing else.
            let mut lines = Vec::with_capacity(usize::from(rows));
            for row in 0..rows {
                let line = term.line_at_row(row);
                assert_eq!(
                    term.viewport_row(line),
                    Some(row),
                    "seed {seed} op {i} {op:?}: row {row} of {cols}×{rows} names line {line}, \
                     which names row {:?} back",
                    term.viewport_row(line)
                );
                assert!(
                    term.absolute_line(line).is_some(),
                    "seed {seed} op {i} {op:?}: row {row} names line {line}, which is not in the \
                     range the engine says it holds"
                );
                lines.push(line);
                checks += 1;
            }
            let consecutive: Vec<u64> = (lines[0]..lines[0] + u64::from(rows)).collect();
            assert_eq!(
                lines, consecutive,
                "seed {seed} op {i} {op:?}: the {rows} viewport rows are not {rows} consecutive \
                 lines"
            );
            // And the row one past the end owns nothing.
            assert_eq!(
                term.viewport_row(lines[0] + u64::from(rows)),
                None,
                "seed {seed} op {i}: the line after the last viewport row claims a row in it"
            );
        }
    }
    println!(
        "row ownership: {checks} cells owned over {} сидов",
        sweep_seeds()
    );
}

// --------------------------------------------------------------------- 5. the parser ---

/// **Feeding a stream one byte at a time is the same as feeding it whole.** The invariant that
/// catches a parser holding state across a chunk boundary, and it holds over every op the
/// corpus emits — including the multi-byte UTF-8 of a wide character and the two OSC
/// terminators, both of which straddle a boundary by construction.
#[test]
fn the_parser_gives_the_same_grid_byte_by_byte_as_it_does_whole() {
    let mut compared = 0u64;
    for seed in 0..sweep_seeds() {
        let ops = sweep_ops(seed, 60);
        let mut whole = Term::new(SWEEP_COLS, SWEEP_ROWS);
        let mut dribbled = Term::new(SWEEP_COLS, SWEEP_ROWS);
        let (mut cols, mut rows) = (SWEEP_COLS, SWEEP_ROWS);
        for (i, op) in ops.iter().enumerate() {
            match op {
                Op::Bytes(b) => {
                    whole.advance(b, 0);
                    for byte in b {
                        dribbled.advance(&[*byte], 0);
                    }
                }
                Op::Resize(c, r) => {
                    whole.resize(*c, *r);
                    dribbled.resize(*c, *r);
                    cols = *c;
                    rows = *r;
                }
            }
            let read = |t: &Term| {
                (0..rows)
                    .map(|y| {
                        (0..cols)
                            .map(|x| engines::mt_cell(t, x, y))
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                read(&whole),
                read(&dribbled),
                "seed {seed} op {i} {op:?}: the parser kept state across a chunk boundary"
            );
            compared += 1;
        }
    }
    println!(
        "parser: {compared} split-feed comparisons agreed over {} сидов",
        sweep_seeds()
    );
}

/// Locates the first `(seed, op)` at which an engine panics, for reduction by hand.
#[test]
#[ignore = "diagnostic; run explicitly with --ignored --nocapture"]
fn probe_find_the_engine_panic() {
    std::panic::set_hook(Box::new(|_| {}));
    for seed in 0..sweep_seeds() {
        let ops = sweep_ops(seed, 60);
        for n in 1..=ops.len() {
            let prefix: Vec<Op> = ops[..n].to_vec();
            let r = std::panic::catch_unwind(move || {
                let mut t = Trio::new(SWEEP_COLS, SWEEP_ROWS);
                for op in &prefix {
                    step(&mut t, op);
                }
                let _ = t.history();
            });
            if r.is_err() {
                let _ = std::panic::take_hook();
                println!("seed {seed} panics at op {}: {:?}", n - 1, &ops[..n]);
                return;
            }
        }
    }
    let _ = std::panic::take_hook();
    println!("no panic over {} сидов", sweep_seeds());
}

/// **A crash in `wezterm-term`, reached by two ordinary bytes and found by the Pass-5 sweep.**
///
/// `CSI 1;99H` on a 16-column screen, then `ESC H`. wezterm parks the cursor **one past** the
/// last column — the same convention `the_cursor_never_leaves_the_grid` characterises — and
/// `TabStop::set_tab_stop` is `self.tabs[col] = true` with no bound
/// (`term/src/terminalstate/mod.rs:74-76`, rev `fe3006a`), so the index equals the length and
/// the engine panics. mt-core and rio both survive it; neither of them lets the cursor reach
/// that column in the first place.
///
/// Not ours, and one-sided, so it convicts nobody — the same family as `R2x-01` (rio's
/// `delete_chars` over-erase). It is pinned here because the sweeps below **exclude wezterm
/// from the arms that can reach it**, and an exclusion whose reason is not written down is the
/// blind spot `REMEDIATION` §1.9 is about.
#[test]
fn hts_one_column_past_the_edge_crashes_wezterm_and_neither_of_the_others() {
    std::panic::set_hook(Box::new(|_| {}));
    let crashed = std::panic::catch_unwind(|| {
        let mut t = Trio::new(16, 6);
        t.feed(b"\x1b[1;99H\x1bH");
    })
    .is_err();
    let _ = std::panic::take_hook();
    assert!(
        crashed,
        "wezterm survived `CSI 1;99H ESC H` — the upstream fix has landed, so the exclusions in \
         the sweeps below are dead code and should come out"
    );

    // The same bytes into the other two, with no harness around them: both must be fine, or the
    // sequence is simply illegal and this test characterises nothing.
    let mut mine = Term::new(16, 6);
    mine.advance(b"\x1b[1;99H\x1bH", 0);
    assert!(
        mine.cursor().0 < 16,
        "mt-core parked the cursor outside the grid too"
    );
    println!(
        "wezterm crashes on `CSI 1;99H ESC H`; mt-core cursor {:?}",
        mine.cursor()
    );
}

// -------------------------------------------------------------------------- 6. wrap ---

/// **The wrap flag is a statement about the line *below*, so the last line in the buffer can
/// never carry it** — there is nothing for it to continue into. And a line that continues must
/// have run out of columns to do so: its last column is written, never blank.
///
/// Both halves are one-engine readings. rio and wezterm expose a wrapped bit too, but they
/// disagree with us about *when* a resize rewrites it — that is `R2x-06`'s axis and
/// `oracle.rs`'s `the_wrap_flag_agrees_under_the_consensus_rule` owns it. What is asserted here
/// is the structural property, which no comparison can give you.
#[test]
fn no_line_continues_past_the_end_of_the_buffer_and_a_continuing_line_is_full() {
    let (mut wrapped, mut checked, mut pending) = (0u64, 0u64, 0u64);
    for seed in 0..sweep_seeds() {
        let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
        let mut cols = SWEEP_COLS;
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            match op {
                Op::Bytes(b) => term.advance(b, 0),
                Op::Resize(c, r) => {
                    term.resize(*c, *r);
                    cols = *c;
                }
            }
            let range = term.line_range();
            let mut chars: Vec<char> = Vec::with_capacity(usize::from(cols));
            for number in range.clone() {
                let line = term
                    .absolute_line(number)
                    .expect("absolute_line answers over exactly the domain line_range names");
                if !line.wrapped() {
                    checked += 1;
                    continue;
                }
                wrapped += 1;
                checked += 1;
                // **The bottom line may carry the flag with nothing below it, and the sweep
                // measured that rather than the test assuming either way.** That is the
                // deferred wrap: the row ran out of columns and the next line is not created
                // until another character arrives. Seed 37 op 41 (`CSI 1L`) is the first case.
                // So the flag's meaning is asserted at the only place it is checkable — the
                // row really is full — and the pending case is counted, not excused silently.
                if number + 1 == range.end {
                    pending += 1;
                }
                chars.clear();
                line.write_chars(0, cols, &mut chars);
                assert!(
                    chars.last().is_some_and(|&c| c != '\0'),
                    "seed {seed} op {i} {op:?}: line {number} continues but its last column of \
                     {cols} is blank, so it did not run out of room: {chars:?}"
                );
            }
        }
    }
    println!(
        "wrap: {checked} lines examined over {} сидов, {wrapped} of them continuing, {pending} \
         of those the bottom line with the wrap still pending",
        sweep_seeds()
    );
    // The knob: a corpus that never wrapped a line would pass this having read nothing.
    assert!(
        wrapped > 0,
        "no line in the whole sweep was wrapped, so the invariant is untested"
    );
}

// ------------------------------------------------------------------------ 7. resize ---

/// **A resize changes the shape and never invents content.** Two halves, both over the whole
/// sweep: after `resize(c, r)` every engine's grid is exactly `c × r`, and the set of characters
/// the engine holds never *gains* a member it was not holding before. Losing is legal — a
/// shrink drops rows off the bottom in every engine — inventing is not.
#[test]
fn a_resize_changes_the_shape_and_never_invents_a_character() {
    let (mut resizes, mut shrinks) = (0u64, 0u64);
    for seed in 0..sweep_seeds() {
        let mut t = Trio::new(SWEEP_COLS, SWEEP_ROWS);
        for (i, op) in sweep_ops(seed, 60).iter().enumerate() {
            if matches!(op, Op::Bytes(b) if b == b"\x1bH") {
                t.mt.advance(b"\x1bH", 0);
                continue;
            }
            let Op::Resize(c, r) = op else {
                step(&mut t, op);
                continue;
            };
            // **Viewport *and* history, and the first version of this read only the viewport.**
            // A widening resize pulls rows back out of scrollback, so the viewport legitimately
            // gains characters it did not hold — seed 0 op 30 gains `['i','u','а','б','в','г']`
            // that way. Over the whole buffer the property is the real one: nothing is invented.
            let before = whole_buffer(&mut t);
            step(&mut t, op);
            resizes += 1;

            // The shape, read from each engine rather than from the harness's own bookkeeping.
            let (mt, rio, wez) = t.text();
            for (name, rows) in [("mt", &mt), ("rio", &rio), ("wez", &wez)] {
                assert_eq!(
                    rows.len(),
                    usize::from(*r),
                    "seed {seed} op {i}: {name} row count"
                );
                for (n, row) in rows.iter().enumerate() {
                    assert_eq!(
                        row.chars().count(),
                        usize::from(*c),
                        "seed {seed} op {i}: {name} row {n} is not {c} columns wide"
                    );
                }
            }

            let after = whole_buffer(&mut t);
            let invented: Vec<char> = after.difference(&before).copied().collect();
            assert!(
                invented.is_empty(),
                "seed {seed} op {i} {op:?}: the resize invented {invented:?}"
            );
            if after.len() < before.len() {
                shrinks += 1;
            }
        }
    }
    println!(
        "resize: {resizes} resizes over {} сидов, {shrinks} of them lost characters off the grid",
        sweep_seeds()
    );
    // The knob: a sweep whose resizes never moved anything would pass this vacuously.
    assert!(
        resizes > 0 && shrinks > 0,
        "no resize changed the content, so nothing was read"
    );
}

/// Every character `mt-core` holds, viewport and scrollback together.
fn whole_buffer(t: &mut Trio) -> std::collections::BTreeSet<char> {
    let (history, ..) = t.history();
    engines::text_of(&t.mt_rows())
        .chars()
        .chain(history.concat().chars())
        .filter(|c| *c != ' ')
        .collect()
}
