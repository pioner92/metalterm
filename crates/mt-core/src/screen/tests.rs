use super::*;

const FG: u32 = 0xefec_e7ff;

fn screen() -> Screen {
    Screen::new(20, 4, FG)
}

/// An erased cell reports no birth, and nothing was testing it.
///
/// Before D3 this was free: `Cell::erased` set `birth_ms: 0` as part of the literal, so
/// the value could not drift from the cell. With the timing in a parallel array it has
/// to be cleared by hand at every blanking site, and an injection that removed all of
/// them reddened **nothing** — the whole suite was blind to it. A stale birth on an
/// erased cell is a cell that animates as though it still held the character that was
/// wiped.
#[test]
fn erasing_a_cell_clears_its_birth() {
    let mut s = screen();
    s.put(0, 0, 'x', FG, 0, 0, 1000);
    assert_eq!(s.cell(0, 0).expect("written").birth_ms, 1000);

    s.erase_cells(0, 0, 1, Blank::NONE);
    // An erased cell holds a space and reports nothing to draw, so read the array directly.
    assert_eq!(
        s.birth[0], 0,
        "the erase left a stale birth on the cell it wiped"
    );

    // The whole-row fast path is a separate site, and the public `erase_cells` cannot
    // reach it — it passes `decay: true`, which the fast path excludes. Only a scroll's
    // blanking goes there, so that is what this drives. Getting this wrong the first
    // time is why the injection is worth running twice: the test passed and still
    // witnessed nothing.
    // The row a scroll exposes at the bottom is the row that was at the **top** — the
    // ring turns, the cells stay. So the birth that must be cleared is the one written
    // to row 0, and checking any other row reads a cell that was zero anyway, which is
    // how the first version of this passed while witnessing nothing.
    let last = s.rows - 1;
    s.put(3, 0, 'y', FG, 0, 0, 2000);
    let exposed = s.row_start(0) + 3;
    assert_eq!(s.birth[exposed], 2000);
    s.scroll_up(0, last, 1, Blank::NONE);
    assert_eq!(
        s.birth[exposed], 0,
        "the row the scroll exposed kept the birth of the content that left it"
    );
}

/// A resize carries the timing with the cell it describes.
///
/// The other half of D3, and the one the suite was blind to: rebuilding `birth` empty
/// here — which the first version of the change did — reddens **none** of the 521 unit
/// tests. It was found by a question about animations, not by a gate, so this is the
/// gate. Empty means every cell on screen reads as maximally old the instant the window
/// changes size, which the renderer takes for "settled" and animates not at all.
///
/// The `trail_cut` branch beside it — a pair straddling the new right edge, whose lead
/// is erased rather than carried — deliberately reads 0, on `erasing_a_cell_clears_its_birth`'s
/// rule.
#[test]
fn a_resize_carries_the_birth_with_the_cell() {
    let mut s = screen();
    let (cols, rows) = (s.cols, s.rows);
    s.put(1, rows - 1, 'a', FG, 0, 0, 1000);

    // Narrower *and* a row off the top, so the cell lands at an index it did not leave
    // from: a carry that only worked in place would pass here by accident.
    s.resize_dropping(cols / 2, rows, 1);
    let moved = s.cell(1, rows - 2).expect("the row the drop moved it to");
    assert_eq!(moved.ch, 'a', "the setup did not move the cell");
    assert_eq!(
        moved.birth_ms, 1000,
        "the resize rebuilt the timing empty and aged every cell on screen"
    );
}

