use super::*;

const FG: u32 = 0xefec_e7ff;

/// A 20x10 grid: 200 cells, so the repaint threshold is 50.
fn screen() -> Screen {
    Screen::new(20, 10, FG)
}

#[test]
fn a_small_in_place_update_stays_below_the_repaint_gate() {
    let mut s = screen();
    s.write_row(0, "cpu  12%", 1000);
    s.finish_batch();

    s.begin_batch();
    s.write_row(0, "cpu  97%", 5000);
    assert_eq!(s.batch_rewrite_count(), 2);
    assert!(!s.finish_batch(), "a two-character change is not a repaint");
}

#[test]
fn a_full_table_update_is_a_repaint() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 200);
    assert!(s.finish_batch(), "a whole-grid rewrite should be a repaint");
    assert_eq!(s.cell(0, 0).unwrap().ch, 'b');
}

#[test]
fn a_first_paint_only_counts_written_padding() {
    let mut s = screen();
    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "first appearance!!!!", 1000);
    }
    // The text itself is a first appearance. Each 19-character row writes one padding
    // space into the twentieth cell, matching the historical repaint classification.
    assert_eq!(s.batch_rewrite_count(), 10);
    assert!(!s.finish_batch());
}

#[test]
fn an_early_repaint_verdict_keeps_later_writes_correct() {
    let mut s = screen();
    for row in 0..3 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..3 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
    }
    s.put(0, 5, 'n', FG, 0, 0, 5000);

    assert_eq!(s.batch_rewrite_count(), 200);
    assert!(s.finish_batch());
    assert_eq!(s.cell(0, 0).unwrap().ch, 'b');
    assert_eq!(s.cell(0, 5).unwrap().ch, 'n');
}

#[test]
fn the_threshold_sits_between_the_two_workloads() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..2 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 40);
    assert!(!s.finish_batch(), "40 of 200 cells should not be a repaint");

    s.begin_batch();
    for row in 0..4 {
        s.write_row(row, "cccccccccccccccccccc", 9000);
    }
    assert_eq!(s.batch_rewrite_count(), 200);
    assert!(s.finish_batch(), "80 of 200 cells should be a repaint");
}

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
    assert_eq!(s.batch_rewrite_count(), 20);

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
    assert_eq!(s.batch_rewrite_count(), 20);
}

#[test]
fn batches_do_not_leak_into_each_other() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for row in 0..10 {
        s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
    }
    assert!(s.finish_batch());

    s.begin_batch();
    s.write_row(0, "Xbbbbbbbbbbbbbbbbbbb", 3000);
    assert_eq!(s.batch_rewrite_count(), 1);
    assert!(
        !s.finish_batch(),
        "the previous repaint leaked into this batch"
    );
}

#[test]
fn a_shift_carries_marks_onto_an_unmarked_destination() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for col in 0..10 {
        s.put(col, 0, 'b', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 10);

    s.insert_cells(0, 0, 10, Blank::NONE);
    assert_eq!(s.batch_rewrite_count(), 10);

    for col in 0..20 {
        s.put(col, 0, 'c', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 20);
}

#[test]
fn a_scrolls_blanking_retires_dedup_marks_on_the_cleared_row() {
    let mut s = screen();
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for col in 0..20 {
        s.put(col, 0, 'b', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 20);

    s.scroll_up(0, 9, 1, Blank::NONE);
    let last = s.rows - 1;
    for col in 0..20 {
        s.put(col, last, 'c', FG, 0, 0, 5000);
    }
    assert_eq!(s.batch_rewrite_count(), 40);
}
