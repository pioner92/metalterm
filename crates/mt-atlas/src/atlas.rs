//! The glyph atlas: a coverage texture plus the table the vertex shader indexes.
//!
//! The atlas stores **coverage**, not colour. Colour is per-instance.
//! This crate owns the CPU side — packing, rasterization, and the table — and hands
//! `Upload`s to `mt-gpu`, which owns the texture.

use std::collections::HashMap;

use crate::boxdraw;
use crate::font::Font;
use crate::fontset::{FontId, FontSet, Style};
use crate::packer::ShelfPacker;
use crate::raster::{RasterGlyph, Rasterizer, SUBPIXEL_BUCKETS};

/// 4096², R8. At 16 MB it holds tens of thousands of subpixel variants comfortably.
pub const ATLAS_SIZE: u32 = 4096;

/// Edge of the **colour** page, texels. 512², RGBA8 — 1 MB.
///
/// Sized to emoji demand rather than mirrored off [`ATLAS_SIZE`], because the two hold
/// different things. A real session shows tens of distinct emoji, not thousands: at the
/// shipped 14 pt on a 2× backing an emoji rasterizes to roughly 40×40 device pixels, so
/// this page holds on the order of 130–150 of them once shelf waste is paid — measured
/// by `colour_capacity_question`, not estimated. The same page at 4096² would be **64
/// MB** of RGBA to hold pictures a 512² page never fills.
pub const COLOUR_PAGE_SIZE: u32 = 512;

/// Marks a glyph-table index as living in the **colour** store rather than the coverage
/// atlas.
///
/// The first of `CellInstance.glyph`'s reserved slice bits, which cost nothing because
/// every reader already masks them off — `cell.metal`'s `glyphs[ci.glyph & 0x00FFFFFFu]`,
/// `uitext.metal`'s the same, and `renderer.rs`'s overlay coverage check. Carrying the
/// flag here rather than in [`GlyphEntry`] is what keeps that struct at 32 bytes: a field
/// there would cost every Latin letter in the table to describe a property only emoji
/// have.
pub const COLOUR_BIT: u32 = 1 << 24;

/// Glyph table index reserved for a blank cell.
///
/// Its entry has zero size, so the vertex shader's existing degenerate-collapse path
/// handles blanks with no extra branch.
pub const BLANK_INDEX: u32 = 0;

/// What identifies one rasterized picture in the atlas.
///
/// `font` is load-bearing: glyph ids are indices into a particular font's table, so
/// two fonts in one atlas without it would silently hand back one font's picture for
/// the other's character. Adding fallback without adding this field is exactly that
/// bug.
/// `set` is load-bearing for the same reason: a `FontId` is an index into one
/// [`FontSet`], so the 10 pt UI set's font 0 and the grid set's font 0 are different
/// faces. Without it, a pill label would hand back the grid's picture of the same
/// character at the wrong size. It costs nothing — the struct already padded to 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub set: u8,
    pub font: FontId,
    pub glyph: u16,
    pub bucket: u8,
}

/// A base character plus the combining marks it can carry. Mirrors
/// `mt_core::screen::MAX_MARKS` plus the base.
///
/// The mirroring is load-bearing and cannot be expressed as a shared constant: this crate
/// rasterises glyphs and knows nothing about the terminal model, and inverting that to
/// import `mt-core` would be the wrong dependency. So the pairing is asserted from the crate
/// that sees both — `mt-gpu`'s `the_two_mark_caps_stay_paired`. Left smaller than
/// `MAX_MARKS + 1`, a mark is kept in the cell and silently dropped here, so the screen shows
/// less than the buffer holds.
pub const MAX_CLUSTER_PARTS: usize = 4;

/// A composed cluster: the base and its marks, each as (font, glyph), zero-padded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ClusterKey {
    parts: [(FontId, u16); MAX_CLUSTER_PARTS],
    set: u8,
    bucket: u8,
}

/// A **shaped** grapheme cluster's cache key: the text itself, not resolved parts.
///
/// Deliberately not a widened [`ClusterKey`], and the reason is the same one that keeps
/// `index_for_shaped` a different entry point from `index_for_cluster`. That key holds
/// `(font, glyph)` pairs because the stacking path resolves each part *before* it draws;
/// shaping resolves nothing in advance — `CTLine` chooses the glyphs, and a family emoji's
/// seven scalars become one glyph that no per-part resolution could have named. The text is
/// therefore the only thing that identifies the picture.
///
/// It also keeps [`MAX_CLUSTER_PARTS`] where it was. That constant is paired with
/// `mt_core::screen::MAX_MARKS` by `mt-gpu`'s `the_two_mark_caps_stay_paired`, and the
/// pairing still describes the marks path exactly: base plus up to three combining marks,
/// each resolved separately and stacked at one pen. A cluster is unbounded and takes no
/// slot in that array, so neither cap moves and the paired test is untouched.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ShapedKey {
    text: Box<[char]>,
    set: u8,
    bucket: u8,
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