/// A cell shifted by `ICH`/`DCH` keeps the birth it was written with.
///
/// The same hole from the other side: the array is indexed by cell, so a shift has to
/// carry it exactly as it carries `marks` and `links`. Removing that copy reddened
/// nothing either. Text that slides sideways under an insert must not re-animate — it
/// did not change, it moved, which is the rule `scroll_up` states for the same reason.
#[test]
fn a_shifted_cell_keeps_its_birth() {
    let mut s = screen();
    s.put(0, 0, 'a', FG, 0, 0, 1000);
    s.put(1, 0, 'b', FG, 0, 0, 1000);

    s.insert_cells(0, 0, 2, Blank::NONE);
    assert_eq!(
        s.cell(2, 0).expect("shifted").ch,
        'a',
        "the setup did not shift"
    );
    assert_eq!(
        s.cell(2, 0).expect("shifted").birth_ms,
        1000,
        "the shift re-birthed the cell it moved"
    );
    assert_eq!(s.birth[0], 0, "the gap the shift opened kept a stale birth");

    // And back the other way.
    s.delete_cells(0, 0, 2, Blank::NONE);
    assert_eq!(s.cell(0, 0).expect("shifted back").birth_ms, 1000);

    // The tail a delete vacates, which is the one place D3 missed. `copy_within` does
    // not clear its source, so the last column keeps the birth of the cell that slid
    // off it.
    //
    // **Not the row's entrance animation**, which was the first reading of this and is
    // wrong: `cell_vertex` returns at its zero-size-glyph branch — which is every
    // space — before it ever reaches `arrived`, so the equality on `newRowsMs` there is
    // unreachable for a blank. The pass that does read a stale stamp is the background
    // one: `cell_bg_vertex` takes `ageSeconds(U, ci.birthMs)` with no arrival gate and
    // no equality at all, so under the `Glow` new-line variant the blank a `DCH` opens
    // washes as though it had just been written. A wider window than an exact batch
    // match, reached through one shipped setting rather than the default.
    let last = s.cols - 1;
    s.put(last, 0, 'z', FG, 0, 0, 1000);
    s.delete_cells(0, 0, 1, Blank::NONE);
    assert_eq!(
        s.cell(last - 1, 0).expect("shifted left").birth_ms,
        1000,
        "the delete re-birthed the cell it moved"
    );
    let tail = s.row_start(0) + usize::from(last);
    assert_eq!(
        s.birth[tail], 0,
        "the tail the delete vacated kept a stale birth"
    );
}

/// The scrollback is 10 000 lines wide multiplied by this number — a 17th byte is 20
/// after alignment, a quarter more memory. `ext` is deliberately in the padding the
/// struct already had; anything that pushes past it has to go somewhere else instead.
///
/// **Sixteen since D3, and the four bytes that left were `birth_ms`.** It is a property
/// of a *live* cell — when it was last written — and a history line has no use for it:
/// settled by definition, and the renderer needs `0` there anyway so a scrolled-off row
/// cannot re-animate. It lives in `Screen::birth` now, indexed like `cells`, which costs
/// the live grid nothing (the array is exactly the space the field left) and takes 20%
/// off the scrollback, which is 10 000 lines against one screen.
#[test]
fn the_cell_stays_sixteen_bytes() {
    assert_eq!(size_of::<Cell>(), 16);
    assert_eq!(align_of::<Cell>(), 4);
}

/// The second number the scrollback multiplies, and the one nothing pinned until now.
///
/// A byte here is 10 KB across a full 10 000-line history, on top of the ~1.57 KB of
/// cells each line already carries. It was **40** while the marks lived in the line as
/// their own `Option<Box<[Marks]>>` — a fat pointer paid by every line in the history,
/// almost none of which has a mark. Behind [`LineExtras`]' thin pointer it is 32, and
/// the next side array joins it for nothing. 80 KB back on a full scrollback.
#[test]
fn the_history_line_header_stays_this_wide() {
    assert_eq!(size_of::<HistoryLine>(), 32, "was 40 with marks inline");
    // The thin pointer is the whole mechanism: assert it rather than trust it.
    assert_eq!(size_of::<Option<Box<LineExtras>>>(), 8);
}

/// A cell that only changed its extended attributes still changed. Without `ext` in
/// `put_ext`'s equality test, `SGR 8` over the character already there is read as a
/// write that did nothing and the conceal never lands.
#[test]
fn concealing_text_that_is_already_there_still_writes() {
    let mut s = screen();
    s.put(0, 0, 'x', FG, 0, 0, 1000);
    s.put_ext(0, 0, 'x', FG, 0, 0, ext_flags::HIDDEN, 5000);
    assert_eq!(
        s.cell(0, 0).unwrap().ext,
        ext_flags::HIDDEN,
        "the conceal was dropped as a write that changed nothing"
    );
}

