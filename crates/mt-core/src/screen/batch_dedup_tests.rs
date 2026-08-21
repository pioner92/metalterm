use super::*;

#[test]
fn a_cell_rewritten_twice_in_one_update_counts_once() {
    // A program redrawing the same small region repeatedly must not be mistaken for
    // a full repaint.
    let mut s = Screen::new(20, 10, 0xefec_e7ff);
    s.write_row(0, "aaaa", 1000);
    s.finish_batch();

    s.begin_batch();
    for i in 0..50 {
        s.write_row(0, if i % 2 == 0 { "bbbb" } else { "cccc" }, 2000);
    }
    let counted = s.batch_rewrite_count();
    assert!(
        counted <= 20,
        "counted {counted} rewrites on a 20-column row — duplicates are not deduped"
    );
    assert!(
        !s.finish_batch(),
        "repeated small writes tripped the repaint gate"
    );
}

#[test]
fn the_count_never_exceeds_the_grid() {
    let mut s = Screen::new(20, 10, 0xefec_e7ff);
    for row in 0..10 {
        s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
    }
    s.finish_batch();

    s.begin_batch();
    for _ in 0..5 {
        for row in 0..10 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
        }
    }
    assert!(
        s.batch_rewrite_count() <= 200,
        "counted {} of 200 cells",
        s.batch_rewrite_count()
    );
}
