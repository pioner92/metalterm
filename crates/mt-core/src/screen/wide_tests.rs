use super::*;

const FG: u32 = 0xffff_ffff;

fn screen() -> Screen {
    Screen::new(10, 3, FG)
}

#[test]
fn a_wide_character_claims_two_columns() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);

    let lead = s.cell(0, 0).expect("lead cell");
    assert_eq!(lead.ch, '中');
    assert_ne!(lead.flags & flags::WIDE, 0, "lead must be marked wide");

    let trail = s.cell(1, 0).expect("trail cell");
    assert_ne!(
        trail.flags & flags::WIDE_TRAIL,
        0,
        "the second column must be a continuation, not a blank"
    );
    assert_eq!(trail.ch, ' ', "a continuation draws no glyph of its own");
}

/// Half a wide pair is not a character. Overwriting either column must take the
/// other with it, or the row keeps a continuation cell with nothing to continue.
#[test]
fn overwriting_the_lead_of_a_pair_clears_its_trail() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(0, 0, 'x', FG, 0, 0, 200);

    assert_eq!(s.cell(0, 0).unwrap().ch, 'x');
    assert_eq!(s.cell(1, 0), None, "the orphaned continuation must be gone");
}

#[test]
fn overwriting_the_trail_of_a_pair_clears_its_lead() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(1, 0, 'x', FG, 0, 0, 200);

    assert_eq!(s.cell(0, 0), None, "the orphaned lead must be gone");
    assert_eq!(s.cell(1, 0).unwrap().ch, 'x');
}

#[test]
fn a_wide_character_at_the_last_column_is_dropped_rather_than_split() {
    let mut s = screen();
    s.put_wide(9, 0, '中', FG, 0, 0, 100);
    assert_eq!(s.cell(9, 0), None, "no room for the pair, so nothing lands");
}

#[test]
fn erasing_the_continuation_of_a_pair_erases_its_lead() {
    let mut s = screen();
    s.put_wide(4, 0, '中', FG, 0, 0, 100);
    s.erase_cells(0, 5, 6, Blank::NONE);
    assert_eq!(s.cell(4, 0), None);
    assert_eq!(s.cell(5, 0), None);
}

#[test]
fn erasing_the_lead_of_a_pair_erases_its_continuation() {
    let mut s = screen();
    s.put_wide(4, 0, '中', FG, 0, 0, 100);
    s.erase_cells(0, 4, 5, Blank::NONE);
    assert_eq!(s.cell(4, 0), None);
    assert_eq!(s.cell(5, 0), None);
}

/// A range erase can clip a pair at either end while fully containing others in
/// between. Every partial pair has to lose its half outside the range too.
#[test]
fn a_range_erase_takes_the_halves_that_hang_off_both_ends() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put_wide(2, 0, '文', FG, 0, 0, 100);
    s.put_wide(6, 0, '字', FG, 0, 0, 100);

    // Starts on the continuation of the first pair, ends on the lead of the last.
    s.erase_cells(0, 1, 7, Blank::NONE);

    for col in 0..8 {
        assert_eq!(s.cell(col, 0), None, "column {col} survived the erase");
    }
}

#[test]
fn erasing_a_single_column_that_is_a_whole_pairs_lead_is_not_a_double_break() {
    let mut s = screen();
    s.put_wide(4, 0, '中', FG, 0, 0, 100);
    s.put(6, 0, 'z', FG, 0, 0, 100);
    s.erase_cells(0, 4, 5, Blank::NONE);
    assert_eq!(
        s.cell(6, 0).unwrap().ch,
        'z',
        "an innocent neighbour was hit"
    );
}

/// One line per column: the glyph, plus `W` for a lead and `T` for a continuation.
fn dump(s: &Screen, row: u16, label: &str) {
    let mut out = String::new();
    for col in 0..s.cols {
        match s.cell(col, row) {
            None => out.push_str("[  ]"),
            Some(c) => {
                let kind = if c.flags & flags::WIDE != 0 {
                    'W'
                } else if c.flags & flags::WIDE_TRAIL != 0 {
                    'T'
                } else {
                    ' '
                };
                out.push_str(&format!("[{}{}]", c.ch, kind));
            }
        }
    }
    println!("{label}: {out}");
}

/// A shift splits the pair straddling the insertion column: the lead stays put and
/// the continuation slides right. Insert mode (`CSI 4 h`) reaches this on every
/// character printed onto a continuation column, so it is not a rare path.
#[test]
fn inserting_on_the_continuation_of_a_pair_retires_the_whole_pair() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(2, 0, 'a', FG, 0, 0, 100);
    dump(&s, 0, "insert mid-pair  before");

    s.insert_cells(0, 1, 1, Blank::NONE);
    dump(&s, 0, "insert mid-pair  after ");

    assert_eq!(s.cell(0, 0), None, "the lead lost its continuation");
    assert_eq!(s.cell(1, 0), None, "the opened column is blank");
    assert_eq!(
        s.cell(2, 0),
        None,
        "the continuation must not ride the shift away from its lead"
    );
    assert_eq!(
        s.cell(3, 0).unwrap().ch,
        'a',
        "the tail still moved one column"
    );
}

