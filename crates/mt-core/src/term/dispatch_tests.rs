use super::*;

fn row_text(term: &Term, row: u16) -> String {
    (0..term.cols())
        .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// A malformed CSI must not consume or reinterpret the valid OSC, DCS and CSI that
/// follow it. This pins parser recovery at the dispatch boundary being split by S004.
#[test]
fn malformed_csi_recovers_before_following_protocol_handlers() {
    let mut term = Term::new(20, 4);
    term.advance(b"left", 0);
    let malformed = format!(
        "\x1b[{}Aright\x1b]0;recovered\x07\x1bPqignored\x1b\\\x1b[5n",
        "1;".repeat(64)
    );
    term.advance(malformed.as_bytes(), 0);

    assert_eq!(row_text(&term, 0), "leftright");
    assert_eq!(term.state.title, "recovered");
    assert_eq!(term.cursor(), (9, 0));
    assert_eq!(term.state.reply, b"\x1b[0n");
}

/// Replies are one byte stream. Moving handlers into protocol modules must preserve
/// the order in which CSI, OSC and DCS append their answers.
#[test]
fn replies_remain_in_stream_order_across_protocol_handlers() {
    let mut term = Term::new(20, 4);
    term.advance(
        b"\x1b[5n\x1b]10;#112233\x1b\\\x1b]10;?\x1b\\\x1bP+q436f\x1b\\\x1b[c",
        0,
    );

    assert_eq!(
        term.state.reply,
        b"\x1b[0n\x1b]10;rgb:1111/2222/3333\x1b\\\x1bP1+r436f=323536\x1b\\\x1b[?62;22c"
    );
}

#[path = "ris_tests.rs"]
mod ris_tests;
