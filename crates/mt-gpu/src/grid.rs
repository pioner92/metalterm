//! The CPU-side grid buffers: cell instances, per-row info, and the uniforms that tie
//! them to the shader.
//!
//! Layout rationale is in spec §4. The short version: the instance carries no geometry,
//! so a row can scroll or fold by rewriting 16 bytes instead of a megabyte.

use mt_atlas::{Atlas, BLANK_INDEX};
use mt_core::GridSource;

/// One cell. **20 bytes** — see the note in `tests::layout_is_what_the_shader_expects`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellInstance {
    /// Bits 0..24 glyph-table index, bits 24..32 atlas slice.
    pub glyph: u32,
    /// RGBA8, sRGB.
    pub fg: u32,
    /// RGBA8, sRGB. Alpha 0 means "no background quad".
    pub bg: u32,
    /// Milliseconds since the renderer epoch. Drives morph and line-in at S3.
    pub birth_ms: u32,
    pub flags: u16,
    /// Pre-reflow column; `NO_PREV_COL` when the cell did not move.
    pub prev_col: u16,
}

pub const NO_PREV_COL: u16 = 0xFFFF;

impl Default for CellInstance {
    fn default() -> Self {
        Self::blank()
    }
}

impl CellInstance {
    pub const fn blank() -> Self {
        Self {
            glyph: BLANK_INDEX,
            fg: 0,
            bg: 0,
            birth_ms: 0,
            flags: 0,
            prev_col: NO_PREV_COL,
        }
    }
}

pub mod flags {
    pub const MORPH: u16 = 1 << 0;
    pub const MORPH_SHORT: u16 = 1 << 1;
    pub const FLASH: u16 = 1 << 2;
    pub const BOLD: u16 = 1 << 3;
    pub const ITALIC: u16 = 1 << 4;
    pub const UNDERLINE: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    pub const WIDE: u16 = 1 << 7;
    pub const CURSOR_CELL: u16 = 1 << 8;
}

/// Per-row vertical state. 16 bytes, one per visible row plus margin.
///
/// This is the buffer that makes fold expressible without touching the instance buffer:
/// collapsing a block moves every row below it, and that is 16 bytes per row per frame
/// rather than 20 bytes per *cell*.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowInfo {
    /// Row top in device pixels.
    pub y: f32,
    /// Pre-reflow / pre-fold y, for the 420 ms lerp at S9.
    pub prev_y: f32,
    /// Absolute block index. A full `u32`, so the depth pass cannot invert after 256
    /// commands the way an 8-bit field would (spec §9.5).
    pub block: u32,
    /// Bits 0..8 row flags, bits 8..16 fold alpha, rest reserved.
    pub packed: u32,
}

impl Default for RowInfo {
    fn default() -> Self {
        Self {
            y: 0.0,
            prev_y: 0.0,
            block: 0,
            packed: 0,
        }
    }
}

/// Mirrors `Uniforms` in `cell.metal`. Device pixels throughout.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Uniforms {
    pub viewport: [f32; 2],
    pub pad_x: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub baseline: f32,
    pub gamma_boost: f32,
    pub cols: u32,
}

/// Default coverage correction for light-on-dark text (RENDERER §5.4).
pub const GAMMA_BOOST: f32 = 1.0 / 1.4;

/// Grid padding in points (DESIGN_TOKENS §2). 34 left leaves room for the 2 pt block
/// gutter at x = 14; 26 right is the scrollbar and meta column.
pub const PAD_X_POINTS: f64 = 34.0;
pub const PAD_RIGHT_POINTS: f64 = 26.0;
pub const PAD_Y_POINTS: f64 = 16.0;

/// Geometry of the grid for one drawable size and font.
#[derive(Debug, Clone, Copy)]
pub struct GridLayout {
    pub cols: u16,
    pub rows: u16,
    pub scale: f64,
    /// Device pixels.
    pub cell_w: f64,
    pub cell_h: f64,
    pub pad_x: f64,
    pub pad_y: f64,
    pub baseline: f64,
    pub viewport: [f64; 2],
}