/// The morph alphabet, in exactly this order.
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
/// free.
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

/// A region of the **colour** page waiting to be blitted. Four bytes per pixel,
/// premultiplied RGBA.
///
/// Its own type rather than a fourth field on [`Upload`]: the two go to different
/// textures with different pixel formats, and a single type would put the choice of
/// which behind a runtime check on every blit.
pub struct ColourUpload {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The colour store: one page beside the coverage atlas, **created on the first colour
/// glyph and never before**.
///
/// Lazy allocation is not an optimization here, it is the property the row was accepted
/// on: a session that draws no emoji — a build log, a `git log`, every TUI that is not a
/// chat client — allocates none of this and its glyph memory is what it was before this
/// path existed. `an_atlas_that_draws_no_colour_glyph_allocates_no_colour_store` is the
/// guard.
struct ColourPage {
    packer: ShelfPacker,
    pending: Vec<ColourUpload>,
    /// Pictures packed since the last reset.
    packed: u32,
    /// Pictures the page had no room for since the last reset.
    pack_failures: u32,
}

impl ColourPage {
    fn new(size: u32) -> Self {
        Self {
            packer: ShelfPacker::new(size, size),
            pending: Vec::new(),
            packed: 0,
            pack_failures: 0,
        }
    }
}

pub struct Atlas {
    /// Set 0 is the grid and is the only metrics authority. Further sets are the UI
    /// sizes the output-element kit draws pill labels, keycaps and captions at — in the
    /// *same* texture, because one draw binds one fragment texture.
    face_sets: Vec<FontSet>,
    /// `(size bits, weight bits) -> set`, for the classes opened through
    /// [`Atlas::face_set_for`]. Kept here rather than in each caller: see that method.
    /// A linear scan over a handful of entries beats hashing two `f64`s.
    face_keys: Vec<(u64, u64, u8)>,
    rasterizer: Rasterizer,
    /// Texture edge, texels. Square. Injectable so exhaustion is testable without
    /// rasterizing the tens of thousands of glyphs it takes to fill 4096².
    size: u32,
    packer: ShelfPacker,
    map: HashMap<GlyphKey, u32>,
    /// Composed base-plus-marks pictures. Consulted only for cells that carry marks,
    /// so an ASCII session never touches it.
    clusters: HashMap<ClusterKey, u32>,
    /// Shaped clusters, keyed by their text. One entry per distinct cluster per subpixel
    /// bucket, and a colour cluster collapses to bucket 0 — so a screen of family emoji
    /// holds **one** shaped picture however many cells show it.
    shaped: HashMap<ShapedKey, u32>,
    entries: Vec<GlyphEntry>,
    pending: Vec<Upload>,
    rasterized: u32,
    /// Glyphs the texture had no room for **since the last reset**. Non-zero means the
    /// atlas is full and characters are drawing blank.
    pack_failures: u32,
    /// Bumped on every reset. `mt-gpu` watches it to know its texture and glyph tables
    /// describe an atlas that no longer exists.
    generation: u32,
    scramble: ScrambleStrip,
    /// `None` until the first colour glyph is asked for. See [`ColourPage`].
    colour: Option<ColourPage>,
    /// Edge of the colour page when one is opened. Injectable for the same reason
    /// `size` is: exhaustion has to be testable without rasterizing a page full of emoji.
    colour_size: u32,
}

impl Atlas {
    pub fn new(fonts: FontSet) -> Self {
        Self::with_size(fonts, ATLAS_SIZE)
    }

    pub fn with_size(fonts: FontSet, size: u32) -> Self {
        Self {
            face_sets: vec![fonts],
            face_keys: Vec::new(),
            rasterizer: Rasterizer::new(),
            size,
            packer: ShelfPacker::new(size, size),
            map: HashMap::new(),
            clusters: HashMap::new(),
            shaped: HashMap::new(),
            // Index 0 is the blank entry, and it is never packed.
            entries: vec![GlyphEntry::default()],
            pending: Vec::new(),
            rasterized: 0,
            pack_failures: 0,
            generation: 0,
            scramble: ScrambleStrip::default(),
            colour: None,
            colour_size: COLOUR_PAGE_SIZE,
        }
    }

