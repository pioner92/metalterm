use super::*;

const FG: u32 = 0xefec_e7ff;

/// A 20x10 grid: 200 cells, so the repaint threshold is 50.
fn screen() -> Screen {
    Screen::new(20, 10, FG)
}

fn animated(s: &Screen, col: u16, row: u16) -> u16 {
    s.cell(col, row).map_or(0, |c| {
        c.flags & (flags::MORPH | flags::MORPH_SHORT | flags::FLASH)
    })
}

#[test]
fn a_small_in_place_update_keeps_its_animation() {
    // The behaviour the design's premise exists for: a few characters change and they morph.
    let mut s = screen();
    s.write_row(0, "cpu  12%", 1000);
    s.finish_batch();

    s.begin_batch();
    s.write_row(0, "cpu  97%", 5000);
    assert!(!s.finish_batch(), "a two-character change is not a repaint");
    assert_ne!(animated(&s, 5, 0), 0, "the changed digit should animate");
}

/// The `top` case: one update rewrites most of the grid, so it is a repaint and
/// nothing should scramble.
#[test]
fn a_full_table_repaint_revokes_its_animations() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
    }
    assert!(
        s.finish_batch(),
        "a whole-grid rewrite should count as a repaint"
    );

    for row in 0..10 {
        assert_eq!(
            animated(&s, 0, row),
            0,
            "row {row} still animates after a repaint"
        );
    }
    // The content and birth still updated — only the animation was revoked.
    assert_eq!(s.cell(0, 0).unwrap().ch, 'b');
}

/// First appearances are never revoked, however much of the grid they cover: a
/// screenful of `ls` output arriving at once is the reveal the design wants.
#[test]
fn a_first_paint_of_the_whole_grid_still_morphs() {
    let mut s = screen();
    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "first appearance!!!!", 1000);
    }
    assert!(
        !s.finish_batch(),
        "first writes must not count as a repaint"
    );
    assert_eq!(
        animated(&s, 0, 0) & flags::MORPH,
        flags::MORPH,
        "a first paint lost its morph"
    );
}

#[test]
fn the_threshold_sits_between_the_two_workloads() {
    // Just under: 4 rows of 20 = 80 cells... too many. Use 2 rows = 40 < 50.
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..2 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
    }
    assert!(!s.finish_batch(), "40 of 200 cells should not be a repaint");
    assert_ne!(animated(&s, 0, 0), 0);

    s.begin_batch();
    for row in 0..4 {
        s.write_row(row, "cccccccccccccccccccc", 9000);
    }
    assert!(s.finish_batch(), "80 of 200 cells should be a repaint");
    assert_eq!(animated(&s, 0, 0), 0);
}

/// B6: a batch that printed and then moved the grid revoked the wrong cells.
///
/// `batch_rewrites` stores absolute cell indices, and every mover of cells — a region
/// scroll, `scroll_down`, `insert_cells`, `delete_cells` — used to `copy_within` the
/// grid without shifting them, the way `shift_deletion_candidates` shifts its own. So
/// `finish_batch` wrote its revocation through stale indices: cells that were not
/// rewritten lost their animation and the rewritten ones kept theirs. vim prints and
/// inserts lines all day, so this was not a corner.
///
/// Found while landing the row ring and measured to predate it rather than argued: with
/// `row_map` in order `normalize` returns immediately and the code that ran here was
/// master's, byte for byte, and failed identically. Nothing else in the suite reaches
/// it, because the oracle does not compare animation flags and no other batch in this
/// file spans a scroll — which is why the assertion sweeps the whole grid rather than
/// naming a cell.
#[test]
fn a_repaint_revoked_across_a_ring_turn_lands_on_the_right_cells() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    // Rows 1..=3 carry the batch past the fifty-cell repaint threshold on their own.
    for row in 1..4 {
        s.write_row(row, "cccccccccccccccccccc", 5000);
    }
    // Row 0 is rewritten in its **left half only**, so the indices recorded for it are
    // columns 0..10 and nothing beyond.
    for col in 0..10 {
        s.put(col, 0, 'c', FG, 0, 0, 5000);
    }
    // **The mover has to carry those cells outside the recorded set, and that is the
    // whole point of this shape.** This test used to scroll here, which was the right
    // mover when it was written — but the row table turned every scroll into a rotation
    // of row indices, so no cell moves and the stored indices stay valid. It went on
    // passing with the fix removed: a test that had quietly stopped measuring what it
    // names. `ICH` still shifts cells inside a row, and shifting row 0 right by ten puts
    // every animated cell on a column this batch never recorded. Rewriting the whole row
    // instead would hide the bug again — the shifted cells would land on indices that
    // are in the list anyway, which is exactly why the first rewrite of this test failed
    // to bite.
    s.insert_cells(0, 0, 10, Blank::NONE);

    assert!(s.finish_batch(), "well past the 50-cell threshold");
    for row in 0..10 {
        for col in 0..20 {
            assert_eq!(
                animated(&s, col, row) & (flags::MORPH_SHORT | flags::FLASH),
                0,
                "cell ({col},{row}) kept a rewrite animation the repaint revoked"
            );
        }
    }
}