impl GridLayout {
    /// Computes columns and rows for a drawable size (RENDERER §9.1).
    pub fn new(atlas: &Atlas, width_px: f64, height_px: f64) -> Self {
        let font = atlas.font();
        let scale = font.scale();
        let cell_w = font.cell_width() * scale;
        let cell_h = font.cell_height() * scale;
        let pad_x = PAD_X_POINTS * scale;
        let pad_y = PAD_Y_POINTS * scale;
        let pad_right = PAD_RIGHT_POINTS * scale;

        let usable_w = (width_px - pad_x - pad_right).max(0.0);
        let usable_h = (height_px - 2.0 * pad_y).max(0.0);

        Self {
            cols: (usable_w / cell_w).floor().max(1.0) as u16,
            rows: (usable_h / cell_h).floor().max(1.0) as u16,
            scale,
            cell_w,
            cell_h,
            pad_x,
            pad_y,
            baseline: font.baseline() * scale,
            viewport: [width_px, height_px],
        }
    }

    pub fn cell_count(&self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
    }

    /// Unsnapped left edge of a column, device pixels.
    pub fn column_x(&self, col: u16) -> f64 {
        self.pad_x + f64::from(col) * self.cell_w
    }

    /// Top of a row, device pixels, snapped to a whole pixel so glyph baselines stay on
    /// the pixel grid.
    pub fn row_y(&self, row: u16) -> f64 {
        (self.pad_y + f64::from(row) * self.cell_h).round()
    }

    pub fn uniforms(&self) -> Uniforms {
        Uniforms {
            viewport: [self.viewport[0] as f32, self.viewport[1] as f32],
            pad_x: self.pad_x as f32,
            cell_w: self.cell_w as f32,
            cell_h: self.cell_h as f32,
            baseline: self.baseline as f32,
            gamma_boost: GAMMA_BOOST,
            cols: u32::from(self.cols),
        }
    }

    pub fn row_infos(&self) -> Vec<RowInfo> {
        (0..self.rows)
            .map(|row| {
                let y = self.row_y(row) as f32;
                RowInfo {
                    y,
                    prev_y: y,
                    block: 0,
                    packed: 0,
                }
            })
            .collect()
    }
}

/// Packs an sRGB colour into the instance format.
pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32)
}

