//! The glyph atlas: a coverage texture plus the table the vertex shader indexes.
//!
//! The atlas stores **coverage**, not colour. Colour is per-instance (RENDERER §2).
//! This crate owns the CPU side — packing, rasterization, and the table — and hands
//! `Upload`s to `mt-gpu`, which owns the texture.

use std::collections::HashMap;

use crate::font::Font;
use crate::packer::ShelfPacker;
use crate::raster::{Rasterizer, SUBPIXEL_BUCKETS};

/// 4096², R8. At 16 MB it holds tens of thousands of subpixel variants comfortably.
pub const ATLAS_SIZE: u32 = 4096;

/// Glyph table index reserved for a blank cell.
///
/// Its entry has zero size, so the vertex shader's existing degenerate-collapse path
/// handles blanks with no extra branch.
pub const BLANK_INDEX: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub glyph: u16,
    pub bucket: u8,
}

/// One row of the glyph table, indexed by `CellInstance.glyph`.
///
/// All geometry is in **device pixels**, relative to the pen origin: x at the cell's
/// snapped left edge, y on the baseline. Keeping this in pixels rather than points is
/// what makes the subpixel buckets exact.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlyphEntry {
    /// Quad top-left, device pixels from the pen origin. `y` is negative for ink above
    /// the baseline.
    pub offset: [f32; 2],
    /// Quad size in device pixels. Zero marks a blank.
    pub size: [f32; 2],
    /// Atlas top-left, normalized.
    pub uv: [f32; 2],
    /// Atlas size, normalized.
    pub uv_size: [f32; 2],
}

/// The morph alphabet (EFFECTS §1), in exactly this order.
///
/// The handoff calls this "36 glyphs" in three places and then gives a string of **39**.
/// Hardcoding 36 as `scrambleCount` would make `hash % count` silently unable to ever
/// select the last three (`F`, `X`, `Z`), so the count is derived from the string.
pub const SCRAMBLE_ALPHABET: &str = r"#%&@$*/\|<>[]{}?!=+~^0123456789ABCDEFXZ";

/// Clear texels between strip cells, so sampling a cell edge never reaches its
/// neighbour.
const STRIP_GUTTER: u32 = 2;

/// Where the contiguous scramble strip lives in the atlas, and how to index it.
///
/// The strip is packed as fixed-size cells in a single run so the shader can pick a
/// glyph by arithmetic instead of a lookup table — that is what makes glyph morph free
/// (RENDERER §2).
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrambleStrip {
    /// Normalized atlas coordinates of the first cell.
    pub origin: [f32; 2],
    /// Normalized size of one cell.
    pub cell_uv: [f32; 2],
    /// Normalized horizontal stride between cells. Larger than `cell_uv[0]` by the
    /// gutter, so linear sampling at a cell edge pulls clear texels rather than the
    /// neighbouring glyph.
    pub stride: f32,
    pub count: u32,
    /// Quad geometry for a strip cell, device pixels relative to the pen origin.
    pub quad_offset: [f32; 2],
    pub quad_size: [f32; 2],
}

/// A region of the atlas texture waiting to be blitted.
pub struct Upload {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub coverage: Vec<u8>,
}

pub struct Atlas {
    font: Font,
    rasterizer: Rasterizer,
    packer: ShelfPacker,
    map: HashMap<GlyphKey, u32>,
    entries: Vec<GlyphEntry>,
    pending: Vec<Upload>,
    rasterized: u32,
    /// Incremented when a glyph could not be packed. The HUD shows this and it should
    /// read 0 forever in a normal session.
    evictions: u32,
    scramble: ScrambleStrip,
}

impl Atlas {
    pub fn new(font: Font) -> Self {
        Self {
            font,
            rasterizer: Rasterizer::new(),
            packer: ShelfPacker::new(ATLAS_SIZE, ATLAS_SIZE),
            map: HashMap::new(),
            // Index 0 is the blank entry, and it is never packed.
            entries: vec![GlyphEntry::default()],
            pending: Vec::new(),
            rasterized: 0,
            evictions: 0,
            scramble: ScrambleStrip::default(),
        }
    }

    pub fn scramble(&self) -> ScrambleStrip {
        self.scramble
    }

