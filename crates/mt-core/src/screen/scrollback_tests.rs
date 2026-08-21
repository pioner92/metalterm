use super::*;

const FG: u32 = 0xffff_ffff;

fn screen() -> Screen {
    Screen::new(10, 3, FG)
}

/// The text of one visible row, trailing blanks trimmed.
fn line(s: &Screen, row: u16) -> String {
    let text: String = (0..s.cols())
        .map(|col| s.cell(col, row).map_or(' ', |c| c.ch))
        .collect();
    text.trim_end().to_string()
}

fn fill(s: &mut Screen, rows: &[&str]) {
    for (i, text) in rows.iter().enumerate() {
        s.write_row(i as u16, text, 100);
    }
}

/// One row's cells, addressed the way the screen itself addresses them.
///
/// Chunking `cells` in storage order is a different question once the ring is turned:
/// physical row 0 holds whichever logical row `row_map` names. The check below is the
/// same check — `row_content[r]` against the cells actually on row `r` — asked of the
/// right cells; reading storage order instead reports a scrolled screen's rows shuffled.
fn row_cells(s: &Screen, row: u16) -> &[Cell] {
    let at = s.row_start(row);
    &s.cells[at..at + usize::from(s.cols)]
}

fn scanned_content_rows(s: &Screen) -> u16 {
    (0..s.rows)
        .rev()
        .find(|&row| row_cells(s, row).iter().any(|cell| cell.occupies_row()))
        .map_or(0, |row| row + 1)
}

fn assert_content_index(s: &Screen) {
    assert_eq!(s.content_rows(), scanned_content_rows(s));
    for row in 0..s.rows {
        let expected = row_cells(s, row)
            .iter()
            .filter(|cell| cell.occupies_row())
            .count() as u16;
        assert_eq!(
            s.row_content[usize::from(row)],
            expected,
            "bad content count for row {row}"
        );
    }
}

#[test]
fn content_rows_follow_visible_cells_not_write_history() {
    let mut s = Screen::new(10, 4, FG);
    assert_eq!(s.content_rows(), 0);

    s.put(0, 2, 'x', FG, 0, 0, 100);
    assert_eq!(s.content_rows(), 3);

    // ZLE also clears list rows by painting ordinary default-colour spaces. The
    // bookkeeping must follow visible ink, not DEFAULT_FG metadata.
    s.put(0, 2, ' ', FG, 0, flags::DEFAULT_FG, 110);
    assert_eq!(s.content_rows(), 0);

    s.put(0, 2, 'x', FG, 0, 0, 120);

    // Erasure keeps `Cell::written` for rewrite classification, but the row is no
    // longer visible and must stop reserving sparse-feed height.
    s.erase_cells(2, 0, 1, Blank::NONE);
    assert_eq!(s.content_rows(), 0);
}

#[test]
fn content_rows_move_with_scrolling_and_resizing() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(3, "bottom", 100);
    assert_eq!(s.content_rows(), 4);
    assert_content_index(&s);

    s.scroll_up(0, 3, 1, Blank::NONE);
    assert_eq!(s.content_rows(), 3);
    assert_content_index(&s);

    s.scroll_down(0, 3, 1, Blank::NONE);
    assert_eq!(s.content_rows(), 4);
    assert_content_index(&s);

    s.write_row(0, "abc", 120);
    s.insert_cells(0, 0, 2, Blank::NONE);
    s.delete_cells(0, 1, 3, Blank::NONE);
    assert_content_index(&s);

    s.resize_dropping(10, 2, 2);
    assert_eq!(s.content_rows(), 2);
    assert_eq!(line(&s, 1), "bottom");
    assert_content_index(&s);

    s.clear();
    assert_content_index(&s);
}