#[test]
fn a_first_write_morphs_with_the_long_curve() {
    let mut s = screen();
    s.write_row(0, "abc", 1000);
    let c = s.cell(0, 0).unwrap();
    assert_eq!(c.ch, 'a');
    assert_eq!(c.flags & flags::MORPH, flags::MORPH);
    assert_eq!(c.flags & flags::FLASH, 0, "a first write is not a change");
    assert_eq!(c.birth_ms, 1000);
}

#[test]
fn rewriting_the_same_text_changes_nothing() {
    let mut s = screen();
    s.write_row(0, "abc", 1000);
    s.take_dirty_rows();
    s.write_row(0, "abc", 5000);

    let c = s.cell(0, 0).unwrap();
    assert_eq!(c.birth_ms, 1000, "an unchanged cell must keep its birth");
    assert!(!s.has_dirty_rows(), "an identical rewrite dirtied the row");
}

/// The highest-value behaviour in the whole design: only the cells that
/// actually changed re-animate.
#[test]
fn only_changed_cells_get_a_fresh_birth() {
    let mut s = screen();
    s.write_row(0, "cpu  12%", 1000);
    s.write_row(0, "cpu  97%", 5000);

    // "cpu  " is unchanged and must not re-animate.
    for col in 0..5 {
        if let Some(c) = s.cell(col, 0) {
            assert_eq!(
                c.birth_ms, 1000,
                "column {col} re-animated but did not change"
            );
        }
    }
    // "12" → "97" changed.
    assert_eq!(s.cell(5, 0).unwrap().birth_ms, 5000);
    assert_eq!(s.cell(6, 0).unwrap().birth_ms, 5000);
    // The '%' did not.
    assert_eq!(s.cell(7, 0).unwrap().birth_ms, 1000);
}

#[test]
fn an_in_place_change_uses_the_short_curve_without_a_block_flash() {
    let mut s = screen();
    s.write_row(0, "12", 1000);
    s.write_row(0, "97", 5000);
    let c = s.cell(0, 0).unwrap();
    assert_eq!(c.flags & flags::MORPH_SHORT, flags::MORPH_SHORT);
    assert_eq!(
        c.flags & flags::FLASH,
        0,
        "morph should not highlight the cell"
    );
    assert_eq!(
        c.flags & flags::MORPH,
        0,
        "should not use the staggered curve"
    );
}

#[test]
fn batch_animation_tracks_morph_without_scheduling_a_flash() {
    let mut s = screen();
    s.begin_batch();
    s.put(7, 0, 'x', FG, 0, 0, 1000);
    assert_eq!(s.batch_animations().max_morph_col, Some(7));

    s.finish_batch();
    s.begin_batch();
    s.put(7, 0, 'y', FG, 0, 0, 2000);
    let animations = s.batch_animations();
    assert!(animations.short_morph);
    assert!(!animations.flash);
    assert_eq!(animations.max_morph_col, None);
}

#[test]
fn unwritten_blank_tail_does_not_extend_the_morph_stagger() {
    let mut s = screen();
    s.begin_batch();
    s.write_row(0, "x", 1000);
    assert_eq!(s.batch_animations().max_morph_col, Some(0));
}

#[test]
fn text_shorter_than_the_row_blanks_the_tail() {
    let mut s = screen();
    s.write_row(0, "abcdef", 1000);
    s.write_row(0, "ab", 2000);
    assert_eq!(s.cell(2, 0), None, "tail was not cleared");
    assert_eq!(s.cell(1, 0).unwrap().ch, 'b');
}

#[test]
fn text_longer_than_the_row_is_clipped() {
    let mut s = screen();
    let long = "x".repeat(100);
    s.write_row(0, &long, 1000);
    assert!(s.cell(19, 0).is_some());
    assert_eq!(s.cell(20, 0), None);
}

/// Spec §9.7. Without this, a full-screen redraw in vim scrambles the whole screen.
#[test]
fn the_alternate_screen_does_not_morph_on_a_full_redraw() {
    let mut s = screen();
    s.set_mode(ScreenMode::Alternate);

    // First paint of an alt-screen app: no morph at all.
    s.write_row(0, "NORMAL", 1000);
    assert_eq!(
        s.cell(0, 0).unwrap().flags,
        0,
        "alt-screen first paint should not animate"
    );

    // A redraw that changes nothing: still nothing.
    s.write_row(0, "NORMAL", 2000);
    assert_eq!(s.cell(0, 0).unwrap().flags, 0);

    // A genuine content change is still owned by the TUI and does not animate.
    s.write_row(0, "INSERT", 3000);
    let c = s.cell(0, 0).unwrap();
    assert_eq!(c.flags & (flags::MORPH | flags::MORPH_SHORT), 0);
    assert_eq!(c.birth_ms, 3000);
}

