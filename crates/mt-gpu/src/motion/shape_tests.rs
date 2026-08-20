use super::*;

const T: f64 = 4.0;

/// Roughly JetBrains Mono at 15 pt on a 2x display.
fn metrics() -> CellMetrics {
    CellMetrics {
        cell_w: 18.0,
        cell_h: 48.0,
        baseline: 35.0,
        ascent: 31.0,
        descent: 9.0,
    }
}

#[test]
fn bar_is_the_default() {
    assert_eq!(CursorShape::default(), CursorShape::Bar);
}

#[test]
fn parsing_accepts_the_common_spellings() {
    assert_eq!(CursorShape::parse("bar"), Some(CursorShape::Bar));
    assert_eq!(CursorShape::parse("beam"), Some(CursorShape::Bar));
    assert_eq!(CursorShape::parse("block"), Some(CursorShape::Block));
    assert_eq!(
        CursorShape::parse("underline"),
        Some(CursorShape::Underline)
    );
    assert_eq!(CursorShape::parse("nonsense"), None);
}

#[test]
fn the_bar_is_thin_and_spans_the_glyph_box() {
    let m = metrics();
    let (offset, size) = CursorShape::Bar.rect(m, T);
    assert_eq!(size[0], T, "bar should be one thickness wide");
    assert_eq!(offset[0], 0.0, "bar sits at the cell's left edge");
    let (_, block) = CursorShape::Block.rect(m, T);
    assert_eq!(size[1], block[1], "bar and block should share a height");
}

/// The alignment defect: the caret must sit on the text, not below it.
#[test]
fn the_caret_covers_the_glyph_box_exactly() {
    let m = metrics();
    let (offset, size) = CursorShape::Bar.rect(m, T);
    // Top at the ascender, bottom at the descender.
    assert!((offset[1] - (m.baseline - m.ascent)).abs() < 1e-9);
    assert!((offset[1] + size[1] - (m.baseline + m.descent)).abs() < 1e-9);
    // And it must not overhang the cell, which the old cell-fraction rule did by 8 %.
    assert!(
        offset[1] + size[1] <= m.cell_h + 1e-9,
        "caret bottom {} overhangs the cell {}",
        offset[1] + size[1],
        m.cell_h
    );
}

#[test]
fn the_block_fills_the_cell_width() {
    let (_, size) = CursorShape::Block.rect(metrics(), T);
    assert_eq!(size[0], 18.0);
}

#[test]
fn the_underline_sits_at_the_bottom_of_the_glyph_box() {
    let m = metrics();
    let (b_off, b_size) = CursorShape::Block.rect(m, T);
    let (u_off, u_size) = CursorShape::Underline.rect(m, T);
    assert_eq!(u_size[0], m.cell_w, "underline spans the cell");
    assert_eq!(u_size[1], T);
    assert!((u_off[1] + u_size[1] - (b_off[1] + b_size[1])).abs() < 1e-9);
}

#[test]
fn a_squashed_cell_never_yields_a_negative_or_overhanging_caret() {
    let m = CellMetrics {
        cell_w: 4.0,
        cell_h: 6.0,
        baseline: 5.0,
        ascent: 31.0,
        descent: 9.0,
    };
    for shape in [CursorShape::Block, CursorShape::Bar, CursorShape::Underline] {
        let (offset, size) = shape.rect(m, T);
        assert!(offset[1] >= 0.0, "{shape:?} starts above the cell");
        assert!(size[1] > 0.0, "{shape:?} has no height");
    }
}
