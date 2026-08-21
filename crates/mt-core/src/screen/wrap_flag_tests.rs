use super::*;

const FG: u32 = 0xffff_ffff;

#[test]
fn a_fresh_row_is_not_wrapped() {
    let s = Screen::new(10, 3, FG);
    assert!(!s.is_wrapped(0));
    assert!(!s.is_wrapped(2));
    assert!(!s.is_wrapped(99), "out of range answers false, not a panic");
}

/// **Both halves are as they were.** A *whole-row* erase ends the logical line — the row
/// stops being the line it was, which is the same fact a recycle records — and stopping
/// short of the carrying column leaves it alone.
///
/// The narrow case between them moved twice: `R4b-03` made a partial erase over the
/// continuation column preserve the flag, and `R3e-02` put it back to dropping on the
/// owner's 3-of-3 count. Neither reading changes this test — both of its erases are
/// decided by the range — which is why it is the stable half and the neighbour below is
/// the one that carries the direction.
#[test]
fn erasing_through_the_last_column_clears_the_flag() {
    let mut s = Screen::new(10, 3, FG);
    s.set_wrapped(0, true);
    // Stopping short of the last column leaves the continuation intact.
    s.erase_cells(0, 0, 9, Blank::NONE);
    assert!(s.is_wrapped(0));
    s.erase_cells(0, 0, 10, Blank::NONE);
    assert!(
        !s.is_wrapped(0),
        "the whole row was erased; nothing continues"
    );
}

/// **`R3e-02`, the owner's direction: the asymmetry, and it is one cell wide.** Inverted
/// from `erasing_only_the_continuation_column_keeps_the_flag_as_a_print_does`, which
/// asserted that both paths preserve. They do not: an erase that covers the continuation
/// column now ends the line — rio, wezterm and libghostty are 3 of 3 there — while a
/// *print* over that same column still leaves it standing, which is D-10 and unchanged.
///
/// So our two write paths answer differently about one cell, deliberately. That is the
/// majority's own asymmetry: in rio and wezterm the flag rides on the last cell, so
/// **any** write to it takes the flag and the two paths cannot diverge; ghostty stores the
/// flag on the row as we do and has exactly the split we now have.
///
/// The third case is the boundary the range rule subsumes rather than special-cases: the
/// moment the erase reaches the carrying column — at the last column or over the whole row
/// — the flag goes.
#[test]
fn erasing_only_the_continuation_column_drops_the_flag_and_a_print_keeps_it() {
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    // `ECH 1` at the last column: one cell, erased.
    s.erase_cells(0, 9, 10, Blank::NONE);
    assert!(
        !s.is_wrapped(0),
        "an ECH over the continuation column left the line claiming a continuation — \
         R3e-02's change to `erase_cells_inner` has been reverted"
    );

    // Stopping one column short leaves it alone: the rule is the range over the column
    // that carries the fact, not "an erase happened on this row".
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.erase_cells(0, 0, 9, Blank::NONE);
    assert!(
        s.is_wrapped(0),
        "an erase short of the continuation column ended the line"
    );

    // The same column, printed over. This never cleared the flag and still does not —
    // D-10's direction, and the half of `R4b-03` that stands.
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.write_row(0, "abcdefghi ", 100);
    assert!(
        s.is_wrapped(0),
        "a print over the continuation column ended the line"
    );

    // The boundary: cover the row and it clears.
    s.erase_cells(0, 0, 10, Blank::NONE);
    assert!(
        !s.is_wrapped(0),
        "a whole-row erase left the line claiming a continuation"
    );
}