/// The seam the row ring introduces, driven past the point where it wraps.
///
/// A full-screen scroll no longer moves the grid — it turns `row_map` — so every row
/// of a screen that has scrolled is at a physical address the arithmetic has to reach
/// for. Scrolling three rows more than ten times takes the base round the array three
/// times, which is the case a mapping that forgot to wrap gets wrong and a single
/// scroll does not. The last two assertions are the other half: a region scroll and a
/// resize both unwind the ring, and a screen that unwound it wrongly reads scrambled
/// rather than empty.
/// A scroll under a coloured pen: the exposed row is blank but not empty.
///
/// The whole-row fast path in `erase_cells_inner` fills the row in one call and has to
/// decide the row's content count in one step too. Zeroing it unconditionally is wrong
/// — a cell erased to a background still occupies its row — and the next write to that
/// row then decrements a count that is already zero.
///
/// **Found by the oracle, not here, and that is the point of the fixture.** All 514
/// unit tests passed over the defect; the random sweep tripped the debug assertion on
/// six axes at once. Every bug the oracle finds is supposed to become a permanent
/// fixture in the corpus that missed it — this is that.
#[test]
fn a_row_exposed_by_a_scroll_under_a_background_still_counts_as_content() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);

    // The blank a scroll under a coloured pen leaves behind.
    s.scroll_up(0, 2, 1, Blank::bg(0x00ff_00ff));
    assert_content_index(&s);
    assert_eq!(
        s.content_rows(),
        3,
        "a row of coloured background is content, not an empty row"
    );

    // The write that used to decrement the count below zero.
    s.write_row(2, "four", 200);
    assert_content_index(&s);

    // And the same row erased to nothing really does empty out.
    s.scroll_up(0, 2, 1, Blank::NONE);
    assert_content_index(&s);
}

/// The ring turned inside a DECSTBM region, past the point where the span wraps.
///
/// A single base could only rotate the whole screen, so a region scroll had to put the
/// grid back in order and move it — 3365 ns against a plain feed's 323. The row table
/// rotates any span instead, which means a region scroll now takes a path that
/// previously did not exist, and this is what walks it: rows outside the region must not
/// move, rows inside must come round in order, and a region makes no history however
/// often it scrolls.
#[test]
fn a_region_scrolls_without_disturbing_the_rows_outside_it() {
    let mut s = Screen::new(10, 5, FG);
    s.write_row(0, "head", 100);
    s.write_row(4, "foot", 100);

    // Rows 1..=3 are the region, scrolled seven times — more than its own height, so the
    // rotation wraps and a mapping that only worked once would show it here.
    for i in 0..7 {
        s.write_row(3, &format!("r{i}"), 100);
        s.scroll_up(1, 3, 1, Blank::NONE);
    }

    assert_eq!(line(&s, 0), "head", "the row above the region moved");
    assert_eq!(line(&s, 4), "foot", "the row below the region moved");
    assert_eq!(line(&s, 1), "r5");
    assert_eq!(line(&s, 2), "r6");
    assert_eq!(line(&s, 3), "");
    assert_eq!(s.scrollback_len(), 0, "a region scroll makes no history");
    assert_content_index(&s);

    // Down the same way: the region's content comes back the other direction and the
    // rows outside it still do not move.
    s.scroll_down(1, 3, 1, Blank::NONE);
    assert_eq!(line(&s, 0), "head");
    assert_eq!(line(&s, 4), "foot");
    assert_eq!(line(&s, 1), "");
    assert_eq!(line(&s, 2), "r5");
    assert_eq!(line(&s, 3), "r6");
    assert_content_index(&s);

    // And a resize unwinds a table left in this state.
    s.resize(10, 5);
    assert_eq!(line(&s, 0), "head");
    assert_eq!(line(&s, 4), "foot");
    assert_content_index(&s);
}