    /// Packs the morph alphabet as a contiguous run of fixed-size cells.
    ///
    /// Fixed-size matters: the shader indexes by multiplying the stride, so the cells
    /// cannot be tightly fitted to each glyph the way ordinary atlas entries are. Each
    /// scramble glyph is drawn into a full cell box at the same pen offset it would have
    /// in the grid, so swapping a real glyph for a scramble one does not move the quad.
    pub fn build_scramble_strip(&mut self, cell_w_px: f64, cell_h_px: f64) -> ScrambleStrip {
        let chars: Vec<char> = SCRAMBLE_ALPHABET.chars().collect();
        let cw = cell_w_px.ceil().max(1.0) as u32;
        let ch = cell_h_px.ceil().max(1.0) as u32;
        let baseline = (self.font.baseline() * self.font.scale()).round();

        // A wide glyph like '%' fills its whole advance, so cells cannot simply abut:
        // linear sampling at the shared edge would pull in the neighbour. The gutter is
        // never sampled, so a bleed reads as transparent instead.
        let stride = cw + STRIP_GUTTER;
        let total_w = stride * chars.len() as u32;
        let Some(slot) = self.packer.insert(total_w, ch) else {
            self.evictions += 1;
            return ScrambleStrip::default();
        };

        // One buffer for the whole strip, so it goes up as a single blit.
        let mut coverage = vec![0u8; (total_w * ch) as usize];
        for (i, &c) in chars.iter().enumerate() {
            let Some(glyph) = self.font.glyph(c) else {
                continue;
            };
            let Some(raster) = self.rasterizer.rasterize(&self.font, glyph, 0) else {
                continue;
            };
            // Place the glyph where it would sit in a real cell: pen at x = 0, baseline
            // at y = baseline.
            let dx = raster.left;
            let dy = baseline as i32 + raster.top;
            for y in 0..raster.height as i32 {
                let ty = dy + y;
                if ty < 0 || ty >= ch as i32 {
                    continue;
                }
                for x in 0..raster.width as i32 {
                    let cell_left = i as i32 * stride as i32;
                    let tx = cell_left + dx + x;
                    // Clip to the cell's sampled region, never into the gutter.
                    if tx < cell_left || tx >= cell_left + cw as i32 {
                        continue;
                    }
                    let src = raster.coverage[(y as u32 * raster.width + x as u32) as usize];
                    let dst = &mut coverage[(ty as u32 * total_w + tx as u32) as usize];
                    *dst = (*dst).max(src);
                }
            }
        }

        self.pending.push(Upload {
            x: slot.x,
            y: slot.y,
            width: total_w,
            height: ch,
            coverage,
        });

        let size = ATLAS_SIZE as f32;
        let strip = ScrambleStrip {
            origin: [slot.x as f32 / size, slot.y as f32 / size],
            cell_uv: [cw as f32 / size, ch as f32 / size],
            stride: stride as f32 / size,
            count: chars.len() as u32,
            quad_offset: [0.0, -baseline as f32],
            quad_size: [cw as f32, ch as f32],
        };
        self.scramble = strip;
        strip
    }

    pub fn font(&self) -> &Font {
        &self.font
    }

    /// Splits a device-pixel x into the whole-pixel pen position and the subpixel
    /// bucket, by quantizing to thirds of a pixel.
    ///
    /// The vertex shader repeats this arithmetic to find the pen, so the two must agree
    /// exactly — hence quantize-then-split rather than rounding the fraction, which can
    /// hand back a bucket of 3.
    pub fn split_pen(x_px: f64) -> (f64, u8) {
        let thirds = (x_px * f64::from(SUBPIXEL_BUCKETS)).round();
        let pen = (thirds / f64::from(SUBPIXEL_BUCKETS)).floor();
        let bucket = (thirds - pen * f64::from(SUBPIXEL_BUCKETS)) as u8;
        debug_assert!(bucket < SUBPIXEL_BUCKETS, "bucket {bucket} out of range");
        (pen, bucket)
    }

    /// Returns the glyph-table index for a character at a subpixel bucket, rasterizing
    /// and packing it on first use.
    ///
    /// Characters with no glyph, and glyphs with no ink, resolve to `BLANK_INDEX`.
    pub fn index_for(&mut self, c: char, bucket: u8) -> u32 {
        let Some(glyph) = self.font.glyph(c) else {
            return BLANK_INDEX;
        };
        self.index_for_glyph(glyph, bucket)
    }