/// Fills `out` with one instance per cell, reading from a [`GridSource`].
///
/// Blank cells still emit an instance — layout option (a) from RENDERER §3, which keeps
/// every row's offset fixed at the cost of degenerate quads the rasterizer discards for
/// free.
///
/// The source is the seam: S4 swaps `StaticGrid` for the real `Term` without touching
/// this function.
pub fn build_instances(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    out: &mut Vec<CellInstance>,
) {
    out.clear();
    out.resize(layout.cell_count(), CellInstance::blank());

    // Each column's subpixel bucket depends only on the layout, so resolve it once per
    // column rather than once per cell.
    let buckets: Vec<u8> = (0..layout.cols)
        .map(|col| Atlas::split_pen(layout.column_x(col)).1)
        .collect();

    for row in 0..layout.rows {
        for col in 0..layout.cols {
            let Some(cell) = source.cell(col, row) else {
                continue;
            };
            let glyph = atlas.index_for(cell.ch, buckets[usize::from(col)]);
            if glyph == BLANK_INDEX && cell.bg == 0 {
                continue;
            }
            out[usize::from(row) * usize::from(layout.cols) + usize::from(col)] = CellInstance {
                glyph,
                fg: cell.fg,
                bg: cell.bg,
                birth_ms: cell.birth_ms,
                flags: cell.flags,
                prev_col: NO_PREV_COL,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_atlas::Font;
    use mt_core::StaticGrid;

    fn source(lines: &[&str], cols: u16, rows: u16, fg: u32) -> StaticGrid {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        StaticGrid::new(&owned, cols, rows, fg)
    }

    fn atlas() -> Atlas {
        Atlas::new(Font::new(15.0, 2.0).expect("no usable monospace font"))
    }

    #[test]
    fn layout_is_what_the_shader_expects() {
        // 4 u32 + 2 u16 = 20, not the 24 the first draft of the spec claimed. The
        // shader's struct must match byte for byte or every field after `glyph` is
        // read from the wrong offset.
        assert_eq!(size_of::<CellInstance>(), 20);
        assert_eq!(align_of::<CellInstance>(), 4);
        assert_eq!(size_of::<RowInfo>(), 16);
        assert_eq!(size_of::<mt_atlas::GlyphEntry>(), 32);
        assert_eq!(size_of::<Uniforms>(), 32);
    }

    #[test]
    fn a_blank_instance_points_at_the_blank_glyph() {
        assert_eq!(CellInstance::blank().glyph, BLANK_INDEX);
        assert_eq!(CellInstance::blank().bg & 0xFF, 0, "no background quad");
    }

    #[test]
    fn grid_dimensions_account_for_padding() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        assert!(l.cols > 0 && l.rows > 0);

        // Every column must fit inside the usable width.
        let right_edge = l.column_x(l.cols - 1) + l.cell_w;
        let limit = 2480.0 - PAD_RIGHT_POINTS * l.scale;
        assert!(
            right_edge <= limit + 1e-6,
            "last column ends at {right_edge}, past {limit}"
        );
        // And one more column would not.
        assert!(l.column_x(l.cols) + l.cell_w > limit);
    }

    #[test]
    fn a_tiny_drawable_still_yields_a_usable_grid() {
        let a = atlas();
        let l = GridLayout::new(&a, 10.0, 10.0);
        assert!(l.cols >= 1 && l.rows >= 1, "grid collapsed to zero");
    }

    #[test]
    fn row_tops_are_pixel_snapped_and_evenly_spaced() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        for row in 0..l.rows {
            let y = l.row_y(row);
            assert_eq!(y, y.round(), "row {row} top {y} is not pixel-snapped");
        }
        // Snapping must not accumulate drift.
        let first = l.row_y(0);
        let last = l.row_y(l.rows - 1);
        let ideal = f64::from(l.rows - 1) * l.cell_h;
        assert!(
            (last - first - ideal).abs() <= 1.0,
            "row spacing drifted by {}",
            last - first - ideal
        );
    }

    #[test]
    fn columns_advance_by_a_fractional_cell_width() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        let step = l.column_x(1) - l.column_x(0);
        assert!((step - l.cell_w).abs() < 1e-9);
        // Over a long line the fractional advance must not be rounded away.
        let far = l.column_x(100) - l.column_x(0);
        assert!((far - 100.0 * l.cell_w).abs() < 1e-6, "column advance drifted");
    }

    #[test]
    fn building_instances_fills_exactly_one_per_cell() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut out = Vec::new();
        let src = source(&["hello"], l.cols, l.rows, rgba8(0xef, 0xec, 0xe7, 0xff));
        build_instances(&mut a, &l, &src, &mut out);
        assert_eq!(out.len(), l.cell_count());
    }

    #[test]
    fn text_lands_in_the_right_cells_and_spaces_stay_blank() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut out = Vec::new();
        let fg = rgba8(0xef, 0xec, 0xe7, 0xff);
        let src = source(&["a b"], l.cols, l.rows, fg);
        build_instances(&mut a, &l, &src, &mut out);

        assert_ne!(out[0].glyph, BLANK_INDEX, "'a' should have a glyph");
        assert_eq!(out[1].glyph, BLANK_INDEX, "space should be blank");
        assert_ne!(out[2].glyph, BLANK_INDEX, "'b' should have a glyph");
        assert_eq!(out[3].glyph, BLANK_INDEX, "past the end of the line");
        assert_eq!(out[0].fg, fg);
    }

    #[test]
    fn overlong_lines_and_extra_rows_are_clipped_not_wrapped() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 400.0, 200.0);
        let long = "M".repeat(usize::from(l.cols) + 50);
        let extra = vec![long.as_str(); usize::from(l.rows) + 10];
        let mut out = Vec::new();
        // The source is deliberately told it is larger than the layout, so the builder
        // has to clip rather than trust it.
        let src = source(&extra, l.cols + 50, l.rows + 10, rgba8(255, 255, 255, 255));
        build_instances(&mut a, &l, &src, &mut out);
        assert_eq!(out.len(), l.cell_count(), "wrote outside the grid");
    }

    #[test]
    fn every_column_picks_a_valid_subpixel_bucket() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        for col in 0..l.cols {
            let (pen, bucket) = Atlas::split_pen(l.column_x(col));
            assert!(bucket < 3, "column {col} chose bucket {bucket}");
            assert_eq!(pen, pen.floor());
        }
    }

    #[test]
    fn row_infos_match_the_layout() {
        let a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let rows = l.row_infos();
        assert_eq!(rows.len(), usize::from(l.rows));
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(f64::from(r.y), l.row_y(i as u16));
            assert_eq!(r.y, r.prev_y, "prev_y should start equal to y");
        }
    }
}
