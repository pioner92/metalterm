use super::*;

fn line(t: &Term, row: u16) -> String {
    (0..t.cols())
        .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// A full-screen program launched after a window grows must be able to address every
/// newly added row. Keeping the old default scrolling bottom makes line feeds scroll at
/// the former edge even though both the grid and the kernel PTY already have the new size.
#[test]
fn growing_the_grid_resets_the_scrolling_region_to_the_new_page() {
    let mut t = Term::new(8, 3);

    t.resize(8, 5);

    assert_eq!(t.state.scroll_top, 0);
    assert_eq!(t.state.scroll_bottom, 4);

    // Model the sequential frame output used by the task_manager E2E fixture. With the
    // stale 3-row region, D and FOOT keep scrolling inside rows 0..=2 and row 4 is blank.
    t.advance(b"\x1b[?1049hA\r\nB\r\nC\r\nD\r\nFOOT", 1000);
    assert_eq!(line(&t, 4), "FOOT");
}

#[test]
fn a_real_resize_discards_an_explicit_vertical_scrolling_region() {
    let mut t = Term::new(8, 5);
    t.advance(b"\x1b[2;4r", 1000);
    assert_eq!((t.state.scroll_top, t.state.scroll_bottom), (1, 3));

    t.resize(8, 7);

    assert_eq!((t.state.scroll_top, t.state.scroll_bottom), (0, 6));
}

#[test]
fn a_same_grid_host_report_preserves_the_scrolling_region() {
    for alternate_screen in [false, true] {
        let mut t = Term::new(8, 5);
        if alternate_screen {
            t.advance(b"\x1b[?1049h", 1000);
        }
        t.advance(b"\x1b[2;4r", 1000);

        t.resize(8, 5);

        assert_eq!(
            (t.state.scroll_top, t.state.scroll_bottom),
            (1, 3),
            "same-grid report reset margins with alternate_screen={alternate_screen}"
        );
    }
}

/// Immutable S020F layout probe. Kept crate-local so it can measure the private cell,
/// history and saved-register records without widening the production API.
#[test]
fn cursor_reflow_residual_layout_contract() {
    use std::mem::size_of;

    println!("s020f_layout Cell={}", size_of::<crate::screen::Cell>());
    println!("s020f_layout SourceCell={}", size_of::<crate::SourceCell>());
    println!(
        "s020f_layout HistoryLine={}",
        size_of::<crate::screen::HistoryLine>()
    );
    println!("s020f_layout Screen={}", size_of::<Screen>());
    println!("s020f_layout TermState={}", size_of::<TermState>());
    println!("s020f_layout Term={}", size_of::<Term>());
    println!("s020f_layout SavedCursor={}", size_of::<SavedCursor>());
    println!("s020f_layout ReflowMap={}", size_of::<crate::ReflowMap>());
    println!("s020f_layout Settle={}", size_of::<crate::screen::Settle>());
    println!(
        "s020f_layout Reflowed={}",
        size_of::<crate::screen::Reflowed>()
    );
}

/// The user-visible bug: after shrinking the window, the prompt appeared twice.
///
/// Shrinking used to keep rows 0..n and discard the bottom, which threw away the
/// cursor's line. The shell then redrew its prompt at the clamped row while the old
/// one was still on screen.
#[test]
fn shrinking_keeps_the_cursor_line_and_drops_from_the_top() {
    let mut t = Term::new(20, 6);
    for i in 0..6 {
        t.advance(format!("line{i}\r\n").as_bytes(), 1000);
    }
    // After six lines with scrolling, the cursor is on the last row.
    let (_, row_before) = t.cursor();
    let cursor_line = line(&t, row_before);

    t.resize(20, 3);

    let (_, row_after) = t.cursor();
    assert!(
        row_after < 3,
        "cursor {row_after} outside the shrunken grid"
    );
    assert_eq!(
        line(&t, row_after),
        cursor_line,
        "the cursor's line did not survive the shrink"
    );
}

/// What the cursor's *absolute* line owes a rewrap, which is the thing a test one
/// crate up got wrong: it asserted the number never moves, and went red on a machine
/// whose history happened to hold a line that straddled the two widths.
///
/// The number is not preserved and must not be. It moves by exactly what the lines
/// above it cost at the new width — no more, which would be an invented row, and no
/// less, which would be a lost one. Swept across every width either side of both
/// grids, because the one that breaks is the one nobody thought to write down.
#[test]
fn a_rewrap_moves_the_cursor_line_by_what_the_lines_above_it_cost() {
    let (wide, narrow) = (81u16, 71u16);
    let mut wrong = Vec::new();
    for width in 1..=180usize {
        let mut t = Term::new(wide, 13);
        t.advance(format!("{}\r\n", "x".repeat(width)).as_bytes(), 1000);
        // Enough below it to put the long line in history and the cursor at the end.
        for i in 0..20 {
            t.advance(format!("line{i}\r\n").as_bytes(), 1000);
        }
        t.advance(b"prompt$ ", 1000);

        let before = t.cursor_line();
        t.resize(narrow, 11);
        let moved = t.cursor_line() as i64 - before as i64;

        let rows_at = |cols: u16| width.div_ceil(usize::from(cols)) as i64;
        let owed = rows_at(narrow) - rows_at(wide);
        if moved != owed {
            wrong.push(format!("a {width}-column line: owed {owed}, moved {moved}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "the rewrap renumbered by something other than what it re-laid:\n{}",
        wrong.join("\n")
    );
}

/// The other half of the same contract: with nothing above it wide enough to rewrap,
/// a pure change of row count must leave the number alone.
#[test]
fn a_regrid_that_rewraps_nothing_leaves_the_cursor_line_alone() {
    let mut short = Term::new(81, 13);
    for i in 0..120 {
        short.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    // The cursor on a prompt, with text under it.
    short.advance(b"prompt$ ", 1000);
    let before = short.cursor_line();
    short.resize(71, 11);
    assert_eq!(
        short.cursor_line(),
        before,
        "a regrid that re-laid every line the same way still renumbered the cursor"
    );

    // And on an empty row below the content, which is the other branch of the
    // rewrap's cursor arithmetic (`Screen::reflow`, `cursor_below`).
    let mut below = Term::new(81, 13);
    for i in 0..120 {
        below.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    let before = below.cursor_line();
    below.resize(71, 11);
    assert_eq!(
        below.cursor_line(),
        before,
        "a cursor below the content was renumbered by a regrid that rewrapped nothing"
    );
}

/// The **third** branch of that arithmetic, which the test above does not reach.
///
/// `Screen::reflow` splits the cursor three ways, not two: a cleared screen, a cursor
/// below the content, and `map.point`. The two the claim named are each witnessed by
/// their own assertion above; injecting `+ 1` into the cleared-screen branch left the
/// whole suite green (R1-09, `LEDGER.md:204`). It is not later drift — the branch was
/// already there at the commit the claim cites.
///
/// A cleared screen is its own case because there is no last content row for the gap to
/// count from. Folding it into `cursor_below` put the cursor on the last line of
/// *history*, which is the one place it certainly is not: those lines are what was just
/// cleared away. So the fixture has to clear — `\x1b[2J` from home, which is what cuts
/// `history_joins_screen` — and then put the cursor somewhere other than row 0, or the
/// branch's `+ cursor.1` term is multiplied by nothing.
#[test]
fn a_regrid_leaves_the_cursor_line_alone_on_a_cleared_screen() {
    let mut cleared = Term::new(81, 13);
    for i in 0..120 {
        cleared.advance(format!("line {i}\r\n").as_bytes(), 1000);
    }
    cleared.advance(b"\x1b[H\x1b[2J", 1000);
    assert_eq!(
        cleared.state.screen.content_rows(),
        0,
        "the clear left content on the screen, so this is not the cleared branch"
    );
    assert!(
        !cleared.state.screen.history_joins_screen(),
        "the clear did not cut the screen loose, so this is not the cleared branch"
    );
    cleared.advance(b"\x1b[4;1H", 1000);

    let before = cleared.cursor_line();
    cleared.resize(71, 11);
    assert_eq!(
        cleared.cursor_line(),
        before,
        "a regrid that re-laid every line the same way renumbered the cursor on a \
         cleared screen"
    );
}

/// The user-visible bug: narrow the window until the prompt wraps, widen it back, and
/// the prompt stays broken with the caret stranded on the row below it.
///
/// A prompt of 71 characters and a trailing space is 72 columns with the caret at 72.
/// The rewrap trims trailing blanks off a logical line's last row — so at 71 columns
/// the line became exactly 71 wide, fitted the row with no wrap flag, and the two
/// halves stopped being one line. Nothing could put them back. Measured against four
/// engines (`oracle-divergences.md`, B7): rio, alacritty and qwertty all bring the
/// caret home, wezterm does not, and the majority is what this now follows.
///
/// Blanks behind the caret are not trailing. That is the whole fix.
#[test]
fn a_prompt_that_ends_exactly_at_the_new_width_comes_back_when_it_widens() {
    for (name, body) in [
        ("last cell printable", "P".repeat(72)),
        ("last cell a space", format!("{} ", "P".repeat(71))),
    ] {
        let mut t = Term::new(81, 13);
        t.advance(body.as_bytes(), 1000);
        assert_eq!(
            t.cursor(),
            (72, 0),
            "{name}: the setup did not put the caret at 72"
        );

        t.resize(71, 11);
        assert!(
            t.screen().is_wrapped(0),
            "{name}: the narrowing split the line without recording that it did, so \
             nothing can rejoin it"
        );

        t.resize(81, 13);
        assert_eq!(
            t.cursor(),
            (72, 0),
            "{name}: widening left the caret where the narrow grid put it"
        );
        assert_eq!(
            line(&t, 0).trim_end(),
            body.trim_end(),
            "{name}: widening did not put the line back together"
        );
        assert!(
            line(&t, 1).is_empty(),
            "{name}: the line's tail was left on a row of its own"
        );
    }
}

#[test]
fn shrinking_discards_the_oldest_rows_not_the_newest() {
    let mut t = Term::new(20, 5);
    t.advance(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee", 1000);
    t.resize(20, 2);
    // "eee" is the cursor's line and must remain; "aaa" is the oldest and must go.
    let visible: Vec<String> = (0..2).map(|r| line(&t, r)).collect();
    assert!(
        visible.contains(&"eee".to_string()),
        "newest row lost: {visible:?}"
    );
    assert!(
        !visible.contains(&"aaa".to_string()),
        "oldest row kept: {visible:?}"
    );
}

#[test]
fn growing_keeps_content_anchored_at_the_top() {
    let mut t = Term::new(20, 3);
    t.advance(b"aaa\r\nbbb", 1000);
    t.resize(20, 6);
    assert_eq!(line(&t, 0), "aaa");
    assert_eq!(line(&t, 1), "bbb");
    let (_, row) = t.cursor();
    assert_eq!(row, 1, "cursor moved on grow");
}

#[test]
fn a_cursor_already_inside_the_new_grid_does_not_move() {
    let mut t = Term::new(20, 10);
    t.advance(b"aaa\r\nbbb", 1000);
    let before = t.cursor();
    t.resize(20, 5);
    assert_eq!(t.cursor(), before, "cursor moved when it did not need to");
    assert_eq!(
        line(&t, 0),
        "aaa",
        "content scrolled when it did not need to"
    );
}

#[test]
fn narrowing_rewraps_instead_of_truncating() {
    let mut t = Term::new(10, 4);
    t.advance(b"abcdefghij", 1000);
    t.resize(5, 4);
    assert_eq!(line(&t, 0), "abcde");
    assert_eq!(
        line(&t, 1),
        "fghij",
        "the tail was cut off instead of wrapped"
    );
}

/// A rewrap moves whole cells, so the spare byte travels with them exactly as `flags`
/// does — a concealed character is still concealed at whatever column it lands on.
#[test]
fn blink_and_conceal_survive_a_rewrap() {
    let mut t = Term::new(10, 4);
    t.advance(b"\x1b[5;8mabcdefghij", 1000);
    t.resize(5, 4);
    let cell = t.cell(2, 1).expect("'h' left the grid");
    assert_eq!(cell.ch, 'h', "the rewrap put something else here");
    assert_eq!(cell.ext, ext_flags::BLINK | ext_flags::HIDDEN);
}

#[test]
fn widening_puts_a_wrapped_line_back_together() {
    let mut t = Term::new(5, 4);
    t.advance(b"abcdefghij", 1000);
    t.resize(10, 4);
    assert_eq!(line(&t, 0), "abcdefghij");
}

/// Why the map is handed out at all: an anchor a caller is holding — a selection's
/// end, a search hit — still names the same character after a column resize. Asserted
/// against the character now at the mapped position, not against fixed coordinates,
/// which would pass just as well if both the map and the rewrap were wrong.
#[test]
fn the_reflow_map_follows_an_anchor_through_a_rewrap() {
    let mut t = Term::new(10, 4);
    t.advance(b"abcdefghij", 1000);
    t.resize(5, 4);
    let map = t
        .take_reflow_map()
        .expect("a column resize produced no map");
    let (line, col) = map.point(0, 7);
    let row = t
        .viewport_row(line)
        .expect("the mapped line left the screen");
    assert_eq!(
        t.cell(col, row).map(|c| c.ch),
        Some('h'),
        "the anchor on 'h' landed on line {line} column {col}, which is not 'h'"
    );
}

#[test]
fn a_reflow_keeps_historical_cwd_on_the_output_it_describes() {
    let mut t = Term::new(10, 4);
    t.advance(b"\x1b]7;file://localhost/one\x07abcdefghij\r\n", 0);
    t.advance(b"\x1b]7;file://localhost/two\x07second", 0);
    assert_eq!(t.state.cwd_at_line(0), Some(("/one", true)));
    assert_eq!(t.state.cwd_at_line(1), Some(("/two", true)));

    t.resize(5, 4);
    assert_eq!(t.state.cwd_at_line(0), Some(("/one", true)));
    assert_eq!(t.state.cwd_at_line(1), Some(("/one", true)));
    assert_eq!(t.state.cwd_at_line(2), Some(("/two", true)));
}

/// The same bargain as `take_settle`: whoever asks first gets it. A second caller
/// taking the same map would move anchors that have already been moved.
#[test]
fn the_reflow_map_is_a_claim_rather_than_a_query() {
    let mut t = Term::new(10, 4);
    t.advance(b"abcdefghij", 1000);
    assert!(
        t.take_reflow_map().is_none(),
        "nothing has been resized yet"
    );
    t.resize(5, 4);
    assert!(t.take_reflow_map().is_some());
    assert!(
        t.take_reflow_map().is_none(),
        "the map was still there for a second caller to apply twice"
    );
    // A map nobody claimed is replaced rather than merged. The widening rewraps the
    // two rows the narrow layout had; the narrowing after it rewraps the one row the
    // wide layout has, so the row count says which of the two is being handed back.
    t.resize(10, 4);
    t.resize(5, 4);
    assert_eq!(
        t.take_reflow_map().map(|m| m.rows()),
        Some(1),
        "the waiting map describes the rewrap before the last one"
    );
}

/// A resize taken while a full-screen program has the terminal rewraps the *parked*
/// primary — a screen the caller never saw. Handing that map back would move a
/// selection's anchors by the wrong rewrap; leaving the earlier one in place would be
/// worse still.
#[test]
fn a_resize_behind_a_full_screen_program_leaves_no_reflow_map() {
    let mut t = Term::new(10, 4);
    t.advance(b"abcdefghij", 1000);
    t.resize(5, 4);
    t.advance(b"\x1b[?1049h", 1000);
    assert!(t.is_alternate_screen());
    t.resize(10, 4);
    assert!(
        t.take_reflow_map().is_none(),
        "a rewrap of the parked primary was offered as the visible screen's"
    );
}

#[test]
fn the_alternate_screen_is_not_rewrapped() {
    let mut t = Term::new(10, 4);
    t.advance(b"\x1b[?1049h", 1000);
    t.advance(b"abcdefghij", 1000);
    assert!(t.is_alternate_screen());
    t.resize(5, 4);
    assert_eq!(line(&t, 0), "abcde");
    assert_eq!(line(&t, 1), "", "a canvas is truncated, not flowed");
}

/// Pinned Ghostty retains the alternate canvas origin across a width-changing host resize.
/// Keeping row 0 is observable before repaint and preserves materialized wrap content.
#[test]
fn the_alternate_screen_width_change_keeps_the_canvas_origin() {
    let mut t = Term::new(10, 4);
    t.advance(b"\x1b[?1049h", 1000);
    for i in 0..4u16 {
        t.advance(format!("\x1b[{};1Hrow{i}", i + 1).as_bytes(), 1000);
    }
    t.resize(5, 2);
    assert_eq!(
        line(&t, 0),
        "row0",
        "the alternate canvas origin moved during shrink"
    );
    assert_eq!(
        line(&t, 1),
        "row1",
        "the alternate canvas was shifted instead of clipped"
    );
}

#[test]
fn the_alternate_screen_rows_only_shrink_keeps_the_bottom() {
    let mut t = Term::new(10, 4);
    t.advance(b"\x1b[?1049h", 1000);
    for i in 0..4u16 {
        t.advance(format!("\x1b[{};1Hrow{i}", i + 1).as_bytes(), 1000);
    }
    t.resize(10, 2);
    assert_eq!(line(&t, 0), "row2");
    assert_eq!(line(&t, 1), "row3");
}

#[test]
fn blank_cursor_pin_recovers_across_narrow_and_wide_reflows() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[999;999H", 0);
    assert_eq!(t.cursor(), (7, 3));
    t.resize(5, 3);
    assert_eq!(t.cursor(), (2, 2));
    t.resize(8, 4);
    assert_eq!(t.cursor(), (7, 3));
}

#[test]
fn detached_decom_cursor_reflows_virtual_rows_and_recovers() {
    let mut blank = Term::new(8, 4);
    blank.advance(b"\x1b[2;3r\x1b[?6h\x1b[999;999H", 0);
    blank.resize(5, 4);
    assert_eq!(blank.cursor(), (2, 3));
    blank.resize(8, 4);
    assert_eq!(blank.cursor(), (7, 2));

    let mut ink = Term::new(8, 4);
    ink.advance(b"\x1b[2;3r\x1b[?6h\x1b[HX\x1b[999;999H", 0);
    ink.resize(5, 3);
    assert_eq!(line(&ink, 0), "X");
    assert_eq!(ink.cursor(), (2, 2));
    ink.resize(8, 4);
    assert_eq!(line(&ink, 0), "");
    assert_eq!(line(&ink, 1), "X");
    assert_eq!(ink.cursor(), (7, 2));
}

#[test]
fn real_cursor_movement_clears_a_detached_cursor_pin_before_resize() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[999;999H", 0);
    t.resize(5, 3);
    assert_eq!(t.state.alternate_cursor, Some((7, 3)));

    t.advance(b"\x1b[D", 0);
    assert_eq!(t.cursor(), (1, 2));
    assert_eq!(t.state.alternate_cursor, None);
    t.resize(8, 4);
    assert_eq!(t.cursor(), (1, 2));
}

#[test]
fn same_size_fast_path_rejects_a_pin_cleared_by_cursor_movement() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[999;999H", 0);
    t.resize(5, 3);
    assert_eq!(t.state.alternate_cursor, Some((7, 3)));

    t.advance(b"\x1b[D", 0);
    assert_eq!(t.state.alternate_cursor, None);
    t.resize(5, 3);
    assert_eq!(t.state.alternate_cursor, None);
    t.resize(8, 4);
    assert_eq!(t.cursor(), (1, 2));
}

#[test]
fn alternate_entry_replaces_a_detached_pin_with_the_parked_primary_cursor() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[999;999H", 0);
    t.resize(5, 3);
    assert_eq!(t.state.alternate_cursor, Some((7, 3)));

    t.advance(b"\x1b[?1049h", 0);
    assert_eq!(t.state.alternate_cursor, Some((2, 2)));
    t.resize(8, 4);
    t.advance(b"\x1b[?1049l", 0);
    assert_eq!(t.cursor(), (2, 2));
}

#[test]
fn same_size_fast_path_preserves_alternate_roundtrip_after_a_blank_resize() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[999;999H", 0);
    t.resize(5, 3);
    assert_eq!(t.state.alternate_cursor, Some((7, 3)));

    t.advance(b"\x1b[?1049h", 0);
    assert_eq!(t.state.alternate_cursor, Some((2, 2)));
    t.resize(5, 3);
    t.advance(b"\x1b[?1049l", 0);
    assert_eq!(t.cursor(), (2, 2));
    assert_eq!(t.state.alternate_cursor, None);
}

#[test]
fn live_and_saved_pending_wrap_follow_narrow_wide_narrow_reflow() {
    let mut t = Term::new(8, 4);
    t.advance(b"\x1b[Habcdefgh\x1b7", 0);
    t.resize(5, 3);
    assert_eq!(t.cursor(), (2, 1));
    assert!(t.state.wrap_pending());
    t.resize(8, 4);
    assert_eq!(t.cursor(), (7, 0));
    assert!(t.state.wrap_pending());
    t.resize(5, 3);
    t.advance(b"\x1b8", 0);
    assert_eq!(t.cursor(), (2, 1));
    assert!(!t.state.wrap_pending());
}

#[test]
fn widening_from_one_column_disarms_the_exposed_pending_wrap() {
    let mut t = Term::new(2, 3);
    t.advance("❤️".as_bytes(), 0);
    t.resize(1, 3);
    t.resize(2, 3);
    assert_eq!(t.cursor(), (0, 1));
    assert!(!t.state.wrap_pending());
}

#[test]
fn alternate_resize_preserves_pending_and_materialized_wrap_rows() {
    let mut pending = Term::new(8, 4);
    pending.advance(b"\x1b[?1049habcdefgh", 0);
    pending.resize(8, 4);
    assert_eq!(line(&pending, 0), "abcdefgh");
    assert_eq!(pending.cursor(), (7, 0));
    assert!(pending.state.wrap_pending());
    pending.resize(5, 3);
    assert_eq!(line(&pending, 0), "abcde");
    assert_eq!(pending.cursor(), (4, 0));
    assert!(pending.state.wrap_pending());

    let mut materialized = Term::new(8, 4);
    materialized.advance(b"\x1b[?1049h12345678Z", 0);
    materialized.resize(5, 3);
    assert_eq!(line(&materialized, 0), "12345");
    assert_eq!(line(&materialized, 1), "Z");
    assert_eq!(materialized.cursor(), (1, 1));
    assert!(!materialized.state.wrap_pending());
}

/// Narrow the window inside `nvim`, quit, and the shell's history used to come back
/// permanently cut off at the new width.
#[test]
fn the_hidden_primary_screen_is_rewrapped_not_truncated() {
    let mut t = Term::new(10, 4);
    t.advance(b"abcdefghij", 1000);
    t.advance(b"\x1b[?1049h", 1000);
    t.resize(5, 4);
    t.advance(b"\x1b[?1049l", 1000);
    assert_eq!(line(&t, 0), "abcde");
    assert_eq!(line(&t, 1), "fghij", "the parked scrollback was truncated");
}

/// A live drag inside Neovim must not rewrap the entire parked shell history at
/// every crossed column. The old prefix deliberately keeps its old row width until
/// the unbounded mouse-up pass; only the tail needed for the eventual viewport is
/// hot during the drag.
#[test]
fn a_bounded_alternate_resize_leaves_old_parked_history_for_mouse_up() {
    let mut t = Term::new(10, 4);
    for i in 0..100 {
        t.advance(format!("line-{i:04}\r\n").as_bytes(), 1000);
    }
    let oldest_width = t.screen().line(0).expect("oldest history row").len();
    assert!(
        oldest_width > 5,
        "the setup row already fits the narrow grid"
    );
    t.advance(b"\x1b[?1049h", 1000);

    t.resize_bounded(5, 4);
    let saved = t.state.saved_primary.as_ref().expect("the parked primary");
    assert_eq!(
        saved.line(0).expect("oldest history row").len(),
        oldest_width,
        "the live pass rewrapped the full parked scrollback"
    );

    t.resize(5, 4);
    let saved = t.state.saved_primary.as_ref().expect("the parked primary");
    assert!(
        saved.line(0).expect("oldest history row").len() <= 5,
        "mouse-up did not finish the parked primary reflow"
    );
}

/// A screen parked behind a full-screen program is still the shell's own buffer, and
/// `high_line` is the high-water mark of `cursor_line`, and the whole of
/// the New line variant is "a line past this mark is a line arriving". A rewrap
/// renumbers absolute lines, so a mark left behind describes a place that no longer
/// means what it meant — and the variant then reads the wrong rows, or none.
///
/// Measured before the fix: printing six wrapped lines and halving the width left
/// `high_line` at 10 with the cursor at 20.
#[test]
fn the_high_water_mark_follows_the_rewrap() {
    let long = "=".repeat(70);
    let build = || {
        let mut t = Term::new(80, 8);
        for i in 0..6 {
            t.advance(format!("{i}{long}\r\n").as_bytes(), 1000);
        }
        t
    };

    // Narrowing stretches the numbering: the mark has to stretch with it, or the
    // next batch claims every row between the two as newly arrived.
    let mut narrow = build();
    let cursor_before = narrow.cursor_line();
    assert_eq!(narrow.high_line(), cursor_before);
    narrow.resize(40, 8);
    assert_eq!(
        narrow.high_line(),
        narrow.cursor_line(),
        "the mark did not follow the content down"
    );

    // Widening shrinks it. A mark left in the future suppresses every arrival until
    // the output climbs back past it — measured at seven silent lines.
    let mut wide = build();
    wide.resize(40, 8);
    for i in 0..4 {
        wide.advance(format!("mid {i}\r\n").as_bytes(), 1500);
    }
    wide.resize(80, 8);
    assert!(
        wide.high_line() <= wide.cursor_line(),
        "the mark was left ahead of the cursor: {} > {}",
        wide.high_line(),
        wide.cursor_line()
    );

    // And the next line printed is still detected as an arrival.
    let before = wide.high_line();
    wide.advance(b"after\r\n", 2000);
    assert!(
        wide.high_line() > before,
        "the very next line was not an arrival"
    );
}

/// its absolute lines are what `objects` and `semantic` are keyed on. Rewrapping it
/// from a made-up origin leaves every one of them off by however much the rewrap
/// changed the row count — invisible in the cells, wrong in every anchor.
#[test]
fn a_resize_behind_a_full_screen_program_keeps_the_line_numbers_straight() {
    let build = || {
        let mut t = Term::new(10, 3);
        t.advance(b"aaaaaaaaaa\r\nbbbbbbbbbb\r\ncccccccccc\r\n", 1000);
        t
    };
    let mut direct = build();
    direct.resize(5, 3);

    let mut parked = build();
    parked.advance(b"\x1b[?1049h", 1000);
    parked.resize(5, 3);
    parked.advance(b"\x1b[?1049l", 1000);

    assert_eq!(
        parked.cursor_line(),
        direct.cursor_line(),
        "the parked screen's absolute lines drifted from the same resize done live"
    );
    assert_eq!(parked.cursor(), direct.cursor());
}

/// A bounded pass is what every step of the drag runs; it has to agree with the
/// unbounded one on everything that is on screen, or the text visibly changes on
/// mouse-up.
#[test]
fn a_bounded_resize_agrees_with_an_unbounded_one_on_screen() {
    let build = || {
        let mut t = Term::new(10, 4);
        for i in 0..8 {
            t.advance(format!("line number {i} is long\r\n").as_bytes(), 1000);
        }
        t
    };
    let mut bounded = build();
    bounded.resize_bounded(5, 4);
    let mut full = build();
    full.resize(5, 4);

    for row in 0..4 {
        assert_eq!(line(&bounded, row), line(&full, row), "row {row}");
    }
}

/// The whole rewrap rests on telling these two apart, and nothing else in the model
/// can: both rows are full to the last column.
#[test]
fn autowrap_is_recorded_and_an_explicit_line_feed_is_not() {
    let mut t = Term::new(5, 4);
    t.advance(b"abcdefgh", 1000);
    assert!(t.screen().is_wrapped(0), "abcde ran out of columns");

    let mut t = Term::new(5, 4);
    t.advance(b"abcde\r\nfgh", 1000);
    assert!(
        !t.screen().is_wrapped(0),
        "a row that happens to be full is not a row that wrapped"
    );
}

/// The flag belongs to the **row**, and the two ways of finding that out.
///
/// A line feed on a row the program is not writing changes nothing about it, so the wrap
/// survives; we read that case the other way until A4 measured it
/// (`oracle-divergences.md`).
///
/// **The erase half is unchanged by either `R4b-03` or `R3e-02` and that is worth a
/// sentence**, because the row is about erases. `\e[1;1H\e[K` covers the whole row, and a
/// row erased in its entirety stops being the line it was — every engine ends the line
/// there and so do we. What moved is the *partial* erase, an `ECH` over the continuation
/// column alone, which `R3e-02` returned to dropping the flag while a print over the same
/// column still keeps it:
/// `screen.rs`'s `erasing_only_the_continuation_column_drops_the_flag_and_a_print_keeps_it`.
#[test]
fn a_line_feed_on_a_wrapped_row_does_not_unwrap_it() {
    let mut t = Term::new(5, 4);
    t.advance(b"abcdefgh", 1000);
    assert!(t.screen().is_wrapped(0), "abcde ran out of columns");

    t.advance(b"\x1b[1;1H\n", 1000);
    assert!(
        t.screen().is_wrapped(0),
        "a line feed unwrapped a row whose content it never touched"
    );

    t.advance(b"\x1b[1;1H\x1b[K", 1000);
    assert!(
        !t.screen().is_wrapped(0),
        "erasing to the end of the row left it claiming a continuation"
    );
}

/// What the flag is *for*, on the case that exposed the defect above.
///
/// The oracle can compare the flag three ways but cannot gate its consequence here:
/// measured, the two witnesses rewrap this input to different depths (rio 9 rows to
/// wezterm's 8, rio carrying an extra trailing blank), so the consensus rule lands in
/// its "the witnesses disagree" branch and rules nothing. This is the assertion that
/// does hold it: 21 characters wrap, a line feed is aimed at the row they start on —
/// a row the program is not writing — and the narrowing afterwards must rewrap one
/// logical line of 21, not two lines of 20 and 1.
#[test]
fn a_line_feed_does_not_split_a_wrapped_line_at_the_next_rewrap() {
    let mut t = Term::new(20, 8);
    t.advance(&"a".repeat(20).into_bytes(), 1000);
    t.advance(b"b", 1000);
    t.advance(b"\x1b[1;1H\n", 1000);
    t.resize(12, 8);

    let mut got = Vec::new();
    for number in t.line_range() {
        let mut text = String::new();
        t.absolute_line(number)
            .expect("line_range's own domain")
            .write_text(0, 12, &mut text);
        if !text.is_empty() {
            got.push(text);
        }
    }
    assert_eq!(
        got,
        ["aaaaaaaaaaaa", "aaaaaaaab"],
        "the line feed split one wrapped line into two before the rewrap saw it"
    );
}