#[test]
fn the_primary_screen_still_morphs_on_first_write() {
    let mut s = screen();
    s.set_mode(ScreenMode::Primary);
    s.write_row(0, "hello", 1000);
    assert_eq!(s.cell(0, 0).unwrap().flags & flags::MORPH, flags::MORPH);
}

#[test]
fn dirty_rows_are_reported_once_and_drained() {
    let mut s = screen();
    s.write_row(1, "a", 1000);
    s.write_row(3, "b", 1000);
    assert_eq!(s.take_dirty_rows(), vec![1, 3]);
    assert_eq!(s.take_dirty_rows(), Vec::<u16>::new(), "not drained");
}

#[test]
fn writing_past_the_last_row_is_ignored() {
    let mut s = screen();
    s.write_row(99, "nope", 1000);
    assert!(!s.has_dirty_rows());
}

#[test]
fn resize_preserves_overlapping_content() {
    let mut s = screen();
    s.write_row(0, "abcdef", 1000);
    s.resize(3, 2);
    assert_eq!((s.cols(), s.rows()), (3, 2));
    assert_eq!(s.cell(0, 0).unwrap().ch, 'a');
    assert_eq!(s.cell(2, 0).unwrap().ch, 'c');
    assert_eq!(s.cell(3, 0), None);
}

#[test]
fn scrolling_one_row_shifts_and_blanks_the_bottom() {
    let mut s = Screen::new(5, 3, FG);
    s.write_row(0, "one", 1000);
    s.write_row(1, "two", 1000);
    s.write_row(2, "three", 1000);

    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(s.cell(0, 0).unwrap().ch, 't');
    assert_eq!(s.cell(0, 1).unwrap().ch, 't');
    assert_eq!(s.cell(0, 2), None);
}

#[test]
fn scrolling_the_full_height_blanks_without_underflow() {
    for amount in [3, u16::MAX] {
        let mut s = Screen::new(5, 3, FG);
        s.write_row(0, "one", 1000);
        s.write_row(1, "two", 1000);
        s.write_row(2, "three", 1000);

        s.scroll_up(0, 2, amount, Blank::NONE);

        for row in 0..3 {
            assert_eq!(s.cell(0, row), None, "row {row} survived scroll {amount}");
        }
    }
}

/// A shrink reads its source cells in **storage** order — `src_row * self.cols + col`,
/// not through `row_start` — so the ring has to be unwound before it runs. Of
/// `normalize`'s three callers only this one is load-bearing, and nothing witnessed it:
/// removing the call left all 574 mt-core tests green while the resized screen came
/// back shifted by a row (R1-01, `LEDGER.md:97`).
///
/// The geometry must change. `resize_dropping` returns before `normalize` when it does
/// not, which is why the closing `resize(10, 5)` of
/// `a_region_scrolls_without_disturbing_the_rows_outside_it` — commented "a resize
/// unwinds a table left in this state" — witnesses nothing on its 10×5 screen.
#[test]
fn a_shrink_unwinds_the_row_ring_before_it_reads_the_grid() {
    let mut s = Screen::new(20, 4, FG);
    for (row, text) in ["aaa", "bbb", "ccc", "ddd"].into_iter().enumerate() {
        s.write_row(row as u16, text, 1000);
    }
    // Turns the ring: logical row 0 now lives at physical row 1.
    s.scroll_up(0, 3, 1, Blank::NONE);
    assert!(!s.rows_are_in_order(), "the scroll did not turn the ring");

    s.resize(10, 3);

    let rows: Vec<String> = (0..3)
        .map(|row| {
            (0..3)
                .map(|col| s.cell(col, row).map_or(' ', |c| c.ch))
                .collect()
        })
        .collect();
    assert_eq!(
        rows,
        ["bbb", "ccc", "ddd"],
        "the shrink read the grid in storage order with the ring still turned"
    );
}
