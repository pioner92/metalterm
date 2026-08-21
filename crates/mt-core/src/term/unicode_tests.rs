use super::*;
use crate::screen::flags;

fn feed(t: &mut Term, text: &str) {
    t.advance(text.as_bytes(), 1000);
}

/// The shell computes its own cursor arithmetic from the same widths. Disagree and
/// every CJK line drifts against what the program thinks it drew.
#[test]
fn a_cjk_character_advances_the_cursor_by_two_columns() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "中");
    assert_eq!(t.cursor(), (2, 0));

    feed(&mut t, "文");
    assert_eq!(t.cursor(), (4, 0));
    assert_eq!(t.cell(0, 0).unwrap().ch, '中');
    assert_eq!(t.cell(2, 0).unwrap().ch, '文');
}

#[test]
fn the_column_after_a_cjk_character_is_a_continuation() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "中x");
    let trail = t.cell(1, 0).expect("continuation");
    assert!(trail.is_wide_trail());
    assert_eq!(
        t.cell(2, 0).unwrap().ch,
        'x',
        "the next glyph clears the pair"
    );
}

#[test]
fn mixed_width_text_keeps_ascii_on_its_own_columns() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "a中b");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
    assert_eq!(t.cell(1, 0).unwrap().ch, '中');
    assert!(t.cell(2, 0).unwrap().is_wide_trail());
    assert_eq!(t.cell(3, 0).unwrap().ch, 'b');
    assert_eq!(t.cursor(), (4, 0));
}

/// Half a glyph in the last column is worse than a wrap.
#[test]
fn a_cjk_character_that_does_not_fit_wraps_whole() {
    let mut t = Term::new(5, 3);
    feed(&mut t, "abcd中");
    assert_eq!(
        t.cell(4, 0),
        None,
        "the odd column is blanked, not half-drawn"
    );
    assert_eq!(t.cell(0, 1).unwrap().ch, '中');
    assert!(t.cell(1, 1).unwrap().is_wide_trail());
    assert_eq!(t.cursor(), (2, 1));
}

#[test]
fn a_full_width_cjk_line_wraps_after_the_last_pair_not_before() {
    let mut t = Term::new(4, 3);
    feed(&mut t, "中文");
    assert_eq!(t.cell(0, 0).unwrap().ch, '中');
    assert_eq!(t.cell(2, 0).unwrap().ch, '文');
    assert_eq!(t.cell(0, 1), None, "wrapped too early");

    feed(&mut t, "x");
    assert_eq!(t.cell(0, 1).unwrap().ch, 'x');
}

#[test]
fn a_combining_mark_attaches_to_the_character_before_the_cursor() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "e\u{0301}");
    assert_eq!(t.cursor(), (1, 0), "a mark must not advance the cursor");

    let cell = t.cell(0, 0).unwrap();
    assert_eq!(cell.ch, 'e');
    assert_eq!(cell.marks[0], '\u{0301}');
    assert_eq!(t.cell(1, 0), None);
}

#[test]
fn a_mark_after_a_cjk_pair_attaches_to_the_lead_not_the_continuation() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "中\u{0301}");
    assert_eq!(t.cell(0, 0).unwrap().marks[0], '\u{0301}');
    assert_eq!(t.cell(1, 0).unwrap().marks[0], '\0');
}

#[test]
fn a_mark_on_the_last_column_attaches_before_the_pending_wrap() {
    let mut t = Term::new(3, 3);
    feed(&mut t, "abc\u{0301}");
    assert_eq!(t.cell(2, 0).unwrap().marks[0], '\u{0301}');
    assert_eq!(t.cell(0, 1), None, "the mark must not trigger the wrap");
}

#[test]
fn a_mark_at_the_start_of_a_line_is_dropped_rather_than_placed() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\u{0301}x");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
}

/// Emoji are outside the BMP: the model must carry the codepoint through intact,
/// whatever the font can do with it.
#[test]
fn an_astral_codepoint_survives_the_parser() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "🚀ok");
    assert_eq!(t.cell(0, 0).unwrap().ch, '🚀');
    assert!(t.cell(1, 0).unwrap().is_wide_trail());
    assert_eq!(t.cell(2, 0).unwrap().ch, 'o');
}

#[test]
fn backspacing_over_a_cjk_pair_lands_on_its_continuation_column() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "中");
    assert_eq!(t.cursor(), (2, 0));
    feed(&mut t, "\u{8}");
    assert_eq!(t.cursor(), (1, 0));
}

#[test]
fn a_narrow_character_over_a_pair_removes_the_whole_pair() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "中\r");
    feed(&mut t, "x");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
    assert_eq!(t.cell(1, 0), None, "the orphaned continuation must be gone");
    assert_eq!(t.cell(0, 0).unwrap().flags & flags::WIDE, 0);
}
