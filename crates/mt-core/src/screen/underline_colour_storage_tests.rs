use super::*;

const FG: u32 = 0xefec_e7ff;
const RED: u32 = 0xff00_00ff;

fn screen() -> Screen {
    Screen::new(20, 4, FG)
}

/// Fact one, and the row's headline number: **a screen that never met an `SGR 58`
/// allocates nothing at all.**
#[test]
fn a_screen_with_no_underline_colour_pays_nothing() {
    let mut s = screen();
    for (col, ch) in "hello world".chars().enumerate() {
        s.put(col as u16, 0, ch, FG, 0, flags::UNDERLINE, 100);
    }
    // Underlined text and no colour is the case that matters: the array must not be
    // allocated by the *underline*, only by a colour.
    assert_eq!(
        s.ul_colour_storage_bytes(),
        0,
        "no SGR 58, no per-cell array"
    );
    // And the setter's own early return, which is what keeps the print path free.
    s.set_ul_colour(0, 0, NO_UL_COLOUR);
    assert_eq!(
        s.ul_colour_storage_bytes(),
        0,
        "clearing a colour must not allocate"
    );
}

/// Fact two: the first colour allocates the grid, and that is what it costs — four
/// bytes a cell, once, for the whole screen.
#[test]
fn the_first_underline_colour_costs_the_grid_and_no_more() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
    s.set_ul_colour(0, 0, RED);
    assert_eq!(s.ul_colour_storage_bytes(), 20 * 4 * size_of::<u32>());
    s.put(1, 0, 'f', FG, 0, flags::UNDERLINE, 100);
    s.set_ul_colour(1, 0, 0x00ff_00ff);
    assert_eq!(
        s.ul_colour_storage_bytes(),
        20 * 4 * size_of::<u32>(),
        "a second colour is a second store, not a second array"
    );
}

/// Fact three: a history line **without** a colour packs `None`, so a session that
/// coloured one line does not spend four bytes a cell on the ten thousand after it.
#[test]
fn a_history_line_without_an_underline_colour_packs_none() {
    let mut s = Screen::new(4, 2, FG);
    s.put(0, 0, 'x', FG, 0, flags::UNDERLINE, 100);
    s.set_ul_colour(0, 0, RED);
    s.put(0, 1, 'y', FG, 0, flags::UNDERLINE, 100);
    // Two feeds: row 0 with the colour goes to history first, then row 1 without it.
    s.scroll_up(0, 1, 1, Blank::NONE);
    s.scroll_up(0, 1, 1, Blank::NONE);
    let coloured = s.history.front().expect("the coloured line");
    assert!(
        coloured.ul_colours_slice().is_some(),
        "the line that had a colour must carry it into history"
    );
    assert_eq!(coloured.ul_colour(0), RED);
    let plain = s.history.get(1).expect("the plain line");
    assert!(
        plain.ul_colours_slice().is_none(),
        "a line with no colour must pack None, not an array of zeroes"
    );
    assert_eq!(plain.ul_colour(0), NO_UL_COLOUR);
}

/// Fact four: the colour travels in the calls the other three side arrays travel in,
/// and is dropped by the same one that drops them. A cell whose character is replaced
/// keeping its colour is the hyperlink bug one axis over.
#[test]
fn a_rewritten_cell_loses_its_underline_colour() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
    s.set_ul_colour(0, 0, RED);
    assert_eq!(s.ul_colour_at(0, 0), RED);
    s.put(0, 0, 'f', FG, 0, flags::UNDERLINE, 100);
    assert_eq!(
        s.ul_colour_at(0, 0),
        NO_UL_COLOUR,
        "the write must clear the colour"
    );

    // And an erase, through the same `clear_side` call.
    s.set_ul_colour(0, 0, RED);
    s.erase_cells(0, 0, 1, Blank::NONE);
    assert_eq!(
        s.ul_colour_at(0, 0),
        NO_UL_COLOUR,
        "the erase must clear the colour"
    );
}

/// Fact five: a sideways shift carries it, which is `side_copy_within`'s contract and
/// the reason the colour is not moved by a helper of its own.
#[test]
fn inserting_cells_carries_the_colour_with_them() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
    s.set_ul_colour(0, 0, RED);
    s.insert_cells(0, 0, 2, Blank::NONE);
    assert_eq!(s.ul_colour_at(2, 0), RED, "the colour moved with its cell");
    assert_eq!(
        s.ul_colour_at(0, 0),
        NO_UL_COLOUR,
        "the opened columns are blank"
    );
}