#[test]
fn the_row_ring_survives_more_scrolls_than_the_screen_is_tall() {
    let mut s = screen();
    for i in 0..10 {
        s.write_row(2, &format!("line{i}"), 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
    }

    // Two blanks — the rows the screen started with — then everything that scrolled off.
    assert_eq!(s.scrollback_len(), 10);
    for i in 0..8 {
        let stored = s.line(i + 2).expect("history line");
        let text: String = stored.cells.iter().map(|c| c.ch()).collect();
        assert_eq!(text.trim_end(), format!("line{i}"), "history line {i}");
    }
    assert_eq!(line(&s, 0), "line8");
    assert_eq!(line(&s, 1), "line9");
    assert_eq!(line(&s, 2), "");
    assert_eq!(s.content_rows(), 2);
    assert_content_index(&s);

    // A region scroll takes the normalising path. The rows it leaves behind must be the
    // same rows, in the same order.
    s.scroll_up(0, 1, 1, Blank::NONE);
    assert_eq!(line(&s, 0), "line9");
    assert_eq!(line(&s, 1), "");
    // Read `10, "a region scroll makes no history"` until R2x-03. This region is anchored
    // at row 0, so `line8` left the buffer and the buffer is where it went; only an *inset*
    // region moves content the screen still holds. The row-ring assertions either side are
    // what this test is for and are unchanged.
    assert_eq!(
        s.scrollback_len(),
        11,
        "a region anchored at row 0 feeds history (R2x-03)"
    );
    assert_content_index(&s);

    // And so does a resize, from a base this test has already turned.
    for i in 0..4 {
        s.write_row(2, &format!("more{i}"), 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
    }
    s.resize(10, 3);
    assert_content_index(&s);
    assert_eq!(line(&s, 0), "more2");
    assert_eq!(line(&s, 1), "more3");
}

#[test]
fn a_line_scrolled_off_the_top_is_kept() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    assert_eq!(s.scrollback_len(), 0);

    s.scroll_up(0, 2, 1, Blank::NONE);
    assert_eq!(s.scrollback_len(), 1);
    assert_eq!(line(&s, 0), "two", "the live screen shifted up");
}

#[test]
fn scrolling_the_view_back_shows_the_kept_line() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(s.scroll_view(1), 1, "one line of history to show");
    assert_eq!(
        line(&s, 0),
        "one",
        "the scrolled-off line is back on screen"
    );
    assert_eq!(line(&s, 1), "two");
    assert_eq!(line(&s, 2), "three");
}

#[test]
fn the_view_cannot_scroll_past_the_oldest_line() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(s.scroll_view(100), 1, "clamped to what history exists");
    assert_eq!(s.view_offset(), 1);
}

#[test]
fn scrolling_forward_returns_to_the_live_screen() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);

    s.scroll_view(-1);
    assert_eq!(s.view_offset(), 0);
    assert_eq!(line(&s, 0), "two");
    assert!(s.is_at_bottom());
}

/// Output arriving while the user is reading history must not yank the view: the
/// content they are looking at stays where it is and the live screen moves under it.
#[test]
fn new_output_leaves_a_scrolled_view_on_the_same_content() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);
    assert_eq!(line(&s, 0), "one");

    s.scroll_up(0, 2, 1, Blank::NONE);
    assert_eq!(
        line(&s, 0),
        "one",
        "the view jumped when new output arrived"
    );
    assert_eq!(s.view_offset(), 2);
}

#[test]
fn new_output_holds_a_scrolled_view_after_the_history_ring_is_full() {
    let mut s = Screen::new(12, 3, FG);
    s.set_scrollback_limit(4);
    for i in 0..12 {
        s.write_row(2, &format!("line-{i}"), 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
    }
    assert_eq!(s.scrollback_len(), 4, "the ring never reached its cap");
    s.set_view_lines(1);
    let anchored = line(&s, 0);

    s.write_row(2, "new-output", 200);
    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(
        s.scrollback_len(),
        4,
        "the ring length should stay constant"
    );
    assert_eq!(line(&s, 0), anchored, "a full ring made the viewport drift");
    assert_eq!(
        s.view_offset(),
        2,
        "the offset did not follow the anchored line"
    );
}

#[test]
fn returning_to_the_bottom_is_one_call() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);
    s.scroll_to_bottom();
    assert!(s.is_at_bottom());
    assert_eq!(line(&s, 0), "two");
}

