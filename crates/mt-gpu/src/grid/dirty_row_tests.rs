#![cfg(test)]

use super::*;
use mt_atlas::FontSet;
use mt_core::{Screen, StaticGrid};

fn atlas() -> Atlas {
    Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
}

const FG: u32 = rgba8(0xff, 0xff, 0xff, 0xff);

#[test]
fn rebuilding_one_row_leaves_the_others_untouched() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut screen = Screen::new(l.cols, l.rows, FG);
    screen.write_row(0, "aaaa", 100);
    screen.write_row(1, "bbbb", 100);

    let mut cells = Vec::new();
    build_instances(&mut a, &l, &screen, &mut cells);
    let row1_before: Vec<CellInstance> =
        cells[usize::from(l.cols)..usize::from(l.cols) * 2].to_vec();

    screen.write_row(0, "cccc", 200);
    build_instance_rows(&mut a, &l, &screen, &[0], &mut cells);

    let row1_after = &cells[usize::from(l.cols)..usize::from(l.cols) * 2];
    assert_eq!(row1_before, row1_after, "an untouched row was rewritten");
    assert_eq!(cells[0].birth_ms, 200, "the dirty row was not rebuilt");
}

#[test]
fn a_rebuilt_row_clears_cells_that_became_blank() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut screen = Screen::new(l.cols, l.rows, FG);
    screen.write_row(0, "abcdef", 100);

    let mut cells = Vec::new();
    build_instances(&mut a, &l, &screen, &mut cells);
    assert_ne!(cells[5].glyph, BLANK_INDEX);

    screen.write_row(0, "ab", 200);
    build_instance_rows(&mut a, &l, &screen, &[0], &mut cells);
    assert_eq!(
        cells[5].glyph, BLANK_INDEX,
        "a cell that became blank kept its old glyph"
    );
}

#[test]
fn a_row_beyond_the_grid_is_ignored() {
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let owned = vec!["x".to_string()];
    let src = StaticGrid::new(&owned, l.cols, l.rows, FG);
    let mut cells = Vec::new();
    build_instances(&mut a, &l, &src, &mut cells);
    // Must not panic or write out of bounds.
    build_instance_rows(&mut a, &l, &src, &[u16::MAX, l.rows, 0], &mut cells);
    assert_eq!(cells.len(), l.cell_count());
}

#[test]
fn a_full_rebuild_and_a_row_rebuild_agree() {
    // The incremental path must produce exactly what the full path would.
    let mut a = atlas();
    let l = GridLayout::new(&a, 1200.0, 600.0);
    let mut screen = Screen::new(l.cols, l.rows, FG);
    for row in 0..6u16 {
        screen.write_row(row, &format!("row {row} content"), 100);
    }
    let mut incremental = Vec::new();
    build_instances(&mut a, &l, &screen, &mut incremental);

    screen.write_row(2, "row 2 CHANGED", 500);
    screen.write_row(4, "row 4 CHANGED", 500);
    build_instance_rows(&mut a, &l, &screen, &[2, 4], &mut incremental);

    let mut full = Vec::new();
    build_instances(&mut a, &l, &screen, &mut full);

    assert_eq!(
        incremental, full,
        "incremental rebuild diverged from a full one"
    );
}