/// **The reflow consequence a partial-erase rule must not reach — `R4b-03`.** A stale
/// continuation on a *cleared* row is not a divergence, it is data loss: reflow joins the
/// row to the one below, and the join takes the row's own content off the screen.
///
/// Measured while `R4b-03` was being written, on the version that preserved over every
/// erase: `\e[2J` then `ab\r\ncd` then a resize to three columns gave
/// `["  c", "d", "", …]` — `"ab"` gone. Both spellings of a full clear are here because
/// `erase_cells_inner`'s own comment names them together: `ED 2`, and the `EL 2` per row
/// that a full-screen TUI emits on `SIGWINCH`.
#[test]
fn a_full_screen_erase_ends_the_logical_line() {
    for (name, erase) in [
        ("ED 2", "\x1b[2J"),
        (
            "EL 2 per row",
            "\x1b[1;1H\x1b[2K\x1b[2;1H\x1b[2K\x1b[3;1H\x1b[2K\x1b[4;1H\x1b[2K",
        ),
    ] {
        let mut t = crate::Term::new(5, 4);
        t.advance(b"abcdefg", 1000);
        assert!(t.screen().is_wrapped(0), "{name}: the fixture must wrap");
        t.advance(erase.as_bytes(), 1000);
        assert!(
            !t.screen().is_wrapped(0),
            "{name}: a cleared row still claims a continuation"
        );

        t.advance(b"\x1b[1;1Hab\r\ncd", 1000);
        t.resize(3, 6);
        let rows: Vec<String> = (0..3)
            .map(|r| {
                (0..t.cols())
                    .map(|c| t.cell(c, r).map_or(' ', |x| x.ch))
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert_eq!(
            rows,
            vec!["ab".to_string(), "cd".to_string(), String::new()],
            "{name}: the rewritten rows were rewrapped as one logical line"
        );
    }
}

#[test]
fn a_scroll_carries_the_flag_with_its_row() {
    let mut s = Screen::new(10, 3, FG);
    s.set_wrapped(1, true);
    s.scroll_up(0, 2, 1, Blank::NONE);
    assert!(s.is_wrapped(0), "row 1 became row 0 and kept its flag");
    assert!(!s.is_wrapped(2), "the row exposed at the bottom is blank");
}

#[test]
fn scrolling_down_carries_the_flag_the_other_way() {
    let mut s = Screen::new(10, 3, FG);
    s.set_wrapped(0, true);
    s.scroll_down(0, 2, 1, Blank::NONE);
    assert!(s.is_wrapped(1));
    assert!(!s.is_wrapped(0));
}

#[test]
fn deleting_cells_clears_the_flag() {
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.delete_cells(0, 0, 1, Blank::NONE);
    assert!(!s.is_wrapped(0), "the last column is blank now");
}

/// **Inverted by R2x-02**, and by a measurement rather than an argument. This read
/// `assert!(s.is_wrapped(0), "content is pushed off the edge; the row is still full")` — the
/// row *is* still full, and both witnesses still say the line has stopped continuing,
/// because the fact was riding on the column that went off the edge. Measured on a wrapped
/// row of 20 columns, `\e[1;1H\e[3@`: ours `true`, rio `false`, wezterm `false`. The
/// continuation now shifts with the cells (`shift_wrap`), so it goes off the edge with them.
#[test]
fn inserting_cells_pushes_the_flag_off_the_edge() {
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.insert_cells(0, 0, 1, Blank::NONE);
    assert!(
        !s.is_wrapped(0),
        "the column carrying the continuation was pushed off the row"
    );
}

#[test]
fn history_remembers_that_a_line_was_wrapped() {
    let mut s = Screen::new(10, 3, FG);
    s.write_row(0, "abcdefghij", 100);
    s.set_wrapped(0, true);
    s.scroll_up(0, 2, 1, Blank::NONE);
    assert_eq!(s.scrollback_len(), 1);
    assert!(s.history[0].wrapped);
}

#[test]
fn a_resize_does_not_leave_stale_flags_behind() {
    let mut s = Screen::new(10, 3, FG);
    s.set_wrapped(2, true);
    s.resize(10, 6);
    assert!(
        !s.is_wrapped(5),
        "rows that never existed cannot be wrapped"
    );
}
