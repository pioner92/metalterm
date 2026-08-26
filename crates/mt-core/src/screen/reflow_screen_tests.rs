use super::*;

const FG: u32 = 0xffff_ffff;

/// A rewrap settles every cell, and leaves the parallel arrays the length of the grid
/// they now describe.
///
/// The reset is deliberate — the long note beside it in `reflow` says why — but
/// "deliberate" and "still true" are different questions, and nothing was asking the
/// second one. A live birth surviving a rewrap re-animates text nobody touched.
/// Injection: `vec![1; …]` in place of the reset reddens this test and **only** this
/// test, out of 523.
///
/// **What this does not witness is the order the three arrays are rebuilt in.** Moving
/// them back to after the rows are laid down — reopening the window in which `cells`
/// already has the new geometry while they still have the old one's length — leaves
/// all 523 green: both orders end with the same lengths and the same zeros, and the
/// window is not observable from outside the call. That ordering rests on reading
/// `write_reflowed_row`, not on this test.
#[test]
fn a_rewrap_settles_every_cell_and_keeps_the_arrays_in_step() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(0, "abcdefghij", 1000);
    s.set_wrapped(0, true);
    s.write_row(1, "klm", 1000);
    assert!(
        s.birth.iter().any(|&b| b != 0),
        "the setup wrote no birth to lose"
    );

    // Narrower, so the grid it rebuilds is a different size from the one it left.
    s.reflow(5, 4, (0, 1), None, 0, ViewAnchor::TopLine);

    assert_eq!(
        s.birth.len(),
        s.cells.len(),
        "the rewrap left the timing array out of step with the cells"
    );
    assert!(
        s.birth.iter().all(|&b| b == 0),
        "a rewrap settles the buffer; a live birth here re-animates untouched text"
    );
}

fn line(s: &Screen, row: u16) -> String {
    (0..s.cols())
        .map(|col| s.cell(col, row).map_or(' ', |c| c.ch))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Three history rows holding one 15-cell logical line.
fn wrapped_history() -> Screen {
    let mut s = Screen::new(5, 2, FG);
    for (text, wrapped) in [("abcde", true), ("fghij", true), ("klmno", false)] {
        s.write_row(0, text, 100);
        s.set_wrapped(0, wrapped);
        s.scroll_up(0, 1, 1, Blank::NONE);
    }
    s
}

#[test]
fn narrowing_splits_a_line_instead_of_cutting_it() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.write_row(1, "klm", 100);
    s.reflow(5, 4, (0, 1), None, 0, ViewAnchor::TopLine);
    assert_eq!(line(&s, 0), "abcde");
    assert_eq!(
        line(&s, 1),
        "fghij",
        "the tail must survive, not be truncated"
    );
    assert_eq!(line(&s, 2), "klm");
}

#[test]
fn widening_rejoins_what_narrowing_split() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(0, "abcdefghij", 100);
    s.reflow(5, 4, (0, 1), None, 0, ViewAnchor::TopLine);
    s.reflow(10, 4, (0, 2), None, 0, ViewAnchor::TopLine);
    assert_eq!(line(&s, 0), "abcdefghij");
    assert_eq!(line(&s, 1), "");
}

#[test]
fn an_explicit_break_is_not_joined_by_widening() {
    let mut s = Screen::new(5, 4, FG);
    s.write_row(0, "abcde", 100);
    s.write_row(1, "fghij", 100);
    // Neither row is flagged, so these are two logical lines that happen to be full.
    s.reflow(10, 4, (0, 2), None, 0, ViewAnchor::TopLine);
    assert_eq!(line(&s, 0), "abcde");
    assert_eq!(line(&s, 1), "fghij");
}

#[test]
fn history_rewraps_with_the_live_screen() {
    let mut s = wrapped_history();
    assert_eq!(s.scrollback_len(), 3);
    s.reflow(15, 2, (0, 0), None, 0, ViewAnchor::TopLine);
    // One 15-cell logical line at 15 columns is exactly one row.
    assert_eq!(s.scrollback_len() + usize::from(s.content_rows()), 1);
}