/// The per-cell dedup has to describe the cell that is at the address *now*.
///
/// `batch_mark` is the reason a program redrawing one region over and over does not
/// inflate the rewrite count until it trips the repaint gate — measured at 4819 % of the
/// grid before it existed. It is indexed by cell, so anything that moves cells or blanks
/// them has to carry or retire it, and until 2026-08-15 `ICH`/`DCH` did neither.
///
/// Twenty cells are rewritten, shifted ten columns right, and rewritten again. Every one
/// of the forty writes lands on a cell whose current occupant has already been counted
/// or has just been blanked, so the honest count is twenty: ten for the cells that were
/// shifted away and rewritten at their new home, ten for the blanks that took their
/// place. Left stale, the marks make the second pass look like fresh work.
#[test]
fn a_shift_carries_the_dedup_marks_with_the_cells() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for col in 0..20 {
        s.put(col, 0, 'b', FG, 0, 0, 5000);
    }
    let after_first = s.batch_rewrite_count();
    assert_eq!(after_first, 20, "twenty cells rewritten");

    s.insert_cells(0, 0, 10, Blank::NONE);
    // Ten of the twenty recorded rewrites follow their cells to columns 10..20; the ten
    // that named those columns are dropped, because the shift overwrote the cells they
    // described. That is `shift_batch_rewrites` (B6) and it leaves the count at ten.
    assert_eq!(
        s.batch_rewrite_count(),
        10,
        "the shift carried ten and retired ten"
    );

    for col in 0..20 {
        s.put(col, 0, 'c', FG, 0, 0, 5000);
    }

    // Columns 10..19 carry the marks that travelled with them, so rewriting them counts
    // nothing new. Columns 0..9 are the blanks the shift created; their marks were
    // retired with the content that left, so those ten are fresh work. Leave the marks
    // behind and the blanks look already-counted: the second pass adds nothing and the
    // count stays at ten, under-reporting the batch to the repaint gate.
    assert_eq!(
        s.batch_rewrite_count(),
        20,
        "the shift left the dedup marks behind — rewriting the blanks it created was \
         skipped as already counted"
    );
}

#[test]
fn batches_do_not_leak_into_each_other() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    // A repaint, then a small change. The small change must keep its animation.
    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
    }
    assert!(s.finish_batch());

    s.begin_batch();
    s.write_row(0, "Xbbbbbbbbbbbbbbbbbbb", 3000);
    assert!(
        !s.finish_batch(),
        "the previous repaint leaked into this batch"
    );
    assert_ne!(animated(&s, 0, 0), 0, "the small change lost its animation");
}

/// The other half of the same claim: the marks **travel** with the cells a shift moves.
///
/// `a_shift_carries_the_dedup_marks_with_the_cells` above looks like the witness for it
/// and is not. It writes all twenty columns before the shift, so every mark in the
/// source range already equals the destination's, and `batch_mark.copy_within` is a
/// no-op on that fixture: struck out, the whole workspace stayed green — mt-core,
/// mt-gpu, mt-shell, mt-atlas, mt-app and xtask (R1-06, `LEDGER.md:123`). The oracle
/// cannot stand in either; no reference engine models a repaint counter.
///
/// What discriminates is marking **half** the row, so the shift lands a marked range on
/// an unmarked destination. Columns 10..20 then carry marks that travelled and count
/// nothing on the second pass; columns 0..10 are the blanks the shift created and are
/// fresh work. Twenty. Leave the marks behind and the ten that travelled are counted a
/// second time: thirty, and the repaint gate fires on a batch that did not earn it.
#[test]
fn a_shift_carries_the_marks_onto_an_unmarked_destination() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for col in 0..10 {
        s.put(col, 0, 'b', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 10, "ten cells rewritten");

    // Columns 0..10 — the marked half — move to 10..20, which nothing has marked.
    s.insert_cells(0, 0, 10, Blank::NONE);
    assert_eq!(s.batch_rewrite_count(), 10, "the shift carried all ten");

    for col in 0..20 {
        s.put(col, 0, 'c', FG, 0, 0, 5000);
    }

    assert_eq!(
        s.batch_rewrite_count(),
        20,
        "the marks did not travel — columns 10..20 were counted a second time"
    );
}

/// A scroll's blanking must **retire** the dedup marks over the row it clears, and only
/// the whole-row fast path does: it calls `clear_side_range`, which zeroes `batch_mark`;
/// the general path clears a cell at a time through `clear_side`, which does not touch
/// it. So the fast path is not only an optimisation, and disabling it left the whole
/// suite green — no test guarded that half of it (R1-07, `LEDGER.md:106`).
///
/// The row a scroll blanks is the one that was at the **top**: the ring turns, the cells
/// stay. So the marks that must be retired are the ones written to row 0, and reading
/// any other row reads cells that were never marked — which is how a test here can look
/// like the witness and witness nothing.
#[test]
fn a_scrolls_blanking_retires_the_dedup_marks_over_the_row_it_clears() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for col in 0..20 {
        s.put(col, 0, 'b', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 20, "twenty cells rewritten");

    // Row 0's cells come round to the bottom, where the scroll blanks them.
    s.scroll_up(0, 9, 1, Blank::NONE);
    let last = s.rows - 1;
    for col in 0..20 {
        s.put(col, last, 'c', FG, 0, 0, 5000);
    }

    assert_eq!(
        s.batch_rewrite_count(),
        40,
        "the blanking left the dedup marks on the cells it cleared — writing to the row \
         the scroll exposed was skipped as already counted"
    );
}
