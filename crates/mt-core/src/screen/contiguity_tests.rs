use crate::Term;

/// An erase that takes out row 0 cuts the live screen loose from the history above
/// it; a partial one does not. That difference is what tells `clear` — where the user
/// asked for a blank feed — from a completion list closing, where they did not.
#[test]
fn only_an_erase_of_row_zero_cuts_the_screen_loose() {
    let mut term = Term::new(20, 4);
    for line in 0..8 {
        term.advance(format!("line {line}\r\n").as_bytes(), 0);
    }
    assert!(term.state.screen.scrollback_len() > 0, "nothing scrolled");
    assert!(term.state.screen.history_joins_screen());

    // `ED 0` from the middle of the screen: the completion list closing.
    term.advance(b"\x1b[3;1H\x1b[J", 0);
    assert!(
        term.state.screen.history_joins_screen(),
        "a partial erase cut the screen loose from its own history"
    );

    // `clear`.
    term.advance(b"\x1b[H\x1b[2J", 0);
    assert!(
        !term.state.screen.history_joins_screen(),
        "`clear` left the screen joined to the history it was asked to hide"
    );

    // And the next line to scroll off joins them again.
    for line in 0..8 {
        term.advance(format!("after {line}\r\n").as_bytes(), 0);
    }
    assert!(term.state.screen.history_joins_screen());
}

/// RD-01: a full-screen TUI repaint erases row 0 too, and it is not `clear`.
///
/// The byte shape is not invented — it is what `claude` (Ink) emits on `SIGWINCH`,
/// measured over a real pty: `CUP home`, then `EL 2` + `CUD 1` for every row of the
/// screen, then the frame redrawn from row 0. An ordinary keystroke repaint emits
/// neither (53 bytes, no `CUP home`, no `EL 2`), which is why the owner sees this only
/// after a window resize.
///
/// Reading that first `EL 2` as `clear` cut the screen loose from history, so
/// the sparse-feed anchor held a window of blank above the redrawn frame and
/// refused to fill it — the text above the TUI vanished, and one pixel of scroll
/// brought all of it back. `ED` and `RIS` still mean it; `EL` and `ECH` do not.
#[test]
fn a_line_erase_of_row_zero_does_not_cut_the_screen_loose() {
    let mut term = Term::new(20, 4);
    for line in 0..8 {
        term.advance(format!("line {line}\r\n").as_bytes(), 0);
    }
    assert!(term.state.screen.scrollback_len() > 0, "nothing scrolled");
    assert!(term.state.screen.history_joins_screen());

    term.advance(b"\x1b[H", 0);
    for _ in 0..4 {
        term.advance(b"\x1b[2K\x1b[1B", 0);
    }
    assert!(
        term.state.screen.history_joins_screen(),
        "a TUI's line-by-line repaint was read as `clear`, so §5's anchor holds blank \
         over the history it should be filling with (RD-01)"
    );

    // `ECH` across the whole of row 0 is a line operation for the same reason.
    term.advance(b"\x1b[H\x1b[20X", 0);
    assert!(
        term.state.screen.history_joins_screen(),
        "`ECH` over row 0 cut the screen loose; only a screen erase may"
    );

    // `ED 2` still means it, which is the half `clear` depends on.
    term.advance(b"\x1b[H\x1b[2J", 0);
    assert!(
        !term.state.screen.history_joins_screen(),
        "`clear` left the screen joined to the history it was asked to hide"
    );

    // And so does `ED 1` **from below**, which is the other half of the claim the
    // doc comment on `erase_screen_cells` makes. Measured, because the qualifier is
    // load-bearing: `ED 1` with the cursor at row 0 column 0 erases exactly one cell
    // and leaves the screen joined, which is right and is not what this asserts.
    let mut from_below = Term::new(20, 4);
    for line in 0..8 {
        from_below.advance(format!("line {line}\r\n").as_bytes(), 0);
    }
    assert!(from_below.state.screen.history_joins_screen());
    from_below.advance(b"\x1b[4;1H\x1b[1J", 0);
    assert!(
        !from_below.state.screen.history_joins_screen(),
        "`ED 1` from below took out row 0 and did not cut the screen loose"
    );
}