/// The alternate screen is a full-screen application's own canvas. Its scrolling is
/// that application redrawing, not history.
#[test]
fn the_alternate_screen_keeps_no_history() {
    let mut s = screen();
    s.set_mode(ScreenMode::Alternate);
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(s.scrollback_len(), 0);
    assert_eq!(s.scroll_view(5), 0, "nothing to scroll back to");
}

#[test]
fn history_is_capped_and_drops_the_oldest_first() {
    let mut s = Screen::new(10, 3, FG);
    s.set_scrollback_limit(4);
    for i in 0..20 {
        s.write_row(2, &format!("l{i}"), 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
    }
    assert_eq!(s.scrollback_len(), 4);

    // Each pass writes the bottom row and scrolls, so a line reaches history two
    // passes after it is written: `l19` and `l18` are still on the live screen.
    // With a limit of 4, history holds l14..=l17.
    s.scroll_view(4);
    assert_eq!(line(&s, 0), "l14", "the oldest kept line");
    assert_eq!(line(&s, 1), "l15");
    assert_eq!(line(&s, 2), "l16");
}

/// A terminal's history is mostly short lines in a wide window. Storing each at the
/// full width would cost several times more for nothing.
#[test]
fn a_stored_line_does_not_keep_its_trailing_blanks() {
    let mut wide = Screen::new(200, 3, FG);
    wide.write_row(0, "hi", 100);
    wide.scroll_up(0, 2, 1, Blank::NONE);
    assert_eq!(wide.scrollback_cells(), 2, "the blank tail was stored");
}

#[test]
fn a_decorated_trailing_space_survives_history_and_grid_source() {
    let mut s = Screen::new(10, 3, FG);
    s.put(9, 0, ' ', FG, 0, flags::OVERLINE, 100);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.set_view_lines(1);

    let cell = GridSource::cell(&s, 9, 0).expect("overlined space was trimmed");
    assert_ne!(cell.flags & flags::OVERLINE, 0);
}

#[test]
fn a_scrolled_view_still_reports_wide_pairs_and_marks() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(2, 0, 'e', FG, 0, 0, 100);
    s.add_combining(2, 0, '\u{0301}');
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);

    assert_eq!(s.cell(0, 0).unwrap().ch, '中');
    assert!(s.cell(1, 0).unwrap().is_wide_trail());
    assert_eq!(s.cell(2, 0).unwrap().marks[0], '\u{0301}');
}

/// Damage is recorded against **live** rows; the renderer reads back through the
/// viewport. Scrolled up, those are different rows — live row 2 might be showing at
/// viewport row 4, or not be on screen at all. Reporting the live index would have
/// the renderer rebuild the wrong row and leave the changed one stale.
#[test]
fn damage_while_scrolled_back_is_reported_against_what_is_on_screen() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);
    s.take_dirty_rows();

    // Live row 2 is viewport row 2 + 1 offset = off the bottom of the view entirely.
    s.write_row(2, "changed", 200);
    let dirty = s.take_dirty_rows();

    for row in &dirty {
        assert!(*row < s.rows(), "row {row} is not a viewport row at all");
    }
    assert!(
        !dirty.is_empty(),
        "the change was dropped: nothing was reported as damaged"
    );
    // Whatever is reported must describe the viewport, so rebuilding exactly those
    // rows reproduces the screen.
    assert_eq!(
        dirty,
        (0..s.rows()).collect::<Vec<_>>(),
        "a scrolled viewport cannot map live damage, so it must report everything"
    );
}

#[test]
fn damage_at_the_bottom_is_still_precise_when_not_scrolled() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.take_dirty_rows();

    s.write_row(1, "changed", 200);
    assert_eq!(
        s.take_dirty_rows(),
        vec![1],
        "the live path must stay precise"
    );
}

#[test]
fn a_resize_clamps_a_view_that_no_longer_fits() {
    let mut s = screen();
    fill(&mut s, &["one", "two", "three"]);
    s.scroll_up(0, 2, 1, Blank::NONE);
    s.scroll_view(1);
    s.resize(10, 3);
    assert!(s.view_offset() <= s.scrollback_len());
}
