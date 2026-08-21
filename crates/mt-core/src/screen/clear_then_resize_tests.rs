use crate::Term;

/// A cleared screen must stay cleared through a rewrap. The renderer resizes the
/// session on every command boundary (the dock's band), so a reflow that refills the
/// live rows from history undoes `clear` a moment after it ran — measured on a live
/// zsh: nine rows of content back on a screen that had just been cleared.
///
#[test]
fn a_rewrap_does_not_refill_a_cleared_screen() {
    let mut term = Term::new(20, 6);
    for line in 0..20 {
        term.advance(format!("line {line}\r\n").as_bytes(), 0);
    }
    term.advance(b"\x1b[H\x1b[2J", 0);
    let before = term.state.screen.content_rows();
    assert_eq!(before, 0, "the clear left {before} rows of content");

    term.resize(20, 7);
    let after = term.state.screen.content_rows();
    assert_eq!(
        after, 0,
        "a rewrap refilled a cleared screen with {after} rows from history"
    );
}