    pub fn index_for_glyph(&mut self, glyph: u16, bucket: u8) -> u32 {
        let key = GlyphKey {
            glyph,
            bucket: bucket % SUBPIXEL_BUCKETS,
        };
        if let Some(&index) = self.map.get(&key) {
            return index;
        }

        let Some(raster) = self.rasterizer.rasterize(&self.font, glyph, key.bucket) else {
            self.map.insert(key, BLANK_INDEX);
            return BLANK_INDEX;
        };
        if raster.is_blank() {
            self.map.insert(key, BLANK_INDEX);
            return BLANK_INDEX;
        }

        let Some(slot) = self.packer.insert(raster.width, raster.height) else {
            // A full atlas is not fatal: the glyph renders blank this session and the
            // counter makes it visible rather than mysterious.
            self.evictions += 1;
            self.map.insert(key, BLANK_INDEX);
            return BLANK_INDEX;
        };

        let size = f32::from(u16::try_from(ATLAS_SIZE).unwrap_or(u16::MAX));
        let entry = GlyphEntry {
            offset: [raster.left as f32, raster.top as f32],
            size: [raster.width as f32, raster.height as f32],
            uv: [slot.x as f32 / size, slot.y as f32 / size],
            uv_size: [raster.width as f32 / size, raster.height as f32 / size],
        };

        let index = self.entries.len() as u32;
        self.entries.push(entry);
        self.pending.push(Upload {
            x: slot.x,
            y: slot.y,
            width: raster.width,
            height: raster.height,
            coverage: raster.coverage,
        });
        self.map.insert(key, index);
        self.rasterized += 1;
        index
    }

    /// Which subpixel buckets a layout can actually produce.
    ///
    /// Depends on both the padding and the cell width, so it is measured rather than
    /// derived: at an integral cell width only bucket 0 is reachable, and warming the
    /// other two would rasterize and upload variants nothing ever indexes.
    pub fn reachable_buckets(pad_x_px: f64, cell_w_px: f64, cols: u16) -> Vec<u8> {
        let mut seen = [false; SUBPIXEL_BUCKETS as usize];
        for col in 0..cols.max(1) {
            let (_, bucket) = Self::split_pen(pad_x_px + f64::from(col) * cell_w_px);
            seen[usize::from(bucket)] = true;
        }
        (0..SUBPIXEL_BUCKETS)
            .filter(|&b| seen[usize::from(b)])
            .collect()
    }

    /// Pre-rasterizes characters across every subpixel bucket.
    ///
    /// Prefer [`Atlas::warm_buckets`] with [`Atlas::reachable_buckets`] when the layout
    /// is known: this variant rasterizes three times as much as most layouts can use.
    pub fn warm(&mut self, chars: impl IntoIterator<Item = char>) {
        let all: Vec<u8> = (0..SUBPIXEL_BUCKETS).collect();
        self.warm_buckets(chars, &all);
    }

    /// Pre-rasterizes characters across the given buckets.
    ///
    /// Worth doing for ASCII at startup: it turns a scatter of first-frame hitches into
    /// one predictable cost.
    pub fn warm_buckets(&mut self, chars: impl IntoIterator<Item = char>, buckets: &[u8]) {
        for c in chars {
            for &bucket in buckets {
                self.index_for(c, bucket);
            }
        }
    }