#[test]
fn the_cursor_keeps_the_text_it_was_sitting_on() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(0, "abcdefghij", 100);
    s.write_row(1, "second", 100);
    // The cursor was on the 'c' of "second"; at 5 columns that row splits, so the
    // meaningful assertion is the character, not the row's text.
    let out = s.reflow(5, 4, (2, 1), None, 0, ViewAnchor::TopLine);
    assert_eq!(s.cell(out.cursor.0, out.cursor.1).unwrap().ch, 'c');
}

#[test]
fn a_cursor_below_the_content_keeps_its_distance_from_it() {
    let mut s = Screen::new(10, 6, FG);
    s.write_row(0, "abcdefghij", 100);
    // Content ends on row 0; the cursor is three rows below it.
    let out = s.reflow(5, 6, (0, 3), None, 0, ViewAnchor::TopLine);
    // At 5 columns the content ends on row 1, so three below that is row 4.
    assert_eq!(out.cursor.1, 4);
}

#[test]
fn a_cursor_on_a_blank_screen_keeps_its_row() {
    let mut s = Screen::new(10, 6, FG);
    let out = s.reflow(5, 6, (3, 2), None, 0, ViewAnchor::TopLine);
    assert_eq!(out.cursor, (3, 2));
}

#[test]
fn a_blank_cursor_column_wraps_at_the_new_width() {
    let mut s = Screen::new(8, 4, FG);
    let narrow = s.reflow(5, 3, (7, 3), None, 0, ViewAnchor::TopLine);
    assert_eq!(narrow.cursor, (2, 2));
    let wide = s.reflow(
        8,
        4,
        (7, 3),
        None,
        narrow.viewport_line,
        ViewAnchor::TopLine,
    );
    assert_eq!(wide.cursor, (7, 3));
}

#[test]
fn the_reported_viewport_line_counts_the_rewrapped_history() {
    let mut s = wrapped_history();
    // Oldest history row is absolute line 700; the buffer is three rows.
    let out = s.reflow(5, 2, (0, 0), None, 700, ViewAnchor::TopLine);
    // Still three rows at the same width, and the live screen holds the last two —
    // so one row stays behind in history and live row 0 is 701.
    assert_eq!(s.scrollback_len(), 1);
    assert_eq!(out.viewport_line, 701);
}

/// Content that now fits comes back down onto the live screen rather than being
/// stranded in history — which is what makes widening the window feel like undo.
#[test]
fn widening_pulls_history_back_onto_the_live_screen() {
    let mut s = wrapped_history();
    let out = s.reflow(15, 2, (0, 0), None, 700, ViewAnchor::TopLine);
    assert_eq!(s.scrollback_len(), 0, "one row of content needs no history");
    assert_eq!(out.viewport_line, 700);
    assert_eq!(line(&s, 0), "abcdefghijklmno");
}

#[test]
fn the_view_anchor_survives_a_rewrap() {
    let mut s = Screen::new(10, 2, FG);
    for i in 0..6 {
        s.write_row(0, &format!("row{i}"), 100);
        s.scroll_up(0, 1, 1, Blank::NONE);
    }
    s.scroll_view(3);
    let anchored = line(&s, 0);
    s.reflow(10, 2, (0, 0), None, 0, ViewAnchor::TopLine);
    assert_eq!(line(&s, 0), anchored, "the view jumped instead of holding");
}