/// The other half of the split: the pair whose continuation is pushed off the right
/// edge. `put_wide` refuses to place a lead in the last column, so a shift must not
/// manufacture one either.
#[test]
fn inserting_retires_a_lead_whose_continuation_is_pushed_off_the_edge() {
    let mut s = Screen::new(6, 3, FG);
    for (col, ch) in "abcd".chars().enumerate() {
        s.put(col as u16, 0, ch, FG, 0, 0, 100);
    }
    s.put_wide(4, 0, '中', FG, 0, 0, 100);
    dump(&s, 0, "insert at edge   before");

    s.insert_cells(0, 0, 1, Blank::NONE);
    dump(&s, 0, "insert at edge   after ");

    assert_eq!(s.cell(0, 0), None, "the opened column is blank");
    assert_eq!(
        s.cell(4, 0).unwrap().ch,
        'd',
        "the narrow tail still shifted"
    );
    assert_eq!(
        s.cell(5, 0),
        None,
        "a lead in the last column has no room for its continuation"
    );
}

/// Retiring the edge pair leaves the last column blank, and a row whose last column is
/// blank reads unwrapped — **including here, where the blank is a hole a wide character
/// was retired from rather than a tail the row shifted away from.**
///
/// This test asserted the opposite until R2x-02, on the argument that "the logical line
/// does still run onto the next row; the blank is a hole where a wide character was, not
/// the end of the line". The argument is coherent and it is the one both witnesses reject:
/// their wrap flag rides on the last cell — `WRAPLINE` in rio, the `wrapped` attribute in
/// wezterm — so any shift that replaces that cell takes the flag with it, and the sweep
/// convicts us where we alone keep it. Deriving the flag from the last column (see
/// `Screen::shift_wrap`) closes R2x-02 and R2x-06 together, and it cannot make an exception
/// for the retired pair without reinstating the hand-maintenance that was the defect.
///
/// What it costs is one rewrap seam where a wide character was pushed off the right edge,
/// which is what rio and wezterm also produce. The rest of the case — the retirement
/// itself — is unchanged and still asserted.
#[test]
fn retiring_the_edge_pair_ends_the_logical_line_as_both_witnesses_do() {
    let mut s = Screen::new(6, 3, FG);
    for (col, ch) in "abcd".chars().enumerate() {
        s.put(col as u16, 0, ch, FG, 0, 0, 100);
    }
    s.put_wide(4, 0, '中', FG, 0, 0, 100);
    s.set_wrapped(0, true);
    assert!(
        s.is_wrapped(0),
        "the fixture must start wrapped, or the shift witnesses nothing"
    );

    s.insert_cells(0, 0, 1, Blank::NONE);

    assert_eq!(
        s.cell(5, 0),
        None,
        "the retired lead left the last column blank"
    );
    assert!(
        !s.is_wrapped(0),
        "R2x-02: a shift that leaves the last column blank ends the line here too"
    );
}

/// The guard on the insertion-point break: a pair whose *lead* sits at the insertion
/// column moves as a unit and must survive untouched. `n` is 2 when insert mode opens
/// both columns of a wide character.
#[test]
fn inserting_at_the_lead_of_a_pair_shifts_it_intact() {
    for n in 1..=2u16 {
        let mut s = screen();
        s.put_wide(2, 0, '中', FG, 0, 0, 100);
        s.insert_cells(0, 2, n, Blank::NONE);
        dump(&s, 0, "insert at lead   after ");

        let lead = s.cell(2 + n, 0).expect("the pair moved as a unit");
        assert_eq!(lead.ch, '中', "n = {n}");
        assert_ne!(
            lead.flags & flags::WIDE,
            0,
            "the lead lost its flag, n = {n}"
        );
        assert_ne!(
            s.cell(3 + n, 0).expect("continuation").flags & flags::WIDE_TRAIL,
            0,
            "the pair was broken though nothing split it, n = {n}"
        );
    }
}

/// `DCH` shifts left, and splits pairs at both of its own boundaries.
#[test]
fn deleting_from_the_continuation_of_a_pair_retires_its_lead() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(2, 0, 'a', FG, 0, 0, 100);
    dump(&s, 0, "delete trail     before");

    s.delete_cells(0, 1, 1, Blank::NONE);
    dump(&s, 0, "delete trail     after ");

    assert_eq!(s.cell(0, 0), None, "the lead lost its continuation");
    assert_eq!(s.cell(1, 0).unwrap().ch, 'a');
}

/// The forbidden state from the other direction: deleting the lead shifts a bare
/// continuation into column 0, where it continues nothing.
#[test]
fn deleting_the_lead_of_a_pair_retires_its_continuation() {
    let mut s = screen();
    s.put_wide(0, 0, '中', FG, 0, 0, 100);
    s.put(2, 0, 'a', FG, 0, 0, 100);
    dump(&s, 0, "delete lead      before");

    s.delete_cells(0, 0, 1, Blank::NONE);
    dump(&s, 0, "delete lead      after ");

    assert_eq!(
        s.cell(0, 0),
        None,
        "a continuation in column 0 continues nothing"
    );
    assert_eq!(s.cell(1, 0).unwrap().ch, 'a');
}

/// `n` clamps to the rest of the row, so the boundary the shift reads sits at `cols`.
/// Reading it as a cell would run off the end of the last row.
#[test]
fn deleting_to_the_end_of_the_row_does_not_index_past_it() {
    let mut s = screen();
    s.put_wide(8, 0, '中', FG, 0, 0, 100);
    s.delete_cells(0, 8, 4, Blank::NONE);
    assert_eq!(s.cell(8, 0), None);
    assert_eq!(s.cell(9, 0), None);

    let mut s = screen();
    s.put_wide(8, 2, '中', FG, 0, 0, 100);
    s.delete_cells(2, 9, 1, Blank::NONE);
    assert_eq!(s.cell(8, 2), None, "the lead lost its continuation");
}