    /// Hands over the regions blitted since the last call.
    pub fn take_uploads(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.pending)
    }

    pub fn has_uploads(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn entries(&self) -> &[GlyphEntry] {
        &self.entries
    }

    pub fn occupancy(&self) -> f32 {
        self.packer.occupancy()
    }

    pub fn rasterized(&self) -> u32 {
        self.rasterized
    }

    pub fn evictions(&self) -> u32 {
        self.evictions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atlas() -> Atlas {
        Atlas::new(Font::new(15.0, 2.0).expect("no usable monospace font"))
    }

    #[test]
    fn index_zero_is_a_zero_sized_blank() {
        let a = atlas();
        assert_eq!(a.entries()[BLANK_INDEX as usize].size, [0.0, 0.0]);
    }

    #[test]
    fn a_glyph_is_rasterized_once_and_then_cached() {
        let mut a = atlas();
        let first = a.index_for('M', 0);
        assert_ne!(first, BLANK_INDEX);
        assert_eq!(a.rasterized(), 1);
        assert_eq!(a.index_for('M', 0), first, "second lookup must hit the cache");
        assert_eq!(a.rasterized(), 1, "second lookup rasterized again");
    }

    #[test]
    fn each_subpixel_bucket_gets_its_own_entry() {
        let mut a = atlas();
        let indices: Vec<u32> = (0..SUBPIXEL_BUCKETS).map(|b| a.index_for('M', b)).collect();
        let unique: std::collections::HashSet<_> = indices.iter().collect();
        assert_eq!(unique.len(), SUBPIXEL_BUCKETS as usize, "buckets share an entry");
    }

    #[test]
    fn buckets_wrap_rather_than_panicking() {
        let mut a = atlas();
        assert_eq!(a.index_for('M', 0), a.index_for('M', SUBPIXEL_BUCKETS));
    }

    #[test]
    fn a_space_resolves_to_blank() {
        let mut a = atlas();
        assert_eq!(a.index_for(' ', 0), BLANK_INDEX);
        assert_eq!(a.index_for('\u{E000}', 0), BLANK_INDEX, "unmapped codepoint");
    }

    #[test]
    fn uploads_are_produced_once_and_drained() {
        let mut a = atlas();
        a.index_for('M', 0);
        a.index_for('W', 0);
        let uploads = a.take_uploads();
        assert_eq!(uploads.len(), 2);
        for u in &uploads {
            assert_eq!(u.coverage.len(), (u.width * u.height) as usize);
            assert!(u.x + u.width <= ATLAS_SIZE && u.y + u.height <= ATLAS_SIZE);
        }
        assert!(a.take_uploads().is_empty(), "uploads were not drained");
    }

    #[test]
    fn uv_rectangles_stay_inside_the_atlas() {
        let mut a = atlas();
        a.warm(('!'..='~').collect::<Vec<_>>());
        for (i, e) in a.entries().iter().enumerate().skip(1) {
            assert!(e.uv[0] >= 0.0 && e.uv[1] >= 0.0, "entry {i} has negative uv");
            assert!(
                e.uv[0] + e.uv_size[0] <= 1.0 && e.uv[1] + e.uv_size[1] <= 1.0,
                "entry {i} uv runs past the atlas edge"
            );
        }
    }

    #[test]
    fn warming_printable_ascii_stays_well_inside_the_atlas() {
        let mut a = atlas();
        a.warm((' '..='~').collect::<Vec<_>>());
        assert_eq!(a.evictions(), 0, "ASCII should never fill a 4096² atlas");
        assert!(
            a.occupancy() < 0.05,
            "ASCII at three buckets used {:.1}% of the atlas",
            a.occupancy() * 100.0
        );
    }

    #[test]
    fn split_pen_agrees_with_the_shader_arithmetic() {
        // Whole pixels land on bucket 0 with no shift.
        assert_eq!(Atlas::split_pen(10.0), (10.0, 0));
        // A third and two thirds map to their buckets.
        assert_eq!(Atlas::split_pen(10.0 + 1.0 / 3.0), (10.0, 1));
        assert_eq!(Atlas::split_pen(10.0 + 2.0 / 3.0), (10.0, 2));
        // Just under the next pixel rounds up to it, bucket 0 — never bucket 3.
        assert_eq!(Atlas::split_pen(10.9), (11.0, 0));
    }

    #[test]
    fn split_pen_never_yields_an_out_of_range_bucket() {
        let mut x = 0.0f64;
        while x < 200.0 {
            let (pen, bucket) = Atlas::split_pen(x);
            assert!(bucket < SUBPIXEL_BUCKETS, "bucket {bucket} at x={x}");
            assert_eq!(pen, pen.floor(), "pen {pen} is not a whole pixel");
            assert!(
                (pen + f64::from(bucket) / 3.0 - x).abs() <= 1.0 / 6.0 + 1e-9,
                "quantization error too large at x={x}"
            );
            x += 0.017;
        }
    }
}

/// Settles spec §9.8: do three subpixel variants earn their 3× atlas cost, or would
/// snapping cell origins to device pixels do just as well?
///
/// The answer depends on the font size, and the default hides it. JetBrains Mono
/// advances 0.6 em, so at 15 pt on a 2× display a cell is exactly 18 device pixels and
/// every column lands on a whole pixel — bucket 0, always. At 13, 14, 16, 17 pt it does
/// not, and columns walk through all three buckets.
///
/// So the variants are free where they are unnecessary and necessary everywhere else.
/// They stay.
#[cfg(test)]
mod subpixel_question {
    use super::*;
    use crate::font::Font;
    use std::collections::BTreeSet;

    /// Grid padding, device pixels at 2× (DESIGN_TOKENS §2: padX = 34 pt).
    const PAD_X: f64 = 68.0;

    fn buckets_used(size: f64, scale: f64) -> (BTreeSet<u8>, f64) {
        let font = Font::new(size, scale).expect("no usable monospace font");
        let cell_w = font.cell_width() * scale;
        let buckets = (0..200u16)
            .map(|col| Atlas::split_pen(PAD_X + f64::from(col) * cell_w).1)
            .collect();
        (buckets, cell_w)
    }

    #[test]
    fn an_integral_cell_width_only_ever_uses_bucket_zero() {
        let (buckets, cell_w) = buckets_used(15.0, 2.0);
        assert_eq!(cell_w, cell_w.round(), "15 pt should give a whole-pixel cell");
        assert_eq!(
            buckets,
            BTreeSet::from([0]),
            "an integral cell width used more than one bucket"
        );
    }

    #[test]
    fn a_fractional_cell_width_needs_every_bucket() {
        // 13 pt: 0.6 em × 13 × 2 = 15.6 device pixels.
        let (buckets, cell_w) = buckets_used(13.0, 2.0);
        assert_ne!(cell_w, cell_w.round(), "13 pt should give a fractional cell");
        assert_eq!(
            buckets,
            BTreeSet::from([0, 1, 2]),
            "a fractional cell width did not exercise all three buckets"
        );
    }

    #[test]
    fn variants_cost_nothing_at_sizes_that_do_not_need_them() {
        // Only the buckets a size actually uses get rasterized, so the 3× figure is a
        // worst case, not a fixed tax.
        let mut atlas = Atlas::new(Font::new(15.0, 2.0).unwrap());
        let cell_w = atlas.font().cell_width() * 2.0;
        for col in 0..80u16 {
            let (_, bucket) = Atlas::split_pen(PAD_X + f64::from(col) * cell_w);
            atlas.index_for('M', bucket);
        }
        assert_eq!(
            atlas.rasterized(),
            1,
            "80 columns of 'M' at an integral cell width rasterized more than one variant"
        );
    }

    #[test]
    fn reachable_buckets_matches_what_the_columns_actually_use() {
        let integral = Font::new(15.0, 2.0).unwrap().cell_width() * 2.0;
        assert_eq!(Atlas::reachable_buckets(PAD_X, integral, 200), vec![0]);

        let fractional = Font::new(13.0, 2.0).unwrap().cell_width() * 2.0;
        assert_eq!(Atlas::reachable_buckets(PAD_X, fractional, 200), vec![0, 1, 2]);
    }

    /// Warming must respect the reachable set, or the app pays the 3× cost the previous
    /// test says it avoids. This is the path the renderer actually takes.
    #[test]
    fn warming_the_way_the_renderer_does_rasterizes_only_reachable_variants() {
        let font = Font::new(15.0, 2.0).unwrap();
        let cell_w = font.cell_width() * 2.0;
        let mut atlas = Atlas::new(font);

        let buckets = Atlas::reachable_buckets(PAD_X, cell_w, 200);
        atlas.warm_buckets('!'..='~', &buckets);
        let reachable = atlas.rasterized();

        let mut naive = Atlas::new(Font::new(15.0, 2.0).unwrap());
        naive.warm('!'..='~');

        assert_eq!(
            naive.rasterized(),
            reachable * 3,
            "the all-buckets warm should cost exactly 3x at this size"
        );
        assert!(reachable > 0);
    }

    #[test]
    fn snapping_instead_of_varying_would_misplace_glyphs_at_fractional_sizes() {
        // The alternative to variants is rounding each column to a whole pixel. Over a
        // line that accumulates into visibly uneven spacing, which is the thing the
        // design's ruler row is drawn to expose.
        let font = Font::new(13.0, 2.0).unwrap();
        let cell_w = font.cell_width() * 2.0;
        let mut worst: f64 = 0.0;
        for col in 0..80u16 {
            let exact = PAD_X + f64::from(col) * cell_w;
            worst = worst.max((exact.round() - exact).abs());
        }
        assert!(
            worst > 0.4,
            "expected snapping to misplace a column by ~half a pixel, got {worst}"
        );

        // With variants the residual error is bounded by half a bucket, 1/6 px.
        let mut worst_variant: f64 = 0.0;
        for col in 0..80u16 {
            let exact = PAD_X + f64::from(col) * cell_w;
            let (pen, bucket) = Atlas::split_pen(exact);
            worst_variant = worst_variant.max((pen + f64::from(bucket) / 3.0 - exact).abs());
        }
        assert!(
            worst_variant <= 1.0 / 6.0 + 1e-9,
            "variant placement error {worst_variant} exceeds a sixth of a pixel"
        );
    }
}

#[cfg(test)]
mod scramble_tests {
    use super::*;
    use crate::font::Font;

    fn atlas() -> Atlas {
        Atlas::new(Font::new(15.0, 2.0).expect("no usable monospace font"))
    }

    /// The handoff says 36 in three places. It is 39, and using 36 would make three
    /// glyphs unreachable through `hash % count`.
    #[test]
    fn the_alphabet_length_is_derived_not_assumed() {
        assert_eq!(SCRAMBLE_ALPHABET.chars().count(), 39);
        assert_ne!(SCRAMBLE_ALPHABET.chars().count(), 36);
        // Spot-check the tail the handoff's count would have hidden.
        let chars: Vec<char> = SCRAMBLE_ALPHABET.chars().collect();
        assert_eq!(&chars[36..], &['F', 'X', 'Z']);
    }

    #[test]
    fn the_strip_is_contiguous_and_uniformly_spaced() {
        let mut a = atlas();
        let strip = a.build_scramble_strip(18.0, 48.0);
        assert_eq!(strip.count, 39);
        assert!(strip.stride > strip.cell_uv[0], "stride must leave a gutter");

        // The whole strip must stay inside the atlas.
        let right = strip.origin[0] + strip.stride * strip.count as f32;
        assert!(right <= 1.0, "strip runs past the atlas edge at {right}");
        assert!(strip.origin[1] + strip.cell_uv[1] <= 1.0);
    }

    #[test]
    fn the_strip_uploads_as_a_single_region() {
        let mut a = atlas();
        a.build_scramble_strip(18.0, 48.0);
        let uploads = a.take_uploads();
        assert_eq!(uploads.len(), 1, "the strip should be one blit, not 39");
        let u = &uploads[0];
        assert_eq!(u.coverage.len(), (u.width * u.height) as usize);
        assert_eq!(u.width, (18 + STRIP_GUTTER) * 39);
    }

    #[test]
    fn every_strip_cell_has_ink() {
        // A blank cell in the strip means a glyph failed to rasterize or landed outside
        // its box, and the morph would flicker to nothing for that index.
        let mut a = atlas();
        a.build_scramble_strip(18.0, 48.0);
        let uploads = a.take_uploads();
        let u = &uploads[0];
        let (cw, stride) = (18u32, 18 + STRIP_GUTTER);
        for i in 0..39u32 {
            let ink: u32 = (0..u.height)
                .flat_map(|y| (0..cw).map(move |x| (x, y)))
                .map(|(x, y)| u32::from(u.coverage[(y * u.width + i * stride + x) as usize]))
                .sum();
            assert!(ink > 0, "strip cell {i} is blank");
        }
    }

    #[test]
    fn the_gutter_between_strip_cells_is_clear() {
        // Wide glyphs like '%' fill their whole advance, so the cells themselves may be
        // ink to the edge. What must be clear is the gutter, which is what linear
        // sampling reaches past a cell boundary.
        let mut a = atlas();
        a.build_scramble_strip(18.0, 48.0);
        let uploads = a.take_uploads();
        let u = &uploads[0];
        let (cw, stride) = (18u32, 18 + STRIP_GUTTER);
        for i in 0..39u32 {
            for g in 0..STRIP_GUTTER {
                let x = i * stride + cw + g;
                let ink: u32 = (0..u.height)
                    .map(|y| u32::from(u.coverage[(y * u.width + x) as usize]))
                    .sum();
                assert_eq!(ink, 0, "gutter column {g} after cell {i} has ink");
            }
        }
    }

    #[test]
    fn the_quad_places_the_strip_where_a_real_glyph_would_sit() {
        let mut a = atlas();
        let baseline = (a.font().baseline() * a.font().scale()).round() as f32;
        let strip = a.build_scramble_strip(18.0, 48.0);
        assert_eq!(strip.quad_offset, [0.0, -baseline]);
        assert_eq!(strip.quad_size, [18.0, 48.0]);
    }
}