/// The settle needs where each cell *was*, in the old live grid's coordinates.
#[test]
fn the_settle_says_where_a_split_line_came_from() {
    let mut s = Screen::new(10, 4, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    let out = s.reflow(5, 4, (0, 1), None, 0, ViewAnchor::TopLine);

    // 'a' did not move: old row 0 column 0.
    assert_eq!(out.settle.prev_col[0], 0);
    assert_eq!(out.settle.prev_row[0], 0);
    // 'f' was column 5 of old row 0, and is now column 0 of new row 1.
    assert_eq!(out.settle.prev_col[5], 5);
    assert_eq!(
        out.settle.prev_row[1], 0,
        "the second row came from the first"
    );
    // 'j' was column 9, now column 4 of row 1.
    assert_eq!(out.settle.prev_col[5 + 4], 9);
}

/// Content pulled down out of history was not on screen, so it has nowhere to travel
/// from and must not be animated into place from a made-up position.
#[test]
fn the_settle_leaves_cells_that_came_from_history_alone() {
    let mut s = wrapped_history();
    let out = s.reflow(15, 2, (0, 0), None, 0, ViewAnchor::TopLine);
    assert!(
        out.settle.prev_col.iter().all(|&c| c == NO_PREV),
        "a cell that was in history was given a previous on-screen position"
    );
}

/// A window that opens mid-logical-line would re-emit that line's tail as though it
/// were a whole line, and leave a `wrapped` flag outside the window describing a
/// structure that no longer exists — the next full pass then joins on it and
/// produces text nobody printed.
#[test]
fn a_bounded_pass_starts_on_a_line_start() {
    let mut bounded = wrapped_history();
    // A window of one line opens on "klmno" — the middle of the logical line.
    bounded.reflow(15, 2, (0, 0), Some(1), 0, ViewAnchor::TopLine);

    let mut full = wrapped_history();
    full.reflow(15, 2, (0, 0), None, 0, ViewAnchor::TopLine);

    assert_eq!(bounded.scrollback_len(), full.scrollback_len());
    assert_eq!(line(&bounded, 0), line(&full, 0));
}

#[test]
fn a_bounded_pass_does_not_cut_a_long_logical_line() {
    let build = || {
        let mut screen = Screen::new(5, 2, FG);
        for _ in 0..12 {
            screen.write_row(0, "abcde", 100);
            screen.set_wrapped(0, true);
            screen.scroll_up(0, 1, 1, Blank::NONE);
        }
        screen.write_row(0, "end", 100);
        screen.scroll_up(0, 1, 1, Blank::NONE);
        screen
    };
    let mut bounded = build();
    let mut full = build();

    bounded.reflow(10, 2, (0, 0), Some(1), 0, ViewAnchor::TopLine);
    full.reflow(10, 2, (0, 0), None, 0, ViewAnchor::TopLine);

    assert_eq!(bounded.scrollback_len(), full.scrollback_len());
    for row in 0..bounded.rows() {
        assert_eq!(line(&bounded, row), line(&full, row), "row {row} diverged");
    }
}

/// The one `if` the horizontal-divider fix rests on, without a Metal device or a shell.
///
/// A full screen over history with `view_offset = 1` is what the renderer's §5 fill
/// produces at the live bottom of a dock-owning prompt. Losing a row with `LiveBottom`
/// must leave the offset at zero for the caller to fill again; with `TopLine` the same
/// resize keeps the line at the top of the view, so the offset grows by the row lost.
#[test]
fn live_bottom_clears_the_offset_where_top_line_keeps_the_line() {
    fn full_screen_over_history() -> Screen {
        let mut s = Screen::new(10, 4, FG);
        for i in 0..12 {
            s.write_row(3, &format!("line-{i}"), 100);
            s.scroll_up(0, 3, 1, Blank::NONE);
        }
        s.write_row(3, "prompt", 100);
        s.set_view_lines(1);
        assert_eq!(s.view_offset(), 1, "the setup's fill did not take");
        s
    }

    let mut bottom = full_screen_over_history();
    bottom.reflow(10, 3, (6, 3), Some(6), 0, ViewAnchor::LiveBottom);
    assert_eq!(
        bottom.view_offset(),
        0,
        "LiveBottom left the fill in the offset, where the next fill adds to it"
    );
    assert_eq!(
        line(&bottom, 2),
        "prompt",
        "the view did not follow the live bottom"
    );

    let mut pinned = full_screen_over_history();
    let watched = line(&pinned, 0);
    pinned.reflow(10, 3, (6, 3), Some(6), 0, ViewAnchor::TopLine);
    assert_eq!(
        pinned.view_offset(),
        2,
        "TopLine did not grow the offset by the row lost"
    );
    assert_eq!(
        line(&pinned, 0),
        watched,
        "TopLine let go of the line at the top"
    );
}
