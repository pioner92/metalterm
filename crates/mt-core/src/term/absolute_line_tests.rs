use super::*;

/// What the view shows on one row, trailing blanks trimmed — the answer
/// `absolute_line` has to agree with for every row that is on screen.
fn row_text(t: &Term, row: u16) -> String {
    (0..t.cols())
        .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn text(t: &Term, line: u64) -> Option<String> {
    let mut out = String::new();
    t.absolute_line(line)?.write_text(0, t.cols(), &mut out);
    Some(out)
}

#[test]
fn an_absolute_line_reads_what_its_row_shows() {
    let mut t = Term::new(20, 4);
    t.advance(b"alpha\r\nbeta\r\ngamma", 1000);
    for row in 0..4 {
        assert_eq!(
            text(&t, t.line_at_row(row)).as_deref(),
            Some(row_text(&t, row).as_str()),
            "row {row}"
        );
    }
}

#[test]
fn an_absolute_line_exposes_wide_continuation_columns_without_copying_it() {
    let mut t = Term::new(20, 4);
    t.advance("a界b".as_bytes(), 1000);
    let line = t.absolute_line(t.cursor_line()).expect("no cursor line");
    assert_eq!(line.text_bounds(), Some((0, 3)));
    assert!(!line.is_wide_trail(1), "wide lead was read as its trail");
    assert!(line.is_wide_trail(2), "wide trail was not exposed");
    assert!(!line.is_wide_trail(3), "following character was a trail");
    assert!(!line.is_wide_trail(19), "blank tail was a trail");
}

#[test]
fn text_bounds_exclude_blank_margins_but_keep_spaces_inside_text() {
    let mut t = Term::new(20, 4);
    t.advance(b"\x1b[6Galpha beta", 1000);
    let line = t.absolute_line(t.cursor_line()).expect("no cursor line");
    assert_eq!(line.text_bounds(), Some((5, 14)));
    assert_eq!(
        t.absolute_line(t.cursor_line() + 1)
            .expect("no blank line")
            .text_bounds(),
        None
    );
}

#[test]
fn text_bounds_keep_explicit_edge_spaces_but_not_erased_cells() {
    let mut t = Term::new(20, 4);
    t.advance(b"  prompt  ", 1000);
    let line = t.absolute_line(t.cursor_line()).expect("no cursor line");
    assert_eq!(line.text_bounds(), Some((0, 9)));
    assert!(
        line.has_text(0),
        "leading explicit space was treated as margin"
    );
    assert!(
        line.has_text(9),
        "trailing explicit space was treated as margin"
    );
    assert!(!line.has_text(10), "untouched tail was treated as text");

    t.advance(b"\r\x1b[2K", 1001);
    let erased = t.absolute_line(t.cursor_line()).expect("no erased line");
    assert_eq!(
        erased.text_bounds(),
        None,
        "erase retained repaint history as selectable text"
    );
}

/// The reason this exists: the renderer walks the view, so a selection taller than
/// the window was silently truncated when it was copied, and a search could only see
/// the screenful in front of it. Everything the buffer still holds has a number.
#[test]
fn a_line_that_scrolled_off_is_still_readable_by_its_number() {
    let mut t = Term::new(20, 3);
    for i in 0..20 {
        t.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    let range = t.line_range();
    assert_eq!(text(&t, range.start).as_deref(), Some("line 0"));
    assert_eq!(text(&t, range.start + 9).as_deref(), Some("line 9"));
    assert!(
        t.absolute_line(range.end).is_none(),
        "one past the live grid is past the end of the buffer"
    );
    assert!(t.absolute_line(u64::MAX).is_none());
}

/// The numbering describes what the buffer holds, not what is on screen. A user
/// scrolled halfway up their history is exactly when a copy of it happens.
#[test]
fn scrolling_the_view_does_not_move_the_numbering() {
    let mut t = Term::new(20, 3);
    for i in 0..20 {
        t.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    let before: Vec<Option<String>> = (0..8).map(|n| text(&t, n)).collect();
    t.state.screen.scroll_view(10);
    let after: Vec<Option<String>> = (0..8).map(|n| text(&t, n)).collect();
    assert_eq!(
        before, after,
        "the same numbers answered with different lines"
    );
    // And the row mapping moved with the view, so the two still agree.
    assert_eq!(
        text(&t, t.line_at_row(0)).as_deref(),
        Some(row_text(&t, 0).as_str())
    );
}

/// A history line keeps only what it holds, and reading past that is blank rather
/// than out of range.
#[test]
fn a_history_line_stores_no_blank_tail() {
    let mut t = Term::new(20, 3);
    for i in 0..8 {
        t.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    let oldest = t.absolute_line(t.line_range().start).unwrap();
    assert_eq!(oldest.len(), 6, "the blank tail was stored");
    let mut chars = Vec::new();
    oldest.write_chars(0, 20, &mut chars);
    assert_eq!(
        chars.len(),
        20,
        "a short line still answers for every column"
    );
    assert_eq!(chars[6], ' ');
}

/// The two writers answer different questions. Text is what a person pastes: a
/// continuation column is not a character, and a combining mark rides with its base.
/// Chars is what a search indexes: one per column, so an index *is* a column.
#[test]
fn text_folds_the_grid_and_chars_preserves_it() {
    let mut t = Term::new(10, 2);
    t.advance("中e\u{301}x".as_bytes(), 1000);
    let line = t.absolute_line(t.line_at_row(0)).unwrap();

    let mut out = String::new();
    line.write_text(0, 10, &mut out);
    assert_eq!(out, "中e\u{301}x");

    let mut chars = Vec::new();
    line.write_chars(0, 10, &mut chars);
    assert_eq!(chars[0], '中');
    assert_eq!(chars[1], ' ', "the continuation column keeps its place");
    assert_eq!(chars[2], 'e', "the mark did not take a column of its own");
    assert_eq!(chars[3], 'x');
}

#[test]
fn search_text_is_logical_while_its_points_stay_in_grid_columns() {
    assert_eq!(std::mem::size_of::<crate::SearchPoint>(), 4);
    let mut plain = Term::new(12, 2);
    plain.advance(b"ascii", 1000);
    let line = plain.absolute_line(plain.line_at_row(0)).unwrap();
    let mut chars = Vec::new();
    let mut points = Vec::new();
    line.write_search_line(plain.cols(), 0, true, usize::MAX, &mut chars, &mut points);
    assert_eq!(&chars[..5], &['a', 's', 'c', 'i', 'i']);
    assert!(
        points.is_empty(),
        "plain one-column text built a coordinate map"
    );

    let mut unicode = Term::new(12, 2);
    unicode.advance("中e\u{301}x".as_bytes(), 1000);
    let line = unicode.absolute_line(unicode.line_at_row(0)).unwrap();
    chars.clear();
    points.clear();
    line.write_search_line(unicode.cols(), 0, true, usize::MAX, &mut chars, &mut points);
    assert_eq!(&chars[..4], &['中', 'e', '\u{301}', 'x']);
    assert_eq!(points.len(), chars.len());
    let mapped: Vec<(u32, u32)> = points[..4]
        .iter()
        .map(|point| (point.linear_offset(), point.width()))
        .collect();
    assert_eq!(mapped, vec![(0, 2), (2, 1), (2, 1), (3, 1)]);
}

#[test]
fn stored_clusters_map_every_scalar_to_their_single_display_span() {
    let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    let mut term = Term::new(12, 2);
    term.advance(b"\x1b[?2027h", 1000);
    term.advance(format!("{family}x").as_bytes(), 1000);
    let line = term.absolute_line(term.line_at_row(0)).unwrap();
    let mut chars = Vec::new();
    let mut points = Vec::new();
    line.write_search_line(term.cols(), 0, true, usize::MAX, &mut chars, &mut points);

    let cluster_len = family.chars().count();
    assert_eq!(chars[..cluster_len].iter().collect::<String>(), family);
    assert!(
        points[..cluster_len]
            .iter()
            .all(|point| (point.linear_offset(), point.width()) == (0, 2))
    );
    assert_eq!(chars[cluster_len], 'x');
    assert_eq!(points[cluster_len].linear_offset(), 2);
}

#[test]
fn search_point_preserves_its_largest_representable_offset_and_width_bit() {
    let mut term = Term::new(2, 1);
    term.advance("界".as_bytes(), 0);
    let line = term.absolute_line(term.line_at_row(0)).unwrap();
    let mut chars = Vec::new();
    let mut points = Vec::new();
    line.write_search_line(
        term.cols(),
        crate::SearchPoint::MAX_LINEAR_OFFSET as usize,
        true,
        usize::MAX,
        &mut chars,
        &mut points,
    );

    assert_eq!(chars, vec!['界']);
    assert_eq!(points.len(), 1);
    assert_eq!(
        (
            points[0].linear_offset(),
            points[0].width(),
            std::mem::size_of::<crate::SearchPoint>(),
        ),
        (crate::SearchPoint::MAX_LINEAR_OFFSET, 2, 4)
    );
}

/// A copy has to know whether to put a newline between two lines or join them, and
/// only the buffer knows — both rows are full to the last column.
#[test]
fn a_line_says_whether_it_wraps_into_the_next() {
    let mut t = Term::new(5, 4);
    t.advance(b"abcdefgh\r\nij", 1000);
    let first = t.line_at_row(0);
    assert!(t.absolute_line(first).unwrap().wrapped());
    assert!(!t.absolute_line(first + 1).unwrap().wrapped());
}

/// **The other half of R2x-03, which nothing witnessed.** `Screen::scroll_up` feeding
/// history for a top-anchored region is only half a fix: `line_at_row` is
/// `viewport_line + row` while `absolute_line` indexes from `viewport_line -
/// scrollback_len`, so a history line gained without `viewport_line` advancing makes the
/// two disagree — `absolute_line(line_at_row(0))` hands back the *last history line*
/// instead of live row 0, and every mark, selection anchor and semantic point reading
/// through it is off by one. Reverting `Term::scroll_up`'s condition to
/// `top == 0 && bottom == rows - 1` while leaving `Screen::scroll_up` fixed left the whole
/// tree green, which is why this exists.
///
/// **The obvious probe does not catch it, and that is worth one sentence.** "A line already
/// in history keeps its absolute number" passes either way: `oldest_line` is a
/// `saturating_sub`, `viewport_line` and `scrollback_len` normally grow together so it sits
/// at 0, and one missed advance only pushes it to −1, where it saturates back to 0. The
/// row-versus-line agreement above is the direction that moves.
///
/// A region ending one row short of the bottom is deliberately the case: `CSI 1;<rows-1>r`
/// is what a full-screen program with a status line emits, so it is both the defect's shape
/// and the common one.
#[test]
fn a_top_anchored_region_scroll_keeps_absolute_lines_and_rows_in_step() {
    let mut t = Term::new(10, 4);
    t.advance(b"one\r\ntwo\r\nthree\r\nfour\r\nfive", 1000);
    let depth_before = t.state.screen.scrollback_len();
    assert_eq!(depth_before, 1, "the fixture must have produced history");

    // A region anchored at row 0 that stops one row short of the bottom, then a feed from
    // its last row — DECSTBM homes the cursor, so without the `CUP` the line feeds below
    // scroll nothing and the assertions would be measuring an unmoved screen.
    t.advance(b"\x1b[1;3r\x1b[3;1H\r\n", 1000);
    assert_eq!(
        t.state.screen.scrollback_len(),
        depth_before + 1,
        "R2x-03: the top-anchored region must have fed one line"
    );
    assert_eq!(
        row_text(&t, 0),
        "three",
        "and the region must have scrolled"
    );
    for row in 0..4 {
        assert_eq!(
            text(&t, t.line_at_row(row)).as_deref().map(str::trim_end),
            Some(row_text(&t, row).as_str()),
            "row {row}: the absolute line it is on reads something else"
        );
    }

    // The control, so this cannot pass on a terminal where the two are trivially in step:
    // an *inset* region feeds nothing, the numbering stands still on both ends, and the
    // same agreement still has to hold.
    let range = t.line_range();
    t.advance(b"\x1b[2;3r\r\n\r\n\r\n", 1000);
    assert_eq!(
        t.state.screen.scrollback_len(),
        depth_before + 1,
        "an inset region feeds nothing"
    );
    assert_eq!(
        t.line_range(),
        range,
        "and moves neither end of the numbering"
    );
    for row in 0..4 {
        assert_eq!(
            text(&t, t.line_at_row(row)).as_deref().map(str::trim_end),
            Some(row_text(&t, row).as_str()),
            "row {row} after the inset region"
        );
    }
}

/// The same answer once the line is in history: `wrapped` is stored with it, so a
/// copy of a scrolled-off paragraph joins the same way one on screen does.
#[test]
fn a_wrapped_line_keeps_saying_so_from_history() {
    let mut t = Term::new(5, 2);
    t.advance(b"abcdefgh\r\n", 1000);
    for i in 0..4 {
        t.advance(format!("{i}\r\n").as_bytes(), 1000);
    }
    let first = t.line_range().start;
    assert_eq!(text(&t, first).as_deref(), Some("abcde"));
    assert!(
        t.absolute_line(first).unwrap().wrapped(),
        "history forgot that the line continued"
    );
    assert!(!t.absolute_line(first + 1).unwrap().wrapped());
}
