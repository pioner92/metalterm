#![cfg(test)]

use super::*;
use mt_atlas::FontSet;
use mt_core::Term;

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
}

fn build(bytes: &[u8]) -> (Vec<CellInstance>, UnderlineColours, GridLayout) {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut term = Term::new(l.cols, l.rows);
    term.advance(bytes, 100);
    let mut buckets = Vec::new();
    write_column_buckets(&l, &mut buckets);
    let mut cells = Vec::new();
    let mut ul = UnderlineColours::new();
    build_instances_with_buckets(&mut a, &l, &term, &buckets, &[], &mut cells, &mut ul);
    (cells, ul, l)
}

/// The instance stayed 20 bytes, which is the whole reason the colour went beside it.
#[test]
fn the_instance_did_not_grow_for_the_colour() {
    assert_eq!(
        size_of::<CellInstance>(),
        20,
        "an SGR 58 colour in `CellInstance` would be 4 bytes on every cell of every frame"
    );
}

/// Underlined text with no colour allocates no array at all — the frame-side twin of
/// `a_screen_with_no_underline_colour_pays_nothing`.
#[test]
fn a_frame_with_no_underline_colour_allocates_nothing() {
    let (cells, ul, _) = build(b"\x1b[4mhello");
    assert!(
        cells[0].flags & flags::UNDERLINE != 0,
        "the fixture must underline"
    );
    assert!(
        ul.is_empty(),
        "an underline with no SGR 58 allocated a colour array"
    );
}

/// And a coloured one fills exactly the cells that have a colour, leaving the rest at the
/// sentinel the shader tests against.
#[test]
fn a_coloured_underline_reaches_the_instance_buffer() {
    let (_, ul, l) = build(b"\x1b[4;58;2;255;0;0mab\x1b[59mcd");
    assert!(!ul.is_empty(), "the colour never reached the frame");
    assert_eq!(
        ul.len(),
        l.cell_count(),
        "the array is indexed like the instances"
    );
    assert_eq!(ul[0], 0xff00_00ff);
    assert_eq!(ul[1], 0xff00_00ff);
    assert_eq!(ul[2], 0, "SGR 59 must leave the sentinel, not a colour");
    assert_eq!(ul[3], 0);
    assert_eq!(ul[usize::from(l.cols)], 0, "a row nothing was written to");
}

/// A row rebuilt after its colour went away must lose it. Without the blanking in
/// `build_instance_rows_with_buckets` the cell keeps the old colour and the shader keeps
/// drawing it, because the flag that gates the read is per **frame**, not per cell.
#[test]
fn a_rebuilt_row_drops_a_colour_that_is_gone() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut term = Term::new(l.cols, l.rows);
    term.advance(b"\x1b[4;58;2;255;0;0mab", 100);
    let mut buckets = Vec::new();
    write_column_buckets(&l, &mut buckets);
    let mut cells = Vec::new();
    let mut ul = UnderlineColours::new();
    build_instances_with_buckets(&mut a, &l, &term, &buckets, &[], &mut cells, &mut ul);
    assert_eq!(ul[0], 0xff00_00ff);

    // Same row, rewritten without the colour.
    term.advance(b"\x1b[59m\x1b[1;1Hxy", 200);
    build_instance_rows_with_buckets(&mut a, &l, &term, &[0], &buckets, &[], &mut cells, &mut ul);
    assert_eq!(
        ul[0], 0,
        "the rebuilt row kept a colour the model no longer has"
    );
    assert_eq!(ul[1], 0);
}