    /// Shrinks the colour page this atlas would open. Tests only — production takes
    /// [`COLOUR_PAGE_SIZE`].
    #[cfg(test)]
    fn with_colour_size(mut self, size: u32) -> Self {
        self.colour_size = size;
        self
    }

    /// Texture edge in texels.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// Bumped whenever the atlas is emptied. A caller holding indices or a texture from
    /// an older generation must throw them away.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Whether the texture ran out of room since the last reset.
    pub fn is_full(&self) -> bool {
        self.pack_failures > 0
    }

    /// Empties the atlas so a full texture can be repacked from what is on screen now.
    ///
    /// Without this a session that exhausts the atlas — a long CJK log, a font-heavy
    /// TUI — draws every *subsequent* new character blank for as long as it runs, and
    /// nothing ever recovers, because the misses are cached as blanks too.
    ///
    /// Every index handed out before this call is void. The generation is what tells
    /// the renderer so: it re-clears the texture and re-uploads the glyph tables rather
    /// than reading entries that now describe different pictures.
    pub fn reset(&mut self) {
        self.packer = ShelfPacker::new(self.size, self.size);
        self.map.clear();
        self.clusters.clear();
        // The shaped cache holds indices into the same table, so it goes with the others —
        // a stale entry here would name a slot that now holds a different picture.
        self.shaped.clear();
        self.entries.clear();
        self.entries.push(GlyphEntry::default());
        self.pending.clear();
        self.pack_failures = 0;
        self.rasterized = 0;
        self.scramble = ScrambleStrip::default();
        // The page is emptied, not dropped: a session that has shown one emoji will show
        // another, and the texture behind it is already allocated. A session that has
        // shown none still holds `None` here and a reset does not change that.
        if let Some(page) = &mut self.colour {
            *page = ColourPage::new(self.colour_size);
        }
        self.generation = self.generation.wrapping_add(1);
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
        let baseline =
            (self.grid_set().primary().baseline() * self.grid_set().primary().scale()).round();

        // A wide glyph like '%' fills its whole advance, so cells cannot simply abut:
        // linear sampling at the shared edge would pull in the neighbour. The gutter is
        // never sampled, so a bleed reads as transparent instead.
        let stride = cw + STRIP_GUTTER;
        let total_w = stride * chars.len() as u32;
        let Some(slot) = self.packer.insert(total_w, ch) else {
            self.pack_failures += 1;
            return ScrambleStrip::default();
        };

        // One buffer for the whole strip, so it goes up as a single blit.
        let mut coverage = vec![0u8; (total_w * ch) as usize];
        for (i, &c) in chars.iter().enumerate() {
            let Some(glyph) = self.grid_set().primary().glyph(c) else {
                continue;
            };
            let Some(raster) = self
                .rasterizer
                .rasterize(self.grid_set().primary(), glyph, 0)
            else {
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

        let size = self.size as f32;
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

    /// The face the grid takes its metrics from.
    ///
    /// Never a bold, italic or fallback face: those have their own advances, and a grid
    /// whose column width depended on which script was on screen would reflow itself
    /// every time a CJK character appeared.
    pub fn font(&self) -> &Font {
        self.grid_set().primary()
    }

    pub fn fonts(&self) -> &FontSet {
        self.grid_set()
    }

    /// The face set behind a size class. Callers measure element labels through this —
    /// `textWidth` must come from the face the label will actually be drawn in.
    ///
    /// An id this atlas does not have falls back to the grid's own set, matching what
    /// [`Self::face_set_for`] does when a face cannot be built: element text at the wrong
    /// size, rather than a panic in the middle of a frame.
    pub fn face_set(&self, set: u8) -> &FontSet {
        self.face_sets
            .get(usize::from(set))
            .unwrap_or_else(|| self.grid_set())
    }

    /// The size class for `(size, weight)`, opening it on first use.
    ///
    /// Keyed **on the atlas**, which is the thing that owns the pictures. One `Atlas` is
    /// shared by every terminal at the same font size and backing scale, so a table kept
    /// per caller meant each tab opened its own `FontSet` for the same 10 pt label and
    /// rasterized its own duplicate copies of the same glyphs into the one 4096² sheet —
    /// exactly what sharing the atlas exists to avoid. It also grew without bound: a
    /// caller that dropped its table on a font change came back to the *same cached*
    /// atlas and opened everything again, until the 256 the id has room for ran out.
    pub fn face_set_for(&mut self, size: f64, weight: f64) -> Result<u8, crate::FontError> {
        // Exact bits: two sizes that differ below f64 rounding are the same face.
        let (s, w) = (size.to_bits(), weight.to_bits());
        if let Some(&(.., set)) = self.face_keys.iter().find(|&&(a, b, _)| a == s && b == w) {
            return Ok(set);
        }
        let scale = self.grid_set().primary().scale();
        let set = self.add_face_set(FontSet::new_weighted(size, scale, weight)?);
        self.face_keys.push((s, w, set));
        Ok(set)
    }

    /// Opens another size class in this atlas and returns its id.
    ///
    /// Costs one `FontSet` (~23 ms, a few KB) and **no texture** — the pictures land in
    /// the same 4096² sheet the grid uses, which is what lets one draw sample both.
    ///
    /// Prefer [`Self::face_set_for`], which will not open the same class twice.
    /// The 257th class reuses the grid's own set rather than panicking. `face_sets` never
    /// evicts, so a session that lives long enough — every font size the settings offer,
    /// across a 1x display and a 2x one, over days — can reach the end of a `u8`. Text
    /// drawn in the wrong size class is a cosmetic wrong; an `expect` here takes every
    /// window in the process.
    pub fn add_face_set(&mut self, fonts: FontSet) -> u8 {
        let Ok(id) = u8::try_from(self.face_sets.len()) else {
            return 0;
        };
        self.face_sets.push(fonts);
        id
    }

    fn grid_set(&self) -> &FontSet {
        &self.face_sets[0]
    }

    /// Resolution memoizes, so it needs `&mut`. Exposed for callers that must know
    /// *which* font a character landed in rather than just its atlas index.
    pub fn fonts_mut(&mut self) -> &mut FontSet {
        &mut self.face_sets[0]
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
    pub fn index_for(&mut self, c: char, style: Style, bucket: u8) -> u32 {
        self.index_for_in(0, c, style, bucket)
    }

    /// As [`Self::index_for`], but in a size class opened by [`Self::add_face_set`].
    pub fn index_for_in(&mut self, set: u8, c: char, style: Style, bucket: u8) -> u32 {
        if boxdraw::is_synthesised(c) {
            return self.index_for_synthesised(set, c);
        }
        let Some(resolved) = self.face_sets[usize::from(set)].resolve(c, style) else {
            return BLANK_INDEX;
        };
        self.index_for_glyph_in(set, resolved.font, resolved.glyph, bucket)
    }

    /// The index for a box-drawing or block character, drawn from the cell rectangle
    /// rather than taken from the font — see [`crate::boxdraw`] for why the font's own
    /// outlines cannot be used.
    ///
    /// Keyed under the real `set`, so a size class or backing scale that opened its own
    /// face set gets its own bitmaps and a stale one is impossible. `font` is 0 and
    /// meaningless; the discriminator is `bucket`, which is [`SUBPIXEL_BUCKETS`] — a
    /// value no rasterized entry can hold, because those are all taken modulo it.
    /// Subpixel variants would be pointless here anyway: the picture is cell-sized and
    /// lands on a whole-pixel pen.
    fn index_for_synthesised(&mut self, set: u8, c: char) -> u32 {
        let key = GlyphKey {
            set,
            font: 0,
            glyph: c as u16,
            bucket: SUBPIXEL_BUCKETS,
        };
        if let Some(&index) = self.map.get(&key) {
            return index;
        }
        let index = self
            .synthesise(set, c)
            .map_or(BLANK_INDEX, |raster| self.pack_raster(raster));
        self.map.insert(key, index);
        index
    }

    /// Draws one synthesised cell into a padded coverage bitmap.
    ///
    /// The one-pixel transparent border mirrors what [`crate::raster`] gives every other
    /// glyph. The packer packs tight, and these bitmaps carry ink right up to their own
    /// edge, so without the border a neighbour in the atlas could bleed across the seam
    /// under linear filtering — the exact artefact this whole path exists to remove.
    fn synthesise(&self, set: u8, c: char) -> Option<RasterGlyph> {
        let font = self.face_sets[usize::from(set)].primary();
        let scale = font.scale();
        let (w, h) = boxdraw::cell_size(c, font.cell_width() * scale, font.cell_height() * scale);
        let cell = boxdraw::render(c, w, h)?;

        let (padded_w, padded_h) = (w + 2, h + 2);
        let mut coverage = vec![0u8; (padded_w as usize) * (padded_h as usize)];
        for row in 0..h {
            let src = (row * w) as usize;
            let dst = ((row + 1) * padded_w + 1) as usize;
            coverage[dst..dst + w as usize].copy_from_slice(&cell[src..src + w as usize]);
        }

        // The pen sits on the baseline; the cell starts a baseline above it. `baseline`
        // is snapped to the device grid at construction, so this is a whole pixel and
        // the bitmap lands texel-aligned — which is what keeps a hard edge hard.
        let top = font.baseline() * scale;
        debug_assert!(
            (top - top.round()).abs() < 1e-9,
            "baseline {top} is not on the device grid; box drawing would resample"
        );
        Some(RasterGlyph {
            coverage,
            width: padded_w,
            height: padded_h,
            left: -1,
            top: -(top.round() as i32) - 1,
        })
    }

    /// The index for a base character carrying combining marks, rasterized as one
    /// picture.
    ///
    /// `marks` is terminated by `'\0'`, matching how a cell stores them. With no marks
    /// this is exactly [`Atlas::index_for`] and costs nothing extra — which matters,
    /// because the caller cannot know without checking and the check is one comparison.
    pub fn index_for_cluster(
        &mut self,
        base: char,
        marks: &[char],
        style: Style,
        bucket: u8,
    ) -> u32 {
        // A box-drawing base is synthesised whatever it is carrying. Nothing in the range
        // takes combining marks, so dropping them costs no picture anyone would notice.
        if boxdraw::is_synthesised(base) {
            return self.index_for_synthesised(0, base);
        }
        // U+FE0F is the emoji presentation selector: the stream is asking for the colour
        // spelling of a character whose default is text. `⚠️`, `❤️`, `⭐️` and `⏱️` all
        // arrive this way, and without this they resolve to the text family's perfectly
        // good monochrome glyph — which is the right answer for a bare `⚠` and the wrong
        // one here. A base with no colour face falls straight through to the text glyph.
        let promoted = marks
            .iter()
            .take_while(|c| **c != '\0')
            .any(|c| *c == '\u{FE0F}')
            .then(|| self.face_sets[0].resolve_in_emoji_face(base))
            .flatten();
        let Some(resolved) = promoted.or_else(|| self.face_sets[0].resolve(base, style)) else {
            return BLANK_INDEX;
        };
        // A colour cluster collapses to one bucket, exactly as a colour single does — or
        // the cache would hold three identical emoji pictures for three pen positions
        // nobody can tell apart.
        let bucket = if self.face_sets[0].font(resolved.font).is_colour() {
            0
        } else {
            bucket % SUBPIXEL_BUCKETS
        };

        let mut key = ClusterKey {
            parts: [(0, 0); MAX_CLUSTER_PARTS],
            set: 0,
            bucket,
        };
        key.parts[0] = (resolved.font, resolved.glyph);
        let mut count = 1;
        for &mark in marks.iter().take_while(|c| **c != '\0') {
            if count == MAX_CLUSTER_PARTS {
                break;
            }
            // A mark the primary family lacks cascades like any other character.
            if let Some(part) = self.face_sets[0].resolve(mark, style) {
                key.parts[count] = (part.font, part.glyph);
                count += 1;
            }
        }
        if count == 1 {
            return self.index_for_glyph(resolved.font, resolved.glyph, bucket);
        }

        if let Some(&index) = self.clusters.get(&key) {
            return index;
        }
        let index = self.pack_cluster(&key.parts[..count], bucket);
        self.clusters.insert(key, index);
        index
    }

    /// The index for a grapheme cluster drawn as **one shaped glyph**.
    ///
    /// A different entry point from [`Self::index_for_cluster`] rather than a widening of
    /// it, because the two answer different questions. That one composes a base and its
    /// combining marks by resolving each separately and drawing them at one pen — correct
    /// for an acute over an `e`, and the reason it exists. This one hands the whole
    /// sequence to CoreText, which runs the font's own ligature substitution: 👨‍👩‍👧‍👦 is
    /// **one glyph** in Apple Color Emoji, not seven overlaid.
    ///
    /// Storing a cluster correctly while drawing it through the stacking path is what
    /// `R7-02d` measured as a *regression* — 🇺🇸 as two boxed letters on one square, 👍🏽 as a
    /// thumb with the swatch painted over it — which is why the model half and this land
    /// together.
    ///
    /// Rasterised **once per distinct cluster**, cached here, never per frame.
    pub fn index_for_shaped(&mut self, text: &[char], style: Style, bucket: u8) -> u32 {
        // A one-scalar "cluster" is a single character and takes the path that already
        // draws one — the caller cannot always know, and the check is one comparison.
        if text.len() < 2 {
            let Some(&c) = text.first() else {
                return BLANK_INDEX;
            };
            return self.index_for(c, style, bucket);
        }
        // The base picks the face, and an emoji base picks the colour one. This is the
        // same promotion `index_for_cluster` does for a VS16 mark, reached here by the
        // base's own presentation rather than by a selector.
        let base = text[0];
        let resolved = self.face_sets[0]
            .resolve_in_emoji_face(base)
            .or_else(|| self.face_sets[0].resolve(base, style));
        let Some(resolved) = resolved else {
            return BLANK_INDEX;
        };
        // A colour cluster collapses to one bucket, exactly as a colour single does — three
        // identical emoji pictures for three pen positions nobody can tell apart is pure
        // waste of the colour page.
        let colour = self.face_sets[0].font(resolved.font).is_colour();
        let bucket = if colour { 0 } else { bucket % SUBPIXEL_BUCKETS };

        let key = ShapedKey {
            text: text.into(),
            set: 0,
            bucket,
        };
        if let Some(&index) = self.shaped.get(&key) {
            return index;
        }
        let font = self.face_sets[0].font(resolved.font);
        let index = if colour {
            match self.rasterizer.rasterize_colour_shaped(font, text) {
                Some(glyph) if !glyph.is_blank() => self.pack_colour(glyph),
                _ => BLANK_INDEX,
            }
        } else {
            match self.rasterizer.rasterize_shaped(font, text, bucket) {
                Some(raster) if !raster.is_blank() => self.pack_raster(raster),
                _ => BLANK_INDEX,
            }
        };
        self.shaped.insert(key, index);
        index
    }

    fn pack_cluster(&mut self, parts: &[(FontId, u16)], bucket: u8) -> u32 {
        let fonts: Vec<(&Font, u16)> = parts
            .iter()
            .map(|&(font, glyph)| (self.face_sets[0].font(font), glyph))
            .collect();
        // The base decides the store. This is the live path for an emoji, not a corner:
        // `🔥\u{FE0F}` reaches the atlas as a base carrying VS16 as a mark, and so does
        // every ZWJ sequence — routing only the single-glyph path would fix the rarer
        // spelling and leave the common one monochrome.
        if fonts[0].0.is_colour() {
            let Some(colour) = self.rasterizer.rasterize_colour_cluster(&fonts) else {
                return BLANK_INDEX;
            };
            if colour.is_blank() {
                return BLANK_INDEX;
            }
            return self.pack_colour(colour);
        }
        let Some(raster) = self.rasterizer.rasterize_cluster(&fonts, bucket) else {
            return BLANK_INDEX;
        };
        if raster.is_blank() {
            return BLANK_INDEX;
        }
        self.pack_raster(raster)
    }

    pub fn index_for_glyph(&mut self, font: FontId, glyph: u16, bucket: u8) -> u32 {
        self.index_for_glyph_in(0, font, glyph, bucket)
    }

    pub fn index_for_glyph_in(&mut self, set: u8, font: FontId, glyph: u16, bucket: u8) -> u32 {
        if self.face_sets[usize::from(set)].font(font).is_colour() {
            return self.index_for_colour(set, font, glyph);
        }
        let key = GlyphKey {
            set,
            font,
            glyph,
            bucket: bucket % SUBPIXEL_BUCKETS,
        };
        if let Some(&index) = self.map.get(&key) {
            return index;
        }

        let Some(raster) = self.rasterizer.rasterize(
            self.face_sets[usize::from(set)].font(font),
            glyph,
            key.bucket,
        ) else {
            self.map.insert(key, BLANK_INDEX);
            return BLANK_INDEX;
        };
        if raster.is_blank() {
            self.map.insert(key, BLANK_INDEX);
            return BLANK_INDEX;
        }

        let index = self.pack_raster(raster);
        self.map.insert(key, index);
        index
    }

    /// The index for a glyph from a colour face, rasterized into the colour store.
    ///
    /// Keyed at **bucket 0 always**. The three subpixel variants the coverage atlas keeps
    /// are a 3× cost that buys stem alignment in a column of letters; an emoji has no
    /// stems, so one bucket is the whole saving and it is perceptual rather than
    /// accidental. A colour face's glyphs never take the coverage path, so bucket 0
    /// cannot collide with a monochrome entry.
    fn index_for_colour(&mut self, set: u8, font: FontId, glyph: u16) -> u32 {
        let key = GlyphKey {
            set,
            font,
            glyph,
            bucket: 0,
        };
        if let Some(&index) = self.map.get(&key) {
            return index;
        }

        let index = match self
            .rasterizer
            .rasterize_colour(self.face_sets[usize::from(set)].font(font), glyph)
        {
            Some(colour) if !colour.is_blank() => self.pack_colour(colour),
            _ => BLANK_INDEX,
        };
        self.map.insert(key, index);
        index
    }

    /// Finds a home in the **colour** page for a premultiplied-RGBA picture, opening the
    /// page if this is the first colour glyph this atlas has ever been asked for.
    ///
    /// The returned index carries [`COLOUR_BIT`], which is what tells the fragment shader
    /// to sample colour instead of multiplying coverage by the foreground.
    fn pack_colour(&mut self, glyph: crate::raster::ColourGlyph) -> u32 {
        let colour_size = self.colour_size;
        let page = self
            .colour
            .get_or_insert_with(|| ColourPage::new(colour_size));

        let Some(slot) = page.packer.insert(glyph.width, glyph.height) else {
            // Same posture as a full coverage atlas: the emoji draws blank, the counter
            // makes it visible rather than mysterious.
            page.pack_failures += 1;
            return BLANK_INDEX;
        };

        let size = colour_size as f32;
        let entry = GlyphEntry {
            offset: [glyph.left as f32, glyph.top as f32],
            size: [glyph.width as f32, glyph.height as f32],
            // Normalized against the **colour** page's edge, not the coverage sheet's:
            // the two are different textures and different sizes.
            uv: [slot.x as f32 / size, slot.y as f32 / size],
            uv_size: [glyph.width as f32 / size, glyph.height as f32 / size],
        };

        page.pending.push(ColourUpload {
            x: slot.x,
            y: slot.y,
            width: glyph.width,
            height: glyph.height,
            pixels: glyph.pixels,
        });
        page.packed += 1;

        // One shared table, so a colour entry costs no second buffer and no second bind
        // of the glyph table — only the flag distinguishes it.
        let index = self.entries.len() as u32;
        self.entries.push(entry);
        self.rasterized += 1;
        index | COLOUR_BIT
    }

    /// Whether a colour page has ever been opened. False for every session that draws no
    /// emoji, which is the acceptance property of `R9k-01`.
    pub fn has_colour_page(&self) -> bool {
        self.colour.is_some()
    }

    /// Bytes the colour store costs on the GPU. **Zero until the first colour glyph.**
    pub fn colour_page_bytes(&self) -> usize {
        match self.colour {
            Some(_) => (self.colour_size as usize) * (self.colour_size as usize) * 4,
            None => 0,
        }
    }

    /// Edge of the colour page in texels, whether or not one is open.
    pub fn colour_page_size(&self) -> u32 {
        self.colour_size
    }

    /// Colour pictures packed since the last reset.
    pub fn colour_pictures(&self) -> u32 {
        self.colour.as_ref().map_or(0, |page| page.packed)
    }

    /// Colour pictures the page had no room for. Non-zero means emoji are drawing blank.
    pub fn colour_pack_failures(&self) -> u32 {
        self.colour.as_ref().map_or(0, |page| page.pack_failures)
    }

    /// Hands over the colour regions blitted since the last call.
    pub fn take_colour_uploads(&mut self) -> Vec<ColourUpload> {
        self.colour
            .as_mut()
            .map(|page| std::mem::take(&mut page.pending))
            .unwrap_or_default()
    }

    pub fn has_colour_uploads(&self) -> bool {
        self.colour
            .as_ref()
            .is_some_and(|page| !page.pending.is_empty())
    }

    /// Finds a home in the texture for a rasterized picture and records its table entry.
    ///
    /// Shared by single glyphs and clusters: everything past rasterization is identical,
    /// and the shader cannot tell the two apart — nor should it.
    fn pack_raster(&mut self, raster: RasterGlyph) -> u32 {
        let Some(slot) = self.packer.insert(raster.width, raster.height) else {
            // A full atlas is not fatal: the glyph renders blank this session and the
            // counter makes it visible rather than mysterious.
            self.pack_failures += 1;
            return BLANK_INDEX;
        };

        let size = self.size as f32;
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
        self.rasterized += 1;
        index
    }

    /// Which subpixel buckets a layout can actually produce.
    ///
    /// Depends on both the padding and the cell width, so it is measured rather than
    /// derived: at an integral cell width only bucket 0 is reachable, and warming the
    /// other two would rasterize and upload variants nothing ever indexes.
    ///
    /// **A half-point of font size changes the atlas cost of the same text by 3×, and this
    /// function is the cliff.** The cell is `pt × 1.2` device pixels on a 2× backing, so only
    /// the sizes where that lands on a whole pixel ask for one bucket instead of three. Swept
    /// over `Field::FontSize`'s whole 10.0–20.0 range by
    /// `capacity_question::how_many_subpixel_buckets_a_real_layout_reaches`:
    /// **5 of 21 settable sizes reach one bucket — 10.0, 12.5, 15.0, 17.5, 20.0 — and the
    /// shipped default of 14.0 is not one of them.** What that buys is capacity, measured by
    /// `how_many_distinct_ideographs_fit_on_top_of_a_latin_day`: on top of an identical Latin
    /// day the sheet holds **15 420 distinct ideographs at 15 pt against 4 995 at 14 pt**.
    ///
    /// So *"it went blank after I nudged the text size"* is a report this arithmetic can
    /// really produce, on CJK-heavy output, from a half-point step. It is not a defect — `mod
    /// subpixel_question` shows the three variants earn their cost wherever they are
    /// reachable — it is a cliff nothing said out loud until `R9c-02`.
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
                self.index_for(c, Style::Regular, bucket);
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

    /// Glyphs the texture had no room for. Should read 0 for a whole session; when it
    /// does not, the atlas is full and those characters are drawing blank.
    pub fn pack_failures(&self) -> u32 {
        self.pack_failures
    }
}

#[cfg(test)]
#[path = "atlas/tests/core.rs"]
mod tests;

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
/// Settles `R9b-05`'s own "done": **`font.family` must not fail to a blank grid**
/// (`prod-readiness.md:1640`).
///
/// The two ways a named family can go wrong fail differently and only one of them is
/// caught by "is the face missing", so both are measured here rather than argued:
///
/// * a name **nothing on this machine has** — `Font::with_family` rejects CoreText's silent
///   substitution, so without the chain behind it there is no face at all, which is the
///   blank grid literally;
/// * a name that **is installed and is not monospaced** — `with_family` succeeds, the
///   chain never runs, and what saves the grid instead is that the cell comes from
///   `size × CELL_WIDTH_RATIO` and not from the face.
///
/// `font.rs`'s two tests establish the *faces*. These establish the **pictures**, which is
/// the level at which a grid is actually blank or not: an entry that packs no ink draws
/// nothing however well the face resolved.
#[cfg(test)]
#[path = "atlas/tests/family_fallback.rs"]
mod family_fallback;

#[cfg(test)]
#[path = "atlas/tests/subpixel_question.rs"]
mod subpixel_question;

#[cfg(test)]
#[path = "atlas/tests/scramble_tests.rs"]
mod scramble_tests;

/// Settles W6: is the failure mode this file names at `:206` — *"the atlas is full and
/// characters are drawing blank"* — reachable by a session, or only by a flood?
///
/// The instrument is [`Atlas::pack_failures`] read off a **full-size** atlas fed through the
/// production entry points, not a modelled capacity compared against a modelled census: that
/// would multiply two estimates. [`Atlas::occupancy`] sums packed area only
/// (`packer.rs:71, 89`) and so under-reports shelf waste — it is printed as colour, never as
/// the verdict.
///
/// The denominator is **one `(size, scale)` pair**, because that is what one atlas is:
/// `mt-gpu`'s `context.rs:199-224` keys atlases on exactly those bits and reclaims the ones
/// no terminal holds, so walking the font size opens *another* texture rather than crowding
/// this one. Only the UI size classes (`GlyphKey::set`, opened through
/// [`Atlas::face_set_for`]) share a sheet with the grid.
#[cfg(test)]
#[path = "atlas/tests/capacity_question.rs"]
mod capacity_question;

/// `R9k-01`: the colour glyph path — detection, the separate store, and the guarantee
/// the row was accepted on.
///
/// The acceptance property is a **guard, not a promise**: a session that draws no emoji
/// must allocate no colour store at all and its glyph memory must be what it was before
/// this path existed. That is measurable with counts, which is why it is a test rather
/// than a paragraph.
#[cfg(test)]
#[path = "atlas/tests/colour_glyphs.rs"]
mod colour_glyphs;

/// The bytes `R9k-01` owes, counted rather than estimated — `capacity_question`'s method
/// applied to the colour store.
///
/// Counts, not timings: this session ran in a fan-out round and a frame time taken under
/// three concurrent builds reports their cost as its own (`REMEDIATION.md` §1.11).
#[cfg(test)]
#[path = "atlas/tests/colour_capacity_question.rs"]
mod colour_capacity_question;
